use super::*;
use axum::{
    body::Body,
    http::{HeaderMap, Request},
};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

struct Test {
    state: AppState,
    app: Router,
    dir: tempfile::TempDir,
    participants: Arc<std::sync::Mutex<Vec<String>>>,
    disconnected: Arc<std::sync::Mutex<Vec<String>>>,
    fail_disconnect: Arc<std::sync::atomic::AtomicBool>,
    fail_rooms: Arc<std::sync::Mutex<std::collections::HashSet<String>>>,
    deleted_rooms: Arc<std::sync::Mutex<Vec<String>>>,
    /// Calls on the fake LiveKit, by room: each participant as LiveKit
    /// lists it. A room that isn't here has `participants` in it.
    calls: Arc<std::sync::Mutex<std::collections::BTreeMap<String, Vec<Value>>>>,
    /// What was sent into calls (`SendData` bodies).
    sent: Arc<std::sync::Mutex<Vec<Value>>>,
}
impl Test {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        // Fake LiveKit room service: exercise the actual disconnect HTTP path.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let api = format!("http://{}", listener.local_addr().unwrap());
        let participants = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let disconnected = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let fail_disconnect = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let fail_rooms = Arc::new(std::sync::Mutex::new(std::collections::HashSet::new()));
        let deleted_rooms = Arc::new(std::sync::Mutex::new(Vec::new()));
        let (failed_rooms, deleted) = (fail_rooms.clone(), deleted_rooms.clone());
        let calls = Arc::new(std::sync::Mutex::new(std::collections::BTreeMap::<
            String,
            Vec<Value>,
        >::new()));
        let sent = Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
        let (rooms, data) = (calls.clone(), sent.clone());
        let (active, removed, fail) = (
            participants.clone(),
            disconnected.clone(),
            fail_disconnect.clone(),
        );
        tokio::spawn(async move {
            axum::serve(
                listener,
                Router::new().fallback(move |uri: axum::http::Uri, Json(body): Json<Value>| {
                    let (active, removed, fail) = (active.clone(), removed.clone(), fail.clone());
                    let (failed_rooms, deleted) = (failed_rooms.clone(), deleted.clone());
                    let (rooms, data) = (rooms.clone(), data.clone());
                    async move {
                        if uri.path().ends_with("ListRooms") {
                            let rooms: Vec<_> = rooms
                                .lock()
                                .unwrap()
                                .iter()
                                .map(|(name, people)| {
                                    json!({"name":name,"num_participants":people.len(),"creation_time":"1700000000"})
                                })
                                .collect();
                            return (StatusCode::OK, Json(json!({"rooms":rooms})));
                        }
                        if uri.path().ends_with("SendData") {
                            data.lock().unwrap().push(body);
                            return (StatusCode::OK, Json(json!({})));
                        }
                        // A call the service can't look into.
                        if uri.path().ends_with("ListParticipants") && body["room"] == "broken" {
                            return (StatusCode::SERVICE_UNAVAILABLE, Json(json!({})));
                        }
                        let call = rooms
                            .lock()
                            .unwrap()
                            .get(body["room"].as_str().unwrap_or_default())
                            .cloned();
                        if uri.path().ends_with("ListParticipants")
                            && let Some(participants) = call
                        {
                            return (StatusCode::OK, Json(json!({"participants":participants})));
                        }
                        if uri.path().ends_with("DeleteRoom")
                            && failed_rooms
                                .lock()
                                .unwrap()
                                .contains(body["room"].as_str().unwrap_or_default())
                        {
                            return (StatusCode::SERVICE_UNAVAILABLE, Json(json!({})));
                        }
                        if uri.path().ends_with("DeleteRoom") {
                            deleted
                                .lock()
                                .unwrap()
                                .push(body["room"].as_str().unwrap().to_owned());
                        }
                        if uri.path().ends_with("ListParticipants") {
                            let participants: Vec<_> = active
                                .lock()
                                .unwrap()
                                .iter()
                                .map(|id| json!({"identity":id}))
                                .collect();
                            let response = if participants.is_empty() {
                                json!({})
                            } else {
                                json!({"participants":participants})
                            };
                            return (StatusCode::OK, Json(response));
                        }
                        if uri.path().ends_with("RemoveParticipant") {
                            if fail.load(std::sync::atomic::Ordering::Relaxed) {
                                return (StatusCode::SERVICE_UNAVAILABLE, Json(json!({})));
                            }
                            let id = body["identity"].as_str().unwrap().to_owned();
                            removed.lock().unwrap().push(id.clone());
                            active.lock().unwrap().retain(|p| p != &id);
                        }
                        (StatusCode::OK, Json(json!({})))
                    }
                }),
            )
            .await
            .unwrap();
        });
        let config = Config {
            bind: "127.0.0.1:0".into(),
            public_url: "http://127.0.0.1:5173".into(),
            database_url: format!("sqlite://{}", dir.path().join("test.db").display()),
            legacy_url: None,
            reserve: None,
            livekit_api_key: "test".into(),
            livekit_api_secret: "test-secret-that-is-at-least-32-characters".into(),
            livekit_public_url: "ws://localhost:7980".into(),
            livekit_api_url: api,
            resend_api_key: None,
            mail_from: "test@example.com".into(),
            bootstrap_email: Some("admin@example.com".into()),
            mail_dir: Some(dir.path().join("mail")),
        };
        let state = AppState::new(config).await.unwrap();
        let app = router(state.clone());
        Self {
            state,
            app,
            dir,
            participants,
            disconnected,
            fail_disconnect,
            fail_rooms,
            deleted_rooms,
            calls,
            sent,
        }
    }
    /// Put `identities` in `room`'s call; one ending in "~" stepped away.
    fn in_call(&self, room: &str, identities: &[&str]) {
        let participants = identities
            .iter()
            .map(|identity| match identity.strip_suffix('~') {
                Some(identity) => json!({"identity":identity,"attributes":{"cubie.away":"1"}}),
                None => json!({"identity":identity}),
            })
            .collect();
        self.calls
            .lock()
            .unwrap()
            .insert(room.to_owned(), participants);
    }
    /// Let the same person be poked again at once.
    async fn forget_poke_limits(&self) {
        sqlx::query("DELETE FROM rate_limits WHERE key LIKE 'poke:%'")
            .execute(&self.state.db)
            .await
            .unwrap();
    }
    /// What the fake LiveKit was asked to send, decoded: room, to whom, message.
    fn sent(&self) -> Vec<(String, Vec<String>, Value)> {
        self.sent
            .lock()
            .unwrap()
            .iter()
            .map(|body| {
                assert_eq!(body["topic"], "cubie.poke");
                assert_eq!(body["kind"], "RELIABLE");
                let to = body["destination_identities"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|v| v.as_str().unwrap().to_owned())
                    .collect();
                let data = unbase64(body["data"].as_str().unwrap());
                (
                    body["room"].as_str().unwrap().to_owned(),
                    to,
                    serde_json::from_slice(&data).unwrap(),
                )
            })
            .collect()
    }
    async fn req(
        &self,
        method: &str,
        path: &str,
        token: &str,
        body: Value,
    ) -> (StatusCode, Value, Option<String>) {
        self.req_from("local", method, path, token, body).await
    }
    async fn req_from(
        &self,
        ip: &str,
        method: &str,
        path: &str,
        token: &str,
        body: Value,
    ) -> (StatusCode, Value, Option<String>) {
        let mut req = Request::builder()
            .header("x-real-ip", ip)
            .method(method)
            .uri(path)
            .header("x-cubie", "1")
            .header("content-type", "application/json");
        if !token.is_empty() {
            req = req.header("authorization", format!("Bearer {token}"));
        }
        let res = self
            .app
            .clone()
            .oneshot(req.body(Body::from(body.to_string())).unwrap())
            .await
            .unwrap();
        let status = res.status();
        let cookie = res.headers().get("set-cookie").map(|v| {
            v.to_str()
                .unwrap()
                .split(';')
                .next()
                .unwrap()
                .trim_start_matches("qc_session=")
                .to_owned()
        });
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        let value = serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| json!({"body":String::from_utf8_lossy(&bytes)}));
        (status, value, cookie)
    }
    async fn magic(&self, email: &str, invite: Option<&str>) -> String {
        let (status, v, _) = self
            .req(
                "POST",
                "/api/auth/request",
                "",
                json!({"email":email,"invite":invite}),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        auth::deliver_pending(&self.state).await.unwrap();
        let email = std::fs::read_to_string(
            self.dir
                .path()
                .join("mail")
                .join(format!("{}.txt", auth::hash(email))),
        )
        .unwrap();
        email.split("#magic=").nth(1).unwrap().trim().into()
    }
    /// Ask for a sign-in email as a browser or an app would: the challenge,
    /// the email's code, and its link when it has one.
    async fn code(
        &self,
        email: &str,
        invite: Option<&str>,
        app: bool,
    ) -> (String, Option<String>, Option<String>) {
        let file = self
            .dir
            .path()
            .join("mail")
            .join(format!("{}.txt", auth::hash(email)));
        let _ = std::fs::remove_file(&file);
        let (status, v, _) = self
            .req(
                "POST",
                "/api/auth/request",
                "",
                json!({"email":email,"invite":invite,"app":app}),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        auth::deliver_pending(&self.state).await.unwrap();
        let id = v["id"].as_str().unwrap().to_owned();
        let Ok(mail) = std::fs::read_to_string(file) else {
            return (id, None, None);
        };
        let code = mail
            .lines()
            .find_map(|line| line.strip_prefix("Your Cubie code: "))
            .map(str::to_owned);
        let link = mail.split("#magic=").nth(1).map(|s| s.trim().to_owned());
        (id, code, link)
    }
    /// Asking for a sign-in email: what the server says to an address that
    /// has no account and no invitation that fits, if it refuses.
    async fn refused(&self, email: &str, invite: Option<&str>) -> Option<String> {
        let (status, v, _) = self
            .req(
                "POST",
                "/api/auth/request",
                "",
                json!({"email":email,"invite":invite}),
            )
            .await;
        (status == StatusCode::NOT_FOUND).then(|| v["error"].as_str().unwrap().to_owned())
    }
    async fn admin(&self) -> String {
        let magic = self.magic("admin@example.com", None).await;
        let (status, v, token) = self
            .req("POST", "/api/auth/verify", "", json!({"token":magic}))
            .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        token.unwrap()
    }
    /// Someone with an account: an admin's invitation to Cubie, then the
    /// emailed link. Their session and their id.
    async fn user(&self, admin: &str, email: &str) -> (String, String) {
        let (status, v, _) = self
            .req("POST", "/api/auth/invites", admin, json!({"email":email}))
            .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        let invite = v["url"].as_str().unwrap().split('=').nth(1).unwrap();
        let magic = self.magic(email, Some(invite)).await;
        let (status, v, token) = self
            .req("POST", "/api/auth/verify", "", json!({"token":magic}))
            .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        (token.unwrap(), v["id"].as_str().unwrap().into())
    }
    async fn guest(&self, name: &str) -> (String, String) {
        let (status, v, token) = self
            .req("POST", "/api/auth/guest", "", json!({"name":name}))
            .await;
        assert_eq!(status, StatusCode::OK);
        (token.unwrap(), v["id"].as_str().unwrap().into())
    }
    async fn room(&self, token: &str, kind: &str) -> String {
        let (status, v, _) = self
            .req(
                "POST",
                "/api/rooms",
                token,
                json!({"name":"Project","kind":kind}),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        v["id"].as_str().unwrap().into()
    }
    async fn join(&self, token: &str, room: &str) -> (StatusCode, Value, Option<String>) {
        self.req(
            "POST",
            "/api/join",
            token,
            json!({"room":room,"identity":"forged","name":"forged"}),
        )
        .await
    }
    async fn gate(&self, token: &str) -> StatusCode {
        let mut h = HeaderMap::new();
        h.insert(
            "x-original-uri",
            format!("/rtc?access_token={token}").parse().unwrap(),
        );
        match rooms::media_check(State(self.state.clone()), h).await {
            Ok(s) => s,
            Err(e) => e.status,
        }
    }
}
#[tokio::test]
async fn invite_only_magic_links_sessions_and_admin() {
    let t = Test::new().await;
    let (s, _, _) = t
        .req(
            "POST",
            "/api/auth/request",
            "",
            json!({"email":"stranger@example.com"}),
        )
        .await;
    // Said plainly, so nobody waits for an email that isn't coming.
    assert_eq!(s, StatusCode::NOT_FOUND);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM mail_requests")
            .fetch_one(&t.state.db)
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM magic_links")
            .fetch_one(&t.state.db)
            .await
            .unwrap(),
        0
    );
    let admin = t.admin().await;
    let (s, v, _) = t
        .req(
            "POST",
            "/api/auth/invites",
            &admin,
            json!({"email":"member@example.com"}),
        )
        .await;
    assert_eq!(s, StatusCode::OK);
    let invite = v["url"].as_str().unwrap().split('=').nth(1).unwrap();
    let magic = t.magic("member@example.com", Some(invite)).await;
    let (s, v, session) = t
        .req("POST", "/api/auth/verify", "", json!({"token":magic}))
        .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["admin"], false);
    assert_eq!(
        t.req("POST", "/api/auth/verify", "", json!({"token":magic}))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    let session = session.unwrap();
    assert_eq!(
        t.req(
            "POST",
            "/api/auth/invites",
            &session,
            json!({"email":"other@example.com"})
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        t.req("POST", "/api/auth/logout", &session, json!({}))
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(
        t.req("GET", "/api/auth/me", &session, json!({})).await.0,
        StatusCode::UNAUTHORIZED
    );
    // Existing account doesn't need its invitation again.
    let next = t.magic("member@example.com", None).await;
    sqlx::query("UPDATE magic_links SET expires=0")
        .execute(&t.state.db)
        .await
        .unwrap();
    assert_eq!(
        t.req("POST", "/api/auth/verify", "", json!({"token":next}))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
}
#[tokio::test]
async fn private_guest_claim_return_remove_and_cached_media_token() {
    let t = Test::new().await;
    let admin = t.admin().await;
    let room = t.room(&admin, "private").await;
    let (g, gid) = t.user(&admin, "guest@example.com").await;
    let (other, _) = t.user(&admin, "other@example.com").await;
    assert_eq!(t.join(&g, &room).await.0, StatusCode::FORBIDDEN);
    assert_eq!(
        t.req(
            "POST",
            &format!("/api/rooms/{room}/invites"),
            &g,
            json!({"kind":"guest"})
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    let (_, v, _) = t
        .req(
            "POST",
            &format!("/api/rooms/{room}/invites"),
            &admin,
            json!({"kind":"guest"}),
        )
        .await;
    let invite = v["url"].as_str().unwrap().split('=').nth(1).unwrap();
    let (a, b) = tokio::join!(
        t.req("POST", "/api/invites/redeem", &g, json!({"token":invite})),
        t.req(
            "POST",
            "/api/invites/redeem",
            &other,
            json!({"token":invite})
        )
    );
    assert_eq!(
        usize::from(a.0 == StatusCode::OK) + usize::from(b.0 == StatusCode::OK),
        1
    );
    let (winner, id) = if a.0 == StatusCode::OK {
        (g, gid)
    } else {
        let mut h = HeaderMap::new();
        h.insert("authorization", format!("Bearer {other}").parse().unwrap());
        let p = auth::current(&t.state, &h).await.unwrap();
        (other, p.id)
    };
    let (s, v, _) = t.join(&winner, &room).await;
    assert_eq!(s, StatusCode::OK);
    assert!(
        v["identity"]
            .as_str()
            .unwrap()
            .starts_with(&format!("{id}:"))
    );
    let media = v["token"].as_str().unwrap();
    assert_eq!(t.gate(media).await, StatusCode::NO_CONTENT);
    assert_eq!(t.join(&winner, &room).await.0, StatusCode::OK); // returns without redeeming again
    let (s, v, _) = t
        .req(
            "DELETE",
            &format!("/api/rooms/{room}/members/{id}"),
            &admin,
            json!({}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(t.join(&winner, &room).await.0, StatusCode::FORBIDDEN);
    assert_eq!(t.gate(media).await, StatusCode::FORBIDDEN);
    // Database reopening preserves membership revocation and account sessions.
    let restarted = AppState::new((*t.state.config).clone()).await.unwrap();
    let mut restored_headers = HeaderMap::new();
    restored_headers.insert("authorization", format!("Bearer {winner}").parse().unwrap());
    assert!(auth::current(&restarted, &restored_headers).await.is_ok());
    assert_eq!(
        rooms::join(
            State(restarted),
            restored_headers,
            Json(rooms::Join { room: room.clone() })
        )
        .await
        .unwrap_err()
        .status,
        StatusCode::FORBIDDEN
    );

    let owner_media = t.join(&admin, &room).await.1["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut h = HeaderMap::new();
    h.insert(
        "x-original-uri",
        format!("/rtc?access_token={owner_media}").parse().unwrap(),
    );
    h.insert("authorization", format!("Bearer {media}").parse().unwrap());
    assert_eq!(
        rooms::media_check(State(t.state.clone()), h)
            .await
            .unwrap_err()
            .status,
        StatusCode::FORBIDDEN
    );
    // cached or refreshed token cannot re-enter
    assert_eq!(
        t.req(
            "POST",
            "/api/invites/redeem",
            &winner,
            json!({"token":invite})
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
}
#[tokio::test]
async fn public_and_direct_rooms_use_server_identity_and_two_slots() {
    let t = Test::new().await;
    let admin = t.admin().await;
    let (g, gid) = t.guest("Guest").await;
    let (other, _) = t.guest("Other").await;
    assert_eq!(
        t.req(
            "POST",
            "/api/rooms",
            &g,
            json!({"name":"bad","kind":"public"})
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    let public = t.room(&admin, "public").await;
    assert_eq!(t.join(&g, &public).await.0, StatusCode::OK);
    assert_eq!(t.join(&other, &public).await.0, StatusCode::OK);
    let direct = t.room(&admin, "direct").await;
    assert_eq!(t.join(&admin, &direct).await.0, StatusCode::OK);
    let (a, b) = tokio::join!(t.join(&g, &direct), t.join(&other, &direct));
    assert_eq!(
        usize::from(a.0 == StatusCode::OK) + usize::from(b.0 == StatusCode::OK),
        1
    );
    if a.0 == StatusCode::OK {
        assert!(
            a.1["identity"]
                .as_str()
                .unwrap()
                .starts_with(&format!("{gid}:"))
        );
        assert_eq!(t.join(&g, &direct).await.0, StatusCode::OK);
    }
    assert_eq!(
        t.req(
            "GET",
            "/api/join?room=anything&identity=spoof",
            "",
            json!({})
        )
        .await
        .0,
        StatusCode::METHOD_NOT_ALLOWED
    );
    assert_eq!(t.join("", &public).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(t.join(&g, "uncreated").await.0, StatusCode::NOT_FOUND);
}
#[tokio::test]
async fn membership_email_invites_and_desktop_proof() {
    let t = Test::new().await;
    let admin = t.admin().await;
    let room = t.room(&admin, "private").await;
    let (g, _) = t.guest("Guest").await;
    let (_, v, _) = t
        .req(
            "POST",
            &format!("/api/rooms/{room}/invites"),
            &admin,
            json!({"kind":"member","email":"admin@example.com"}),
        )
        .await;
    let invite = v["url"].as_str().unwrap().split('=').nth(1).unwrap();
    assert_eq!(
        t.req("POST", "/api/invites/redeem", &g, json!({"token":invite}))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        t.req(
            "POST",
            "/api/invites/redeem",
            &admin,
            json!({"token":invite})
        )
        .await
        .0,
        StatusCode::OK
    );
    let (_, start, _) = t
        .req("POST", "/api/auth/desktop/start", "", json!({}))
        .await;
    assert_eq!(
        t.req("POST", "/api/auth/desktop/poll", "", start.clone())
            .await
            .1["pending"],
        true
    );
    assert_eq!(
        t.req(
            "POST",
            "/api/auth/desktop/approve",
            &g,
            json!({"id":start["id"],"code":start["code"]})
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        t.req(
            "POST",
            "/api/auth/desktop/poll",
            "",
            json!({"id":start["id"],"secret":"wrong"})
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    let (s, v, _) = t
        .req("POST", "/api/auth/desktop/poll", "", start.clone())
        .await;
    assert_eq!(s, StatusCode::OK);
    assert!(v["token"].is_string());
    assert_eq!(
        t.req("POST", "/api/auth/desktop/poll", "", start).await.0,
        StatusCode::BAD_REQUEST
    );
}
#[tokio::test]
async fn contact_lookup_names_accounts_by_hash_only_for_users() {
    let t = Test::new().await;
    let admin = t.admin().await;
    // Anna gets an account; Boris never signs up.
    let (status, v, _) = t
        .req(
            "POST",
            "/api/auth/invites",
            &admin,
            json!({"email":"anna@example.com"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let invite = v["url"]
        .as_str()
        .unwrap()
        .split("#accountInvite=")
        .nth(1)
        .unwrap()
        .to_owned();
    let magic = t.magic("anna@example.com", Some(&invite)).await;
    let (status, v, _) = t
        .req("POST", "/api/auth/verify", "", json!({"token":magic}))
        .await;
    assert_eq!(status, StatusCode::OK, "{v}");

    let hashes = json!({"hashes":[
        auth::hash("anna@example.com"),
        auth::hash("boris@example.com"),
        auth::hash("admin@example.com"),
    ]});
    let (status, v, _) = t
        .req("POST", "/api/contacts/match", &admin, hashes.clone())
        .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    // Anna, by her hash; not Boris, and not the asker.
    let matches = v["matches"].as_array().unwrap();
    assert_eq!(matches.len(), 1, "{v}");
    assert_eq!(matches[0]["hash"], auth::hash("anna@example.com"));
    assert!(matches[0].get("email").is_none());

    // Guests and strangers learn nothing.
    let (guest, _) = t.guest("Guest").await;
    let (status, _, _) = t
        .req("POST", "/api/contacts/match", &guest, hashes.clone())
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _, _) = t.req("POST", "/api/contacts/match", "", hashes).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // No more than a thousand at a time, and a whole address book fits.
    let many = |n: usize| json!({"hashes": (0..n).map(|i| auth::hash(&i.to_string())).collect::<Vec<_>>()});
    let (status, _, _) = t
        .req("POST", "/api/contacts/match", &admin, many(1000))
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, _) = t
        .req("POST", "/api/contacts/match", &admin, many(1001))
        .await;
    assert_ne!(status, StatusCode::OK);

    // Ten thousand addresses a day, however they're split up: 1,003 so far.
    for _ in 0..8 {
        let (status, _, _) = t
            .req("POST", "/api/contacts/match", &admin, many(1000))
            .await;
        assert_eq!(status, StatusCode::OK);
    }
    let (status, _, _) = t
        .req("POST", "/api/contacts/match", &admin, many(1000))
        .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
}

fn configure_public_origins(state: &mut AppState) {
    let config = Arc::make_mut(&mut state.config);
    config.public_url = "https://call.example.test".into();
    config.legacy_url = Some("https://legacy.example.test".into());
    config.livekit_public_url = "wss://call.example.test".into();
    config.reserve = Some(config::Reserve {
        origin: "https://backup.example.test".into(),
        signaling: "wss://backup.example.test".into(),
        proxy: "192.0.2.10".parse().unwrap(),
    });
}

#[tokio::test]
async fn email_signin_returns_to_the_requesting_browser_origin() {
    let t = Test::new().await;
    let mut state = t.state.clone();
    configure_public_origins(&mut state);
    let app = router(state.clone());
    for origin in [
        "https://legacy.example.test",
        "https://call.example.test",
        "https://backup.example.test",
    ] {
        let req = Request::post("/api/auth/request")
            .header("x-cubie", "1")
            .header("origin", origin)
            .header("content-type", "application/json")
            .body(Body::from(r#"{"email":"admin@example.com"}"#))
            .unwrap();
        assert_eq!(
            app.clone().oneshot(req).await.unwrap().status(),
            StatusCode::OK
        );
        assert_eq!(auth::deliver_pending(&state).await.unwrap(), 1);
        let message = std::fs::read_to_string(
            t.dir
                .path()
                .join("mail")
                .join(format!("{}.txt", auth::hash("admin@example.com"))),
        )
        .unwrap();
        assert!(
            message
                .lines()
                .any(|line| line.starts_with(&format!("{origin}/signin#magic=")))
        );
    }
}

#[tokio::test]
async fn reserve_proxy_uses_its_own_signaling_and_invitation_urls() {
    let t = Test::new().await;
    let admin = t.admin().await;
    let room = t.room(&admin, "private").await;
    let mut state = t.state.clone();
    configure_public_origins(&mut state);
    let app = router(state);
    for (peer, origin, signaling) in [
        (
            "203.0.113.1",
            "https://call.example.test",
            "wss://call.example.test",
        ),
        (
            "192.0.2.10",
            "https://backup.example.test",
            "wss://backup.example.test",
        ),
    ] {
        for (path, body, prefix) in [
            (
                "/api/join".to_owned(),
                json!({ "room": room }),
                signaling.to_owned(),
            ),
            (
                format!("/api/rooms/{room}/invites"),
                json!({ "kind": "guest" }),
                format!("{origin}/#roomInvite="),
            ),
            (
                "/api/auth/invites".to_owned(),
                json!({ "email": "friend@example.com" }),
                format!("{origin}/#accountInvite="),
            ),
        ] {
            let req = Request::post(path)
                .header("x-cubie", "1")
                .header("x-forwarded-host", "backup.example.test")
                .header("x-forwarded-for", peer)
                .header("origin", origin)
                .header("authorization", format!("Bearer {admin}"))
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap();
            let res = app.clone().oneshot(req).await.unwrap();
            assert_eq!(res.status(), StatusCode::OK);
            let value: Value =
                serde_json::from_slice(&res.into_body().collect().await.unwrap().to_bytes())
                    .unwrap();
            assert!(
                value["url"].as_str().unwrap().starts_with(&prefix),
                "{value}"
            );
        }
    }
}

#[tokio::test]
async fn a_custom_origin_ignores_the_production_proxy_address() {
    let t = Test::new().await;
    let mut headers = HeaderMap::new();
    headers.insert("x-forwarded-for", "192.0.2.10".parse().unwrap());
    assert_eq!(
        t.state.config.link_origin(&headers),
        t.state.config.public_url
    );
    assert_eq!(
        t.state.config.signaling_url(&headers),
        t.state.config.livekit_public_url
    );
}

#[tokio::test]
async fn csrf_and_email_rate_limits() {
    let t = Test::new().await;
    for headers in [
        vec![],
        vec![("x-cubie", "1"), ("origin", "https://evil.example")],
        vec![
            ("x-quipcall", "1"),
            ("origin", "https://legacy.example.test"),
        ],
    ] {
        let mut req = Request::builder()
            .method("POST")
            .uri("/api/auth/guest")
            .header("content-type", "application/json");
        for (key, value) in headers {
            req = req.header(key, value);
        }
        let res = t
            .app
            .clone()
            .oneshot(req.body(Body::from(r#"{"name":"Guest"}"#)).unwrap())
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::FORBIDDEN);
    }
    let mut production = t.state.clone();
    configure_public_origins(&mut production);
    let production = router(production);
    for (header, origin, expected) in [
        ("x-cubie", "https://call.example.test", StatusCode::OK),
        ("x-quipcall", "https://legacy.example.test", StatusCode::OK),
        ("x-cubie", "https://legacy.example.test", StatusCode::OK),
        ("x-cubie", "https://backup.example.test", StatusCode::OK),
        (
            "x-cubie",
            "https://backup.example.test.evil.example",
            StatusCode::FORBIDDEN,
        ),
        (
            "x-cubie",
            "https://legacy.example.test.evil.example",
            StatusCode::FORBIDDEN,
        ),
    ] {
        let req = Request::builder()
            .method("POST")
            .uri("/api/auth/guest")
            .header(header, "1")
            .header("origin", origin)
            .header("content-type", "application/json")
            .body(Body::from(r#"{"name":"Guest"}"#))
            .unwrap();
        assert_eq!(
            production.clone().oneshot(req).await.unwrap().status(),
            expected
        );
    }
    // An address nobody invited is told so, twenty times an hour from one
    // place: enough for typos, not for trying a list of addresses.
    let ask = async |ip: &str, email: &str| {
        t.req_from(ip, "POST", "/api/auth/request", "", json!({"email":email}))
            .await
            .0
    };
    for i in 0..20 {
        assert_eq!(
            ask("curious", &format!("unknown{i}@example.com")).await,
            StatusCode::NOT_FOUND
        );
    }
    assert_eq!(
        ask("curious", "unknown20@example.com").await,
        StatusCode::TOO_MANY_REQUESTS
    );
    // From then on that requester learns nothing about any address, one
    // with an account included. Someone else is unaffected.
    assert_eq!(
        ask("curious", "admin@example.com").await,
        StatusCode::TOO_MANY_REQUESTS
    );
    assert_eq!(
        ask("elsewhere", "unknown@example.com").await,
        StatusCode::NOT_FOUND
    );
    assert_eq!(ask("elsewhere", "admin@example.com").await, StatusCode::OK);
}

#[tokio::test]
async fn entry_preview_never_claims_access_and_hides_private_metadata() {
    let t = Test::new().await;
    let owner = t.admin().await;
    let private = t.room(&owner, "private").await;
    let (_, link, _) = t
        .req(
            "POST",
            &format!("/api/rooms/{private}/invites"),
            &owner,
            json!({"kind":"guest"}),
        )
        .await;
    let invite = link["url"]
        .as_str()
        .unwrap()
        .split("roomInvite=")
        .nth(1)
        .unwrap();
    let (_, entry, _) = t
        .req("POST", "/api/entry", "", json!({"room":private}))
        .await;
    assert_eq!(entry, json!({"state":"private"}));
    for _ in 0..2 {
        let (_, entry, _) = t
            .req("POST", "/api/entry", "", json!({"invite":invite}))
            .await;
        // Whose room and which, to someone who has to sign in before it's theirs.
        assert_eq!(entry["state"], "signin");
        assert_eq!(entry["room"]["name"], "Project");
        assert!(entry["room"].get("owner").is_none());
    }
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM principals")
        .fetch_one(&t.state.db)
        .await
        .unwrap();
    assert_eq!(count, 1, "preview must not create guest identities");
    // A name alone doesn't open a private room, and trying uses nothing up.
    let (nameless, _) = t.guest("Guest").await;
    let (_, entry, _) = t
        .req("POST", "/api/entry", &nameless, json!({"invite":invite}))
        .await;
    assert_eq!(entry["state"], "signin");
    assert_eq!(
        t.req(
            "POST",
            "/api/invites/redeem",
            &nameless,
            json!({"token":invite})
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(t.join(&nameless, &private).await.0, StatusCode::FORBIDDEN);
    let (guest, id) = t.user(&owner, "guest@example.com").await;
    assert_eq!(t.join(&guest, &private).await.0, StatusCode::FORBIDDEN);
    let (_, entry, _) = t
        .req("POST", "/api/entry", &guest, json!({"invite":invite}))
        .await;
    assert_eq!(entry["state"], "invite");
    assert_eq!(
        t.req(
            "POST",
            "/api/invites/redeem",
            &guest,
            json!({"token":invite})
        )
        .await
        .0,
        StatusCode::OK
    );
    let (_, entry, _) = t
        .req("POST", "/api/entry", &guest, json!({"invite":invite}))
        .await;
    assert_eq!(entry["state"], "ready");
    let (_, entry, _) = t
        .req("POST", "/api/entry", "", json!({"invite":invite}))
        .await;
    assert_eq!(entry["state"], "used");
    assert!(entry.get("room").is_none());
    assert_eq!(
        t.req(
            "DELETE",
            &format!("/api/rooms/{private}/members/{id}"),
            &owner,
            json!({})
        )
        .await
        .0,
        StatusCode::OK
    );
    for body in [json!({"room":private}), json!({"invite":invite})] {
        let (_, entry, _) = t.req("POST", "/api/entry", &guest, body).await;
        assert_eq!(entry["state"], "removed");
        assert!(entry.get("room").is_none());
    }
    let (_, link, _) = t
        .req(
            "POST",
            &format!("/api/rooms/{private}/invites"),
            &owner,
            json!({"kind":"guest"}),
        )
        .await;
    let fresh = link["url"]
        .as_str()
        .unwrap()
        .split("roomInvite=")
        .nth(1)
        .unwrap();
    let (_, entry, _) = t
        .req("POST", "/api/entry", &guest, json!({"invite":fresh}))
        .await;
    assert_eq!(
        entry["state"], "invite",
        "fresh invitations allow deliberate re-inviting"
    );
    sqlx::query("UPDATE room_invites SET expires=0 WHERE hash=?")
        .bind(auth::hash(fresh))
        .execute(&t.state.db)
        .await
        .unwrap();
    assert_eq!(
        t.req("POST", "/api/entry", &guest, json!({"invite":fresh}))
            .await
            .1["state"],
        "expired"
    );
}

#[tokio::test]
async fn entry_preview_reports_member_signin_direct_capacity_and_closed_rooms() {
    let t = Test::new().await;
    let owner = t.admin().await;
    let direct = t.room(&owner, "direct").await;
    for _ in 0..2 {
        assert_eq!(
            t.req("POST", "/api/entry", "", json!({"room":direct}))
                .await
                .1["state"],
            "ready"
        );
    }
    let (guest, _) = t.guest("Guest").await;
    assert_eq!(t.join(&guest, &direct).await.0, StatusCode::OK);
    assert_eq!(
        t.req("POST", "/api/entry", "", json!({"room":direct}))
            .await
            .1,
        json!({"state":"full"})
    );
    assert_eq!(
        t.req("POST", "/api/entry", &guest, json!({"room":direct}))
            .await
            .1["state"],
        "ready"
    );
    let public = t.room(&owner, "public").await;
    assert_eq!(
        t.req("POST", "/api/entry", "", json!({"room":public}))
            .await
            .1["state"],
        "ready"
    );
    t.req("DELETE", &format!("/api/rooms/{public}"), &owner, json!({}))
        .await;
    assert_eq!(
        t.req("POST", "/api/entry", "", json!({"room":public}))
            .await
            .1,
        json!({"state":"unavailable"})
    );
    let private = t.room(&owner, "private").await;
    let (_, link, _) = t
        .req(
            "POST",
            &format!("/api/rooms/{private}/invites"),
            &owner,
            json!({"kind":"member","email":"admin@example.com"}),
        )
        .await;
    let token = link["url"]
        .as_str()
        .unwrap()
        .split("roomInvite=")
        .nth(1)
        .unwrap();
    let (_, entry, _) = t
        .req("POST", "/api/entry", &guest, json!({"invite":token}))
        .await;
    assert_eq!(entry["state"], "signin");
    assert!(entry.get("email").is_none());
    assert_eq!(
        t.req("POST", "/api/entry", &owner, json!({"invite":token}))
            .await
            .1["state"],
        "ready"
    );
}

#[tokio::test]
async fn desktop_polling_does_not_starve_shared_ip_signin_or_approval() {
    // The allowances count per clock minute, and one that starts over midway
    // proves nothing: the whole story happens in one minute, on a fresh
    // server each try.
    for _ in 0..3 {
        let t = Test::new().await;
        let owner = t.admin().await;
        let minute = auth::now() / 60;
        let mut challenges = Vec::new();
        for _ in 0..4 {
            let (status, challenge, _) = t
                .req("POST", "/api/auth/desktop/start", "", json!({}))
                .await;
            assert_eq!(status, StatusCode::OK);
            challenges.push(challenge);
        }
        // More than the shared auth allowance, but ordinary traffic per
        // challenge; then one valid proof keeps going until it's throttled.
        let mut polls = Vec::new();
        for _ in 0..35 {
            for challenge in &challenges {
                polls.push(
                    t.req("POST", "/api/auth/desktop/poll", "", challenge.clone())
                        .await,
                );
            }
        }
        for _ in 0..25 {
            polls.push(
                t.req("POST", "/api/auth/desktop/poll", "", challenges[0].clone())
                    .await,
            );
        }
        let throttled = t
            .req("POST", "/api/auth/desktop/poll", "", challenges[0].clone())
            .await
            .0;
        // The browser and the other Macs remain usable.
        let browser = t
            .req(
                "POST",
                "/api/auth/request",
                "",
                json!({"email":"admin@example.com"}),
            )
            .await
            .0;
        let approved = t
            .req(
                "POST",
                "/api/auth/desktop/approve",
                &owner,
                json!({"id":challenges[1]["id"],"code":challenges[1]["code"]}),
            )
            .await
            .0;
        let (status, result, _) = t
            .req("POST", "/api/auth/desktop/poll", "", challenges[1].clone())
            .await;
        // Polling from this address uses up its own allowance (as if
        // 1,800 polls had come this minute): the browser and approvals
        // from it still get through.
        sqlx::query("INSERT INTO rate_limits(key,window,count,expires) VALUES (?,?,1800,?) ON CONFLICT(key) DO UPDATE SET window=excluded.window,count=excluded.count,expires=excluded.expires")
            .bind(format!("desktop-poll-ip:{}", auth::client_ip(&HeaderMap::new())))
            .bind(minute)
            .bind(auth::now() + 60)
            .execute(&t.state.db)
            .await
            .unwrap();
        let polls_spent = t
            .req("POST", "/api/auth/desktop/poll", "", challenges[2].clone())
            .await
            .0;
        let browser_after = t
            .req(
                "POST",
                "/api/auth/request",
                "",
                json!({"email":"admin@example.com"}),
            )
            .await
            .0;
        let approved_after = t
            .req(
                "POST",
                "/api/auth/desktop/approve",
                &owner,
                json!({"id":challenges[3]["id"],"code":challenges[3]["code"]}),
            )
            .await
            .0;
        if auth::now() / 60 != minute {
            continue;
        }
        for (status, body, _) in &polls {
            assert_eq!(*status, StatusCode::OK, "{body}");
            assert_eq!(body["pending"], true);
        }
        assert_eq!(throttled, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(browser, StatusCode::OK);
        assert_eq!(approved, StatusCode::OK);
        assert_eq!(status, StatusCode::OK);
        assert!(result["token"].is_string());
        assert_eq!(polls_spent, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(browser_after, StatusCode::OK);
        assert_eq!(approved_after, StatusCode::OK);
        assert_eq!(
            t.req("POST", "/api/auth/logout", &owner, json!({})).await.0,
            StatusCode::OK
        );
        return;
    }
    panic!("every try crossed a minute");
}

#[tokio::test]
async fn room_rename_is_owner_only_and_survives_reload() {
    let t = Test::new().await;
    let owner = t.admin().await;
    let room = t.room(&owner, "public").await;
    let (guest, _) = t.guest("Guest").await;
    assert_eq!(
        t.req(
            "PATCH",
            &format!("/api/rooms/{room}"),
            &guest,
            json!({"name":"Not mine"})
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        t.req(
            "PATCH",
            &format!("/api/rooms/{room}"),
            &owner,
            json!({"name":"  Project lounge  "})
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        t.req("GET", &format!("/api/rooms/{room}"), &owner, json!({}))
            .await
            .1["room"]["name"],
        "Project lounge"
    );
    assert_eq!(
        t.req("GET", "/api/rooms", &owner, json!({})).await.1[0]["name"],
        "Project lounge"
    );
    assert_eq!(
        t.req("POST", "/api/entry", "", json!({"room":room}))
            .await
            .1["room"]["name"],
        "Project lounge"
    );
}

#[tokio::test]
async fn desktop_approval_requires_the_initiating_device_code_and_limits_guesses() {
    let t = Test::new().await;
    let owner = t.admin().await;
    let challenge = t
        .req("POST", "/api/auth/desktop/start", "", json!({}))
        .await
        .1;
    assert_eq!(challenge["code"].as_str().unwrap().len(), 8);
    for code in ["", "incorrect"] {
        assert_eq!(
            t.req(
                "POST",
                "/api/auth/desktop/approve",
                &owner,
                json!({"id":challenge["id"],"code":code})
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
    }
    assert_eq!(
        t.req("POST", "/api/auth/desktop/poll", "", challenge.clone())
            .await
            .1["pending"],
        true
    );
    assert_eq!(
        t.req(
            "POST",
            "/api/auth/desktop/approve",
            &owner,
            json!({"id":challenge["id"],"code":challenge["code"]})
        )
        .await
        .0,
        StatusCode::OK
    );
    assert!(
        t.req("POST", "/api/auth/desktop/poll", "", challenge)
            .await
            .1["token"]
            .is_string()
    );

    let locked = t
        .req("POST", "/api/auth/desktop/start", "", json!({}))
        .await
        .1;
    for _ in 0..5 {
        assert_eq!(
            t.req(
                "POST",
                "/api/auth/desktop/approve",
                &owner,
                json!({"id":locked["id"],"code":"wrong"})
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
    }
    assert_eq!(
        t.req(
            "POST",
            "/api/auth/desktop/approve",
            &owner,
            json!({"id":locked["id"],"code":locked["code"]})
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        t.req("POST", "/api/auth/desktop/poll", "", locked).await.1["pending"],
        true
    );
}

#[tokio::test]
async fn email_abuse_is_scoped_and_delivered_links_still_work() {
    let t = Test::new().await;
    // One IP cannot exhaust a global email budget or block other auth endpoints.
    for i in 0..120 {
        assert_eq!(
            t.req_from(
                "attacker",
                "POST",
                "/api/auth/request",
                "",
                json!({"email":format!("unknown{i}@example.com")})
            )
            .await
            .0,
            // Told so at first, then not even that.
            if i < 20 {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::TOO_MANY_REQUESTS
            }
        );
    }
    assert_eq!(
        t.req_from(
            "attacker",
            "POST",
            "/api/auth/request",
            "",
            json!({"email":"more@example.com"})
        )
        .await
        .0,
        StatusCode::TOO_MANY_REQUESTS
    );
    auth::deliver_pending(&t.state).await.unwrap();
    auth::deliver_pending(&t.state).await.unwrap();
    let token = t.magic("admin@example.com", None).await;
    for _ in 0..5 {
        assert_eq!(
            t.req_from(
                "mail-attacker",
                "POST",
                "/api/auth/request",
                "",
                json!({"email":"admin@example.com"})
            )
            .await
            .0,
            StatusCode::OK
        );
        auth::deliver_pending(&t.state).await.unwrap();
    }
    // The attacker's recipient allowance does not prevent this IP requesting
    // a fresh link, even before the older delivered link is consumed.
    let before_verify = t.magic("admin@example.com", None).await;
    assert_ne!(before_verify, token);
    assert_eq!(
        t.req("POST", "/api/auth/verify", "", json!({"token":token}))
            .await
            .0,
        StatusCode::OK
    );
    // Verification clears mail suppression; the next sign-in can get a link.
    let next = t.magic("admin@example.com", None).await;
    assert_ne!(next, token);
    t.guest("Unaffected").await;
    assert_eq!(
        t.req("POST", "/api/auth/desktop/start", "", json!({}))
            .await
            .0,
        StatusCode::OK
    );
    let globals: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM rate_limits WHERE key IN ('email-global','verify','guest','desktop-start')")
        .fetch_one(&t.state.db).await.unwrap();
    assert_eq!(globals, 0);
}

#[tokio::test]
async fn delivery_failure_and_late_ineligibility_are_off_the_response_path() {
    let t = Test::new().await;
    // Make the local provider fail; asking never touches it.
    std::fs::write(t.dir.path().join("mail"), "not a directory").unwrap();
    // Invited when asking, not by the time the email would go out.
    sqlx::query(
        "INSERT INTO principals VALUES ('inviter','user','Inviter','inviter@example.com',0)",
    )
    .execute(&t.state.db)
    .await
    .unwrap();
    sqlx::query("INSERT INTO account_invites VALUES (?,'later@example.com',?,'inviter')")
        .bind(auth::hash("invitation"))
        .bind(auth::now() + 600)
        .execute(&t.state.db)
        .await
        .unwrap();
    for body in [
        json!({"email":"admin@example.com"}),
        json!({"email":"later@example.com","invite":"invitation"}),
    ] {
        let (status, value, _) = t.req("POST", "/api/auth/request", "", body).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(value["ok"], true);
        assert_eq!(value["id"].as_str().unwrap().len(), 64);
        assert_eq!(value.as_object().unwrap().len(), 2);
    }
    sqlx::query("DELETE FROM account_invites")
        .execute(&t.state.db)
        .await
        .unwrap();
    // An address nobody invited queues nothing.
    assert!(t.refused("unknown@example.com", None).await.is_some());
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM mail_requests")
            .fetch_one(&t.state.db)
            .await
            .unwrap(),
        2
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM magic_links")
            .fetch_one(&t.state.db)
            .await
            .unwrap(),
        0
    );
    // Failure schedules durable backoff; it neither drops nor immediately retries.
    let restarted = AppState::new((*t.state.config).clone()).await.unwrap();
    assert_eq!(auth::deliver_pending(&restarted).await.unwrap(), 2);
    let (attempts, available): (i64, i64) =
        sqlx::query_as("SELECT attempts,available FROM mail_requests")
            .fetch_one(&t.state.db)
            .await
            .unwrap();
    assert_eq!(attempts, 1);
    assert!(available >= auth::now() + 29);
    assert_eq!(auth::deliver_pending(&restarted).await.unwrap(), 0);
    // The failed send might have reached the provider before a timeout; do not
    // invalidate a late-delivered token or refund an ambiguous delivery attempt.
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM magic_links")
            .fetch_one(&t.state.db)
            .await
            .unwrap(),
        1
    );
    std::fs::remove_file(t.dir.path().join("mail")).unwrap();
    // Restart with a retry due soon: it must wake at the deadline, without a
    // new enqueue/notification and without waiting for the five-minute fallback.
    sqlx::query("UPDATE mail_requests SET available=?")
        .bind(auth::now() + 1)
        .execute(&t.state.db)
        .await
        .unwrap();
    let restarted_again = AppState::new((*t.state.config).clone()).await.unwrap();
    let worker = tokio::spawn(auth::mail_worker(restarted_again));
    tokio::time::timeout(Duration::from_secs(5), async {
        while sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM mail_requests")
            .fetch_one(&t.state.db)
            .await
            .unwrap()
            != 0
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    worker.abort();
    let _ = worker.await;
    let mail = std::fs::read_to_string(
        t.dir
            .path()
            .join("mail")
            .join(format!("{}.txt", auth::hash("admin@example.com"))),
    )
    .unwrap();
    let token = mail.split("#magic=").nth(1).unwrap().trim();
    assert_eq!(
        t.req("POST", "/api/auth/verify", "", json!({"token":token}))
            .await
            .0,
        StatusCode::OK
    );
}

#[tokio::test]
async fn mail_worker_drains_backlog_and_wakes_for_new_requests() {
    let t = Test::new().await;
    // More than one delivery batch is already durable when the process starts.
    for _ in 0..101 {
        sqlx::query("INSERT INTO mail_requests(email,requester,created) VALUES ('unknown@example.com','test',?)")
            .bind(auth::now()).execute(&t.state.db).await.unwrap();
    }
    let worker = tokio::spawn(auth::mail_worker(t.state.clone()));
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let remaining: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM mail_requests")
                .fetch_one(&t.state.db)
                .await
                .unwrap();
            if remaining == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let path = t
        .dir
        .path()
        .join("mail")
        .join(format!("{}.txt", auth::hash("admin@example.com")));
    // The worker's fallback is five minutes; this delivery must be notified.
    assert_eq!(
        t.req(
            "POST",
            "/api/auth/request",
            "",
            json!({"email":"admin@example.com"})
        )
        .await
        .0,
        StatusCode::OK
    );
    tokio::time::timeout(Duration::from_secs(5), async {
        while !path.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    worker.abort();
    let _ = worker.await;
}

#[tokio::test]
async fn claimed_invite_survives_expiry_and_cleanup_without_restoring_removed_access() {
    let t = Test::new().await;
    let owner = t.admin().await;
    let room = t.room(&owner, "private").await;
    let (guest, id) = t.user(&owner, "guest@example.com").await;
    let link = t
        .req(
            "POST",
            &format!("/api/rooms/{room}/invites"),
            &owner,
            json!({"kind":"guest"}),
        )
        .await
        .1;
    let token = link["url"].as_str().unwrap().split('=').nth(1).unwrap();
    assert_eq!(
        t.req(
            "POST",
            "/api/invites/redeem",
            &guest,
            json!({"token":token})
        )
        .await
        .0,
        StatusCode::OK
    );
    t.req(
        "POST",
        &format!("/api/rooms/{room}/invites"),
        &owner,
        json!({"kind":"guest"}),
    )
    .await;
    sqlx::query("UPDATE room_invites SET expires=0")
        .execute(&t.state.db)
        .await
        .unwrap();
    rooms::cleanup_invites(&t.state.db).await.unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM room_invites")
            .fetch_one(&t.state.db)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        t.req("POST", "/api/entry", &guest, json!({"invite":token}))
            .await
            .1["state"],
        "ready"
    );
    assert_eq!(
        t.req(
            "POST",
            "/api/invites/redeem",
            &guest,
            json!({"token":token})
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        t.req("POST", "/api/entry", "", json!({"invite":token}))
            .await
            .1,
        json!({"state":"used"})
    );
    assert_eq!(
        t.req(
            "DELETE",
            &format!("/api/rooms/{room}/members/{id}"),
            &owner,
            json!({})
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        t.req("POST", "/api/entry", &guest, json!({"invite":token}))
            .await
            .1["state"],
        "removed"
    );
    assert_eq!(
        t.req(
            "POST",
            "/api/invites/redeem",
            &guest,
            json!({"token":token})
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn multiple_connections_are_removed_and_fresh_identities_cannot_reclaim_direct_slot() {
    let t = Test::new().await;
    let owner = t.admin().await;
    let room = t.room(&owner, "direct").await;
    let (guest, id) = t.guest("Guest A").await;
    let (replacement, _) = t.guest("Guest B").await;
    let first = t.join(&guest, &room).await.1;
    let second = t.join(&guest, &room).await.1;
    let owner_join = t.join(&owner, &room).await.1;
    assert_ne!(first["identity"], second["identity"]);
    for value in [&first, &second] {
        assert_eq!(
            t.gate(value["token"].as_str().unwrap()).await,
            StatusCode::NO_CONTENT
        );
    }
    *t.participants.lock().unwrap() = vec![
        first["identity"].as_str().unwrap().into(),
        second["identity"].as_str().unwrap().into(),
        id.clone(),
        owner_join["identity"].as_str().unwrap().into(),
    ];
    t.fail_disconnect
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let path = format!("/api/rooms/{room}/members/{id}");
    assert_eq!(
        t.req("DELETE", &path, &owner, json!({})).await.0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(
        t.req("POST", "/api/entry", &replacement, json!({"room":room}))
            .await
            .1["state"],
        "full"
    );
    assert_eq!(t.join(&replacement, &room).await.0, StatusCode::FORBIDDEN);
    t.fail_disconnect
        .store(false, std::sync::atomic::Ordering::Relaxed);
    assert_eq!(
        t.req("DELETE", &path, &owner, json!({})).await.0,
        StatusCode::OK
    );
    assert_eq!(t.disconnected.lock().unwrap().len(), 3); // both connections and a legacy identity
    assert_eq!(
        *t.participants.lock().unwrap(),
        vec![owner_join["identity"].as_str().unwrap().to_owned()]
    );
    assert_eq!(t.join(&guest, &room).await.0, StatusCode::FORBIDDEN);
    for value in [&first, &second] {
        assert_eq!(
            t.gate(value["token"].as_str().unwrap()).await,
            StatusCode::FORBIDDEN
        );
    }
    // Retrying removal must not reopen the bearer link.
    assert_eq!(
        t.req("POST", "/api/entry", "", json!({"room":room}))
            .await
            .1["state"],
        "full"
    );
    assert_eq!(t.join(&replacement, &room).await.0, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn desktop_session_replacement_revokes_only_the_previous_mac_credential() {
    let t = Test::new().await;
    let browser = t.admin().await;
    let (old, _) = t.guest("Old Mac identity").await;
    let challenge = t
        .req("POST", "/api/auth/desktop/start", "", json!({}))
        .await
        .1;
    assert_eq!(
        t.req("POST", "/api/auth/desktop/poll", &old, challenge.clone())
            .await
            .1["pending"],
        true
    );
    assert_eq!(
        t.req("GET", "/api/auth/me", &old, json!({})).await.0,
        StatusCode::OK
    );
    assert_eq!(
        t.req(
            "POST",
            "/api/auth/desktop/poll",
            &old,
            json!({"id":challenge["id"],"secret":"wrong"})
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        t.req("GET", "/api/auth/me", &old, json!({})).await.0,
        StatusCode::OK
    );
    assert_eq!(
        t.req(
            "POST",
            "/api/auth/desktop/approve",
            &browser,
            challenge.clone()
        )
        .await
        .0,
        StatusCode::OK
    );
    let (status, result, _) = t
        .req("POST", "/api/auth/desktop/poll", &old, challenge)
        .await;
    assert_eq!(status, StatusCode::OK);
    let new = result["token"].as_str().unwrap();
    assert_eq!(
        t.req("GET", "/api/auth/me", &old, json!({})).await.0,
        StatusCode::OK
    );
    // Only using the stored replacement activates it. Parallel initial requests
    // can both succeed, but the old credential is revoked once.
    let (me, rooms) = tokio::join!(
        t.req("GET", "/api/auth/me", new, json!({})),
        t.req("GET", "/api/rooms", new, json!({}))
    );
    assert_eq!(me.0, StatusCode::OK);
    assert_eq!(rooms.0, StatusCode::OK);
    assert_eq!(
        t.req("GET", "/api/auth/me", &old, json!({})).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        t.req("GET", "/api/auth/me", &browser, json!({})).await.0,
        StatusCode::OK
    );
}

#[tokio::test]
async fn owners_and_existing_members_do_not_consume_guest_invitations() {
    let t = Test::new().await;
    let owner = t.admin().await;
    let room = t.room(&owner, "private").await;
    let link = t
        .req(
            "POST",
            &format!("/api/rooms/{room}/invites"),
            &owner,
            json!({"kind":"guest"}),
        )
        .await
        .1;
    let token = link["url"].as_str().unwrap().split('=').nth(1).unwrap();
    for _ in 0..2 {
        assert_eq!(
            t.req("POST", "/api/entry", &owner, json!({"invite":token}))
                .await
                .1["state"],
            "ready"
        );
        assert_eq!(
            t.req(
                "POST",
                "/api/invites/redeem",
                &owner,
                json!({"token":token})
            )
            .await
            .0,
            StatusCode::OK
        );
    }
    let (guest, guest_id) = t.user(&owner, "actual@example.com").await;
    assert_eq!(
        t.req(
            "POST",
            "/api/invites/redeem",
            &guest,
            json!({"token":token})
        )
        .await
        .0,
        StatusCode::OK
    );
    let detail = t
        .req("GET", &format!("/api/rooms/{room}"), &owner, json!({}))
        .await
        .1;
    assert_eq!(detail["members"].as_array().unwrap().len(), 1);
    assert_eq!(detail["members"][0]["id"], guest_id);
    let link = t
        .req(
            "POST",
            &format!("/api/rooms/{room}/invites"),
            &owner,
            json!({"kind":"guest"}),
        )
        .await
        .1;
    let token = link["url"].as_str().unwrap().split('=').nth(1).unwrap();
    assert_eq!(
        t.req(
            "POST",
            "/api/invites/redeem",
            &guest,
            json!({"token":token})
        )
        .await
        .0,
        StatusCode::OK
    );
    let used: Option<String> = sqlx::query_scalar("SELECT used_by FROM room_invites WHERE hash=?")
        .bind(auth::hash(token))
        .fetch_one(&t.state.db)
        .await
        .unwrap();
    assert!(used.is_none());
}

#[tokio::test]
async fn claims_are_atomic_with_multiple_connections_and_zero_row_updates_are_denied() {
    let mut t = Test::new().await;
    // Exercise real concurrent SQLite connections, not the alpha single pool slot.
    t.state.db = SqlitePoolOptions::new()
        .max_connections(4)
        .connect_with(
            t.state
                .config
                .database_url
                .parse::<SqliteConnectOptions>()
                .unwrap()
                .foreign_keys(true)
                .busy_timeout(Duration::from_secs(5)),
        )
        .await
        .unwrap();
    t.app = router(t.state.clone());
    let owner = t.admin().await;
    let (a, _) = t.user(&owner, "a@example.com").await;
    let (b, _) = t.user(&owner, "b@example.com").await;
    let direct = t.room(&owner, "direct").await;
    let (first, second) = tokio::join!(t.join(&a, &direct), t.join(&b, &direct));
    let mut statuses = [first.0, second.0];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::OK, StatusCode::FORBIDDEN]);
    let private = t.room(&owner, "private").await;
    let link = t
        .req(
            "POST",
            &format!("/api/rooms/{private}/invites"),
            &owner,
            json!({"kind":"guest"}),
        )
        .await
        .1;
    let token = link["url"].as_str().unwrap().split('=').nth(1).unwrap();
    let (first, second) = tokio::join!(
        t.req("POST", "/api/invites/redeem", &a, json!({"token":token})),
        t.req("POST", "/api/invites/redeem", &b, json!({"token":token}))
    );
    let mut statuses = [first.0, second.0];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::OK, StatusCode::FORBIDDEN]);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM memberships WHERE room=?")
            .bind(&private)
            .fetch_one(&t.state.db)
            .await
            .unwrap(),
        1
    );
    // Simulate a conditional update losing its claim even with a fresh read.
    sqlx::query("CREATE TRIGGER ignore_slot BEFORE UPDATE OF guest ON rooms BEGIN SELECT RAISE(IGNORE); END").execute(&t.state.db).await.unwrap();
    let unclaimed = t.room(&owner, "direct").await;
    assert_eq!(t.join(&a, &unclaimed).await.0, StatusCode::FORBIDDEN);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM memberships WHERE room=?")
            .bind(&unclaimed)
            .fetch_one(&t.state.db)
            .await
            .unwrap(),
        0
    );
    sqlx::query("CREATE TRIGGER ignore_invite BEFORE UPDATE OF used_by ON room_invites BEGIN SELECT RAISE(IGNORE); END").execute(&t.state.db).await.unwrap();
    let private = t.room(&owner, "private").await;
    let link = t
        .req(
            "POST",
            &format!("/api/rooms/{private}/invites"),
            &owner,
            json!({"kind":"guest"}),
        )
        .await
        .1;
    let token = link["url"].as_str().unwrap().split('=').nth(1).unwrap();
    assert_eq!(
        t.req("POST", "/api/invites/redeem", &a, json!({"token":token}))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM memberships WHERE room=?")
            .bind(&private)
            .fetch_one(&t.state.db)
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn temporary_direct_calls_expire_and_only_the_owner_can_keep_them() {
    let t = Test::new().await;
    let owner = t.admin().await;
    let (guest, _) = t.guest("Guest").await;
    let quick = t.room(&owner, "direct").await;
    assert_eq!(
        t.req("GET", "/api/rooms", &owner, json!({})).await.1,
        json!([])
    );
    let token = t.join(&owner, &quick).await.1["token"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        t.req(
            "POST",
            &format!("/api/rooms/{quick}/keep"),
            &guest,
            json!({})
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    sqlx::query("UPDATE rooms SET expires=? WHERE id=?")
        .bind(auth::now() - 1)
        .bind(&quick)
        .execute(&t.state.db)
        .await
        .unwrap();
    // Both admission paths agree until cleanup commits closure, in either order.
    assert_eq!(t.join(&guest, &quick).await.0, StatusCode::OK);
    assert_eq!(t.gate(&token).await, StatusCode::NO_CONTENT);
    sqlx::query("UPDATE rooms SET expires=? WHERE id=?")
        .bind(auth::now() - 1)
        .bind(&quick)
        .execute(&t.state.db)
        .await
        .unwrap();
    assert_eq!(t.gate(&token).await, StatusCode::NO_CONTENT);
    assert_eq!(t.join(&guest, &quick).await.0, StatusCode::OK);
    assert_eq!(
        t.req("POST", "/api/entry", &guest, json!({"room":quick}))
            .await
            .1["state"],
        "ready"
    );
    sqlx::query("UPDATE rooms SET expires=? WHERE id=?")
        .bind(auth::now() - 1)
        .bind(&quick)
        .execute(&t.state.db)
        .await
        .unwrap();
    rooms::cleanup_quick_calls(&t.state).await.unwrap();
    assert!(
        !sqlx::query_scalar::<_, bool>("SELECT closed FROM rooms WHERE id=?")
            .bind(&quick)
            .fetch_one(&t.state.db)
            .await
            .unwrap()
    );
    sqlx::query("UPDATE rooms SET empty_since=?,cleanup_after=0 WHERE id=?")
        .bind(auth::now() - 601)
        .bind(&quick)
        .execute(&t.state.db)
        .await
        .unwrap();
    rooms::cleanup_quick_calls(&t.state).await.unwrap();
    assert_eq!(t.join(&guest, &quick).await.0, StatusCode::NOT_FOUND);
    assert_eq!(
        t.req("POST", "/api/entry", &guest, json!({"room":quick}))
            .await
            .1["state"],
        "unavailable"
    );
    assert_eq!(t.gate(&token).await, StatusCode::FORBIDDEN);
    assert!(
        sqlx::query_scalar::<_, bool>("SELECT closed FROM rooms WHERE id=?")
            .bind(&quick)
            .fetch_one(&t.state.db)
            .await
            .unwrap()
    );
    let saved = t.room(&owner, "direct").await;
    assert_eq!(
        t.req(
            "POST",
            &format!("/api/rooms/{saved}/keep"),
            &owner,
            json!({})
        )
        .await
        .0,
        StatusCode::OK
    );
    let rooms = t.req("GET", "/api/rooms", &owner, json!({})).await.1;
    assert_eq!(rooms.as_array().unwrap().len(), 1);
    assert_eq!(rooms[0]["id"], saved);
    assert!(rooms[0]["expires"].is_null());
    assert_eq!(t.join(&guest, &saved).await.0, StatusCode::OK);
}

#[tokio::test]
async fn rotating_ips_cannot_bypass_the_recipient_delivery_cap() {
    let t = Test::new().await;
    for i in 0..20 {
        assert_eq!(
            t.req_from(
                &format!("ip-{i}"),
                "POST",
                "/api/auth/request",
                "",
                json!({"email":"admin@example.com"})
            )
            .await
            .0,
            StatusCode::OK
        );
        auth::deliver_pending(&t.state).await.unwrap();
    }
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM magic_links WHERE email='admin@example.com'"
        )
        .fetch_one(&t.state.db)
        .await
        .unwrap(),
        6
    );
    // Suppression preserves delivered links and never leaks eligibility.
    let content = std::fs::read_to_string(
        t.dir
            .path()
            .join("mail")
            .join(format!("{}.txt", auth::hash("admin@example.com"))),
    )
    .unwrap();
    let token = content.split("#magic=").nth(1).unwrap().trim();
    assert_eq!(
        t.req("POST", "/api/auth/verify", "", json!({"token":token}))
            .await
            .0,
        StatusCode::OK
    );
}

#[tokio::test]
async fn mail_retries_are_bounded_and_dont_spin_on_permanent_failure() {
    let t = Test::new().await;
    std::fs::write(t.dir.path().join("mail"), "not a directory").unwrap();
    t.req(
        "POST",
        "/api/auth/request",
        "",
        json!({"email":"admin@example.com"}),
    )
    .await;
    for attempt in 1..=5 {
        assert_eq!(auth::deliver_pending(&t.state).await.unwrap(), 1);
        assert_eq!(auth::deliver_pending(&t.state).await.unwrap(), 0);
        let queued: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM mail_requests")
            .fetch_one(&t.state.db)
            .await
            .unwrap();
        assert_eq!(queued, i64::from(attempt < 5));
        sqlx::query("UPDATE mail_requests SET available=0")
            .execute(&t.state.db)
            .await
            .unwrap();
    }
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM magic_links")
            .fetch_one(&t.state.db)
            .await
            .unwrap(),
        5
    );
}

#[tokio::test]
async fn abandoned_desktop_exchanges_keep_the_previous_session_usable() {
    let t = Test::new().await;
    let browser = t.admin().await;
    let (old, _) = t.guest("Mac").await;
    for cancel in [false, true] {
        let challenge = t
            .req("POST", "/api/auth/desktop/start", "", json!({}))
            .await
            .1;
        t.req(
            "POST",
            "/api/auth/desktop/approve",
            &browser,
            challenge.clone(),
        )
        .await;
        let issued = t
            .req("POST", "/api/auth/desktop/poll", &old, challenge)
            .await
            .1;
        let new = issued["token"].as_str().unwrap();
        if cancel {
            t.req("POST", "/api/auth/logout", new, json!({})).await;
        } else {
            // Lost response: the provisional credential expires unused.
            sqlx::query("UPDATE sessions SET expires=0 WHERE hash=?")
                .bind(auth::hash(new))
                .execute(&t.state.db)
                .await
                .unwrap();
        }
        assert_eq!(
            t.req("GET", "/api/auth/me", new, json!({})).await.0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            t.req("GET", "/api/auth/me", &old, json!({})).await.0,
            StatusCode::OK
        );
    }
}

#[tokio::test]
async fn cleanup_is_fair_retries_failures_and_preserves_active_calls() {
    let t = Test::new().await;
    let owner = t.admin().await;
    let active = t.room(&owner, "direct").await;
    let owner_id = t.req("GET", "/api/auth/me", &owner, json!({})).await.1["id"]
        .as_str()
        .unwrap()
        .to_owned();
    // Joining near the deadline renews it for a full day of activity.
    sqlx::query("UPDATE rooms SET expires=? WHERE id=?")
        .bind(auth::now() + 1)
        .bind(&active)
        .execute(&t.state.db)
        .await
        .unwrap();
    let token = t.join(&owner, &active).await.1["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let deadline: i64 = sqlx::query_scalar("SELECT expires FROM rooms WHERE id=?")
        .bind(&active)
        .fetch_one(&t.state.db)
        .await
        .unwrap();
    assert!(deadline >= auth::now() + 86399);
    // An uninterrupted long call also stays open without a fresh API join.
    t.participants
        .lock()
        .unwrap()
        .push("still-connected".into());
    sqlx::query("UPDATE rooms SET expires=? WHERE id=?")
        .bind(auth::now() - 1)
        .bind(&active)
        .execute(&t.state.db)
        .await
        .unwrap();
    rooms::cleanup_quick_calls(&t.state).await.unwrap();
    assert!(t.deleted_rooms.lock().unwrap().is_empty());
    assert_eq!(t.gate(&token).await, StatusCode::NO_CONTENT);
    t.participants.lock().unwrap().clear();
    // More failing rooms than a batch must not starve the healthy tail.
    for i in 0..102 {
        let id = format!("expired-{i:03}");
        sqlx::query("INSERT INTO rooms(id,name,kind,owner,expires,empty_since) VALUES (?,'test','direct',?,?,?)")
            .bind(&id).bind(&owner_id).bind(auth::now()-900).bind(auth::now()-700).execute(&t.state.db).await.unwrap();
        if i < 100 {
            t.fail_rooms.lock().unwrap().insert(id);
        }
    }
    rooms::cleanup_quick_calls(&t.state).await.unwrap();
    rooms::cleanup_quick_calls(&t.state).await.unwrap();
    assert_eq!(t.deleted_rooms.lock().unwrap().len(), 2);
    t.fail_rooms.lock().unwrap().clear();
    sqlx::query(
        "UPDATE rooms SET cleanup_after=0 WHERE id LIKE 'expired-%' AND cleanup_after IS NOT NULL",
    )
    .execute(&t.state.db)
    .await
    .unwrap();
    rooms::cleanup_quick_calls(&t.state).await.unwrap();
    assert_eq!(t.deleted_rooms.lock().unwrap().len(), 102);
    rooms::cleanup_quick_calls(&t.state).await.unwrap();
    assert_eq!(t.deleted_rooms.lock().unwrap().len(), 102); // completed work stays done
}

#[tokio::test]
async fn failed_close_reports_closure_and_can_be_retried() {
    let t = Test::new().await;
    let owner = t.admin().await;
    let room = t.room(&owner, "public").await;
    t.fail_rooms.lock().unwrap().insert(room.clone());
    let (status, body, _) = t
        .req("DELETE", &format!("/api/rooms/{room}"), &owner, json!({}))
        .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        body["error"],
        "Room closed, but disconnection failed. Retry closing the room."
    );
    assert_eq!(t.join(&owner, &room).await.0, StatusCode::NOT_FOUND);
    t.fail_rooms.lock().unwrap().clear();
    assert_eq!(
        t.req("DELETE", &format!("/api/rooms/{room}"), &owner, json!({}))
            .await
            .0,
        StatusCode::OK
    );
}

#[tokio::test]
async fn guest_creation_has_its_own_budget_and_reuses_existing_sessions() {
    let t = Test::new().await;
    let (session, _) = t.guest("Returning").await;
    for _ in 1..30 {
        t.guest("New guest").await;
    }
    assert_eq!(
        t.req("POST", "/api/auth/guest", "", json!({"name":"Limited"}))
            .await
            .0,
        StatusCode::TOO_MANY_REQUESTS
    );
    assert_eq!(
        t.req(
            "POST",
            "/api/auth/guest",
            &session,
            json!({"name":"Returning"})
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        t.req_from(
            "another-ip",
            "POST",
            "/api/auth/guest",
            "",
            json!({"name":"Other IP"})
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM principals WHERE kind='guest'")
            .fetch_one(&t.state.db)
            .await
            .unwrap(),
        31
    );
    // Exhausting new guests does not block browser approval initiation.
    assert_eq!(
        t.req("POST", "/api/auth/desktop/start", "", json!({}))
            .await
            .0,
        StatusCode::OK
    );
    sqlx::query("UPDATE rate_limits SET count=100 WHERE key=?")
        .bind(format!("guest-day:{}", auth::hash("another-ip")))
        .execute(&t.state.db)
        .await
        .unwrap();
    assert_eq!(
        t.req_from(
            "another-ip",
            "POST",
            "/api/auth/guest",
            "",
            json!({"name":"Daily limited"})
        )
        .await
        .0,
        StatusCode::TOO_MANY_REQUESTS
    );
}

#[tokio::test]
async fn cleanup_prunes_orphan_guests_but_preserves_access_and_approval_references() {
    let t = Test::new().await;
    let owner = t.admin().await;
    let room = t.room(&owner, "public").await;
    let (orphan, orphan_id) = t.guest("Orphan").await;
    let (_, active_id) = t.guest("Active session").await;
    let (member, member_id) = t.guest("Revoked member").await;
    assert_eq!(t.join(&member, &room).await.0, StatusCode::OK);
    t.req(
        "DELETE",
        &format!("/api/rooms/{room}/members/{member_id}"),
        &owner,
        json!({}),
    )
    .await;
    let (_, approval_id) = t.guest("Pending approval").await;
    sqlx::query("INSERT INTO desktop_logins(id,secret_hash,principal,expires,code_hash) VALUES ('pending','proof',?,?,'code')")
        .bind(&approval_id).bind(auth::now()+600).execute(&t.state.db).await.unwrap();
    for id in [&orphan_id, &member_id, &approval_id] {
        sqlx::query("UPDATE sessions SET expires=0 WHERE principal=?")
            .bind(id)
            .execute(&t.state.db)
            .await
            .unwrap();
    }
    auth::cleanup(&t.state).await.unwrap();
    assert_eq!(
        t.req("GET", "/api/auth/me", &orphan, json!({})).await.0,
        StatusCode::UNAUTHORIZED
    );
    for (id, kept) in [
        (&orphan_id, false),
        (&active_id, true),
        (&member_id, true),
        (&approval_id, true),
    ] {
        assert_eq!(
            sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT 1 FROM principals WHERE id=?)")
                .bind(id)
                .fetch_one(&t.state.db)
                .await
                .unwrap(),
            kept
        );
    }
}

#[tokio::test]
async fn removing_unknown_principal_is_not_a_server_error_or_a_membership_mutation() {
    let t = Test::new().await;
    let owner = t.admin().await;
    let room = t.room(&owner, "private").await;
    assert_eq!(
        t.req(
            "DELETE",
            &format!("/api/rooms/{room}/members/unknown"),
            &owner,
            json!({})
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM memberships WHERE room=?")
            .bind(&room)
            .fetch_one(&t.state.db)
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn stalled_media_cleanup_does_not_delay_auth_housekeeping() {
    let t = Test::new().await;
    let owner = t.admin().await;
    let room = t.room(&owner, "direct").await;
    sqlx::query("UPDATE rooms SET expires=0 WHERE id=?")
        .bind(&room)
        .execute(&t.state.db)
        .await
        .unwrap();
    sqlx::query("INSERT INTO rate_limits VALUES ('expired',0,1,0)")
        .execute(&t.state.db)
        .await
        .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut config = (*t.state.config).clone();
    config.livekit_api_url = format!("http://{}", listener.local_addr().unwrap());
    let (entered, mut received) = tokio::sync::mpsc::unbounded_channel();
    let service = tokio::spawn(async move {
        axum::serve(
            listener,
            Router::new().fallback(move || {
                let entered = entered.clone();
                async move {
                    entered.send(()).unwrap();
                    std::future::pending::<StatusCode>().await
                }
            }),
        )
        .await
        .unwrap();
    });
    let state = AppState {
        config: Arc::new(config),
        ..t.state.clone()
    };
    let workers = start_cleanup(state);
    tokio::time::timeout(Duration::from_secs(2), received.recv())
        .await
        .unwrap()
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let remaining: bool =
                sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM rate_limits WHERE key='expired')")
                    .fetch_one(&t.state.db)
                    .await
                    .unwrap();
            if !remaining {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    for worker in workers {
        worker.abort();
        let _ = worker.await;
    }
    service.abort();
}

#[tokio::test]
async fn media_admission_reads_while_unrelated_writer_holds_a_transaction() {
    let t = Test::new().await;
    let owner = t.admin().await;
    for kind in ["public", "direct"] {
        let room = t.room(&owner, kind).await;
        let joined = t.join(&owner, &room).await.1;
        assert_eq!(joined["room_name"], "Project");
        let mut writer = t.state.db.begin_with("BEGIN IMMEDIATE").await.unwrap();
        sqlx::query("INSERT INTO rate_limits VALUES ('held-writer',0,1,0)")
            .execute(&mut *writer)
            .await
            .unwrap();
        assert_eq!(
            tokio::time::timeout(
                Duration::from_millis(500),
                t.gate(joined["token"].as_str().unwrap())
            )
            .await
            .unwrap(),
            StatusCode::NO_CONTENT
        );
        writer.rollback().await.unwrap();
    }
}

#[tokio::test]
async fn active_sessions_renew_without_reviving_expired_or_logged_out_credentials() {
    let t = Test::new().await;
    let owner = t.admin().await;
    let (guest, _) = t.guest("Guest").await;
    for (token, lifetime) in [(&owner, 30 * 86400), (&guest, 365 * 86400)] {
        let hash = auth::hash(token);
        sqlx::query("UPDATE sessions SET expires=? WHERE hash=?")
            .bind(auth::now() + lifetime / 2 - 10)
            .bind(&hash)
            .execute(&t.state.db)
            .await
            .unwrap();
        // Browser response must extend the cookie too, not just the DB row.
        let response = t
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/auth/me")
                    .header("cookie", format!("qc_session={token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let cookie = response.headers()["set-cookie"].to_str().unwrap();
        let age: i64 = cookie
            .split("Max-Age=")
            .nth(1)
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .parse()
            .unwrap();
        assert!(age >= lifetime - 2);
        let expiry: i64 = sqlx::query_scalar("SELECT expires FROM sessions WHERE hash=?")
            .bind(&hash)
            .fetch_one(&t.state.db)
            .await
            .unwrap();
        assert!(expiry >= auth::now() + lifetime - 2);
        assert_eq!(
            t.req("GET", "/api/auth/me", token, json!({})).await.0,
            StatusCode::OK
        );
        let unchanged: i64 = sqlx::query_scalar("SELECT expires FROM sessions WHERE hash=?")
            .bind(&hash)
            .fetch_one(&t.state.db)
            .await
            .unwrap();
        assert_eq!(expiry, unchanged, "fresh sessions need no renewal write");
        sqlx::query("UPDATE sessions SET expires=0 WHERE hash=?")
            .bind(&hash)
            .execute(&t.state.db)
            .await
            .unwrap();
        assert_eq!(
            t.req("GET", "/api/auth/me", token, json!({})).await.0,
            StatusCode::UNAUTHORIZED
        );
        assert!(
            auth::renewed_cookie(&t.state, token)
                .await
                .unwrap()
                .is_none()
        );
    }
    let (token, _) = t.guest("Logout").await;
    let response = t
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/auth/logout")
                .header("x-cubie", "1")
                .header("cookie", format!("qc_session={token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(
        response.headers()["set-cookie"]
            .to_str()
            .unwrap()
            .contains("Max-Age=0")
    );
    assert!(
        auth::renewed_cookie(&t.state, &token)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn concurrent_pending_desktop_polls_commit_without_wal_upgrade_errors() {
    let t = Test::new().await;
    let challenge = t
        .req("POST", "/api/auth/desktop/start", "", json!({}))
        .await
        .1;
    let (a, b, c, d) = tokio::join!(
        t.req("POST", "/api/auth/desktop/poll", "", challenge.clone()),
        t.req("POST", "/api/auth/desktop/poll", "", challenge.clone()),
        t.req("POST", "/api/auth/desktop/poll", "", challenge.clone()),
        t.req("POST", "/api/auth/desktop/poll", "", challenge.clone()),
    );
    for result in [a, b, c, d] {
        assert_eq!(result.0, StatusCode::OK);
        assert_eq!(result.1["pending"], true);
    }
}

#[tokio::test]
async fn sign_in_codes_need_their_challenge_and_work_once_a_few_tries() {
    let t = Test::new().await;
    let verify = async |body: Value| t.req("POST", "/api/auth/verify", "", body).await;
    let (id, code, link) = t.code("admin@example.com", None, false).await;
    let (code, link) = (code.unwrap(), link.unwrap());
    assert_eq!(code.len(), 6);
    assert!(code.chars().all(|c| c.is_ascii_digit()));
    let wrong = if code == "000000" { "000001" } else { "000000" };
    // A wrong code, and the right code with someone else's challenge.
    let (status, miss, _) = verify(json!({"id":id,"code":wrong})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        t.refused("nobody@example.com", None)
            .await
            .unwrap()
            .starts_with("No Cubie account uses this email"),
        "an address nobody invited is told so"
    );
    let (status, unknown, _) = verify(json!({"id":"0".repeat(64),"code":code})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        miss, unknown,
        "a wrong code and a code never sent look alike"
    );
    // Typed with a space, as the email shows it.
    let spaced = format!("{} {}", &code[..3], &code[3..]);
    let (status, me, session) = verify(json!({"id":id,"code":spaced})).await;
    assert_eq!(status, StatusCode::OK, "{me}");
    assert_eq!(me["email"], "admin@example.com");
    assert_eq!(me["name"], "", "a new account is asked for its name");
    assert!(session.is_some(), "a browser gets its cookie");
    // Once: neither the code nor the link of that email works again.
    assert_eq!(
        verify(json!({"id":id,"code":code})).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        verify(json!({"token":link})).await.0,
        StatusCode::BAD_REQUEST
    );

    // Five wrong tries use a challenge up, even for the right code.
    let (id, code, _) = t.code("admin@example.com", None, false).await;
    let code = code.unwrap();
    let wrong = if code == "000000" { "000001" } else { "000000" };
    for _ in 0..5 {
        assert_eq!(
            verify(json!({"id":id,"code":wrong})).await.0,
            StatusCode::BAD_REQUEST
        );
    }
    assert_eq!(
        verify(json!({"id":id,"code":code})).await.0,
        StatusCode::BAD_REQUEST
    );
    // Its link is the way on.
    let (_, _, link) = t.code("admin@example.com", None, false).await;
    assert_eq!(
        verify(json!({"token":link.unwrap()})).await.0,
        StatusCode::OK
    );

    // Twenty wrong codes in a day stop codes for that email from whoever
    // gave them. The owner, somewhere else, still signs in with theirs.
    sqlx::query("UPDATE rate_limits SET count=20 WHERE key LIKE 'wrong-code:%'")
        .execute(&t.state.db)
        .await
        .unwrap();
    sqlx::query("DELETE FROM rate_limits WHERE key LIKE 'email%'")
        .execute(&t.state.db)
        .await
        .unwrap();
    let (id, code, _) = t.code("admin@example.com", None, false).await;
    let answer = json!({"id":id,"code":code.unwrap()});
    assert_eq!(verify(answer.clone()).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(
        t.req_from("elsewhere", "POST", "/api/auth/verify", "", answer)
            .await
            .0,
        StatusCode::OK
    );
}

#[tokio::test]
async fn apps_sign_in_with_a_code_and_get_a_provisional_credential() {
    let t = Test::new().await;
    let (id, code, link) = t.code("admin@example.com", None, true).await;
    assert_eq!(link, None, "a link would sign in the browser, not the app");
    let (status, v, cookie) = t
        .req(
            "POST",
            "/api/auth/verify",
            "",
            json!({"id":id,"code":code.unwrap(),"app":true}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(cookie, None);
    assert_eq!(v["principal"]["email"], "admin@example.com");
    let first = v["token"].as_str().unwrap().to_owned();
    assert_eq!(
        t.req("GET", "/api/auth/me", &first, json!({})).await.0,
        StatusCode::OK
    );
    // Signing in again from the same app replaces its credential, once the
    // new one has been used.
    let (id, code, _) = t.code("admin@example.com", None, true).await;
    let (_, v, _) = t
        .req(
            "POST",
            "/api/auth/verify",
            &first,
            json!({"id":id,"code":code.unwrap(),"app":true}),
        )
        .await;
    let second = v["token"].as_str().unwrap().to_owned();
    assert_eq!(
        t.req("GET", "/api/auth/me", &first, json!({})).await.0,
        StatusCode::OK,
        "the old credential works until the new one is saved and used"
    );
    assert_eq!(
        t.req("GET", "/api/auth/me", &second, json!({})).await.0,
        StatusCode::OK
    );
    assert_eq!(
        t.req("GET", "/api/auth/me", &first, json!({})).await.0,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn a_private_room_invitation_registers_one_account() {
    let t = Test::new().await;
    let admin = t.admin().await;
    t.req(
        "PATCH",
        "/api/auth/me",
        &admin,
        json!({"name":"Anna Petrova"}),
    )
    .await;
    let room = t.room(&admin, "private").await;
    let invite = async |body: Value| {
        let (status, v, _) = t
            .req("POST", &format!("/api/rooms/{room}/invites"), &admin, body)
            .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        v["url"]
            .as_str()
            .unwrap()
            .split('=')
            .nth(1)
            .unwrap()
            .to_owned()
    };
    let users = async || {
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM principals WHERE kind='user'")
            .fetch_one(&t.state.db)
            .await
            .unwrap()
    };

    // The page says whose room it is.
    let link = invite(json!({"kind":"guest"})).await;
    let (_, entry, _) = t
        .req("POST", "/api/entry", "", json!({"invite":link}))
        .await;
    assert_eq!(entry["state"], "signin");
    assert_eq!(entry["room"]["host"], "Anna Petrova");

    // Two people ask with the same link before either finishes: the first to
    // finish has the account, the other is left with nothing half-made.
    let (mom, mom_code, _) = t.code("mom@example.com", Some(&link), false).await;
    let (dad, dad_code, _) = t.code("dad@example.com", Some(&link), false).await;
    let (status, me, session) = t
        .req(
            "POST",
            "/api/auth/verify",
            "",
            json!({"id":mom,"code":mom_code.unwrap()}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{me}");
    assert_eq!(me["kind"], "user");
    assert_eq!(me["name"], "");
    let session = session.unwrap();
    assert_eq!(t.join(&session, &room).await.0, StatusCode::OK);
    let (status, v, _) = t
        .req(
            "POST",
            "/api/auth/verify",
            "",
            json!({"id":dad,"code":dad_code.unwrap()}),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{v}");
    assert_eq!(users().await, 2);
    // The link is used: nobody else gets an email from it, and is told so.
    assert!(
        t.refused("late@example.com", Some(&link))
            .await
            .unwrap()
            .starts_with("This invitation doesn't work for this email")
    );
    // Until she says her name, people see the start of her email.
    let (_, detail, _) = t
        .req("GET", &format!("/api/rooms/{room}"), &admin, json!({}))
        .await;
    assert_eq!(detail["members"][0]["name"], "mom");

    // An invitation made for one email registers only that email.
    let bound = invite(json!({"kind":"member","email":"max@example.com"})).await;
    assert!(t.refused("eve@example.com", Some(&bound)).await.is_some());
    let (id, code, _) = t.code("max@example.com", Some(&bound), true).await;
    let (status, v, _) = t
        .req(
            "POST",
            "/api/auth/verify",
            "",
            json!({"id":id,"code":code.unwrap(),"app":true}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(
        t.join(v["token"].as_str().unwrap(), &room).await.0,
        StatusCode::OK
    );

    // Someone with an account keeps their invitation for the join itself.
    let third = invite(json!({"kind":"guest"})).await;
    let (id, code, _) = t.code("mom@example.com", Some(&third), false).await;
    assert_eq!(
        t.req(
            "POST",
            "/api/auth/verify",
            "",
            json!({"id":id,"code":code.unwrap()})
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        sqlx::query_scalar::<_, Option<String>>("SELECT used_by FROM room_invites WHERE hash=?")
            .bind(auth::hash(&third))
            .fetch_one(&t.state.db)
            .await
            .unwrap(),
        None
    );
    // A closed room invites nobody.
    t.req("DELETE", &format!("/api/rooms/{room}"), &admin, json!({}))
        .await;
    assert!(t.refused("new@example.com", Some(&third)).await.is_some());
    assert_eq!(users().await, 3);
}

fn unbase64(text: &str) -> Vec<u8> {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = Vec::new();
    for chunk in text.as_bytes().chunks(4) {
        let mut n = 0u32;
        let mut bytes = 3;
        for (i, c) in chunk.iter().enumerate() {
            match ALPHABET.iter().position(|a| a == c) {
                Some(v) => n |= (v as u32) << (18 - 6 * i),
                None => bytes = bytes.min(i - 1),
            }
        }
        out.extend(&n.to_be_bytes()[1..1 + bytes]);
    }
    out
}

#[tokio::test]
async fn a_poke_reaches_someone_in_another_call_and_is_taken_back_when_the_call_ends() {
    let t = Test::new().await;
    let anna = t.admin().await;
    let (max, max_id) = t.user(&anna, "max@example.com").await;
    let (_, lena_id) = t.user(&anna, "lena@example.com").await;
    let (guest, guest_id) = t.guest("Passer-by").await;
    let anna_id = t.req("GET", "/api/auth/me", &anna, json!({})).await.1["id"]
        .as_str()
        .unwrap()
        .to_owned();
    // Anna's private room, with Max in it; Lena was never invited.
    let room = t.room(&anna, "private").await;
    let invite = t
        .req(
            "POST",
            &format!("/api/rooms/{room}/invites"),
            &anna,
            json!({"kind":"guest"}),
        )
        .await
        .1["url"]
        .as_str()
        .unwrap()
        .split('=')
        .nth(1)
        .unwrap()
        .to_owned();
    assert_eq!(
        t.req("POST", "/api/invites/redeem", &max, json!({"token":invite}))
            .await
            .0,
        StatusCode::OK
    );
    // His app's key for pokes, as it joins a call: his alone.
    let key = |join: Value| join["poke_key"].as_str().unwrap().to_owned();
    let max_key = key(t.join(&max, &room).await.1);
    assert_eq!(max_key.len(), 32);
    assert_eq!(max_key, key(t.join(&max, &room).await.1));
    assert_ne!(max_key, key(t.join(&anna, &room).await.1));
    // Whoever is in the call sees who else could be; accounts only. A
    // link alone lists nobody.
    let anna_here = format!("{anna_id}:a1");
    let people = async |token: &str| {
        t.req("GET", &format!("/api/rooms/{room}"), token, json!({}))
            .await
            .1
    };
    t.in_call(&room, &[&anna_here]);
    let detail = people(&max).await;
    assert!(detail.get("people").is_none(), "{detail}");
    assert!(detail.get("members").is_none());
    let detail = people(&anna).await;
    assert_eq!(detail["people"], json!([{"id":max_id,"name":"max"}]));
    t.in_call(&room, &[&format!("{max_id}:m0")]);
    assert_eq!(
        people(&max).await["people"],
        json!([{"id":anna_id,"name":"admin"}])
    );
    assert!(people(&anna).await.get("people").is_none());

    let poke = format!("/api/rooms/{room}/poke");
    // Not in the call yourself: there's nothing to poke anyone into.
    t.in_call(&room, &[]);
    let (status, body, _) = t
        .req("POST", &poke, &anna, json!({"principal":max_id}))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    // In the call, Max nowhere: the poke has no way to him.
    t.in_call(&room, &[&anna_here]);
    t.forget_poke_limits().await;
    let (status, body, _) = t
        .req("POST", &poke, &anna, json!({"principal":max_id}))
        .await;
    assert_eq!(
        (status, &body),
        (StatusCode::OK, &json!({"reached":false,"here":false}))
    );
    assert!(t.sent().is_empty());
    // Max in another call, on two devices, with someone else there too.
    let (max_mac, max_web) = (format!("{max_id}:m1"), format!("{max_id}:m2"));
    t.in_call("standup", &[&max_mac, "someone:else", &max_web]);
    // Strangers to the room, guests and yourself can't be poked, and a
    // guest pokes nobody: each is told the same as for a room that isn't there.
    for (token, target, told) in [
        (&anna, &lena_id, StatusCode::NOT_FOUND),
        (&anna, &guest_id, StatusCode::NOT_FOUND),
        (&anna, &anna_id, StatusCode::NOT_FOUND),
        (&guest, &max_id, StatusCode::FORBIDDEN),
    ] {
        let (status, _, _) = t
            .req("POST", &poke, token, json!({"principal":target}))
            .await;
        assert_eq!(status, told);
    }
    // Max, in the room but not in its call, learns nothing about who
    // belongs to it: the same answer for a member and a stranger.
    for target in [&anna_id, &lena_id] {
        let (status, _, _) = t
            .req("POST", &poke, &max, json!({"principal":target}))
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }
    assert!(t.sent().is_empty());
    t.forget_poke_limits().await;
    let (status, body, _) = t
        .req("POST", &poke, &anna, json!({"principal":max_id}))
        .await;
    assert_eq!(
        (status, &body),
        (StatusCode::OK, &json!({"reached":true,"here":false}))
    );
    let name = detail["room"]["name"].clone();
    let sent = t.sent();
    let at = sent[0].2["at"].as_u64().unwrap();
    assert!(at > 1_700_000_000_000, "{at}");
    assert_eq!(
        sent,
        vec![(
            "standup".to_owned(),
            vec![max_mac.clone(), max_web.clone()],
            json!({"type":"poke","room":room,"room_name":name,"from":"admin","at":at,"key":max_key})
        )]
    );
    // Again at once: not yet.
    assert_eq!(
        t.req("POST", &poke, &anna, json!({"principal":max_id}))
            .await
            .0,
        StatusCode::TOO_MANY_REQUESTS
    );
    // While someone is in Anna's call, nothing is taken back.
    tokio::time::sleep(rooms::POKE_WATCH * 4).await;
    assert_eq!(t.sent().len(), 1);
    // The call ends: Max's apps are told, once.
    t.in_call(&room, &[]);
    tokio::time::sleep(rooms::POKE_WATCH * 6).await;
    let sent = t.sent();
    let over = sent[1].2["at"].as_u64().unwrap();
    assert!(over >= at, "{over} {at}");
    assert_eq!(
        sent[1..],
        [(
            "standup".to_owned(),
            vec![max_mac.clone(), max_web],
            json!({"type":"over","room":room,"at":over,"key":max_key})
        )]
    );
    assert!(t.state.pokes.lock().unwrap().is_empty());
}

#[tokio::test]
async fn everyone_poked_is_told_its_over_and_a_call_that_cant_be_asked_is_passed_over() {
    let t = Test::new().await;
    let anna = t.admin().await;
    let (max, max_id) = t.user(&anna, "max@example.com").await;
    let (lena, lena_id) = t.user(&anna, "lena@example.com").await;
    let anna_id = t.req("GET", "/api/auth/me", &anna, json!({})).await.1["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let room = t.room(&anna, "public").await;
    let key = |join: Value| join["poke_key"].as_str().unwrap().to_owned();
    let max_key = key(t.join(&max, &room).await.1);
    let lena_key = key(t.join(&lena, &room).await.1);
    assert_ne!(max_key, lena_key);
    let poke = format!("/api/rooms/{room}/poke");
    let anna_here = format!("{anna_id}:a1");
    t.in_call(&room, &[&anna_here]);
    // Max is in two calls, and one of them can't be looked into just now:
    // the poke still reaches him in the other, and is looked after.
    let (max_there, lena_there) = (format!("{max_id}:m1"), format!("{lena_id}:l1"));
    t.in_call("broken", &[&format!("{max_id}:m2")]);
    t.in_call("other", &[&max_there, &lena_there]);
    for target in [&max_id, &lena_id] {
        let (status, body, _) = t
            .req("POST", &poke, &anna, json!({"principal":target}))
            .await;
        assert_eq!(
            (status, &body),
            (StatusCode::OK, &json!({"reached":true,"here":false}))
        );
    }
    let told = |kind: &str| {
        let mut told: Vec<_> = t
            .sent()
            .into_iter()
            .filter(|(_, _, message)| message["type"] == kind)
            .map(|(room, to, message)| (room, to, message["key"].as_str().unwrap().to_owned()))
            .collect();
        told.sort();
        told
    };
    let mut each = vec![
        ("other".to_owned(), vec![max_there], max_key),
        ("other".to_owned(), vec![lena_there], lena_key),
    ];
    each.sort();
    assert_eq!(told("poke"), each);
    // One task looks after the room, for both.
    assert_eq!(t.state.pokes.lock().unwrap()[&room].len(), 2);
    // Nobody reachable at all, and a call that couldn't be asked: that's an
    // error, not "they aren't in a call".
    t.in_call("other", &[]);
    t.forget_poke_limits().await;
    assert_eq!(
        t.req("POST", &poke, &anna, json!({"principal":max_id}))
            .await
            .0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    // The call ends while one call still can't be looked into: each is
    // told with their own key, and told again, since either may be in the
    // call that didn't answer.
    t.in_call(
        "other",
        &[&format!("{max_id}:m1"), &format!("{lena_id}:l1")],
    );
    t.in_call(&room, &[]);
    tokio::time::sleep(rooms::POKE_WATCH * 6).await;
    let mut overs = told("over");
    assert!(overs.len() > each.len(), "{}", overs.len());
    overs.dedup();
    assert_eq!(overs, each);
    assert!(!t.state.pokes.lock().unwrap().is_empty());
    // That call is gone: once everyone was told with nothing in the way,
    // nobody is told again, and the room is looked after no more.
    t.calls.lock().unwrap().remove("broken");
    tokio::time::sleep(rooms::POKE_WATCH * 6).await;
    let told_by_now = told("over").len();
    tokio::time::sleep(rooms::POKE_WATCH * 4).await;
    assert_eq!(told("over").len(), told_by_now);
    assert!(t.state.pokes.lock().unwrap().is_empty());
}

#[tokio::test]
async fn someone_who_stepped_away_can_be_poked_back_and_someone_here_cannot() {
    let t = Test::new().await;
    let anna = t.admin().await;
    let (max, max_id) = t.user(&anna, "max@example.com").await;
    let anna_id = t.req("GET", "/api/auth/me", &anna, json!({})).await.1["id"]
        .as_str()
        .unwrap()
        .to_owned();
    // A public room: its owner can poke whoever joined it with an account.
    let room = t.room(&anna, "public").await;
    assert_eq!(t.join(&max, &room).await.0, StatusCode::OK);
    let poke = format!("/api/rooms/{room}/poke");
    let (anna_here, max_here) = (format!("{anna_id}:a1"), format!("{max_id}:m1"));
    t.in_call(&room, &[&anna_here, &max_here]);
    // Only the owner: anyone joins a public room, and who joined before
    // isn't theirs to see or to call in.
    let people = async |token: &str| {
        t.req("GET", &format!("/api/rooms/{room}"), token, json!({}))
            .await
            .1["people"]
            .clone()
    };
    assert_eq!(people(&anna).await, json!([{"id":max_id,"name":"max"}]));
    assert_eq!(people(&max).await, json!([]));
    let (status, body, _) = t
        .req("POST", &poke, &max, json!({"principal":anna_id}))
        .await;
    assert_eq!(
        (status, &body),
        (StatusCode::OK, &json!({"reached":false,"here":true}))
    );
    let (lena, lena_id) = t.user(&anna, "lena@example.com").await;
    assert_eq!(t.join(&lena, &room).await.0, StatusCode::OK);
    let (status, body, _) = t
        .req("POST", &poke, &max, json!({"principal":lena_id}))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(body["error"].as_str().unwrap().contains("owner"), "{body}");
    assert!(t.sent().is_empty());
    let (status, body, _) = t
        .req("POST", &poke, &anna, json!({"principal":max_id}))
        .await;
    assert_eq!(
        (status, &body),
        (StatusCode::OK, &json!({"reached":false,"here":true}))
    );
    assert!(t.sent().is_empty());
    // Max stepped away into another call, still connected here: the poke
    // goes to both of his connections, and whichever app shows it once.
    let max_away = format!("{max_here}~");
    let max_there = format!("{max_id}:m2");
    t.in_call(&room, &[&anna_here, &max_away]);
    t.in_call("other", &[&max_there]);
    t.forget_poke_limits().await;
    let (status, body, _) = t
        .req("POST", &poke, &anna, json!({"principal":max_id}))
        .await;
    assert_eq!(
        (status, &body),
        (StatusCode::OK, &json!({"reached":true,"here":false}))
    );
    let mut to: Vec<_> = t
        .sent()
        .into_iter()
        .map(|(room, to, _)| (room, to))
        .collect();
    let mut expected = vec![
        ("other".to_owned(), vec![max_there]),
        (room.clone(), vec![max_here.clone()]),
    ];
    to.sort();
    expected.sort();
    assert_eq!(to, expected);
    // Someone away can't poke: they aren't in the call to be joined.
    t.in_call(&room, &[&format!("{anna_here}~"), &max_here]);
    t.forget_poke_limits().await;
    assert_eq!(
        t.req("POST", &poke, &anna, json!({"principal":max_id}))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    // Whoever is in the call can call back someone who stepped away from
    // it, the owner or not: they're in it for all to see.
    t.in_call("other", &[&format!("{anna_id}:a2")]);
    let (status, body, _) = t
        .req("POST", &poke, &max, json!({"principal":anna_id}))
        .await;
    assert_eq!(
        (status, &body),
        (StatusCode::OK, &json!({"reached":true,"here":false}))
    );
}

#[tokio::test]
async fn the_newest_poke_counts_whichever_is_noted_last() {
    let t = Test::new().await;
    // Two pokes for Max into one room; the older one took longer to send.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    rooms::watch_call(&t.state, "family", "max", now);
    rooms::watch_call(&t.state, "family", "max", now - 500);
    assert_eq!(t.state.pokes.lock().unwrap()["family"]["max"], now);
}

#[test]
fn base64_as_livekit_reads_it() {
    for text in [
        "",
        "a",
        "ab",
        "abc",
        "abcd",
        "{\"type\":\"over\"}",
        "Привет",
    ] {
        let encoded = rooms::base64_for_tests(text.as_bytes());
        assert_eq!(unbase64(&encoded), text.as_bytes(), "{encoded}");
        assert_eq!(encoded.len() % 4, 0);
    }
    assert_eq!(rooms::base64_for_tests(b"ab"), "YWI=");
    assert_eq!(rooms::base64_for_tests(b"a"), "YQ==");
}

#[tokio::test]
async fn room_icon_is_shared_persistent_and_only_editable_by_its_owner() {
    use base64::Engine as _;
    let t = Test::new().await;
    let owner = t.admin().await;
    let room = t.room(&owner, "public").await;
    let (guest, _) = t.guest("Guest").await;
    // Incompressible pixels exercise the icon route's larger body limit.
    let image = image::RgbaImage::from_fn(128, 128, |x, y| {
        let n = (x + y * 128).wrapping_mul(2654435761);
        image::Rgba([n as u8, (n >> 8) as u8, (n >> 16) as u8, 255])
    });
    let mut bytes = std::io::Cursor::new(Vec::new());
    image.write_to(&mut bytes, image::ImageFormat::Png).unwrap();
    let icon = format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(bytes.into_inner())
    );
    assert!(icon.len() > 8192);
    let path = format!("/api/rooms/{room}");
    assert_eq!(
        t.req("PATCH", &path, &guest, json!({"name":"Stolen","icon":icon}))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        t.req("PATCH", &path, &owner, json!({"name":"Lounge","icon":icon}))
            .await
            .0,
        StatusCode::OK
    );
    // A fresh state opens the same DB, as on restart; both detail and list carry it.
    let state = AppState::new((*t.state.config).clone()).await.unwrap();
    let stored: String = sqlx::query_scalar("SELECT icon FROM rooms WHERE id=?")
        .bind(&room)
        .fetch_one(&state.db)
        .await
        .unwrap();
    assert_eq!(stored, icon);
    assert_eq!(
        t.req("GET", &path, &guest, json!({})).await.1["room"]["icon"],
        icon
    );
    assert_eq!(
        t.req("GET", "/api/rooms", &owner, json!({})).await.1[0]["icon"],
        icon
    );
    assert_eq!(
        t.req("POST", "/api/entry", "", json!({"room":room}))
            .await
            .1["room"]["icon"],
        icon
    );
    let renamed = t
        .req("PATCH", &path, &owner, json!({"name":"From an older app"}))
        .await;
    assert_eq!(renamed.0, StatusCode::OK);
    // New clients replace their stale local snapshot with the persisted room.
    assert_eq!(renamed.1["icon"], icon);
    assert_eq!(renamed.1["name"], "From an older app");
    assert_eq!(
        t.req("GET", &path, &owner, json!({})).await.1["room"]["icon"],
        icon
    );
    for invalid in [
        "data:image/png;base64,bm90LWFuLWltYWdl".to_owned(),
        "data:image/svg+xml,<svg/>".to_owned(),
        "x".repeat(90_001),
    ] {
        assert_eq!(
            t.req(
                "PATCH",
                &path,
                &owner,
                json!({"name":"Must not change","icon":invalid})
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
    }
    let kept = t.req("GET", &path, &owner, json!({})).await.1;
    assert_eq!(kept["room"]["name"], "From an older app");
    assert_eq!(kept["room"]["icon"], icon);
    assert_eq!(
        t.req(
            "PATCH",
            &path,
            &owner,
            json!({"name":"No image","icon":null})
        )
        .await
        .0,
        StatusCode::OK
    );
    assert!(t.req("GET", &path, &owner, json!({})).await.1["room"]["icon"].is_null());
}
#[tokio::test]
async fn email_invitations_are_sent_and_rooms_count_their_people() {
    let t = Test::new().await;
    let admin = t.admin().await;
    let room = t.room(&admin, "private").await;
    // The owner gets the shareable link. The recipient's email also carries
    // a one-time sign-in proof.
    let (status, v, _) = t
        .req(
            "POST",
            &format!("/api/rooms/{room}/invites"),
            &admin,
            json!({"kind":"member","email":"Friend@Example.com","send":true}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["emailed"], true);
    let url = v["url"].as_str().unwrap();
    let outbox = |email: &str| {
        t.dir
            .path()
            .join("mail")
            .join(format!("{}.invite.txt", auth::hash(email)))
    };
    let mail = std::fs::read_to_string(outbox("friend@example.com")).unwrap();
    assert!(mail.contains("invited you to Project"), "{mail}");
    let email_url = mail.lines().last().unwrap();
    let email_proof = email_url
        .strip_prefix(url)
        .and_then(|suffix| suffix.strip_prefix("&emailProof="))
        .unwrap();
    assert_eq!(email_proof.len(), 64);
    let token = url.split('=').nth(1).unwrap();
    assert_ne!(email_proof, token);
    assert_eq!(v["hash"], auth::hash(token));
    let entry = async |body: Value| t.req("POST", "/api/entry", "", body).await.1;
    let shared = entry(json!({"invite":token})).await;
    assert_eq!(shared["state"], "signin");
    assert_eq!(shared["inviteEmail"], "friend@example.com");
    assert!(shared.get("emailJoin").is_none());
    let emailed = entry(json!({"invite":token,"email_proof":email_proof})).await;
    assert_eq!(emailed["state"], "invite");
    assert_eq!(
        emailed["emailJoin"],
        json!({"email":"friend@example.com","name":""})
    );
    let email_entry = async |session: &str| {
        t.req(
            "POST",
            "/api/entry",
            session,
            json!({"invite":token,"email_proof":email_proof}),
        )
        .await
        .1
    };
    let owner_entry = email_entry(&admin).await;
    assert_eq!(owner_entry["state"], "ready");
    assert!(owner_entry.get("emailJoin").is_none());
    // Older apps don't ask for the email: they show the link themselves.
    let (_, v, _) = t
        .req(
            "POST",
            &format!("/api/rooms/{room}/invites"),
            &admin,
            json!({"kind":"member","email":"old@example.com"}),
        )
        .await;
    assert_eq!(v["emailed"], false);
    assert!(!outbox("old@example.com").exists());
    // A link for anyone is only handed back.
    let (_, v, _) = t
        .req(
            "POST",
            &format!("/api/rooms/{room}/invites"),
            &admin,
            json!({"kind":"guest","send":true}),
        )
        .await;
    assert_eq!(v["emailed"], false);
    let (_, list, _) = t.req("GET", "/api/rooms", &admin, json!({})).await;
    let listed = &list.as_array().unwrap()[0];
    assert_eq!(listed["id"], room);
    assert_eq!(listed["people"], 1);
    assert_eq!(listed["invited"], 3);
    assert!(listed.get("live").is_none(), "{listed}");
    let (_, live, _) = t.req("GET", "/api/rooms/live", &admin, json!({})).await;
    assert_eq!(live[&room], json!({"count":0,"names":[]}));
    // Someone takes the link for anyone, and there's a call.
    let (g, _) = t.user(&admin, "max@example.com").await;
    let other_entry = email_entry(&g).await;
    assert_eq!(other_entry["state"], "signin");
    assert!(other_entry.get("emailJoin").is_none());
    let guest_token = v["url"].as_str().unwrap().split('=').nth(1).unwrap();
    assert_eq!(
        t.req(
            "POST",
            "/api/invites/redeem",
            &g,
            json!({"token":guest_token})
        )
        .await
        .0,
        StatusCode::OK
    );
    let member_entry = email_entry(&g).await;
    assert_eq!(member_entry["state"], "ready");
    assert!(member_entry.get("emailJoin").is_none());
    t.calls.lock().unwrap().insert(
        room.clone(),
        vec![
            json!({"identity":"x:1","name":"Anna"}),
            json!({"identity":"y:1"}),
            // Anna on her phone too, and someone who stepped away.
            json!({"identity":"x:2","name":"Anna"}),
            json!({"identity":"z:1","name":"Lee","attributes":{(cubie_protocol::AWAY):"other"}}),
        ],
    );
    let (_, list, _) = t.req("GET", "/api/rooms", &admin, json!({})).await;
    let listed = &list.as_array().unwrap()[0];
    assert_eq!(listed["people"], 2);
    assert_eq!(listed["invited"], 2);
    let (_, live, _) = t.req("GET", "/api/rooms/live", &admin, json!({})).await;
    assert_eq!(
        live[&room],
        json!({"count":2,"names":["Anna","Guest"],"since":1700000000})
    );
    // A member sees how many people and who's in the call, not the owner's
    // invitations.
    let (_, list, _) = t.req("GET", "/api/rooms", &g, json!({})).await;
    let listed = &list.as_array().unwrap()[0];
    assert_eq!(listed["people"], 2);
    assert_eq!(listed["invited"], 0);
    let (_, live, _) = t.req("GET", "/api/rooms/live", &g, json!({})).await;
    assert_eq!(live[&room]["names"], json!(["Anna", "Guest"]));
    // In a public room everyone who ever joined stays: they see how many
    // are in its call, and only its owner sees who.
    let public = t.room(&admin, "public").await;
    assert_eq!(t.join(&g, &public).await.0, StatusCode::OK);
    t.calls.lock().unwrap().insert(
        public.clone(),
        vec![json!({"identity":"x:1","name":"Anna"})],
    );
    let (_, live, _) = t.req("GET", "/api/rooms/live", &g, json!({})).await;
    assert_eq!(live[&public], json!({"count":1}));
    // Anyone with its link can join: no count of who may.
    let (_, list, _) = t.req("GET", "/api/rooms", &g, json!({})).await;
    let listed = list
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == public)
        .unwrap();
    assert_eq!(listed["people"], Value::Null);
    let (_, live, _) = t.req("GET", "/api/rooms/live", &admin, json!({})).await;
    assert_eq!(live[&public]["names"], json!(["Anna"]));

    let accept = async |proof: &str, session: &str| {
        t.req(
            "POST",
            "/api/auth/invite",
            session,
            json!({"invite":token,"email_proof":proof,"name":"Friend"}),
        )
        .await
    };
    let (status, _, cookie) = accept(email_proof, &admin).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(cookie.is_none());
    let (status, _, cookie) = accept(token, "").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(cookie.is_none());
    // Previews leave the proof available, and two Join clicks can only
    // create one session and one membership.
    let (a, b) = tokio::join!(accept(email_proof, ""), accept(email_proof, ""));
    let (ok, rejected) = if a.0 == StatusCode::OK {
        (a, b)
    } else {
        (b, a)
    };
    assert_eq!(ok.0, StatusCode::OK, "{}", ok.1);
    assert_eq!(rejected.0, StatusCode::BAD_REQUEST);
    assert!(rejected.2.is_none());
    assert_eq!(ok.1["principal"]["email"], "friend@example.com");
    assert_eq!(ok.1["principal"]["name"], "Friend");
    assert_eq!(ok.1["room"]["id"], room);
    let session = ok.2.unwrap();
    assert_eq!(t.join(&session, &room).await.0, StatusCode::OK);
    assert_eq!(
        entry(json!({"invite":token,"email_proof":email_proof})).await,
        json!({"state":"used"})
    );
}

#[tokio::test]
async fn room_detail_lists_participants_and_call_presence_for_allowed_accounts() {
    let t = Test::new().await;
    let anna = t.admin().await;
    let anna_id = t.req("GET", "/api/auth/me", &anna, json!({})).await.1["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let (max, max_id) = t.user(&anna, "max@example.com").await;
    let (lena, lena_id) = t.user(&anna, "lena@example.com").await;
    let (guest, _guest_id) = t.guest("Visitor").await;

    // Private room with Max active, Lena revoked, and one pending email invite.
    let room = t.room(&anna, "private").await;
    for user in [&max, &lena] {
        let token = t
            .req(
                "POST",
                &format!("/api/rooms/{room}/invites"),
                &anna,
                json!({"kind":"guest"}),
            )
            .await
            .1["url"]
            .as_str()
            .unwrap()
            .split('=')
            .nth(1)
            .unwrap()
            .to_owned();
        assert_eq!(
            t.req("POST", "/api/invites/redeem", user, json!({"token":token}))
                .await
                .0,
            StatusCode::OK
        );
    }
    assert_eq!(
        t.req(
            "DELETE",
            &format!("/api/rooms/{room}/members/{lena_id}"),
            &anna,
            json!({}),
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        t.req(
            "POST",
            &format!("/api/rooms/{room}/invites"),
            &anna,
            json!({"kind":"member","email":"bob@example.com"}),
        )
        .await
        .0,
        StatusCode::OK
    );

    // Anna is actively in the call (plus away on another device); Max is only away.
    t.in_call(
        &room,
        &[
            &format!("{anna_id}:a1"),
            &format!("{anna_id}:a2~"),
            &format!("{max_id}:m1~"),
        ],
    );

    let expected_participants = json!([
        {"id": anna_id, "name": "admin", "kind": "user", "owner": true},
        {"id": max_id, "name": "max", "kind": "user", "owner": false},
    ]);

    // Owner sees participants (active only, owner first), invites, and live call presence.
    let (status, detail, _) = t
        .req("GET", &format!("/api/rooms/{room}"), &anna, json!({}))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(detail["participants"], expected_participants);
    assert_eq!(detail["in_call"], json!([anna_id]));
    assert_eq!(detail["away"], json!([max_id]));
    assert_eq!(detail["invites"].as_array().unwrap().len(), 1);
    assert_eq!(detail["invites"][0]["email"], "bob@example.com");

    // Non-owner member sees participants and live presence even when not in the call,
    // without owner-only management fields (members/invites).
    t.in_call(&room, &[]);
    let (status, detail, _) = t
        .req("GET", &format!("/api/rooms/{room}"), &max, json!({}))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(detail["participants"], expected_participants);
    assert_eq!(detail["in_call"], json!([]));
    assert_eq!(detail["away"], json!([]));
    assert!(detail.get("members").is_none());
    assert!(detail.get("invites").is_none());

    // Revoked member gets no room details or roster.
    let (status, revoked_detail, _) = t
        .req("GET", &format!("/api/rooms/{room}"), &lena, json!({}))
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{revoked_detail}");

    // Public room: owner sees accounts only (case-insensitively sorted) and call presence;
    // non-owner sees neither.
    let (zara, _zara_id) = t.user(&anna, "zara@example.com").await;
    assert_eq!(
        t.req("PATCH", "/api/auth/me", &zara, json!({"name":"Zara"}))
            .await
            .0,
        StatusCode::OK
    );
    let public = t.room(&anna, "public").await;
    assert_eq!(t.join(&zara, &public).await.0, StatusCode::OK);
    assert_eq!(t.join(&max, &public).await.0, StatusCode::OK);
    assert_eq!(t.join(&guest, &public).await.0, StatusCode::OK);
    t.in_call(&public, &[&format!("{max_id}:m1")]);

    let (_, owner_pub, _) = t
        .req("GET", &format!("/api/rooms/{public}"), &anna, json!({}))
        .await;
    let names: Vec<&str> = owner_pub["participants"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["admin", "max", "Zara"]);
    assert_eq!(owner_pub["in_call"], json!([max_id]));
    assert_eq!(owner_pub["away"], json!([]));

    let (_, member_pub, _) = t
        .req("GET", &format!("/api/rooms/{public}"), &max, json!({}))
        .await;
    assert!(member_pub.get("participants").is_none(), "{member_pub}");
    assert!(member_pub.get("in_call").is_none(), "{member_pub}");
    assert!(member_pub.get("away").is_none(), "{member_pub}");

    // Guests never receive the room roster.
    let (_, guest_pub, _) = t
        .req("GET", &format!("/api/rooms/{public}"), &guest, json!({}))
        .await;
    assert!(guest_pub.get("participants").is_none(), "{guest_pub}");

    // Direct room: owner sees the guest in participants; the guest gets no roster.
    let direct = t.room(&anna, "direct").await;
    assert_eq!(t.join(&guest, &direct).await.0, StatusCode::OK);
    let (_, owner_direct, _) = t
        .req("GET", &format!("/api/rooms/{direct}"), &anna, json!({}))
        .await;
    let direct_names: Vec<&str> = owner_direct["participants"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    assert_eq!(direct_names, vec!["admin", "Visitor"]);
    let (_, guest_direct, _) = t
        .req("GET", &format!("/api/rooms/{direct}"), &guest, json!({}))
        .await;
    assert!(guest_direct.get("participants").is_none(), "{guest_direct}");

    // LiveKit failure omits `in_call` and `away` rather than claiming an empty call.
    sqlx::query("INSERT INTO rooms(id,name,kind,owner) VALUES ('broken','Broken','private',?)")
        .bind(&anna_id)
        .execute(&t.state.db)
        .await
        .unwrap();
    let (status, broken_detail, _) = t.req("GET", "/api/rooms/broken", &anna, json!({})).await;
    assert_eq!(status, StatusCode::OK);
    assert!(broken_detail["participants"].is_array());
    assert!(broken_detail.get("in_call").is_none(), "{broken_detail}");
    assert!(broken_detail.get("away").is_none(), "{broken_detail}");
}
