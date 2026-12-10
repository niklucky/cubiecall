use crate::{
    AppError, AppState, Result,
    auth::{self, Principal, hash, now, random},
};
use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
};
use cubie_protocol::{AWAY, POKE_LIFETIME_MS, POKE_TOPIC, PokeMessage};
use livekit_api::access_token::{AccessToken, TokenVerifier, VideoGrants};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{FromRow, SqliteConnection};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::Duration,
};

#[derive(Serialize, FromRow)]
pub struct Room {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub owner: String,
    pub guest: Option<String>,
    pub closed: bool,
    pub expires: Option<i64>,
    pub icon: Option<String>,
}
// Cleanup commits the terminal closed state after confirming inactivity.
// The inactivity deadline alone is not a separate admission boundary.
pub(super) async fn room(db: &mut SqliteConnection, id: &str) -> Result<Room> {
    sqlx::query_as("SELECT * FROM rooms WHERE id=? AND closed=0")
        .bind(id)
        .fetch_optional(db)
        .await?
        .ok_or_else(AppError::missing)
}
async fn membership(
    db: &mut SqliteConnection,
    room: &str,
    principal: &str,
) -> Result<Option<bool>> {
    Ok(
        sqlx::query_scalar("SELECT revoked FROM memberships WHERE room=? AND principal=?")
            .bind(room)
            .bind(principal)
            .fetch_optional(db)
            .await?,
    )
}
fn permits(r: &Room, principal: &str, revoked: Option<bool>) -> bool {
    if r.owner == principal {
        return true;
    }
    if revoked == Some(true) {
        return false;
    }
    match r.kind.as_str() {
        "public" => true,
        "direct" => r.guest.as_deref() == Some(principal),
        _ => revoked == Some(false),
    }
}
async fn allowed(db: &mut SqliteConnection, r: &Room, principal: &str) -> Result<bool> {
    Ok(permits(
        r,
        principal,
        membership(db, &r.id, principal).await?,
    ))
}
async fn owned(s: &AppState, h: &HeaderMap, id: &str) -> Result<Room> {
    Ok(owned_by(s, h, id).await?.1)
}
/// The room, if the account asking owns it, and that account.
async fn owned_by(s: &AppState, h: &HeaderMap, id: &str) -> Result<(Principal, Room)> {
    let p = auth::user(s, h).await?;
    let r = room(&mut *s.db.acquire().await?, id).await?;
    if p.id != r.owner {
        return Err(AppError::forbidden("Only the room owner can manage access"));
    }
    Ok((p, r))
}
/// A room in someone's list: the room and how many people it has. Who's
/// in its call is asked apart ([`live`]), so the list never waits on the
/// call service.
#[derive(Serialize, FromRow)]
pub struct Listed {
    #[sqlx(flatten)]
    #[serde(flatten)]
    room: Room,
    /// Everyone who can join it now: its owner and each member who accepted
    /// an invitation, still let in. None for a public room, which anyone
    /// with its link can join.
    people: Option<i64>,
    /// Invitations nobody has used yet; the owner's alone to see.
    invited: i64,
}
/// The rooms in `principal`'s list, as SQL after `FROM rooms r`.
const LISTED: &str = "r.closed=0 AND r.expires IS NULL AND (r.owner=?1 OR EXISTS(SELECT 1 FROM memberships m WHERE m.room=r.id AND m.principal=?1 AND m.revoked=0))";
pub async fn list(State(s): State<AppState>, h: HeaderMap) -> Result<Json<Vec<Listed>>> {
    let p = auth::current(&s, &h).await?;
    Ok(Json(sqlx::query_as(&format!("SELECT r.*, CASE WHEN r.kind='public' THEN NULL ELSE 1+(SELECT COUNT(*) FROM memberships m WHERE m.room=r.id AND m.revoked=0 AND m.principal<>r.owner) END AS people, CASE WHEN r.owner=?1 THEN (SELECT COUNT(*) FROM room_invites i WHERE i.room=r.id AND i.used_by IS NULL AND i.expires>?2) ELSE 0 END AS invited FROM rooms r WHERE {LISTED} ORDER BY r.rowid DESC"))
        .bind(&p.id)
        .bind(now())
        .fetch_all(&s.db)
        .await?))
}
/// Who is in a room's call now.
#[derive(Serialize)]
pub struct Presence {
    count: usize,
    /// Their names, for whoever may see who's in the room: its owner, and
    /// anyone let into a room that isn't public. In a public room everyone
    /// who ever joined stays in it, so they see how many, not who.
    #[serde(skip_serializing_if = "Option::is_none")]
    names: Option<Vec<String>>,
    /// When the call began, unix seconds; with the names, or not at all.
    #[serde(skip_serializing_if = "Option::is_none")]
    since: Option<i64>,
}
/// How long the call service has to list its rooms, and then each room's
/// people.
const LIVE_BUDGET: Duration = Duration::from_secs(2);
const LIVE_ROOM_BUDGET: Duration = Duration::from_millis(1500);
/// Room lookups in flight at once, for everyone together, and how often one
/// account may ask (Home asks every 20 seconds, and as it comes to the front).
static LIVE_LOOKUPS: std::sync::LazyLock<tokio::sync::Semaphore> =
    std::sync::LazyLock::new(|| tokio::sync::Semaphore::new(16));
