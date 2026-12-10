//! Native room creation and access management. All permissions are checked by
//! the server; callbacks are discarded when the account or window changes.
use crate::{
    Args, Shell,
    assets::Icon,
    auth,
    store::{RoomKind, SavedRoom},
    text_input::{InputEvent, TextInput},
    theme::{ACCENT, BG, DANGER, FIELD, LINE, TEXT, TEXT_DIM, TEXT_FAINT},
    ui::{Kind, button},
};
use gpui::prelude::*;
use gpui::{
    App, Bounds, ClipboardItem, Context, Div, Entity, FontWeight, Subscription, TitlebarOptions,
    Window, WindowBounds, WindowOptions, div, px, rgb, size,
};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Clone, Deserialize)]
pub(crate) struct Member {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub revoked: bool,
}
#[derive(Clone, Deserialize)]
pub(crate) struct Invitation {
    pub hash: String,
    pub email: Option<String>,
    pub expires: i64,
}
/// An account that can join the room.
#[derive(Clone, Deserialize)]
pub(crate) struct Person {
    pub id: String,
    pub name: String,
}
/// An active participant in the room (owner or non-revoked member).
#[derive(Clone, Deserialize)]
pub(crate) struct Participant {
    pub id: String,
    pub name: String,
    pub kind: String,
    #[serde(default)]
    pub owner: bool,
}
#[derive(Clone, Deserialize)]
pub(crate) struct Detail {
    pub room: SavedRoom,
    /// Active participants (owner + non-revoked members), for anyone allowed
    /// to see the room's roster.
    #[serde(default)]
    pub participants: Option<Vec<Participant>>,
    /// Principals currently active in the room's call (not away).
    /// `None` when the call service couldn't be queried or on older servers.
    #[serde(default)]
    pub in_call: Option<Vec<String>>,
    /// Principals currently connected only as away in the room's call.
    #[serde(default)]
    pub away: Option<Vec<String>>,
    /// Everyone else with an account who can join: who to poke. The server
    /// says it only to someone in the room's call.
    #[serde(default)]
    pub people: Option<Vec<Person>>,
    #[serde(default)]
    pub members: Vec<Member>,
    #[serde(default)]
    pub invites: Vec<Invitation>,
}
impl Detail {
    /// Active participants of this room, falling back to `members`/`people`
    /// when talking to an older server that doesn't send `participants`.
    pub fn resolved_participants(
        &self,
        me: Option<&crate::auth::Principal>,
        me_name: &str,
    ) -> Vec<Participant> {
        if let Some(participants) = &self.participants {
            return participants.clone();
        }
        let mut out = Vec::new();
        if let Some(me) = me
            && me.id == self.room.owner
        {
            out.push(Participant {
                id: me.id.clone(),
                name: if me.name.is_empty() {
                    me_name.to_owned()
                } else {
                    me.name.clone()
                },
                kind: me.kind.clone(),
                owner: true,
            });
            let mut active: Vec<Participant> = self
                .members
                .iter()
                .filter(|m| !m.revoked && m.id != self.room.owner)
                .map(|m| Participant {
                    id: m.id.clone(),
                    name: m.name.clone(),
                    kind: m.kind.clone(),
                    owner: false,
                })
                .collect();
            active.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));
            out.extend(active);
            return out;
        }
        if let Some(people) = &self.people {
            if let Some(me) = me {
                out.push(Participant {
                    id: me.id.clone(),
                    name: if me.name.is_empty() {
                        me_name.to_owned()
                    } else {
                        me.name.clone()
                    },
                    kind: me.kind.clone(),
                    owner: me.id == self.room.owner,
                });
            }
            for person in people {
                out.push(Participant {
                    id: person.id.clone(),
                    name: person.name.clone(),
                    kind: "user".into(),
                    owner: person.id == self.room.owner,
                });
            }
            out.sort_by(|a, b| {
                b.owner
                    .cmp(&a.owner)
                    .then_with(|| a.name.cmp(&b.name))
                    .then_with(|| a.id.cmp(&b.id))
            });
        }
        out
    }
}
#[derive(Clone)]
enum Action {
    Load,
    Create,
    Keep,
    InviteGuest,
    InviteMember,
}
/// An invitation just made: its link (which works once), the pending
/// invitation it is, and for an email, whether the email went out.
#[derive(Clone, Debug, PartialEq)]
struct Issued {
    url: String,
    hash: Option<String>,
    email: Option<String>,
    emailed: bool,
}
struct Reply {
    detail: Option<Detail>,
    issued: Option<Issued>,
    mutation_error: Option<String>,
}

