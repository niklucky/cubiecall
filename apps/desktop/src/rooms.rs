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
struct Member {
    id: String,
    name: String,
    kind: String,
    revoked: bool,
}
#[derive(Clone, Deserialize)]
struct Invitation {
    hash: String,
    email: Option<String>,
    expires: i64,
}
/// An account that can join the room.
#[derive(Clone, Deserialize)]
struct Person {
    id: String,
    name: String,
}
#[derive(Clone, Deserialize)]
struct Detail {
    room: SavedRoom,
    /// Everyone else with an account who can join: who to poke. The server
    /// says it only to someone in the room's call.
    #[serde(default)]
    people: Option<Vec<Person>>,
    #[serde(default)]
    members: Vec<Member>,
    #[serde(default)]
    invites: Vec<Invitation>,
}
/// How often a room is asked who can be poked, per call, and how long
/// between two asks.
const PEOPLE_TRIES: u8 = 3;
const PEOPLE_RETRY: std::time::Duration = std::time::Duration::from_secs(2);
#[derive(Default)]
struct People {
    call: Option<gpui::EntityId>,
    asked: u8,
    asking: bool,
    /// The room's detail has them, from this call.
    known: bool,
    /// Counts the room's loads: an answer asked for before the last one
    /// is older than what's shown (someone may have been removed since).
    loads: u64,
    /// Counts the asks, across calls: an answer to any but the last is
    /// nobody's.
    asks: u64,
}
#[derive(Clone, PartialEq)]
enum Confirm {
    Remove(String),
    Close,
}
#[derive(Clone)]
enum Action {
    Load,
    Create,
    Keep,
    InviteGuest,
    InviteMember,
    Revoke(String),
    Remove(String),
    Close,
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
                .is_ok_and(|v| v.id == id && !v.invalid_session && !v.closed);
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
            // Snapshots can see a whole room's access at once.
            size(
                px(540.0),
                px(if cfg!(feature = "snapshot") {
                    std::env::var("CUBIE_ACCESS_HEIGHT")
                        .ok()
                        .and_then(|h| h.parse().ok())
                        .unwrap_or(650.0)
                } else {
                    650.0
                }),
            ),
            cx,
        ))),
        window_min_size: Some(size(px(460.0), px(420.0))),
        titlebar: Some(TitlebarOptions {
            title: Some(
                if id.is_some() {
                    "Room access"
                } else {
                    "New room"
                }
                .into(),
            ),
            appears_transparent: crate::ui::SEE_THROUGH_TITLEBAR,
            ..Default::default()
        }),
        ..Default::default()
    };
    // Often called from inside a Call or Home entity update.
    cx.defer(move |cx| {
        let _ = cx
            .open_window(options, |w, cx| cx.new(|cx| RoomAccess::new(id, w, cx)))
            .inspect_err(|e| tracing::warn!("open room access: {e:#}"));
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
    closed: bool,
    error: Option<String>,
    notice: Option<String>,
    /// The invitation made last, shown until another is made.
    issued: Option<Issued>,
    /// The links of invitations made in this window, by invitation: a
    /// link is only ever shown once, so it's kept here to copy again.
    links: std::collections::HashMap<String, String>,
    copied: Option<String>,
    confirm: Option<Confirm>,
    /// The call you're in, if it's in this room: who's in it, and what
    /// became of your pokes.
    call: Option<(Entity<crate::call::Call>, Subscription)>,
    /// Asking who can be poked: the call it's for, how many times it's
    /// been asked in it, and whether an ask is under way.
    people: People,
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
                    this.links.clear();
                    this.confirm = None;
                    this.error = Some("Your account changed. Close and reopen this window.".into());
                }
                this.watch_call(cx);
                this.load_people(cx);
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
            closed: false,
            error: None,
            notice: None,
            issued: None,
            links: Default::default(),
            copied: None,
            confirm: None,
            call: None,
            people: People::default(),
            _subscriptions: subscriptions,
        };
        this.watch_call(cx);
        if this.id.is_some() {
            this.run(Action::Load, cx);
        }
        this
    }
    /// Follow the call you're in while it's in this room.
    fn watch_call(&mut self, cx: &mut Context<Self>) {
        let call = Shell::global(cx)
            .read(cx)
            .call()
            .filter(|call| Some(&call.read(cx).room.id) == self.id.as_ref());
        if self.call.as_ref().map(|(call, _)| call.entity_id())
            != call.as_ref().map(Entity::entity_id)
        {
            self.call = call.map(|call| {
                let changed = cx.observe(&call, |this, _, cx| {
                    this.load_people(cx);
                    cx.notify();
                });
                (call, changed)
            });
        }
    }
    /// The call you're in here, once it's connected.
    fn connected_call(&self, cx: &App) -> Option<gpui::EntityId> {
        let (call, _) = self.call.as_ref()?;
        (call.read(cx).status == crate::call::Status::Connected).then(|| call.entity_id())
    }
    /// Who can be poked comes only to someone in the call, so a room loaded
    /// before you were in it is asked about once more. By itself, without
    /// touching what the window shows or asks: a few tries, for when the
    /// call service can't say who's in the call just then.
    fn load_people(&mut self, cx: &mut Context<Self>) {
        let (Some(call), Some(id)) = (self.connected_call(cx), self.id.clone()) else {
            return;
        };
        if self.people.call != Some(call) {
            self.people = People {
                call: Some(call),
                loads: self.people.loads,
                asks: self.people.asks,
                ..People::default()
            };
        }
        if self.people.known || self.people.asking || self.people.asked >= PEOPLE_TRIES {
            return;
        }
        // An action under way ends by loading the room: that may do.
        if self.busy || self.invalid_session || self.closed {
            return;
        }
        self.people.asking = true;
        self.people.asked += 1;
        self.people.asks += 1;
        let (loads, ask) = (self.people.loads, self.people.asks);
        let args = self.args.clone();
        cx.spawn(async move |this, cx| {
            let people = auth::request(
                &args.server,
                args.session.as_deref(),
                &format!("/rooms/{id}"),
                None,
                "GET",
            )
            .await
            .ok()
            .and_then(|v| serde_json::from_value::<Detail>(v).ok())
            .and_then(|detail| detail.people);
            // Not at once again: the call tells of every change in it.
            if people.is_none() {
                cx.background_executor().timer(PEOPLE_RETRY).await;
            }
            let _ = this.update(cx, |v, cx| {
                // Another call, or asked again since (out of this call and
                // back in): that ask has its own answer coming.
                if v.people.call != Some(call) || v.people.asks != ask {
                    return;
                }
                v.people.asking = false;
                if v.people.loads != loads {
                    // The room was loaded since: this try doesn't count.
                    v.people.asked = v.people.asked.saturating_sub(1);
                } else if let (Some(people), Some(detail)) = (people, v.detail.as_mut()) {
                    detail.people = Some(people);
                    v.people.known = true;
                }
                v.load_people(cx);
                cx.notify();
            });
        })
        .detach();
    }
    /// Who can be poked into the call you're in here: everyone with an
    /// account who can join and isn't in it, or stepped away from it. Each
    /// with whether they're away, and what became of your poke.
    fn pokeable(&self, cx: &App) -> Vec<(Person, bool, Option<crate::call::Poked>)> {
        let (Some((call, _)), Some(detail)) = (&self.call, &self.detail) else {
            return Vec::new();
        };
        let call = call.read(cx);
        if call.status != crate::call::Status::Connected || call.away {
            return Vec::new();
        }
        // Someone here on one device and away on another is here.
        let here = |id: &str, away: bool| {
            call.others.iter().any(|m| {
                let m = m.read(cx);
                crate::call::principal_of(&m.identity) == id && m.away == away
            })
        };
        detail
            .people
            .iter()
            .flatten()
            .filter(|person| !here(&person.id, false))
            .map(|person| {
                (
                    person.clone(),
                    here(&person.id, true),
                    call.poked.get(&person.id).copied(),
                )
            })
            .collect()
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
        if self.busy || self.invalid_session || self.closed {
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
        self.confirm = None;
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
                                cx.notify();
                            });
                            // An invitation accepted, or revoked elsewhere,
                            // has no link to copy any more.
                            let open =
                                |hash: &String| detail.invites.iter().any(|i| &i.hash == hash);
                            v.links.retain(|hash, _| open(hash));
                            if v.issued
                                .as_ref()
                                .and_then(|i| i.hash.as_ref())
                                .is_some_and(|h| !open(h))
                            {
                                v.issued = None;
                            }
                            // Loaded in the call, it says who can be poked;
                            // if not, what was known of that still holds.
                            let mut detail = detail;
                            v.people.loads += 1;
                            match &detail.people {
                                Some(_) => {
                                    let call = v.connected_call(cx);
                                    if v.people.call != call {
                                        v.people = People {
                                            call,
                                            loads: v.people.loads,
                                            asks: v.people.asks,
                                            ..People::default()
                                        };
                                    }
                                    v.people.known = call.is_some();
                                }
                                None => {
                                    detail.people = v.detail.take().and_then(|d| d.people);
                                }
                            }
                            v.detail = Some(detail);
                            v.load_people(cx);
                            if created {
                                let id = room.id;
                                crate::home::with_home(cx, move |home, _, cx| {
                                    home.select_room(id.clone(), cx)
                                });
                            }
                        } else if matches!(performed, Action::Close) && !mutation_failed {
                            v.closed = true;
                            v.detail = None;
                            v.issued = None;
                            if let Some(id) = &v.id {
                                Shell::global(cx).update(cx, |s, cx| {
                                    s.store.close_room(id);
                                    s.store.save();
                                    cx.notify();
                                });
                                let id = id.clone();
                                crate::home::with_home(cx, move |home, _, cx| {
                                    home.forget_room(&id, cx)
                                });
                            }
                        }
                        let issued = reply.issued;
                        if let Some(issued) = &issued {
                            if let Some(hash) = &issued.hash {
                                v.links.insert(hash.clone(), issued.url.clone());
                            }
                            if issued.email.is_some() {
                                v.email.update(cx, |input, cx| input.set_text("", cx));
                            }
                            v.issued = Some(issued.clone());
                            v.copied = None;
                        }
                        if !mutation_failed {
                            // An invitation's card says what became of it.
                            v.notice = match performed {
                                Action::Load => Some("Room access refreshed."),
                                Action::Create => Some("Room created."),
                                Action::Keep => Some("Room kept. Its link no longer expires."),
                                Action::InviteGuest | Action::InviteMember => None,
                                Action::Revoke(_) => Some("Invitation revoked."),
                                Action::Remove(_) => Some("Access removed."),
                                Action::Close => Some("Room closed."),
                            }
                            .map(Into::into);
                            if let Action::Revoke(hash) = &performed {
                                v.links.remove(hash);
                                if v.issued.as_ref().and_then(|i| i.hash.as_ref()) == Some(hash) {
                                    v.issued = None;
                                }
                            }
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
            // "room-poke", or "room-poke=Max" for whoever's name starts so.
            poke if poke.starts_with("room-poke") => {
                let who = poke.strip_prefix("room-poke=").unwrap_or_default();
                let call = self.call.as_ref().map(|(call, _)| call.clone());
                let person = self
                    .pokeable(cx)
                    .into_iter()
                    .find(|(person, ..)| person.name.starts_with(who));
                match (person, call) {
                    (Some((person, ..)), Some(call)) => {
                        call.update(cx, |c, cx| c.poke_someone(&person.id, &person.name, cx))
                    }
                    _ => tracing::warn!("script: nobody to poke"),
                }
            }
            "room-remove" => {
                if let Some(m) = self
                    .detail
                    .as_ref()
                    .and_then(|d| d.members.iter().find(|m| !m.revoked))
                    .cloned()
                {
                    self.run(Action::Remove(m.id), cx);
                }
            }
            "room-retry-remove" => {
                if let Some(m) = self
                    .detail
                    .as_ref()
                    .and_then(|d| d.members.iter().find(|m| m.revoked))
                    .cloned()
                {
                    self.run(Action::Remove(m.id), cx);
                }
            }
            "room-revoke" => {
                if let Some(i) = self
                    .detail
                    .as_ref()
                    .and_then(|d| d.invites.first())
                    .cloned()
                {
                    self.run(Action::Revoke(i.hash), cx);
                }
            }
            "room-close" => self.run(Action::Close, cx),
            _ => {}
        }
    }
    #[cfg(feature = "snapshot")]
    fn export_test_state(&self) {
        let Ok(path) = std::env::var("CUBIE_ROOM_TEST_STATE") else {
            return;
        };
        let value = json!({"room":self.id,"kind":self.kind,"closed":self.closed,"link":self.issued.as_ref().map(|i| &i.url),"emailed":self.issued.as_ref().map(|i| i.emailed),"error":self.error,"notice":self.notice,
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
        Action::Revoke(hash) => {
            request(&format!("{path}/invites/{hash}"), Some(json!({})), "DELETE").await
        }
        Action::Remove(id) => {
            request(&format!("{path}/members/{id}"), Some(json!({})), "DELETE").await
        }
        Action::Close => request(&path, Some(json!({})), "DELETE").await,
    };
    let error = match mutation {
        Err(e) if auth::unauthorized(&e) => return Err(e),
        other => other.err().map(|e| e.to_string()),
    };
    // Removal can persist revocation even when LiveKit disconnect fails. Refresh
    // that state, keep the error and offer retry instead of claiming success.
    if matches!(action, Action::Close) {
        return Ok(Reply {
            detail: None,
            issued: None,
            mutation_error: error,
        });
    }
    if let Some(error) = error
        .as_ref()
        .filter(|_| !matches!(action, Action::Remove(_)))
    {
        anyhow::bail!("{error}");
    }
    let detail = request(&format!("/rooms/{room_id}"), None, "GET")
        .await
        .and_then(|v| serde_json::from_value::<Detail>(v).map_err(Into::into));
    match detail {
        Ok(detail) => Ok(Reply {
            detail: Some(detail),
            issued,
            mutation_error: error,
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
        let ready = !self.busy && !self.invalid_session && !self.closed;
        let mut body = div().flex().flex_col().gap(px(14.0));
        if self.invalid_session {
            body = body.child(note(
                "Sign in to the intended account, then reopen Room access.",
            ));
        } else if self.closed {
            body = body.child(heading("Room closed")).child(note(
                "The link no longer admits anyone. Your local call history is kept.",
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
            // Its name first; renaming is in Room settings, with the icon.
            body = body.child(heading(d.room.name.clone())).child(note(format!(
                "{}. {}",
                d.room.kind.label(),
                d.room.kind.description()
            )));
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
                                "Copy room address"
                            },
                            Some(Icon::Link),
                            Kind::Secondary,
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
            if d.room.kind == RoomKind::Private {
                body = body.child(note(
                    "The room address is for people who already have access.",
                ));
            }
            // In a call here: whoever can join and isn't in it can be poked.
            let pokeable = self.pokeable(cx);
            if !pokeable.is_empty() {
                body = body.child(heading("Not in the call")).child(note(
                    "A poke reaches someone who is in another call: their Cubie chimes and offers to bring them here.",
                ));
            }
            for (index, (person, away, poked)) in pokeable.into_iter().enumerate() {
                use crate::call::Poked;
                let call = self.call.as_ref().map(|(call, _)| call.clone());
                let (id, name) = (person.id.clone(), person.name.clone());
                body = body.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(10.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(div().truncate().child(person.name.clone()))
                                .child(note(match poked {
                                    Some(Poked::Reached) => {
                                        "Poked. They can join from the card by their call."
                                    }
                                    Some(Poked::NotInACall) => {
                                        "Not in a call now, so a poke can't reach them yet. Send them the room address."
                                    }
                                    _ if away => "Stepped away into another call",
                                    _ => "Can join this room",
                                })),
                        )
                        .child(
                            button(
                                ("poke", index),
                                match poked {
                                    None => "Poke",
                                    Some(Poked::Sending) => "Poking…",
                                    Some(Poked::Reached) => "Poked",
                                    Some(Poked::NotInACall) => "Not reached",
                                },
                                Some(if poked == Some(Poked::Reached) {
                                    Icon::Check
                                } else {
                                    Icon::BellRing
                                }),
                                if poked.is_none() {
                                    Kind::Primary
                                } else {
                                    Kind::Secondary
                                },
                                true,
                            )
                            .on_click(move |_, _, cx| {
                                if let Some(call) = &call {
                                    call.update(cx, |c, cx| c.poke_someone(&id, &name, cx));
                                }
                            }),
                        ),
                );
            }
            if owner && d.room.kind == RoomKind::Private {
                // By email first: Cubie sends the link. A link to send
                // yourself is the other way, asked for on purpose.
                body = body
                    .child(heading("Invite someone"))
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
            } else if !owner && d.room.kind == RoomKind::Private {
                body = body.child(note(
                    "Ask the room owner to invite someone or change access.",
                ));
            }
            if owner {
                if !d.members.is_empty() {
                    body = body.child(heading("People"));
                }
                for (index, m) in d
                    .members
                    .iter()
                    .filter(|m| m.id != d.room.owner)
                    .enumerate()
                {
                    let id = m.id.clone();
                    let confirmation = self.confirm == Some(Confirm::Remove(id.clone()));
                    body = body.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(10.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(div().truncate().child(m.name.clone()))
                                    .child(note(format!(
                                        "{}{}",
                                        if m.kind == "guest" { "Guest" } else { "Member" },
                                        if m.revoked { " · access removed" } else { "" }
                                    ))),
                            )
                            .child(
                                button(
                                    ("remove-member", index),
                                    if m.revoked {
                                        "Disconnect again"
                                    } else if confirmation {
                                        "Confirm removal"
                                    } else {
                                        "Remove"
                                    },
                                    None,
                                    if confirmation {
                                        Kind::Danger
                                    } else {
                                        Kind::Secondary
                                    },
                                    true,
                                )
                                .when(!ready, |v| v.opacity(0.45))
                                .on_click(cx.listener(
                                    move |v, _, _, cx| {
                                        if !v.busy {
                                            if confirmation
                                                || v.detail.as_ref().is_some_and(|d| {
                                                    d.members
                                                        .iter()
                                                        .any(|m| m.id == id && m.revoked)
                                                })
                                            {
                                                v.run(Action::Remove(id.clone()), cx);
                                            } else {
                                                v.confirm = Some(Confirm::Remove(id.clone()));
                                                cx.notify();
                                            }
                                        }
                                    },
                                )),
                            ),
                    );
                }
                if !d.invites.is_empty() {
                    body = body.child(heading("Not accepted yet"));
                }
                for (index, i) in d.invites.iter().enumerate() {
                    let hash = i.hash.clone();
                    body = body.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(10.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(div().truncate().child(
                                        i.email.clone().unwrap_or_else(|| "One-time link".into()),
                                    ))
                                    .child(note(format!(
                                        "{} · expires {}",
                                        if i.email.is_some() {
                                            "Invited by email"
                                        } else {
                                            "For whoever opens it first"
                                        },
                                        crate::store::day(i.expires.max(0) as u64)
                                    ))),
                            )
                            .children(self.links.get(&i.hash).cloned().map(|link| {
                                let copied = self.copied.as_ref() == Some(&link);
                                button(
                                    ("copy-invite", index),
                                    if copied { "Copied" } else { "Copy link" },
                                    Some(if copied { Icon::Check } else { Icon::Copy }),
                                    Kind::Secondary,
                                    true,
                                )
                                .on_click(cx.listener(move |v, _, _, cx| v.copy(link.clone(), cx)))
                            }))
                            .child(
                                button(
                                    ("revoke-invite", index),
                                    "Revoke",
                                    None,
                                    Kind::Secondary,
                                    true,
                                )
                                .when(!ready, |v| v.opacity(0.45))
                                .on_click(cx.listener(
                                    move |v, _, _, cx| v.run(Action::Revoke(hash.clone()), cx),
                                )),
                            ),
                    );
                }
                let confirming = self.confirm == Some(Confirm::Close);
                body=body.child(div().mt(px(12.0)).pt(px(14.0)).border_t_1().border_color(rgb(LINE)).child(button("close-room",if confirming {"Confirm: close for everyone"}else{"Close room"},Some(Icon::Trash),if confirming {Kind::Danger}else{Kind::Secondary},false).when(!ready,|v|v.opacity(0.45)).on_click(cx.listener(move|v,_,_,cx| {if !v.busy {if confirming {v.run(Action::Close,cx);}else{v.confirm=Some(Confirm::Close);cx.notify();}}}))).child(note("Closes the room and disconnects everyone. Local history stays on this computer.")));
            }
        } else {
            body = body.child(note(if self.busy {
                "Loading room…"
            } else {
                "Room details could not be loaded."
            }));
        }
        let can_refresh = self.id.is_some() && !self.invalid_session && !self.closed;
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
                    .gap(px(8.0))
                    .when(can_refresh, |v| {
                        v.child(
                            button("refresh", "Refresh", None, Kind::Secondary, false)
                                .when(!ready, |v| v.opacity(0.45))
                                .on_click(cx.listener(|v, _, _, cx| v.run(Action::Load, cx))),
                        )
                    })
                    .when(self.confirm.is_some(), |v| {
                        v.child(
                            button("cancel-confirm", "Cancel", None, Kind::Secondary, false)
                                .on_click(cx.listener(|v, _, _, cx| {
                                    v.confirm = None;
                                    cx.notify();
                                })),
                        )
                    })
                    .child(div().flex_1())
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
            (Action::Close, "DELETE", "/api/rooms/r"),
            (
                Action::Remove("guest".into()),
                "DELETE",
                "/api/rooms/r/members/guest",
            ),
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
    #[test]
    fn disconnect_failure_keeps_revoked_membership_visible_for_retry() {
        let (args, task) = server(vec![
            (
                "DELETE",
                "/api/rooms/room/members/guest",
                503,
                json!({"error":"Access revoked, but disconnection failed. Retry removal."}),
            ),
            (
                "GET",
                "/api/rooms/room",
                200,
                json!({"room":room(),"members":[{"id":"guest","name":"Guest","kind":"guest","revoked":true}],"invites":[]}),
            ),
        ]);
        let reply = crate::test_support::block_on(execute(
            &args,
            Some("room"),
            RoomKind::Private,
            "",
            "",
            &Action::Remove("guest".into()),
        ))
        .unwrap();
        assert!(reply.detail.unwrap().members[0].revoked);
        assert!(reply.mutation_error.unwrap().contains("Retry removal"));
        task.join().unwrap();
    }
}