const LIVE_ASKS_A_MINUTE: i64 = 12;
/// The calls in the rooms of someone's list, by room. A room whose call
/// couldn't be looked into isn't there: the client keeps what it knew.
pub async fn live(
    State(s): State<AppState>,
    h: HeaderMap,
) -> Result<Json<HashMap<String, Presence>>> {
    let p = auth::current(&s, &h).await?;
    auth::rate(&s, &format!("presence:{}", p.id), LIVE_ASKS_A_MINUTE, 60).await?;
    let rooms: Vec<(String, String, String)> = sqlx::query_as(&format!(
        "SELECT r.id,r.kind,r.owner FROM rooms r WHERE {LISTED}"
    ))
    .bind(&p.id)
    .fetch_all(&s.db)
    .await?;
    let mut out = HashMap::new();
    if rooms.is_empty() {
        return Ok(Json(out));
    }
    let ids: Vec<&str> = rooms.iter().map(|(id, ..)| id.as_str()).collect();
    let grants = VideoGrants {
        room_list: true,
        ..Default::default()
    };
    let listed = tokio::time::timeout(
        LIVE_BUDGET,
        room_service(&s, "ListRooms", grants, json!({"names":ids})),
    )
    .await
    .map_err(|_| {
        AppError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "Call service is slow. Try again.",
        )
    })??;
    let listed: HashMap<&str, &Value> = listed
        .as_ref()
        .and_then(|listed| listed["rooms"].as_array())
        .into_iter()
        .flatten()
        .filter_map(|room| Some((room["name"].as_str()?, room)))
        .collect();
    // Protobuf's JSON leaves out zeros and writes 64-bit numbers as strings.
    let number = |v: &Value| v.as_i64().or_else(|| v.as_str()?.parse().ok());
    let mut lookups = tokio::task::JoinSet::new();
    for (id, kind, owner) in rooms {
        let names = owner == p.id || kind != "public";
        let call = listed
            .get(id.as_str())
            .filter(|room| number(&room["num_participants"]).unwrap_or(0) > 0);
        let Some(call) = call else {
            out.insert(
                id,
                Presence {
                    count: 0,
                    names: names.then(Vec::new),
                    since: None,
                },
            );
            continue;
        };
        let since = number(&call["creation_time"]).filter(|t| *t > 0);
        let s = s.clone();
        lookups.spawn(async move {
            let grants = VideoGrants {
                room_admin: true,
                room: id.clone(),
                ..Default::default()
            };
            // Waiting for a turn counts against the room's time.
            let asked = async {
                let _turn = LIVE_LOOKUPS.acquire().await;
                room_service(&s, "ListParticipants", grants, json!({"room":id})).await
            };
            let here = tokio::time::timeout(LIVE_ROOM_BUDGET, asked).await;
            (id, names, since, here)
        });
    }
    while let Some(done) = lookups.join_next().await {
        let Ok((id, names, since, here)) = done else {
            continue;
        };
        let here = match here {
            Ok(Ok(here)) => here,
            Ok(Err(e)) => {
                tracing::warn!(room = %id, "who's in the call: {}", e.message);
                continue;
            }
            Err(_) => {
                tracing::warn!(room = %id, "who's in the call: the call service is slow");
                continue;
            }
        };
        // Each person once, however many devices they're on, and not
        // whoever stepped away into another call.
        let mut seen = HashSet::new();
        let people: Vec<String> = here
            .as_ref()
            .and_then(|here| here["participants"].as_array())
            .into_iter()
            .flatten()
            .filter(|p| p["attributes"][AWAY].as_str().is_none_or(str::is_empty))
            .filter(|p| seen.insert(media_principal(p["identity"].as_str().unwrap_or_default())))
            .map(|p| {
                p["name"]
                    .as_str()
                    .filter(|n| !n.is_empty())
                    .unwrap_or("Guest")
                    .to_owned()
            })
            .collect();
        out.insert(
            id,
            Presence {
                count: people.len(),
                since: since.filter(|_| names && !people.is_empty()),
                names: names.then_some(people),
            },
        );
    }
    Ok(Json(out))
}
#[derive(Deserialize)]
pub struct Create {
    pub name: String,
    pub kind: String,
}
pub async fn create(
    State(s): State<AppState>,
    h: HeaderMap,
    Json(req): Json<Create>,
) -> Result<Json<Room>> {
    let p = auth::user(&s, &h).await?;
    auth::rate(&s, &format!("rooms:{}", p.id), 30, 60).await?;
    let name = auth::clean_name(&req.name);
    if name.is_empty() || !matches!(req.kind.as_str(), "direct" | "public" | "private") {
        return Err(AppError::bad("Choose a room name and type"));
    }
    let id = random();
    sqlx::query("INSERT INTO rooms(id,name,kind,owner,expires) VALUES (?,?,?,?,?)")
        .bind(&id)
        .bind(name)
        .bind(&req.kind)
        .bind(p.id)
        .bind((req.kind == "direct").then(|| now() + 86400))
        .execute(&s.db)
        .await?;
    Ok(Json(room(&mut *s.db.acquire().await?, &id).await?))
}
pub async fn keep(
    State(s): State<AppState>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Room>> {
    owned(&s, &h, &id).await?;
    sqlx::query("UPDATE rooms SET expires=NULL WHERE id=? AND closed=0")
        .bind(&id)
        .execute(&s.db)
        .await?;
    Ok(Json(room(&mut *s.db.acquire().await?, &id).await?))
}

pub async fn detail(
    State(s): State<AppState>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>> {
    let p = auth::current(&s, &h).await?;
    let mut db = s.db.acquire().await?;
    let r = room(&mut db, &id).await?;
    // Unclaimed direct calls can be previewed, but only join reserves the slot.
    let has_access = allowed(&mut db, &r, &p.id).await?;
    if !has_access && !(r.kind == "direct" && r.guest.is_none()) {
        return Err(AppError::missing());
    }
    let mut result = json!({"room":r});
    if r.owner == p.id {
        #[derive(Serialize, FromRow)]
        struct Member {
            id: String,
            name: String,
            kind: String,
            revoked: bool,
        }
        let members: Vec<Member> = sqlx::query_as(&format!("SELECT p.id,{} AS name,p.kind,m.revoked FROM memberships m JOIN principals p ON p.id=m.principal WHERE m.room=?", auth::SHOWN_NAME)).bind(&id).fetch_all(&mut *db).await?;
        #[derive(Serialize, FromRow)]
        struct Invite {
            hash: String,
            kind: String,
            email: Option<String>,
            expires: i64,
        }
        let invites: Vec<Invite> = sqlx::query_as("SELECT hash,kind,email,expires FROM room_invites WHERE room=? AND used_by IS NULL AND expires>?").bind(&id).bind(now()).fetch_all(&mut *db).await?;
        result["members"] = json!(members);
        result["invites"] = json!(invites);
    }
    // Active room participants (owner + non-revoked members) for everyone who
    // may see the room's roster: members of non-public rooms, and the owner of
    // any room (`pokes`). Non-owners of a public room don't see who joined before.
    // Public rooms list accounts only (one-off guests can't be poked and can grow
    // without bound), and the roster is capped for footprint.
    const ROSTER_LIMIT: i64 = 200;
    let sees_roster = has_access && p.kind == "user" && pokes(&r, &p.id);
    if sees_roster {
        #[derive(Serialize, FromRow)]
        struct Participant {
            id: String,
            name: String,
            kind: String,
            owner: bool,
        }
        let kind_filter = if r.kind == "public" {
            "p.kind='user' AND "
        } else {
            ""
        };
        let participants: Vec<Participant> = sqlx::query_as(&format!(
            "SELECT p.id,{} AS name,p.kind,CASE WHEN p.id=?1 THEN 1 ELSE 0 END AS owner FROM principals p WHERE {kind_filter}(p.id=?1 OR EXISTS(SELECT 1 FROM memberships m WHERE m.room=?2 AND m.principal=p.id AND m.revoked=0)) ORDER BY CASE WHEN p.id=?1 THEN 0 ELSE 1 END,name COLLATE NOCASE,p.id LIMIT ?3",
            auth::SHOWN_NAME
        ))
        .bind(&r.owner)
        .bind(&id)
        .bind(ROSTER_LIMIT)
        .fetch_all(&mut *db)
        .await?;
        result["participants"] = json!(participants);
    }
    // Who else could be in the call, for an account to poke. Only for
    // someone who is in it, and in a public room only for its owner
    // (`pokes`): the others get an empty list, which says "nobody to poke"
    // and not "ask again". If the call service can't be reached, omit
    // `in_call`/`away` rather than falsely claiming the call is empty.
    if has_access && p.kind == "user" {
        drop(db);
        match connections(&s, &r.id).await {
            Ok(here) => {
                if sees_roster {
                    let mut present: Vec<String> = here
                        .iter()
                        .filter(|(_, away)| !*away)
                        .map(|(identity, _)| media_principal(identity).to_owned())
                        .collect();
                    present.sort();
                    present.dedup();
                    let mut away_ids: Vec<String> = here
                        .iter()
                        .filter(|(_, away)| *away)
                        .map(|(identity, _)| media_principal(identity).to_owned())
                        .filter(|id| present.binary_search(id).is_err())
                        .collect();
                    away_ids.sort();
                    away_ids.dedup();
                    result["in_call"] = json!(present);
                    result["away"] = json!(away_ids);
                }
                if here
                    .iter()
                    .any(|(identity, _)| media_principal(identity) == p.id)
                {
                    let mut db = s.db.acquire().await?;
                    result["people"] = if pokes(&r, &p.id) {
                        json!(people(&mut db, &r, &p.id).await?)
                    } else {
                        json!([])
                    };
                }
            }
            Err(e) => {
                tracing::warn!(room = %r.id, "room detail presence: {}", e.message);
            }
        }
    }
    Ok(Json(result))
}
/// Omitted icons preserve the existing one (including older clients' renames).
#[derive(Deserialize)]
pub struct Settings {
    name: String,
    #[serde(default, deserialize_with = "icon_change")]
    icon: Option<Option<String>>,
}
fn icon_change<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Option<Option<String>>, D::Error> {
    Option::<String>::deserialize(d).map(Some)
}
fn validate_icon(icon: &str) -> Result<()> {
    use base64::Engine as _;
    let bad = || AppError::bad("Choose a PNG, JPG or WebP and crop it again");
    if icon.len() > 90_000 {
        return Err(bad());
    }
    let data = icon
        .strip_prefix("data:image/png;base64,")
        .ok_or_else(bad)?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data)
        .map_err(|_| bad())?;
    let mut reader =
        image::ImageReader::with_format(std::io::Cursor::new(bytes), image::ImageFormat::Png);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(128);
    limits.max_image_height = Some(128);
    limits.max_alloc = Some(1024 * 1024);
    reader.limits(limits);
    let image = reader.decode().map_err(|_| bad())?;
    if image.width() != 128 || image.height() != 128 {
        return Err(bad());
    }
    Ok(())
}
pub async fn settings(
    State(s): State<AppState>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<Settings>,
) -> Result<Json<Room>> {
    owned(&s, &h, &id).await?;
    let name = auth::clean_name(&req.name);
    if name.is_empty() {
        return Err(AppError::bad("Enter a room name"));
    }
    if let Some(Some(icon)) = &req.icon {
        validate_icon(icon)?;
    }
    // Name and image change together, so a failed image never renames the room.
    sqlx::query(
        "UPDATE rooms SET name=?,icon=CASE WHEN ? THEN ? ELSE icon END WHERE id=? AND closed=0",
    )
    .bind(name)
    .bind(req.icon.is_some())
    .bind(req.icon.flatten())
    .bind(&id)
    .execute(&s.db)
    .await?;
    Ok(Json(room(&mut *s.db.acquire().await?, &id).await?))
}
#[derive(Deserialize)]
pub struct Invite {
    pub kind: String,
    pub email: Option<String>,
    /// Email it. Older apps don't ask and show the link themselves, so
    /// their invitations aren't emailed too.
    #[serde(default)]
    pub send: bool,
}
/// Invitation emails one owner may send a day, one owner may send to one
/// address, and one address may get from everyone, so nobody uses up
/// another inviter's allowance for an address.
const INVITE_MAILS_A_DAY: i64 = 50;
const INVITE_MAILS_TO_ONE_FROM_ONE_A_DAY: i64 = 3;
const INVITE_MAILS_TO_ONE_A_DAY: i64 = 10;
/// How long the owner's request waits for the email to go out before
/// leaving it to the retries.
const INVITE_MAIL_WAIT: Duration = Duration::from_secs(8);
/// An invitation for one person. Only its email carries the proof that
/// lets the recipient sign in directly. The owner gets the shareable link.
pub async fn invite(
    State(s): State<AppState>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<Invite>,
) -> Result<Json<Value>> {
    let (p, r) = owned_by(&s, &h, &id).await?;
    if r.kind != "private" || !matches!(req.kind.as_str(), "member" | "guest") {
        return Err(AppError::bad("Invitations are for private rooms"));
    }
    let email = if req.kind == "member" {
        Some(auth::email(req.email.as_deref().unwrap_or_default())?)
    } else {
        None
    };
    let token = random();
    let invite_hash = hash(&token);
    let email_proof = email.as_ref().filter(|_| req.send).map(|_| random());
    sqlx::query("INSERT INTO room_invites(hash,room,kind,email,expires,email_proof_hash) VALUES (?,?,?,?,?,?)")
        .bind(&invite_hash)
        .bind(&id)
        .bind(&req.kind)
        .bind(&email)
        .bind(now() + 7 * 86400)
        .bind(email_proof.as_deref().map(hash))
        .execute(&s.db)
        .await?;
    let url = format!("{}/#roomInvite={token}", s.config.link_origin(&h));
    let emailed = match email.zip(email_proof) {
        Some((email, proof)) => {
            let email_url = format!("{url}&emailProof={proof}");
            mail_invite(&s, &p, &r, &invite_hash, email, email_url).await
        }
        None => false,
    };
    Ok(Json(
        json!({"url":url,"hash":invite_hash,"emailed":emailed}),
    ))
}
/// Email an invitation: whether it went out. One that didn't is tried
/// again for a few minutes in the background; one over the day's limits
/// isn't, and the owner sends the link themselves.
async fn mail_invite(
    s: &AppState,
    p: &Principal,
    r: &Room,
    invite: &str,
    email: String,
    url: String,
) -> bool {
    let to = hash(&email);
    let limits = [
        (format!("invite-mail:{}", p.id), INVITE_MAILS_A_DAY),
        (
            format!("invite-mail-pair:{}:{to}", p.id),
            INVITE_MAILS_TO_ONE_FROM_ONE_A_DAY,
        ),
        (format!("invite-mail-to:{to}"), INVITE_MAILS_TO_ONE_A_DAY),
    ];
    if auth::rate_all(s, &limits, 86400).await.is_err() {
        return false;
    }
    let inviter = auth::shown_name(&p.name, p.email.as_deref());
    let room = r.name.clone();
    let invite = invite.to_owned();
    let first = tokio::time::timeout(
        INVITE_MAIL_WAIT,
        auth::send_room_invite(s, &invite, &email, &inviter, &room, &url),
    )
    .await;
    match first {
        Ok(Ok(())) => return true,
        Ok(Err(e)) if refused(&e) => {
            tracing::warn!("room invitation email refused: {e:#}");
            return false;
        }
        Ok(Err(e)) => tracing::warn!("room invitation email: {e:#}"),
        Err(_) => tracing::warn!("room invitation email: timed out"),
    }
    let s = s.clone();
    tokio::spawn(async move {
        for attempt in 0..3u32 {
            tokio::time::sleep(Duration::from_secs(30 << attempt)).await;
            // Revoked, used, expired or its room closed meanwhile: no email.
            let open: std::result::Result<Option<i64>, _> = sqlx::query_scalar(
                "SELECT 1 FROM room_invites i JOIN rooms r ON r.id=i.room WHERE i.hash=? AND i.used_by IS NULL AND i.expires>? AND r.closed=0",
            )
            .bind(&invite)
            .bind(now())
            .fetch_optional(&s.db)
            .await;
            if !matches!(open, Ok(Some(_))) {
                return;
            }
            match auth::send_room_invite(&s, &invite, &email, &inviter, &room, &url).await {
                Ok(()) => return,
                Err(e) if refused(&e) => {
                    tracing::warn!("room invitation email refused: {e:#}");
                    return;
                }
                Err(e) => tracing::warn!(attempt, "room invitation email: {e:#}"),
            }
        }
        tracing::error!("room invitation email: retries exhausted");
    });
    false
}
/// The mail service turned the email down for good (a bad address, say):
/// trying again won't send it. Too many requests is worth waiting out.
fn refused(e: &anyhow::Error) -> bool {
    e.downcast_ref::<reqwest::Error>()
        .and_then(reqwest::Error::status)
        .is_some_and(|s| s.is_client_error() && s != StatusCode::TOO_MANY_REQUESTS)
}
pub async fn revoke_invite(
    State(s): State<AppState>,
    h: HeaderMap,
    Path((id, invite)): Path<(String, String)>,
) -> Result<Json<Value>> {
    owned(&s, &h, &id).await?;
    sqlx::query("DELETE FROM room_invites WHERE room=? AND hash=? AND used_by IS NULL")
        .bind(id)
        .bind(invite)
        .execute(&s.db)
        .await?;
    Ok(Json(json!({"ok":true})))
}
/// Claim into durable room access in the caller's write transaction.
pub(super) async fn claim_invite(
    db: &mut SqliteConnection,
    invite: Option<&str>,
    p: &Principal,
) -> Result<Option<String>> {
    let room: Option<String> = sqlx::query_scalar(
        "UPDATE room_invites SET used_by=?1, email_proof_hash=NULL
         WHERE hash=?2 AND used_by IS NULL AND expires>?3 AND (email IS NULL OR email=?4)
         AND EXISTS(SELECT 1 FROM rooms r WHERE r.id=room_invites.room AND r.closed=0)
         RETURNING room",
    )
    .bind(&p.id)
    .bind(invite)
    .bind(now())
    .bind(&p.email)
    .fetch_optional(&mut *db)
    .await?;
    if let Some(room) = &room {
        // The owner can redeem a personal link to sign in and already has access.
        sqlx::query(
            "INSERT INTO memberships(room,principal,revoked)
             SELECT id,?2,0 FROM rooms WHERE id=?1 AND owner<>?2
             ON CONFLICT(room,principal) DO UPDATE SET revoked=0",
        )
        .bind(room)
        .bind(&p.id)
        .execute(db)
        .await?;
    }
    Ok(room)
}
pub async fn redeem(
    State(s): State<AppState>,
    h: HeaderMap,
    Json(req): Json<auth::Token>,
) -> Result<Json<Room>> {
    let p = auth::current(&s, &h).await?;
    let mut tx = s.db.begin_with("BEGIN IMMEDIATE").await?;
    let invite = hash(&req.token);
    let (id, kind, email, used): (String, String, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT room,kind,email,used_by FROM room_invites WHERE hash=? AND (used_by IS NOT NULL OR expires>?)",
    )
    .bind(&invite)
    .bind(now())
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| AppError::bad("Invitation invalid or expired"))?;
    let r = room(&mut tx, &id).await?;
    // Owners and existing members already have access. Inspecting their own
    // link must not consume the guest's claim or add an owner membership.
    if allowed(&mut tx, &r, &p.id).await? {
        return Ok(Json(r));
    }
    if used.is_some() {
        return Err(AppError::forbidden("This invitation has already been used"));
    }
    // A private room is for accounts. Someone new makes theirs with the
    // invitation (`auth::verify_link`); a name alone doesn't get in.
    if p.kind != "user" {
        return Err(AppError::forbidden("Sign in to accept this invitation"));
    }
    if kind == "member" && p.email != email {
        return Err(AppError::forbidden(
            "Sign in with the invited email to accept membership",
        ));
    }
    if claim_invite(&mut tx, Some(&invite), &p).await?.is_none() {
        return Err(AppError::forbidden(
            "This invitation has already been used or expired",
        ));
    }
    tx.commit().await?;
    Ok(Json(r))
}
/// Read-only preflight. Opening an invitation must never consume it or claim
/// the direct-call slot. Private metadata is disclosed only with access or an
/// unused, valid invitation; denial responses contain no room details.
#[derive(Deserialize)]
pub struct Entry {
    pub room: Option<String>,
    pub invite: Option<String>,
    pub email_proof: Option<String>,
}
pub async fn entry(
    State(s): State<AppState>,
    h: HeaderMap,
    Json(req): Json<Entry>,
) -> Result<Json<Value>> {
    let p = match auth::current(&s, &h).await {
        Ok(p) => Some(p),
        Err(e) if e.status == StatusCode::UNAUTHORIZED => None,
        Err(e) => return Err(e),
    };
    let mut db = s.db.acquire().await?;
    #[derive(FromRow)]
    struct InvitationPreview {
        room: String,
        kind: String,
        email: Option<String>,
        used_by: Option<String>,
        expires: i64,
        email_proof_hash: Option<String>,
    }
    let mut invitation = None;
    let id = match (req.room, req.invite) {
        (Some(id), None) => id,
        (None, Some(token)) => {
            let value: Option<InvitationPreview> = sqlx::query_as(
                "SELECT room,kind,email,used_by,expires,email_proof_hash FROM room_invites WHERE hash=?",
            )
            .bind(hash(&token))
            .fetch_optional(&mut *db)
            .await?;
            let Some(InvitationPreview {
                room: id,
                kind,
                email,
                used_by: used,
                expires,
                email_proof_hash,
            }) = value
            else {
                return Ok(Json(json!({"state":"expired"})));
            };
            if used.is_none() && expires <= now() {
                return Ok(Json(json!({"state":"expired"})));
            }
            let email_proved = used.is_none()
                && p.as_ref().is_none_or(|p| p.kind != "user")
                && kind == "member"
                && email.is_some()
                && email_proof_hash.is_some()
                && email_proof_hash == req.email_proof.as_deref().map(hash);
            invitation = Some((kind, email, used, email_proved));
            id
        }
        _ => return Err(AppError::bad("Provide a room or an invitation")),
    };
    let r = match room(&mut db, &id).await {
        Ok(r) => r,
        Err(e) if e.status == StatusCode::NOT_FOUND => {
            return Ok(Json(json!({"state":"unavailable"})));
        }
        Err(e) => return Err(e),
    };
    let membership = if let Some(p) = &p {
        membership(&mut db, &id, &p.id).await?
    } else {
        None
    };
    let revoked = membership == Some(true);
    let already_allowed = p.as_ref().is_some_and(|p| permits(&r, &p.id, membership));
    let state = if already_allowed {
        "ready"
    } else if let Some((kind, email, used, email_proved)) = &invitation {
        // A fresh invitation intentionally allows the owner to re-invite a
        // removed guest. An already consumed link cannot restore access.
        if used.is_some() {
            if used.as_deref() != p.as_ref().map(|p| p.id.as_str()) {
                "used"
            } else if revoked {
                "removed"
            } else {
                "private"
            }
        } else if *email_proved {
            "invite"
        } else if p
            .as_ref()
            .is_none_or(|p| p.kind != "user" || (kind == "member" && p.email != *email))
        {
            // An account first: any, or the one the invitation names.
            "signin"
        } else {
            "invite"
        }
    } else if revoked {
        "removed"
    } else {
        match r.kind.as_str() {
            "public" => "ready",
            "direct" if r.guest.is_none() => "ready",
            "direct" => "full",
            _ => "private",
        }
    };
    let mut value = json!({"state":state});
    if matches!(state, "ready" | "invite" | "signin") {
        // Whose room it is: "Anna invited you" says more than a room's kind.
        let host: Option<String> = sqlx::query_scalar(&format!(
            "SELECT {} FROM principals p WHERE p.id=?",
            auth::SHOWN_NAME
        ))
        .bind(&r.owner)
        .fetch_optional(&mut *db)
        .await?;
        let mine = p.as_ref().is_some_and(|p| p.id == r.owner);
        value["room"] =
            json!({"id":r.id,"name":r.name,"kind":r.kind,"icon":r.icon,"host":host,"mine":mine});
        if let Some((kind, email, _, email_proved)) = invitation {
            value["inviteKind"] = json!(kind);
            if let Some(email) = email {
                if email_proved && state == "invite" {
                    let name: Option<String> = sqlx::query_scalar(
                        "SELECT p.name FROM principals p JOIN identities i ON i.principal=p.id
                         WHERE i.provider='email' AND i.subject=?",
                    )
                    .bind(&email)
                    .fetch_optional(&mut *db)
                    .await?;
                    value["emailJoin"] = json!({"email":email,"name":name.unwrap_or_default()});
                } else if state == "signin" {
                    value["inviteEmail"] = json!(email);
                }
            }
        }
    }
    Ok(Json(value))
}