pub fn open(id: Option<String>, cx: &mut App) {
    // Reuse only the same room's window; a new room never replaces a pending
    // invitation being copied from another room.
    for handle in cx.windows() {
        if let Some(existing) = handle.downcast::<RoomAccess>() {
            let same = existing
                .read(cx)
                .is_ok_and(|v| v.id == id && !v.invalid_session);
            if same {
                let _ = existing.update(cx, |v, w, cx| {
                    w.activate_window();
                    if !v.busy {
                        v.run(Action::Load, cx);
                    }
                });
                return;
            }
        }
    }
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None,
            size(
                px(480.0),
                px(if cfg!(feature = "snapshot") {
                    std::env::var("CUBIE_ACCESS_HEIGHT")
                        .ok()
                        .and_then(|h| h.parse().ok())
                        .unwrap_or(390.0)
                } else {
                    390.0
                }),
            ),
            cx,
        ))),
        window_min_size: Some(size(px(420.0), px(280.0))),
        titlebar: Some(TitlebarOptions {
            title: Some(if id.is_some() { "Invite" } else { "New room" }.into()),
            appears_transparent: crate::ui::SEE_THROUGH_TITLEBAR,
            ..Default::default()
        }),
        ..Default::default()
    };
    // Often called from inside a Call or Home entity update.
    cx.defer(move |cx| {
        let _ = cx
            .open_window(options, |w, cx| cx.new(|cx| RoomAccess::new(id, w, cx)))
            .inspect_err(|e| tracing::warn!("open invite window: {e:#}"));
    });
}

