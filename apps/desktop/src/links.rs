//! Call links: one another app or the site opened (`cubie://`), or one pasted
//! into Home. The server says first what the link leads to, so a link that
//! can't get you in says why before anything starts. A link from elsewhere
//! asks before joining: any page can open one, and joining turns the
//! microphone on.

use std::time::Duration;

use cubie_protocol::{CallLink, Entry};
use gpui::{App, Context, PromptButton, PromptLevel};
use serde_json::json;

use crate::call::RoomRef;
use crate::{Shell, auth};

/// A link waiting for something first (signing in). `ask`: it came from
/// another app or a page, so joining waits for a yes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingLink {
    pub link: CallLink,
    pub ask: bool,
}

impl Shell {
    /// The sites this app takes links from besides `cubie://`: its own.
    pub fn link_origins(&self) -> [String; 3] {
        [
            self.args.server.clone(),
            self.args.web.clone(),
            self.args.web_origin().to_owned(),
        ]
    }

    /// The call link in `text`, if there is one this app can open.
    pub fn find_link(&self, text: &str) -> Option<CallLink> {
        let origins = self.link_origins();
        let origins: Vec<&str> = origins.iter().map(String::as_str).collect();
        CallLink::find(text, &origins)
    }

    /// Go where `link` leads: sign in first if need be, then into its call,
    /// or a word on why it can't. `ask`: say which call and ask first.
    pub fn open_link(&mut self, link: CallLink, ask: bool, cx: &mut Context<Self>) {
        if self.in_call() {
            tracing::info!("ignoring a call link: already in a call");
            return;
        }
        // Signed in, but still choosing a name: the link waits for that, as
        // the one that signed you in does. That one stays if it's an
        // invitation, which signing in has claimed.
        if self.naming {
            let pinned = matches!(
                self.pending_link,
                Some(PendingLink {
                    link: CallLink::Invite(_),
                    ..
                })
            );
            if !pinned {
                self.pending_link = Some(PendingLink { link, ask });
            }
            // The question may have been closed: it's what goes on to it.
            cx.defer(crate::onboarding::open_first_run);
            return;
        }
        if self.args.session.is_none() {
            self.sign_in_for(PendingLink { link, ask }, cx);
            return;
        }
        // One at a time: a second link while the first is asked about waits
        // for nothing, as its sheet would stack on the first.
        if self.opening_link {
            tracing::info!("ignoring a call link: another is being opened");
            return;
        }
        self.opening_link = true;
        // Home is where the answer shows (and a window keeps the app from
        // quitting meanwhile, as it does once its last window closes).
        self.open_home(cx);
        let server = self.args.server.clone();
        let session = self.args.session.clone();
        let body = match &link {
            CallLink::Room(id) => json!({"room": id}),
            CallLink::Invite(token) => json!({"invite": token}),
        };
        cx.spawn(async move |this, cx| {
            let entry = auth::request(&server, session.as_deref(), "/entry", Some(body), "POST")
                .await
                .and_then(|value| Ok(serde_json::from_value::<Entry>(value)?));
            // `/entry` takes a dead session for a guest, and turns a guest
            // away from a private room, a taken call or an invitation that
            // wants an account. Is that why? (A live one can hear the same.)
            let expired = match &entry {
                Ok(entry) if !matches!(entry.state.as_str(), "ready" | "invite") => {
                    auth::request(&server, session.as_deref(), "/auth/me", None, "GET")
                        .await
                        .is_err_and(|e| auth::unauthorized(&e))
                }
                _ => false,
            };
            let _ = this.update(cx, |s, cx| {
                s.entered(link, ask, session, entry, expired, cx)
            });
        })
        .detach();
    }

    fn entered(
        &mut self,
        link: CallLink,
        ask: bool,
        session: Option<String>,
        entry: anyhow::Result<Entry>,
        expired: bool,
        cx: &mut Context<Self>,
    ) {
        // The session expired (this answer says so, or another request
        // found out first): the link goes on once signed in again.
        if (expired && self.expire_session(session.as_deref(), cx))
            || self.expired_meanwhile(session.as_deref())
        {
            self.opening_link = false;
            self.sign_in_for(PendingLink { link, ask }, cx);
            return;
        }
        // Signed out or in as someone else meanwhile: that link was theirs.
        if self.args.session != session {
            self.opening_link = false;
            return;
        }
        let entry = match entry {
            Ok(entry) => entry,
            Err(e) => {
                self.opening_link = false;
                tracing::warn!("call link: {e:#}");
                alert(cx, "Can’t open this link", &e.to_string());
                return;
            }
        };
        let email = self.principal.as_ref().and_then(|p| p.email.clone());
        if let Some((title, detail)) = entry.refusal(email.as_deref()) {
            self.opening_link = false;
            alert(cx, &title, &detail);
            return;
        }
        if !ask {
            self.follow(link, entry, cx);
            return;
        }
        let question = format!("Join {}?", entry.call_name());
        prompt(
            cx,
            PromptLevel::Info,
            question,
            "A link opened Cubie to join a call. Your microphone turns on when you join.",
            vec![PromptButton::ok("Join"), PromptButton::cancel("Cancel")],
            move |answer, cx| {
                Shell::global(cx).update(cx, |s, cx| {
                    if answer == 0 {
                        s.follow(link, entry, cx);
                    } else {
                        s.opening_link = false;
                    }
                })
            },
        );
    }