#[derive(Deserialize)]
pub struct Join {
    pub room: String,
}
pub async fn join(
    State(s): State<AppState>,
    h: HeaderMap,
    Json(req): Json<Join>,
) -> Result<Json<cubie_protocol::JoinInfo>> {
    let p = auth::current(&s, &h).await?;
    let mut tx = s.db.begin_with("BEGIN IMMEDIATE").await?;
    let mut r = room(&mut tx, &req.room).await?;
    let membership = membership(&mut tx, &r.id, &p.id).await?;
    if r.kind == "direct" && r.owner != p.id && r.guest.is_none() {
        let blocked = membership == Some(true);
        if blocked {
            return Err(AppError::forbidden("Your access was removed"));
        }
        let claimed =
            sqlx::query("UPDATE rooms SET guest=? WHERE id=? AND guest IS NULL AND closed=0")
                .bind(&p.id)
                .bind(&r.id)
                .execute(&mut *tx)
                .await?
                .rows_affected();
        if claimed != 1 {
            return Err(AppError::forbidden("This call is full or unavailable"));
        }
        r.guest = Some(p.id.clone());
    }
    if !permits(&r, &p.id, membership) {
        return Err(AppError::forbidden(
            "This room is private, full, or your access was removed",
        ));
    }
    if p.id != r.owner {
        sqlx::query("INSERT OR IGNORE INTO memberships VALUES (?,?,0)")
            .bind(&r.id)
            .bind(&p.id)
            .execute(&mut *tx)
            .await?;
    }
    if r.expires.is_some() {
        touch(&mut tx, &r.id).await?;
    }
    // LiveKit identities belong to connections, access belongs to principals.
    // The signed subject preserves this binding across LiveKit token refreshes.
    let identity = format!("{}:{}", p.id, random());
    let token = AccessToken::with_api_key(&s.config.livekit_api_key, &s.config.livekit_api_secret)
        .with_identity(&identity)
        .with_name(&auth::shown_name(&p.name, p.email.as_deref()))
        .with_ttl(Duration::from_secs(120))
        .with_grants(VideoGrants {
            room_join: true,
            room: r.id,
            can_publish: Some(true),
            can_subscribe: Some(true),
            can_publish_data: Some(true),
            can_update_own_metadata: Some(true),
            ..Default::default()
        })
        .to_jwt()?;
    tx.commit().await?;
    Ok(Json(cubie_protocol::JoinInfo {
        room_name: Some(r.name),
        url: s.config.signaling_url(&h).to_owned(),
        token,
        identity,
        poke_key: Some(poke_key(&s, &p.id)),
    }))
}
/// Called by nginx auth_request on *every* LiveKit signaling handshake, including
/// reconnects with LiveKit-refreshed tokens. The public signaling port is loopback-only.
pub async fn media_check(State(s): State<AppState>, h: HeaderMap) -> Result<StatusCode> {
    let uri = h
        .get("x-original-uri")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    let query = uri.split_once('?').map_or("", |(_, q)| q);
    // Match LiveKit's precedence exactly: a nonempty Authorization header
    // wins over the query. Otherwise a revoked header token could ride past
    // this gate alongside an allowed query token.
    let token = if let Some(header) = h.get("authorization").filter(|h| !h.is_empty()) {
        header
            .to_str()
            .ok()
            .and_then(|v| v.strip_prefix("Bearer "))
            .map(str::to_owned)
    } else {
        let mut tokens =
            url::form_urlencoded::parse(query.as_bytes()).filter(|(k, _)| k == "access_token");
        let first = tokens.next().map(|(_, v)| v.into_owned());
        if tokens.next().is_some() {
            return Err(AppError::unauthorized());
        }
        first
    }
    .ok_or_else(AppError::unauthorized)?;
    let claims =
        TokenVerifier::with_api_key(&s.config.livekit_api_key, &s.config.livekit_api_secret)
            .verify(&token)
            .map_err(|_| AppError::unauthorized())?;
    if !claims.video.room_join || claims.sub.is_empty() {
        return Err(AppError::unauthorized());
    }
    let mut db = s.db.acquire().await?;
    // auth_request understands 401/403, not 404.
    let r = room(&mut db, &claims.video.room).await.map_err(|e| {
        if e.status == StatusCode::NOT_FOUND {
            AppError::forbidden("Room unavailable")
        } else {
            e
        }
    })?;
    let principal = media_principal(&claims.sub);
    if !allowed(&mut db, &r, principal).await? {
        return Err(AppError::forbidden("Room access removed"));
    }
    let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM principals WHERE id=?)")
        .bind(principal)
        .fetch_one(&mut *db)
        .await?;
    if !exists {
        return Err(AppError::unauthorized());
    }
    if r.expires.is_some_and(|expires| expires < now() + 43200) && !touch(&mut db, &r.id).await? {
        return Err(AppError::forbidden("Room unavailable"));
    }
    Ok(StatusCode::NO_CONTENT)
}
// Also accept legacy tokens whose signed identity was the principal itself.
fn media_principal(identity: &str) -> &str {
    identity
        .split_once(':')
        .map_or(identity, |(principal, _)| principal)
}
pub async fn cleanup_invites(db: &sqlx::SqlitePool) -> Result<()> {
    // Claimed links remain return addresses; membership still controls access.
    sqlx::query("DELETE FROM room_invites WHERE expires<? AND used_by IS NULL")
        .bind(now())
        .execute(db)
        .await?;
    Ok(())
}
/// Renew temporary room activity; closed rooms are never resurrected.
async fn touch(db: &mut SqliteConnection, id: &str) -> Result<bool> {
    Ok(sqlx::query("UPDATE rooms SET expires=CASE WHEN expires IS NOT NULL THEN ? ELSE NULL END,empty_since=NULL,cleanup_after=0 WHERE id=? AND closed=0")
        .bind(now()+86400).bind(id).execute(db).await?.rows_affected() == 1)
}
pub async fn cleanup_quick_calls(s: &AppState) -> Result<()> {
    let expired: Vec<Room> = sqlx::query_as("SELECT * FROM rooms WHERE expires<=? AND cleanup_after<=? ORDER BY cleanup_after,expires,id LIMIT 100")
        .bind(now()+600).bind(now()).fetch_all(&s.db).await?;
    for room in expired {
        // Move this room behind unattempted work even if LiveKit fails. Process
        // every candidate independently; retry closed rooms until deletion works.
        sqlx::query("UPDATE rooms SET cleanup_after=? WHERE id=? AND cleanup_after IS NOT NULL")
            .bind(now() + 600)
            .bind(&room.id)
            .execute(&s.db)
            .await?;
        if let Err(e) = cleanup_quick_call(s, &room).await {
            tracing::warn!(room = %room.id, "quick call cleanup: {}", e.message);
        }
    }
    Ok(())
}
async fn cleanup_quick_call(s: &AppState, room: &Room) -> Result<()> {
    if !room.closed {
        let active = livekit(s, "ListParticipants", room, None).await?;
        let occupied = match active.get("participants") {
            Some(Value::Array(participants)) => !participants.is_empty(),
            None if active.is_object() => false, // omitted empty protobuf list
            _ => {
                return Err(AppError::new(
                    StatusCode::BAD_GATEWAY,
                    "Invalid room presence response",
                ));
            }
        };
        if occupied {
            touch(&mut *s.db.acquire().await?, &room.id).await?;
            return Ok(());
        }
        // Two empty observations ten minutes apart leave room for reconnects.
        sqlx::query("UPDATE rooms SET empty_since=COALESCE(empty_since,?) WHERE id=? AND closed=0 AND expires<=?")
            .bind(now()).bind(&room.id).bind(now()).execute(&s.db).await?;
        let closed = sqlx::query(
            "UPDATE rooms SET closed=1 WHERE id=? AND closed=0 AND expires<=? AND empty_since<=?",
        )
        .bind(&room.id)
        .bind(now())
        .bind(now() - 600)
        .execute(&s.db)
        .await?
        .rows_affected();
        if closed == 0 {
            return Ok(());
        } // renewed, kept, or still in the grace period
    }
    livekit(s, "DeleteRoom", room, None).await?;
    sqlx::query("UPDATE rooms SET cleanup_after=NULL WHERE id=? AND closed=1")
        .bind(&room.id)
        .execute(&s.db)
        .await?;
    Ok(())
}