pub struct RoomAccess {
    id: Option<String>,
    args: Args,
    name: Entity<TextInput>,
    email: Entity<TextInput>,
    kind: RoomKind,
    detail: Option<Detail>,
    busy: bool,
    invalid_session: bool,
    error: Option<String>,
    notice: Option<String>,
    /// The invitation made last, shown until another is made.
    issued: Option<Issued>,
    copied: Option<String>,
    _subscriptions: Vec<Subscription>,
}
impl RoomAccess {
    fn new(id: Option<String>, w: &mut Window, cx: &mut Context<Self>) -> Self {
        let shell = Shell::global(cx);
        let args = shell.read(cx).args.clone();
        let name = cx.new(|cx| TextInput::new("", "Room name", cx));
        let email = cx.new(|cx| TextInput::new("", "Their email", cx).with_max_len(254));
        if id.is_none() {
            name.update(cx, |v, cx| v.focus(w, cx));
        } else {
            email.update(cx, |v, cx| v.focus(w, cx));
        }
        let subscriptions = vec![
            cx.subscribe_in(&name, w, |this, _, event, w, cx| match event {
                InputEvent::Submit => this.run(Action::Create, cx),
                InputEvent::Cancel => w.remove_window(),
                InputEvent::Changed => cx.notify(),
            }),
            cx.subscribe_in(&email, w, |this, _, event, w, cx| match event {
                InputEvent::Submit => this.run(Action::InviteMember, cx),
                InputEvent::Cancel => w.remove_window(),
                InputEvent::Changed => cx.notify(),
            }),
            cx.observe(&shell, |this, shell, cx| {
                if shell.read(cx).args.session != this.args.session {
                    this.invalid_session = true;
                    this.detail = None;
                    this.issued = None;
                    this.error = Some("Your account changed. Close and reopen this window.".into());
                }
                cx.notify();
            }),
        ];
        let mut this = Self {
            id,
            args,
            name,
            email,
            kind: RoomKind::Private,
            detail: None,
            busy: false,
            invalid_session: false,
            error: None,
            notice: None,
            issued: None,
            copied: None,
            _subscriptions: subscriptions,
        };
        if this.id.is_some() {
            this.run(Action::Load, cx);
        }
        this
    }
    fn owner(&self, cx: &App) -> bool {
        self.detail.as_ref().is_some_and(|d| {
            Shell::global(cx)
                .read(cx)
                .principal
                .as_ref()
                .is_some_and(|p| p.id == d.room.owner && p.kind == "user")
        })
    }
    fn can_create(&self, cx: &App) -> bool {
        let shell = Shell::global(cx);
        let shell = shell.read(cx);
        shell.args.session.is_some() && shell.principal.as_ref().is_none_or(|p| p.kind == "user")
    }
    fn run(&mut self, action: Action, cx: &mut Context<Self>) {
        if self.busy || self.invalid_session {
            return;
        }
        if matches!(action, Action::Load) && self.id.is_none() {
            return;
        }
        if !matches!(action, Action::Load | Action::Create) && !self.owner(cx) {
            return;
        }
        if matches!(action, Action::Create) && !self.can_create(cx) {
            return;
        }
        let name = self.name.read(cx).text().trim().to_owned();
        let email = self.email.read(cx).text().trim().to_owned();
        if matches!(action, Action::Create) && name.is_empty() {
            self.error = Some("Enter a room name.".into());
            cx.notify();
            return;
        }
        if matches!(action, Action::InviteMember) && email.is_empty() {
            self.error = Some("Enter the email to send the invitation to.".into());
            cx.notify();
            return;
        }
        let args = self.args.clone();
        let id = self.id.clone();
        let kind = self.kind;
        self.busy = true;
        self.error = None;
        self.notice = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let performed = action.clone();
            let result = execute(&args, id.as_deref(), kind, &name, &email, &action).await;
            let _ = this.update(cx, |v, cx| {
                if v.invalid_session || Shell::global(cx).read(cx).args.session != v.args.session {
                    return;
                }
                v.busy = false;
                match result {
                    Ok(reply) => {
                        let mutation_failed = reply.mutation_error.is_some();
                        v.error = reply.mutation_error;
                        if let Some(detail) = reply.detail {
                            let created = v.id.is_none();
                            v.id = Some(detail.room.id.clone());
                            v.kind = detail.room.kind;
                            if matches!(performed, Action::Load | Action::Create) {
                                v.name.update(cx, |input, cx| {
                                    input.set_text(detail.room.name.clone(), cx)
                                });
                            }
                            let room = detail.room.clone();
                            Shell::global(cx).update(cx, |s, cx| {
                                s.store.cache_room(room.clone());
                                s.store.save();
                                if matches!(performed, Action::InviteGuest | Action::InviteMember) {
                                    s.refresh_rooms(cx);
                                }
                                cx.notify();
                            });
                            // An invitation accepted, or revoked elsewhere,
                            // has no link to copy any more.
                            let open =
                                |hash: &String| detail.invites.iter().any(|i| &i.hash == hash);
                            if v.issued
                                .as_ref()
                                .and_then(|i| i.hash.as_ref())
                                .is_some_and(|h| !open(h))
                            {
                                v.issued = None;
                            }
                            let home_detail = detail.clone();
                            let panel_detail = detail.clone();
                            let panel_session = v.args.session.clone();
                            v.detail = Some(detail);
                            crate::home::with_home(cx, move |home, _, cx| {
                                home.apply_room_detail(&home_detail, cx);
                                if created {
                                    home.select_room(home_detail.room.id.clone(), cx);
                                }
                            });
                            cx.defer(move |cx| {
                                for window in cx.windows() {
                                    if let Some(regular) =
                                        window.downcast::<crate::regular::Regular>()
                                    {
                                        let _ = regular.update(cx, |view, _, cx| {
                                            view.apply_room_detail(
                                                &panel_detail,
                                                panel_session.as_deref(),
                                                cx,
                                            );
                                        });
                                    }
                                }
                            });
                        }
                        let issued = reply.issued;
                        if let Some(issued) = &issued {
                            if issued.email.is_some() {
                                v.email.update(cx, |input, cx| input.set_text("", cx));
                            }
                            v.issued = Some(issued.clone());
                            v.copied = None;
                        }
                        if !mutation_failed {
                            // An invitation's card says what became of it.
                            v.notice = match performed {
                                Action::Load | Action::InviteGuest | Action::InviteMember => None,
                                Action::Create => Some("Room created."),
                                Action::Keep => Some("Room kept. Its link no longer expires."),
                            }
                            .map(Into::into);
                        }
                    }
                    Err(e) => {
                        let recovered = Shell::global(cx)
                            .update(cx, |s, cx| s.recover_auth(&e, args.session.as_deref(), cx));
                        v.invalid_session |= recovered;
                        v.error = Some(e.to_string());
                    }
                }
                #[cfg(feature = "snapshot")]
                v.export_test_state();
                cx.notify();
            });
        })
        .detach();
    }
    #[cfg(feature = "snapshot")]
    pub fn scripted(&mut self, action: &str, cx: &mut Context<Self>) {
        match action {
            "room-create-private" | "room-create-public" => {
                self.kind = if action.ends_with("public") {
                    RoomKind::Public
                } else {
                    RoomKind::Private
                };
                self.name.update(cx, |v, cx| v.set_text("Project room", cx));
                self.run(Action::Create, cx);
            }
            "room-guest" => self.run(Action::InviteGuest, cx),
            // "room-member", or "room-member=<email>".
            member if member.starts_with("room-member") => {
                let email = member
                    .strip_prefix("room-member=")
                    .unwrap_or("member@example.test")
                    .to_owned();
                self.email.update(cx, |v, cx| v.set_text(email, cx));
                self.run(Action::InviteMember, cx);
            }
            "room-refresh" => self.run(Action::Load, cx),
            _ => {}
        }
    }
    #[cfg(feature = "snapshot")]
    fn export_test_state(&self) {
        let Ok(path) = std::env::var("CUBIE_ROOM_TEST_STATE") else {
            return;
        };
        let value = json!({"room":self.id,"kind":self.kind,"link":self.issued.as_ref().map(|i| &i.url),"emailed":self.issued.as_ref().map(|i| i.emailed),"error":self.error,"notice":self.notice,
            "members":self.detail.as_ref().map(|d|d.members.iter().map(|m|json!({"id":m.id,"revoked":m.revoked})).collect::<Vec<_>>()),
            "invites":self.detail.as_ref().map(|d|d.invites.len())});
        let _ = std::fs::write(path, serde_json::to_vec(&value).unwrap());
    }

    /// The invitation just made: sent, or its link to send yourself.
    fn issued_card(&self, issued: &Issued, cx: &mut Context<Self>) -> Div {
        let copied = self.copied.as_ref() == Some(&issued.url);
        let link = issued.url.clone();
        let (title, text, kind) = match (&issued.email, issued.emailed) {
            (Some(email), true) => (
                format!("Invitation sent to {email}"),
                "If it doesn't arrive, copy the link and send it another way. It works once, and only for that email.",
                Kind::Secondary,
            ),
            (Some(email), false) => (
                format!("Invitation ready for {email}"),
                "The email didn't go out. Copy the link and send it yourself; it works once, and only for that email.",
                Kind::Primary,
            ),
            (None, _) => (
                "One-time link ready".to_owned(),
                "It lets in the first person who opens it. They sign in or make an account, then they're in until you remove them.",
                Kind::Primary,
            ),
        };
        div()
            .p(px(12.0))
            .rounded(px(9.0))
            .bg(rgb(FIELD))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .when(issued.emailed, |el| {
                        el.child(crate::ui::icon(
                            Icon::Check,
                            14.0,
                            rgb(crate::theme::SPEAKING),
                        ))
                    })
                    .child(heading(title)),
            )
            .child(note(text))
            .when(issued.email.is_none(), |el| {
                el.child(
                    div()
                        .truncate()
                        .text_size(px(12.0))
                        .text_color(rgb(TEXT_DIM))
                        .child(issued.url.clone()),
                )
            })
            .child(
                div().flex().child(
                    button(
                        "copy-invitation",
                        if copied { "Copied" } else { "Copy link" },
                        Some(if copied { Icon::Check } else { Icon::Copy }),
                        kind,
                        issued.emailed,
                    )
                    .on_click(cx.listener(move |v, _, _, cx| v.copy(link.clone(), cx))),
                ),
            )
    }

    fn copy(&mut self, text: String, cx: &mut Context<Self>) {
        if self.invalid_session {
            return;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
        self.copied = Some(text);
        cx.notify();
    }
}