    /// Into the call: an invitation is taken first, which makes you one of
    /// the room's people. The link counts as being opened until then, so a
    /// second one can't claim its invitation too.
    fn follow(&mut self, link: CallLink, entry: Entry, cx: &mut Context<Self>) {
        let token = match link {
            _ if self.in_call() => {
                self.opening_link = false;
                return;
            }
            CallLink::Room(id) => {
                self.opening_link = false;
                self.join_link(id, entry.room.map(|r| r.name), cx);
                return;
            }
            CallLink::Invite(token) => token,
        };
        let server = self.args.server.clone();
        let session = self.args.session.clone();
        cx.spawn(async move |this, cx| {
            let room = auth::request(
                &server,
                session.as_deref(),
                "/invites/redeem",
                Some(json!({"token": &token})),
                "POST",
            )
            .await;
            let _ = this.update(cx, |s, cx| {
                s.opening_link = false;
                // The session expired: the invitation, which you said yes
                // to, is still there to take once signed in again. Whether
                // this answer or another request found out first; not after
                // a sign-out or another account, though.
                if (room.as_ref().is_err_and(auth::unauthorized)
                    && s.expire_session(session.as_deref(), cx))
                    || s.expired_meanwhile(session.as_deref())
                {
                    let link = CallLink::Invite(token);
                    s.sign_in_for(PendingLink { link, ask: false }, cx);
                    return;
                }
                if s.args.session != session {
                    return;
                }
                let room = room.and_then(|value| {
                    let id = value["id"].as_str().unwrap_or_default().to_owned();
                    let name = value["name"].as_str().unwrap_or("Call").to_owned();
                    anyhow::ensure!(
                        cubie_protocol::is_valid_room_id(&id),
                        "The server’s answer makes no sense"
                    );
                    Ok((id, name))
                });
                match room {
                    Ok((id, name)) => {
                        // It's one of your rooms now.
                        s.refresh_account(cx);
                        if !s.in_call() {
                            s.start_call(
                                RoomRef {
                                    id,
                                    name,
                                    one_time: false,
                                },
                                cx,
                            );
                        }
                    }
                    Err(e) => alert(cx, "Can’t use this invitation", &e.to_string()),
                }
            });
        })
        .detach();
    }
}

/// Tell the person something, on Home (opened for it if need be).
pub fn alert(cx: &mut App, title: &str, detail: &str) {
    prompt(
        cx,
        PromptLevel::Warning,
        title.to_owned(),
        detail,
        vec![PromptButton::ok("OK")],
        |_, _| {},
    );
}

/// A question on Home, answered with the index of the button pressed. Home
/// opens for it if it isn't open; Escape (and a window that closes) answers
/// the last button.
pub fn prompt(
    cx: &mut App,
    level: PromptLevel,
    message: String,
    detail: &str,
    answers: Vec<PromptButton>,
    then: impl FnOnce(usize, &mut App) + 'static,
) {
    let detail = detail.to_owned();
    let last = answers.len().saturating_sub(1);
    tracing::info!(%message, %detail, "asking");
    // An answer left over from an earlier question isn't for this one.
    #[cfg(feature = "snapshot")]
    while script::ANSWERS.1.try_recv().is_ok() {}
    let shell = Shell::global(cx);
    cx.spawn(async move |cx| {
        // Here, not before the spawn: this is called from inside Shell's own
        // updates, and updating it again from within one panics.
        cx.update(|cx| shell.update(cx, |s, cx| s.open_home(cx)));
        #[cfg(feature = "snapshot")]
        if std::env::var_os("CUBIE_SCRIPT").is_some() {
            // Scripts answer with `prompt-answer=<n>`; nothing opens on screen.
            let answers = script::ANSWERS.1.clone();
            let answer = answers.recv().await.unwrap_or(last);
            cx.update(|cx| then(answer, cx));
            return;
        }
        // Home opens deferred; give it a moment.
        let mut home = None;
        for _ in 0..40 {
            home = cx.update(|cx| shell.read(cx).home);
            if home.is_some() {
                break;
            }
            cx.background_executor()
                .timer(Duration::from_millis(50))
                .await;
        }
        let Some(home) = home else {
            tracing::warn!("no window to ask in: {message}");
            cx.update(|cx| then(last, cx));
            return;
        };
        let answer = home.update(cx, |_, window, cx| {
            window.activate_window();
            window.prompt(level, &message, Some(&detail), &answers, cx)
        });
        let answer = match answer {
            Ok(answer) => answer.await.unwrap_or(last),
            Err(_) => last,
        };
        cx.update(|cx| then(answer, cx));
    })
    .detach();
}

#[cfg(feature = "snapshot")]
pub mod script {
    use std::sync::LazyLock;

    pub static ANSWERS: LazyLock<(async_channel::Sender<usize>, async_channel::Receiver<usize>)> =
        LazyLock::new(async_channel::unbounded);

    /// `prompt-answer=<n>`: press the question's button `n` (0 is the first).
    pub fn answer(n: usize) {
        let _ = ANSWERS.0.try_send(n);
    }
}