async fn livekit(s: &AppState, method: &str, r: &Room, identity: Option<&str>) -> Result<Value> {
    let grants = VideoGrants {
        room_admin: true,
        room_create: method == "DeleteRoom",
        room: r.id.clone(),
        ..Default::default()
    };
    let body = match identity {
        Some(identity) => json!({"room":r.id,"identity":identity}),
        None => json!({"room":r.id}),
    };
    // A room LiveKit doesn't have has nobody in it.
    Ok(room_service(s, method, grants, body)
        .await?
        .unwrap_or_else(|| json!({"participants":[]})))
}
/// One call to LiveKit's room service. `None`: it has no such room.
async fn room_service(
    s: &AppState,
    method: &str,
    grants: VideoGrants,
    body: Value,
) -> Result<Option<Value>> {
    let token = AccessToken::with_api_key(&s.config.livekit_api_key, &s.config.livekit_api_secret)
        .with_ttl(Duration::from_secs(60))
        .with_grants(grants)
        .to_jwt()?;
    let response = s
        .http
        .post(format!(
            "{}/twirp/livekit.RoomService/{method}",
            s.config.livekit_api_url.trim_end_matches('/')
        ))
        .bearer_auth(token)
        .json(&body)
        .send()
        .await?;
    if response.status() == StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if response.status().is_success() {
        return Ok(Some(response.json().await?));
    }
    Err(AppError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        format!("Call service {method} failed. Try again."),
    ))
}
fn removal_error(e: AppError) -> AppError {
    tracing::warn!("removed participant disconnection: {}", e.message);
    AppError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        "Access revoked, but disconnection failed. Retry removal.",
    )
}
pub async fn remove(
    State(s): State<AppState>,
    h: HeaderMap,
    Path((id, principal)): Path<(String, String)>,
) -> Result<Json<Value>> {
    let r = owned(&s, &h, &id).await?;
    if principal == r.owner {
        return Err(AppError::bad("The owner cannot be removed"));
    }
    // Persist first: even if LiveKit is down, no new/replayed tokens get in.
    let mut tx = s.db.begin_with("BEGIN IMMEDIATE").await?;
    let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM principals WHERE id=?)")
        .bind(&principal)
        .fetch_one(&mut *tx)
        .await?;
    if !exists {
        return Err(AppError::missing());
    }
    sqlx::query("INSERT INTO memberships VALUES (?,?,1) ON CONFLICT(room,principal) DO UPDATE SET revoked=1")
        .bind(&id).bind(&principal).execute(&mut *tx).await?;
    // Keep the claimed slot occupied: a fresh anonymous identity must not
    // bypass removal by reclaiming the same bearer link. Start a new direct
    // call to invite someone else.
    tx.commit().await?;
    let active = livekit(&s, "ListParticipants", &r, None)
        .await
        .map_err(removal_error)?;
    if let Some(participants) = active["participants"].as_array() {
        for identity in participants.iter().filter_map(|p| p["identity"].as_str()) {
            if media_principal(identity) == principal {
                livekit(&s, "RemoveParticipant", &r, Some(identity))
                    .await
                    .map_err(removal_error)?;
            }
        }
    }
    Ok(Json(json!({"ok":true})))
}
pub async fn close(
    State(s): State<AppState>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>> {
    // Allow retrying a failed disconnect after the room was marked closed.
    let p: Principal = auth::user(&s, &h).await?;
    let r: Room = sqlx::query_as("SELECT * FROM rooms WHERE id=? AND owner=?")
        .bind(&id)
        .bind(p.id)
        .fetch_optional(&s.db)
        .await?
        .ok_or_else(AppError::missing)?;
    sqlx::query("UPDATE rooms SET closed=1 WHERE id=?")
        .bind(id)
        .execute(&s.db)
        .await?;
    livekit(&s, "DeleteRoom", &r, None).await.map_err(|e| {
        tracing::warn!("closed room disconnection: {}", e.message);
        AppError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "Room closed, but disconnection failed. Retry closing the room.",
        )
    })?;
    Ok(Json(json!({"ok":true})))
}