async fn execute(
    args: &Args,
    id: Option<&str>,
    kind: RoomKind,
    name: &str,
    email: &str,
    action: &Action,
) -> anyhow::Result<Reply> {
    let request = |path: &str, body: Option<Value>, method: &str| {
        auth::request(&args.server, args.session.as_deref(), path, body, method)
    };
    if matches!(action, Action::Create) {
        let room: SavedRoom = serde_json::from_value(
            request("/rooms", Some(json!({"name":name,"kind":kind})), "POST").await?,
        )?;
        return Ok(Reply {
            detail: Some(Detail {
                room,
                participants: None,
                in_call: None,
                away: None,
                people: None,
                members: vec![],
                invites: vec![],
            }),
            issued: None,
            mutation_error: None,
        });
    }
    let room_id = id.unwrap_or_default();
    let path = format!("/rooms/{room_id}");
    let mut issued = None;
    let mutation = match action {
        Action::Load => Ok(json!({})),
        Action::Create => unreachable!("handled above"),
        Action::Keep => request(&format!("{path}/keep"), Some(json!({})), "POST").await,
        Action::InviteGuest | Action::InviteMember => {
            let kind = if matches!(action, Action::InviteGuest) {
                "guest"
            } else {
                "member"
            };
            request(
                &format!("{path}/invites"),
                Some(json!({"kind":kind,"email":email,"send":true})),
                "POST",
            )
            .await
            .and_then(|value| {
                issued = Some(Issued {
                    url: value["url"]
                        .as_str()
                        .ok_or_else(|| anyhow::anyhow!("Missing invitation link"))?
                        .into(),
                    hash: value["hash"].as_str().map(str::to_owned),
                    email: matches!(action, Action::InviteMember).then(|| email.to_owned()),
                    emailed: value["emailed"].as_bool().unwrap_or(false),
                });
                Ok(value)
            })
        }
    };
    mutation?;
    let detail = request(&format!("/rooms/{room_id}"), None, "GET")
        .await
        .and_then(|v| serde_json::from_value::<Detail>(v).map_err(Into::into));
    match detail {
        Ok(detail) => Ok(Reply {
            detail: Some(detail),
            issued,
            mutation_error: None,
        }),
        Err(e) if auth::unauthorized(&e) => Err(e),
        // Don't lose a freshly issued single-use link if the follow-up read fails.
        Err(e) if issued.is_some() => Ok(Reply {
            detail: None,
            issued,
            mutation_error: Some(format!(
                "Invitation created, but refreshing the list failed: {e}"
            )),
        }),
        Err(e) => Err(e),
    }
}