// ---- pokes ------------------------------------------------------------------
//
// Someone in a call wants a person who could be there and isn't. There is no
// connection to an app outside a call yet (the presence hub is Stage 3), so
// a poke goes through LiveKit, into whichever call that person is in now.

/// How often a call people were poked into is looked at, to tell them once
/// it's over.
pub(crate) const POKE_WATCH: Duration = if cfg!(test) {
    Duration::from_millis(40)
} else {
    Duration::from_secs(5)
};

/// Calls people were poked into: who, and when (unix ms). One task per
/// room looks after it, for as long as the room is in here.
pub type Pokes = Arc<std::sync::Mutex<HashMap<String, HashMap<String, u64>>>>;

/// How long one poke, or taking pokes back, may spend asking LiveKit, all
/// rooms together; and any one room of them.
const POKE_BUDGET: Duration = Duration::from_secs(8);
const POKE_ROOM_BUDGET: Duration = Duration::from_secs(2);

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}
/// What the server's pokes to `principal` carry, and nobody else's: their
/// app got it as it joined its call, and takes no poke without it. Anyone
/// in a call can send data on the pokes' topic.
fn poke_key(s: &AppState, principal: &str) -> String {
    let mut key = hash(&format!(
        "cubie.poke:{principal}:{}",
        s.config.livekit_api_secret
    ));
    key.truncate(32);
    key
}

#[derive(Serialize, FromRow)]
struct Person {
    id: String,
    name: String,
}
/// In a public room only its owner pokes people into the call: anyone with
/// the link joins one, and who joined before isn't theirs to see or to call
/// in.
fn pokes(r: &Room, principal: &str) -> bool {
    r.kind != "public" || r.owner == principal
}
/// The accounts that can join `r` besides `except`: its owner and its
/// members. Guests aren't listed: a name without an account can't be poked.
async fn people(db: &mut SqliteConnection, r: &Room, except: &str) -> Result<Vec<Person>> {
    Ok(sqlx::query_as(&format!(
        "SELECT p.id,{} AS name FROM principals p WHERE p.kind='user' AND p.id<>? AND (p.id=? OR EXISTS(SELECT 1 FROM memberships m WHERE m.room=? AND m.principal=p.id AND m.revoked=0)) ORDER BY name,p.id",
        auth::SHOWN_NAME
    ))
    .bind(except)
    .bind(&r.owner)
    .bind(&r.id)
    .fetch_all(db)
    .await?)
}
/// Who is connected to `room`'s call: each connection's identity, and
/// whether it stepped away ([`AWAY`]).
async fn connections(s: &AppState, room: &str) -> Result<Vec<(String, bool)>> {
    let grants = VideoGrants {
        room_admin: true,
        room: room.to_owned(),
        ..Default::default()
    };
    let active = room_service(s, "ListParticipants", grants, json!({"room":room})).await?;
    Ok(active
        .as_ref()
        .and_then(|active| active["participants"].as_array())
        .into_iter()
        .flatten()
        .filter_map(|p| {
            let away = p["attributes"][AWAY]
                .as_str()
                .is_some_and(|v| !v.is_empty());
            Some((p["identity"].as_str()?.to_owned(), away))
        })
        .collect())
}
/// Send each of `principals` their `message` wherever they are in a call
/// now: to each of their connections, in every room. Who was reached, and
/// what went wrong on the way, if anything did: a room that can't be asked
/// and a send that fails are passed over, and someone not reached may then
/// have been in one of those.
async fn tell(
    s: &AppState,
    principals: &[String],
    message: impl Fn(&str, String) -> PokeMessage,
) -> (HashSet<String>, Option<AppError>) {
    let deadline = tokio::time::Instant::now() + POKE_BUDGET;
    let slow = || {
        AppError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "Call service is slow. Try again.",
        )
    };
    let mut reached = HashSet::new();
    let grants = VideoGrants {
        room_list: true,
        ..Default::default()
    };
    let listed = room_service(s, "ListRooms", grants, json!({}));
    let rooms = match tokio::time::timeout_at(deadline, listed).await {
        Ok(Ok(rooms)) => rooms,
        Ok(Err(e)) => return (reached, Some(e)),
        Err(_) => return (reached, Some(slow())),
    };
    let mut failed = None;
    for room in rooms
        .as_ref()
        .and_then(|rooms| rooms["rooms"].as_array())
        .into_iter()
        .flatten()
        .filter_map(|room| room["name"].as_str())
    {
        // One room that doesn't answer mustn't take the others' time.
        let patience = deadline.min(tokio::time::Instant::now() + POKE_ROOM_BUDGET);
        let scan = async {
            let here = connections(s, room).await?;
            let mut failed = None;
            for principal in principals {
                let theirs: Vec<&str> = here
                    .iter()
                    .map(|(identity, _)| identity.as_str())
                    .filter(|identity| media_principal(identity) == principal)
                    .collect();
                if theirs.is_empty() {
                    continue;
                }
                let grants = VideoGrants {
                    room_admin: true,
                    room: room.to_owned(),
                    ..Default::default()
                };
                let message = message(principal, poke_key(s, principal));
                let data = base64(&serde_json::to_vec(&message)?);
                let body = json!({"room":room,"data":data,"kind":"RELIABLE","destination_identities":theirs,"topic":POKE_TOPIC});
                match room_service(s, "SendData", grants, body).await {
                    Ok(Some(_)) => {
                        reached.insert(principal.clone());
                    }
                    // The room closed since it was listed.
                    Ok(None) => {}
                    // The next one in this room may still get theirs.
                    Err(e) => failed = Some(e),
                }
            }
            Ok::<_, AppError>(failed)
        };
        let e = match tokio::time::timeout_at(patience, scan).await {
            Ok(Ok(None)) => continue,
            Ok(Ok(Some(e))) | Ok(Err(e)) => e,
            Err(_) => slow(),
        };
        tracing::warn!(room, "poke: {}", e.message);
        failed = Some(e);
        if tokio::time::Instant::now() >= deadline {
            break;
        }
    }
    (reached, failed)
}
/// Standard base64, padded: how LiveKit's JSON API takes bytes.
fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, b)| n | u32::from(*b) << (16 - 8 * i));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ALPHABET[(n >> (18 - 6 * i)) as usize & 63] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}
#[cfg(test)]
pub(crate) fn base64_for_tests(bytes: &[u8]) -> String {
    base64(bytes)
}
#[derive(Deserialize)]
pub struct Poke {
    pub principal: String,
}
/// Someone in `id`'s call asks for a person who can join it and isn't
/// there. `reached`: that person is in another call and has been told;
/// `here`: they're in this one already.
pub async fn poke(
    State(s): State<AppState>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<Poke>,
) -> Result<Json<Value>> {
    let p = auth::current(&s, &h).await?;
    if p.kind != "user" {
        return Err(AppError::forbidden(
            "Sign in with an account to poke people",
        ));
    }
    let r = {
        let mut db = s.db.acquire().await?;
        let r = room(&mut db, &id).await?;
        if !allowed(&mut db, &r, &p.id).await? {
            return Err(AppError::missing());
        }
        r
    };
    auth::rate(&s, &format!("poke:{}", p.id), 30, 600).await?;
    // A poke says a call is on and you're wanted in it: both have to be
    // true. Asked before who's invited, so only someone in the call learns
    // whether an account belongs to the room.
    let here = connections(&s, &r.id).await?;
    let present = |principal: &str| {
        here.iter()
            .any(|(identity, away)| !away && media_principal(identity) == principal)
    };
    if !present(&p.id) {
        return Err(AppError::forbidden("Join the call to poke people into it"));
    }
    // Someone who stepped away from this call is in it for all to see:
    // anyone here can call them back. Anyone else, in a public room, is
    // the owner's to poke.
    let connected = here
        .iter()
        .any(|(identity, _)| media_principal(identity) == req.principal);
    if !connected && !pokes(&r, &p.id) {
        return Err(AppError::forbidden(
            "Only the owner pokes people into a room anyone can join",
        ));
    }
    // Anyone else gets the same answer as a room that isn't there: who
    // has an account stays unsaid.
    let invited = people(&mut *s.db.acquire().await?, &r, &p.id)
        .await?
        .iter()
        .any(|person| person.id == req.principal);
    if !invited {
        return Err(AppError::missing());
    }
    // The same person again, from whichever room: not more than every ten
    // seconds.
    auth::rate(&s, &format!("poke:{}:{}", p.id, req.principal), 1, 10).await?;
    if present(&req.principal) {
        return Ok(Json(json!({"reached":false,"here":true})));
    }
    let at = now_ms();
    let message = |_: &str, key| PokeMessage::Poke {
        room: r.id.clone(),
        room_name: r.name.clone(),
        from: auth::shown_name(&p.name, p.email.as_deref()),
        at,
        key,
    };
    let (reached, failed) = tell(&s, std::slice::from_ref(&req.principal), message).await;
    let reached = !reached.is_empty();
    if reached {
        watch_call(&s, &r.id, &req.principal, at);
    } else if let Some(e) = failed {
        // Not "they aren't in a call": the call they're in couldn't be asked.
        return Err(e);
    }
    Ok(Json(json!({"reached":reached,"here":false})))
}
/// Look after `room`'s call for `principal`, who was poked into it at `at`:
/// once nobody is left in it, their app is told, and takes the poke off
/// screen.
pub(crate) fn watch_call(s: &AppState, room: &str, principal: &str, at: u64) {
    {
        let mut pokes = s.pokes.lock().unwrap();
        let watched = pokes.contains_key(room);
        // The newest counts: two pokes can get here in either order.
        let poked = pokes.entry(room.to_owned()).or_default();
        let newest = poked.entry(principal.to_owned()).or_insert(at);
        *newest = at.max(*newest);
        if watched {
            return;
        }
    }
    let (s, room) = (s.clone(), room.to_owned());
    tokio::spawn(async move {
        // The room is in the map for as long as this task looks after it,
        // with nobody in it too: a poke meanwhile joins the others, and
        // starts no second task. The task ends as it takes the room out.
        //
        // Who is still to be told that the call was over, and as of when.
        // Kept apart from the pokes: telling them doesn't wait for the
        // call to be empty again, and goes on until it got through
        // everywhere, or the pokes it's about are past their time anyway.
        let mut untold: HashMap<String, u64> = HashMap::new();
        loop {
            tokio::time::sleep(POKE_WATCH).await;
            // Past their time, the apps have taken the pokes away themselves.
            let fresh = now_ms().saturating_sub(POKE_LIFETIME_MS);
            untold.retain(|_, over| *over > fresh);
            if settle_pokes(&s.pokes, &room, untold.is_empty(), |poked| {
                poked.retain(|_, at| *at > fresh)
            })
            .is_none()
            {
                return;
            }
            let seen = now_ms();
            // A look that failed says nothing: look again next time.
            let empty = connections(&s, &room)
                .await
                .is_ok_and(|here| here.iter().all(|(_, away)| *away));
            if empty {
                // Nobody was there at `seen`: the pokes up to then are
                // over. One that came since is for a call that's on again.
                let Some(over) = settle_pokes(&s.pokes, &room, false, |poked| {
                    let over: Vec<String> = poked
                        .iter()
                        .filter(|(_, at)| **at <= seen)
                        .map(|(principal, _)| principal.clone())
                        .collect();
                    poked.retain(|_, at| *at > seen);
                    over
                }) else {
                    return;
                };
                untold.extend(over.into_iter().map(|principal| (principal, seen)));
            }
            if !untold.is_empty() {
                let to: Vec<String> = untold.keys().cloned().collect();
                let message = |principal: &str, key| PokeMessage::Over {
                    room: room.clone(),
                    at: untold[principal],
                    key,
                };
                match tell(&s, &to, message).await.1 {
                    None => untold.clear(),
                    // Any of them may have a connection that wasn't
                    // reached: all of them again next time. Told twice
                    // changes nothing.
                    Some(e) => tracing::warn!(room = %room, "poke over: {}", e.message),
                }
            }
            if untold.is_empty() && settle_pokes(&s.pokes, &room, true, |_| ()).is_none() {
                return;
            }
        }
    });
}
/// Change the pokes into `room` under the map's lock. `None`: the room is
/// in the map no more, and its task ends. That's when it wasn't there, or
/// when `ends` and nobody is left in it after the change.
fn settle_pokes<T>(
    pokes: &Pokes,
    room: &str,
    ends: bool,
    change: impl FnOnce(&mut HashMap<String, u64>) -> T,
) -> Option<T> {
    let mut pokes = pokes.lock().unwrap();
    let poked = pokes.get_mut(room)?;
    let changed = change(poked);
    if ends && poked.is_empty() {
        pokes.remove(room);
        return None;
    }
    Some(changed)
}