fn field(input: &Entity<TextInput>) -> Div {
    div()
        .h(px(36.0))
        .flex_1()
        .min_w_0()
        .px(px(11.0))
        .flex()
        .items_center()
        .rounded(px(8.0))
        .bg(rgb(FIELD))
        .border_1()
        .border_color(rgb(LINE))
        .child(input.clone())
}
fn note(text: impl Into<gpui::SharedString>) -> Div {
    div()
        .text_size(px(12.0))
        .text_color(rgb(TEXT_DIM))
        .child(text.into())
}
fn heading(text: impl Into<gpui::SharedString>) -> Div {
    div()
        .text_size(px(14.0))
        .font_weight(FontWeight::SEMIBOLD)
        .child(text.into())
}

impl Render for RoomAccess {
    fn render(&mut self, _w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let owner = self.owner(cx);
        let ready = !self.busy && !self.invalid_session;
        let mut body = div().flex().flex_col().gap(px(14.0));
        if self.invalid_session {
            body = body.child(note(
                "Sign in to the intended account, then reopen this window.",
            ));
        } else if self.id.is_none() {
            body = body
                .child(heading("Create a room"))
                .child(field(&self.name));
            let mut choices = div().flex().gap(px(8.0));
            for (key, kind) in [("private", RoomKind::Private), ("public", RoomKind::Public)] {
                choices = choices.child(
                    button(
                        key,
                        kind.label(),
                        Some(Icon::Users),
                        if self.kind == kind {
                            Kind::Primary
                        } else {
                            Kind::Secondary
                        },
                        false,
                    )
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if !v.busy {
                            v.kind = kind;
                            cx.notify();
                        }
                    })),
                );
            }
            body = body.child(choices).child(note(self.kind.description()));
            if !self.can_create(cx) {
                body = body
                    .child(note("Sign in with an account to create rooms."))
                    .child(
                        button(
                            "signin",
                            "Sign in",
                            Some(Icon::LogIn),
                            Kind::Secondary,
                            false,
                        )
                        .on_click(|_, _, cx| {
                            Shell::global(cx).update(cx, |s, cx| s.sign_in(None, cx))
                        }),
                    );
            }
            body = body.child(
                button(
                    "create",
                    if self.busy {
                        "Creating…"
                    } else {
                        "Create room"
                    },
                    Some(Icon::Plus),
                    Kind::Primary,
                    false,
                )
                .when(!ready || !self.can_create(cx), |v| v.opacity(0.45))
                .on_click(cx.listener(|v, _, _, cx| v.run(Action::Create, cx))),
            );
        } else if let Some(d) = self.detail.clone() {
            body = body.child(heading(d.room.name.clone())).child(note(format!(
                "{}. {}",
                d.room.kind.label(),
                d.room.kind.description()
            )));
            if owner && d.room.kind == RoomKind::Private {
                // By email first: Cubie sends the link. A link to send
                // yourself is the other way, asked for on purpose.
                body = body
                    .child(
                        div().flex().gap(px(8.0)).child(field(&self.email)).child(
                            button(
                                "member-invite",
                                "Send invitation",
                                Some(Icon::Mail),
                                Kind::Primary,
                                false,
                            )
                            .when(!ready, |v| v.opacity(0.45))
                            .on_click(cx.listener(|v, _, _, cx| v.run(Action::InviteMember, cx))),
                        ),
                    )
                    .child(note(
                        "Cubie emails them a link that works for that address only. Someone new makes their account with it.",
                    ));
                if let Some(issued) = self.issued.clone().filter(|i| i.email.is_some()) {
                    body = body.child(self.issued_card(&issued, cx));
                }
                body = body.child(
                    div()
                        .mt(px(4.0))
                        .flex()
                        .flex_col()
                        .items_start()
                        .gap(px(6.0))
                        .child(
                            button(
                                "guest-link",
                                "Create a one-time link",
                                Some(Icon::Link),
                                Kind::Secondary,
                                true,
                            )
                            .when(!ready, |v| v.opacity(0.45))
                            .on_click(cx.listener(|v, _, _, cx| v.run(Action::InviteGuest, cx))),
                        )
                        .child(note(
                            "Or send a link yourself, in any messenger: it lets in the first person who opens it.",
                        )),
                );
                if let Some(issued) = self.issued.clone().filter(|i| i.email.is_none()) {
                    body = body.child(self.issued_card(&issued, cx));
                }
            } else {
                let url = crate::call::link(self.args.web_origin(), &d.room.id);
                body = body.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(12.0))
                                .text_color(rgb(TEXT_FAINT))
                                .child(url.clone()),
                        )
                        .child(
                            button(
                                "room-link",
                                if self.copied.as_ref() == Some(&url) {
                                    "Copied"
                                } else {
                                    "Copy link"
                                },
                                Some(Icon::Link),
                                Kind::Primary,
                                true,
                            )
                            .on_click(cx.listener(move |v, _, _, cx| v.copy(url.clone(), cx))),
                        ),
                );
                if let Some(expires) = d.room.expires {
                    let at = expires.max(0) as u64;
                    body = body.child(note(format!(
                        "Available until {} at {} if unused. Active calls stay open.",
                        crate::store::day(at),
                        crate::store::clock(at)
                    )));
                    if owner {
                        body = body.child(
                            button(
                                "keep-room",
                                "Keep as room",
                                Some(Icon::Plus),
                                Kind::Secondary,
                                true,
                            )
                            .when(!ready, |v| v.opacity(0.45))
                            .on_click(cx.listener(|v, _, _, cx| v.run(Action::Keep, cx))),
                        );
                    }
                }
                if !owner && d.room.kind == RoomKind::Private {
                    body = body.child(note(
                        "This link works for people who already have access. Ask the room owner to invite someone new.",
                    ));
                }
            }
        } else {
            body = body.child(note(if self.busy {
                "Loading room…"
            } else {
                "Room details could not be loaded."
            }));
        }
        div()
            .size_full()
            .bg(rgb(BG))
            .text_color(rgb(TEXT))
            .text_size(px(13.0))
            .flex()
            .flex_col()
            .child(div().h(px(40.0)).flex_none())
            .child(
                div()
                    .id("room-access-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px(px(24.0))
                    .pb(px(18.0))
                    .child(body),
            )
            .when(
                self.error.is_some() || self.notice.is_some() || self.busy,
                |v| {
                    let (message, color) = if let Some(error) = &self.error {
                        (error.as_str(), DANGER)
                    } else if self.busy {
                        ("Working…", ACCENT)
                    } else {
                        (self.notice.as_deref().unwrap_or_default(), TEXT_DIM)
                    };
                    v.child(
                        div()
                            .flex_none()
                            .px(px(24.0))
                            .py(px(10.0))
                            .text_size(px(12.0))
                            .text_color(rgb(color))
                            .child(message.to_owned()),
                    )
                },
            )
            .child(
                div()
                    .flex_none()
                    .border_t_1()
                    .border_color(rgb(LINE))
                    .p(px(16.0))
                    .flex()
                    .justify_end()
                    .child(
                        button("done", "Done", None, Kind::Secondary, false)
                            .on_click(|_, w, _| w.remove_window()),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        net::TcpListener,
        thread,
    };

    fn server(
        replies: Vec<(&'static str, &'static str, u16, Value)>,
    ) -> (Args, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let server = format!("http://{}", listener.local_addr().unwrap());
        let task = thread::spawn(move || {
            for (method, path, status, body) in replies {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(std::time::Duration::from_secs(3)))
                    .unwrap();
                let mut request = Vec::new();
                let mut byte = [0];
                while !request.ends_with(b"\r\n\r\n") {
                    stream.read_exact(&mut byte).unwrap();
                    request.push(byte[0]);
                }
                let headers = String::from_utf8(request).unwrap();
                assert!(
                    headers.starts_with(&format!("{method} {path} HTTP/1.1\r\n")),
                    "{headers}"
                );
                assert!(
                    headers
                        .to_lowercase()
                        .contains("authorization: bearer test-session\r\n")
                );
                assert!(headers.to_lowercase().contains("x-cubie: 1\r\n"));
                let length = headers
                    .lines()
                    .find_map(|line| {
                        line.to_lowercase()
                            .strip_prefix("content-length: ")
                            .map(|s| s.parse::<usize>().unwrap())
                    })
                    .unwrap_or(0);
                let mut body_bytes = vec![0; length];
                stream.read_exact(&mut body_bytes).unwrap();
                let body = body.to_string();
                write!(stream,"HTTP/1.1 {status} Response\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
            }
        });
        (
            Args {
                session: Some("test-session".into()),
                server,
                web: "http://localhost".into(),
                name: "Owner".into(),
                name_given: true,
                room: None,
                camera: false,
                regular: false,
            },
            task,
        )
    }
    #[test]
    fn room_actions_preserve_401_for_session_recovery() {
        for (action, method, path) in [
            (Action::Load, "GET", "/api/rooms/r"),
            (Action::Keep, "POST", "/api/rooms/r/keep"),
        ] {
            let (args, task) = server(vec![(method, path, 401, json!({"error":"expired"}))]);
            let result = crate::test_support::block_on(execute(
                &args,
                Some("r"),
                RoomKind::Private,
                "Name",
                "",
                &action,
            ));
            assert!(auth::unauthorized(&result.err().unwrap()));
            task.join().unwrap();
        }
        // A mutation that worked, then an expired session reading back.
        let (args, task) = server(vec![
            ("POST", "/api/rooms/r/keep", 200, json!({})),
            ("GET", "/api/rooms/r", 401, json!({"error":"expired"})),
        ]);
        let result = crate::test_support::block_on(execute(
            &args,
            Some("r"),
            RoomKind::Private,
            "Name",
            "",
            &Action::Keep,
        ));
        assert!(auth::unauthorized(&result.err().unwrap()));
        task.join().unwrap();
    }

    fn room() -> Value {
        json!({"id":"room","name":"Project","kind":"private","owner":"owner"})
    }
    #[test]
    fn created_room_is_returned_without_a_second_network_request() {
        let (args, task) = server(vec![("POST", "/api/rooms", 200, room())]);
        let reply = crate::test_support::block_on(execute(
            &args,
            None,
            RoomKind::Private,
            "Project",
            "",
            &Action::Create,
        ))
        .unwrap();
        assert_eq!(reply.detail.unwrap().room.owner, "owner");
        task.join().unwrap();
    }
    #[test]
    fn issued_invite_survives_followup_read_failure() {
        let (args, task) = server(vec![
            (
                "POST",
                "/api/rooms/room/invites",
                200,
                json!({"url":"https://example.test/#roomInvite=test"}),
            ),
            (
                "GET",
                "/api/rooms/room",
                503,
                json!({"error":"Temporarily unavailable"}),
            ),
        ]);
        let reply = crate::test_support::block_on(execute(
            &args,
            Some("room"),
            RoomKind::Private,
            "",
            "",
            &Action::InviteGuest,
        ))
        .unwrap();
        assert_eq!(
            reply.issued.map(|i| i.url).as_deref(),
            Some("https://example.test/#roomInvite=test")
        );
        assert!(reply.mutation_error.unwrap().contains("Invitation created"));
        task.join().unwrap();
    }
}
