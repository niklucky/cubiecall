//! Home: your rooms and call history on the left, the selected call on the
//! right. Clicking a room shows its latest call; Call (or the phone on
//! hover) joins it. Opened during a call, it says so where Quick call was,
//! and joining anything else waits until you leave.

use gpui::prelude::*;
use gpui::{
    AnyElement, App, Bounds, ClipboardItem, Context, Div, Entity, FontWeight, MouseButton,
    SharedString, Stateful, Subscription, TitlebarOptions, Window, WindowBounds, WindowHandle,
    WindowOptions, div, px, rgb, size,
};

use crate::Shell;
use crate::assets::Icon;
use crate::call::{Call, Mode};
use crate::store::{self, HistoryItem, Store};
use crate::text_input::{InputEvent, TextInput};
use crate::theme::{
    BG, DANGER, FIELD, LINE, RAISED, RAISED_2, SIDE, SPEAKING, TEXT, TEXT_DIM, TEXT_FAINT,
    first_name, white,
};
use crate::timeline;
use crate::ui::{
    self, Kind, avatar, avatar_stack, button, empty_state, icon, icon_button, tooltip,
};

const SIDEBAR: f32 = 280.0;
/// How often Home asks who's in the rooms' calls.
/// How often Home asks who's in its rooms' calls, and how many of those
/// asks go by before it asks for the rooms again (their people, names and
/// images change rarely).
const PRESENCE_POLL: std::time::Duration = std::time::Duration::from_secs(20);
const ROOMS_EVERY: u32 = 15;

pub fn open(cx: &mut App) -> Option<WindowHandle<Home>> {
    let bounds = Bounds::centered(None, size(px(960.0), px(640.0)), cx);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: Some(TitlebarOptions {
            title: Some("Cubie".into()),
            appears_transparent: crate::ui::SEE_THROUGH_TITLEBAR,
            ..Default::default()
        }),
        window_min_size: Some(size(px(720.0), px(460.0))),
        ..Default::default()
    };
    cx.open_window(options, |window, cx| cx.new(|cx| Home::new(window, cx)))
        .inspect_err(|e| tracing::warn!("open home: {e:#}"))
        .ok()
}

/// Test scripts: open Join with a link with `text` typed in it.
#[cfg(feature = "snapshot")]
pub fn script_paste_link(text: &str, cx: &mut App) {
    let text = text.to_owned();
    with_home(cx, move |home, window, cx| {
        home.link_open = true;
        home.link_input.update(cx, |input, cx| {
            input.set_text(text.clone(), cx);
            input.focus(window, cx);
        });
        cx.notify();
    });
}

/// Test scripts: press Join with a link's Join.
#[cfg(feature = "snapshot")]
pub fn script_join_pasted(cx: &mut App) {
    with_home(cx, |home, _, cx| home.join_pasted(cx));
}

/// Defer window updates until the caller's entity update has finished.
pub(crate) fn with_home(
    cx: &mut App,
    mut update: impl FnMut(&mut Home, &mut Window, &mut Context<Home>) + 'static,
) {
    cx.defer(move |cx| {
        for window in cx.windows() {
            if let Some(home) = window.downcast::<Home>() {
                let _ = home.update(cx, |home, window, cx| update(home, window, cx));
            }
        }
    });
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Side {
    Rooms,
    History,
}

/// A call's page: what it left.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Transcript,
    Summary,
    Recordings,
}

/// A room's page: its calls, its people, and what was shared in it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum RoomTab {
    History,
    People,
    Files,
}

/// The selected room's participants and pending invitations, for the
/// room's People tab.
struct RoomPeople {
    room: String,
    loading: bool,
    detail: Option<crate::rooms::Detail>,
    /// Error from the last load (cleared on the next successful load).
    load_error: Option<String>,
    /// Error from a remove/revoke action (kept across background polls until
    /// another action succeeds or the user switches rooms).
    action_error: Option<String>,
    /// Pending invitation currently being revoked (hash).
    revoking: Option<String>,
    /// Member awaiting second-click confirmation before removal (principal id).
    confirm_remove: Option<String>,
    /// Member currently being removed or disconnected (principal id).
    removing: Option<String>,
    /// Revoked member IDs whose live disconnect failed in this session: kept
    /// visible with "Disconnect again" until a retry succeeds.
    failed_disconnects: std::collections::HashSet<String>,
    /// Monotonic counter so stale async responses are discarded.
    generation: u64,
}

impl RoomPeople {
    fn new(room: String, loading: bool, generation: u64) -> Self {
        Self {
            room,
            loading,
            detail: None,
            load_error: None,
            action_error: None,
            revoking: None,
            confirm_remove: None,
            removing: None,
            failed_disconnects: std::collections::HashSet::new(),
            generation,
        }
    }

    fn busy_mutating(&self) -> bool {
        self.revoking.is_some() || self.removing.is_some()
    }

    fn visible_error(&self) -> Option<&str> {
        self.action_error.as_deref().or(self.load_error.as_deref())
    }

    /// Start a reload in place for the same room without dropping in-progress
    /// confirmation, mutation error, or failed-disconnect retry rows.
    /// Returns `false` if a load or mutation is already in flight.
    fn begin_reload(&mut self, force: bool, generation: u64) -> bool {
        if self.loading || self.busy_mutating() || (!force && self.detail.is_some()) {
            return false;
        }
        self.loading = true;
        self.load_error = None;
        self.generation = generation;
        true
    }

    /// Apply a completed GET reply if its generation still matches and no
    /// mutation started meanwhile.
    fn finish_load(
        &mut self,
        generation: u64,
        result: Result<crate::rooms::Detail, String>,
    ) -> bool {
        if self.generation != generation || self.busy_mutating() {
            return false;
        }
        self.loading = false;
        match result {
            Ok(detail) => {
                // Disarm a pending removal confirmation only if that member is
                // no longer an active participant.
                if let Some(target) = self.confirm_remove.as_deref()
                    && detail
                        .participants
                        .as_ref()
                        .is_some_and(|list| !list.iter().any(|p| p.id == target))
                {
                    self.confirm_remove = None;
                }
                self.detail = Some(detail);
                self.load_error = None;
            }
            Err(e) => {
                self.load_error = Some(e);
            }
        }
        true
    }

    /// Whether a revoked membership row should be shown for retry: only when
    /// disconnecting failed in this session or the member is still in the call.
    fn show_revoked(
        &self,
        member_id: &str,
        detail: &crate::rooms::Detail,
        line: Option<&CallLine>,
    ) -> bool {
        self.failed_disconnects.contains(member_id)
            || line.is_some_and(|l| {
                l.present_ids.iter().any(|id| id == member_id)
                    || l.away_ids.iter().any(|id| id == member_id)
            })
            || detail
                .in_call
                .as_ref()
                .is_some_and(|ids| ids.iter().any(|id| id == member_id))
            || detail
                .away
                .as_ref()
                .is_some_and(|ids| ids.iter().any(|id| id == member_id))
    }
}

/// What the right pane shows: a room (saved or one-time), and one of its
/// calls (newest first), or the room itself.
#[derive(Clone, PartialEq, Eq)]
struct Selected {
    room: String,
    call: Option<usize>,
    /// That call's [`HistoryItem::key`]: a call ending in the room puts
    /// its own in front, and this finds the one shown again.
    key: Option<u64>,
}

pub struct Home {
    side: Side,
    selected: Option<Selected>,
    tab: Tab,
    room_tab: RoomTab,
    room_people: Option<RoomPeople>,
    people_generation: u64,
    /// Asking for the rooms now and then, for who's in their calls.
    _poll: gpui::Task<()>,
    /// The room settings modal, if open.
    room_settings: Option<(
        String,
        Entity<crate::room_settings::RoomSettings>,
        Subscription,
    )>,
    /// The selected call's recording, playing under its transcript.
    playback: Option<Playback>,
    account: AccountView,
    account_open: bool,
    /// "Join with a link": a field for a link someone sent, open or not.
    link_input: Entity<TextInput>,
    link_open: bool,
    _link_input: Subscription,
    _activation: Subscription,
    /// In front: Home asks the server for news only then, and as it comes
    /// to the front.
    active: bool,
    confirm_remove: Option<String>,
    /// The call you're in, if Home was opened during one.
    in_call: Option<InCall>,
    _subscription: Subscription,
    icons: crate::room_settings::RoomIcons,
    _icons_release: Subscription,
    /// Summaries being written, and speech models arriving for them.
    _summaries: [Subscription; 2],
}

/// Watching the call you're in, for Home's line about it.
struct InCall {
    line: CallLine,
    _observe: Subscription,
    _tick: gpui::Task<()>,
}

/// What Home shows of the call you're in. Kept to just that, so the call's
/// many changes (who's speaking, levels) don't draw Home again.
#[derive(Clone, PartialEq)]
struct CallLine {
    call: Entity<Call>,
    room: String,
    name: String,
    /// You first.
    people: Vec<String>,
    minutes: Option<u64>,
    /// The call window is open (else the pill).
    window: bool,
    status: crate::call::Status,
    away: bool,
    /// Distinct principal IDs actively in this call (not away).
    present_ids: Vec<String>,
    /// Distinct principal IDs connected only as away in this call.
    away_ids: Vec<String>,
    /// Sorted `(principal_id, Poked)` for active/queued pokes in this call.
    poked: Vec<(String, crate::call::Poked)>,
}

impl CallLine {
    fn of(call: &Entity<Call>, cx: &App) -> Self {
        let c = call.read(cx);
        let shell = Shell::global(cx).read(cx);
        // A saved room by the name it has here; a link joined by hand
        // only has its id until the server names it.
        let saved = shell
            .store
            .rooms
            .iter()
            .find(|r| r.id == c.room.id)
            .map(|r| r.name.clone());
        let mut present_ids: Vec<String> = Vec::new();
        let mut away_ids: Vec<String> = Vec::new();
        for member in c.members() {
            let m = member.read(cx);
            let id = crate::call::principal_of(&m.identity);
            if id.is_empty() {
                continue;
            }
            if m.away {
                away_ids.push(id.to_owned());
            } else {
                present_ids.push(id.to_owned());
            }
        }
        if c.status == crate::call::Status::Connected
            && !c.away
            && let Some(me) = &shell.principal
        {
            present_ids.push(me.id.clone());
        }
        present_ids.sort();
        present_ids.dedup();
        away_ids.retain(|id| present_ids.binary_search(id).is_err());
        away_ids.sort();
        away_ids.dedup();
        Self {
            call: call.clone(),
            room: c.room.id.clone(),
            name: match saved {
                Some(name) => name,
                None if c.room.name.is_empty() => "Call".to_owned(),
                None => c.room.name.clone(),
            },
            people: c.members().map(|m| m.read(cx).name.clone()).collect(),
            minutes: c.elapsed().map(|d| d.as_secs() / 60),
            window: c.mode == Mode::Regular,
            status: c.status.clone(),
            away: c.away,
            present_ids,
            away_ids,
            poked: c.active_pokes(),
        }
    }

    fn poke_state(&self, principal: &str) -> Option<crate::call::Poked> {
        self.poked
            .iter()
            .find(|(id, _)| id == principal)
            .map(|(_, state)| *state)
    }

    /// "12 min", for the line where Quick call was.
    fn time(&self) -> String {
        match self.minutes {
            None => "Joining…".to_owned(),
            Some(0) => "Now".to_owned(),
            Some(m) => format!("{m} min"),
        }
    }
}

/// Loading the identity for an existing credential is not an account switch.
#[derive(Default)]
struct AccountView {
    principal: Option<String>,
    session: Option<String>,
}
impl AccountView {
    fn update(&mut self, session: Option<&str>, principal: Option<&str>) -> bool {
        let replaced = self.session.as_deref() != session;
        let changed = self.session.is_some() != session.is_some()
            || principal.is_some_and(|p| self.principal.as_deref().is_some_and(|old| old != p))
            || (self.principal.is_none() && replaced);
        if replaced {
            self.session = session.map(str::to_owned);
        }
        if session.is_none() {
            self.principal = None;
        } else if let Some(p) = principal {
            self.principal = Some(p.to_owned());
        }
        changed
    }
}

/// A recording in Home's player.
struct Playback {
    player: cubie_core::player::Player,
    /// Where the recording starts in its call, ms.
    start_ms: i64,
    playing: bool,
    _tick: gpui::Task<()>,
}

impl Home {
    #[cfg(feature = "snapshot")]
    pub(crate) fn script_room_settings(
        &mut self,
        action: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if action == "room-settings" {
            if let Some(selected) = &self.selected {
                self.open_room_settings(selected.room.clone(), window, cx);
            }
        } else if let Some((_, modal, _)) = &self.room_settings {
            modal.update(cx, |modal, cx| modal.scripted(action, cx));
        }
    }

    /// Snapshot tests: on a room's page, go to its latest call.
    #[cfg(feature = "snapshot")]
    fn open_a_call(&mut self) {
        if let Some(selected) = &mut self.selected {
            selected.call.get_or_insert(0);
        }
    }

    /// Snapshot tests: `home-room=<name>` shows the page of the room whose
    /// name starts so, `home-call` the selected room's latest call,
    /// `home-history` the History list beside it, `home-people` the room's
    /// People tab, and `home-poke` / `home-poke=<name>` pokes a participant.
    #[cfg(feature = "snapshot")]
    pub fn scripted(&mut self, action: &str, cx: &mut Context<Self>) {
        if let Some(name) = action.strip_prefix("home-room=") {
            let room = Shell::global(cx)
                .read(cx)
                .store
                .rooms
                .iter()
                .find(|r| r.name.starts_with(name))
                .map(|r| r.id.clone());
            if let Some(room) = room {
                self.select_room(room, cx);
            }
        } else if action == "home-call" {
            if let Some(room) = self.selected.as_ref().map(|s| s.room.clone()) {
                self.select(room, Some(0), cx);
            }
        } else if action == "home-history" {
            self.side = Side::History;
            cx.notify();
        } else if action == "home-people" {
            if let Some(room) = self.selected.as_ref().map(|s| s.room.clone()) {
                self.select(room.clone(), None, cx);
                self.room_tab = RoomTab::People;
                self.load_room_people(&room, true, cx);
                cx.notify();
            }
        } else if let Some(who) = action.strip_prefix("home-poke") {
            let prefix = who.strip_prefix('=').unwrap_or_default();
            let Some(room_id) = self.selected.as_ref().map(|s| s.room.clone()) else {
                tracing::warn!("script: no room selected for home-poke");
                return;
            };
            let Some(detail) = self
                .room_people
                .as_ref()
                .filter(|rp| rp.room == room_id)
                .and_then(|rp| rp.detail.as_ref())
            else {
                tracing::warn!("script: room people not loaded for home-poke");
                return;
            };
            let shell = Shell::global(cx);
            let s = shell.read(cx);
            let me_id = s.principal.as_ref().map(|p| p.id.clone());
            let me_name = s.args.name.clone();
            let participants = detail.resolved_participants(s.principal.as_ref(), &me_name);
            let saved = s.store.rooms.iter().find(|r| r.id == room_id);
            let latest = s.store.calls_in(&room_id).next();
            let title = title_of(saved, latest);
            let one_time = latest.is_none_or(|i| i.one_time);
            let line = self
                .in_call
                .as_ref()
                .map(|c| &c.line)
                .filter(|l| l.room == room_id);
            let mine = me_id.as_deref() == Some(detail.room.owner.as_str());
            let target = participants.into_iter().find(|p| {
                if me_id.as_deref() == Some(p.id.as_str()) || p.kind != "user" {
                    return false;
                }
                let in_call = match line {
                    Some(l) => l.present_ids.contains(&p.id),
                    None => detail
                        .in_call
                        .as_ref()
                        .is_some_and(|ids| ids.contains(&p.id)),
                };
                let away = match line {
                    Some(l) => l.away_ids.contains(&p.id),
                    None => detail.away.as_ref().is_some_and(|ids| ids.contains(&p.id)),
                };
                let allowed = detail.room.kind != store::RoomKind::Public || mine || away;
                !in_call && allowed && (prefix.is_empty() || p.name.starts_with(prefix))
            });
            match target {
                Some(person) => {
                    Shell::global(cx).update(cx, |s, cx| {
                        s.join_and_poke(&room_id, &title, one_time, &person.id, &person.name, cx)
                    });
                }
                None => tracing::warn!("script: nobody to poke in home-people"),
            }
        }
    }

    /// Snapshot tests: show the selected call's recordings.
    #[cfg(feature = "snapshot")]
    pub fn show_recordings(&mut self, cx: &mut Context<Self>) {
        self.open_a_call();
        self.tab = Tab::Recordings;
        cx.notify();
    }

    /// Snapshot tests: the Summary tab.
    #[cfg(feature = "snapshot")]
    pub fn show_summary(&mut self, cx: &mut Context<Self>) {
        self.open_a_call();
        self.tab = Tab::Summary;
        cx.notify();
    }

    /// Snapshot tests: press Summarize on the selected call.
    #[cfg(feature = "snapshot")]
    pub fn summarize(&mut self, cx: &mut Context<Self>) {
        let shell = Shell::global(cx);
        let key = self.selected.as_ref().and_then(|sel| {
            calls(&shell.read(cx).store, &sel.room)
                .get(sel.call?)
                .map(|i| crate::summaries::key_of(i))
        });
        if let Some(key) = key {
            crate::summaries::Summaries::global(cx).update(cx, |s, cx| s.start(key, cx));
        }
    }

    /// Snapshot tests: play the selected call from its first line.
    #[cfg(feature = "snapshot")]
    pub fn play_first_line(&mut self, cx: &mut Context<Self>) {
        let shell = Shell::global(cx);
        let item = self.selected.as_ref().and_then(|sel| {
            calls(&shell.read(cx).store, &sel.room)
                .get(sel.call?)
                .map(|i| (*i).clone())
        });
        if let Some(item) = item {
            let at = item.transcript.first().map_or(0, |l| l.at_ms);
            self.play_from(&item.recordings, at, cx);
        }
    }

    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let summaries = crate::summaries::Summaries::global(cx);
        let models = crate::models::Models::global(cx);
        let watch_summaries = [
            cx.observe(&summaries, |_, _, cx| cx.notify()),
            cx.observe(&models, |_, _, cx| cx.notify()),
        ];
        let link_input =
            cx.new(|cx| TextInput::new("", "Paste a call link", cx).with_max_len(2048));
        let link_events =
            cx.subscribe_in(&link_input, window, |this, _, event, _, cx| match event {
                InputEvent::Submit => this.join_pasted(cx),
                InputEvent::Cancel => this.close_link(cx),
                InputEvent::Changed => cx.notify(),
            });
        let shell = Shell::global(cx);
        let store = &shell.read(cx).store;
        let call = shell.read(cx).call();
        let call_room = call
            .as_ref()
            .map(|c| c.read(cx).room.id.clone())
            .filter(|id| store.rooms.iter().any(|r| &r.id == id));
        // Open on the room you're in, else the latest call's room (or
        // the call, if its room isn't in your list), else the first room.
        let (side, selected) = match (call_room, store.history.first()) {
            (Some(room), _) => (
                Side::Rooms,
                Some(Selected {
                    room,
                    call: None,
                    key: None,
                }),
            ),
            (None, Some(item)) => {
                let saved = store.rooms.iter().any(|r| r.id == item.room_id);
                (
                    if saved { Side::Rooms } else { Side::History },
                    Some(Selected {
                        room: item.room_id.clone(),
                        call: (!saved).then_some(0),
                        key: (!saved).then(|| item.key()),
                    }),
                )
            }
            (None, None) => (
                Side::Rooms,
                store.rooms.first().map(|r| Selected {
                    room: r.id.clone(),
                    call: None,
                    key: None,
                }),
            ),
        };
        let mut home = Self {
            _summaries: watch_summaries,
            link_input,
            link_open: false,
            _link_input: link_events,
            side,
            selected,
            tab: Tab::Transcript,
            room_tab: RoomTab::History,
            room_people: None,
            people_generation: 0,
            _poll: cx.spawn(async move |this, cx| {
                for tick in 0u32.. {
                    let alive = this.update(cx, |this, cx| {
                        if !this.active {
                            return;
                        }
                        Shell::global(cx).update(cx, |shell, cx| {
                            if tick > 0 && tick % ROOMS_EVERY == 0 {
                                shell.refresh_rooms(cx);
                            }
                            shell.refresh_presence(cx);
                        });
                        if this.room_tab == RoomTab::People
                            && let Some(Selected {
                                room, call: None, ..
                            }) = &this.selected
                        {
                            let room = room.clone();
                            this.load_room_people(&room, true, cx);
                        }
                    });
                    if alive.is_err() {
                        break;
                    }
                    cx.background_executor().timer(PRESENCE_POLL).await;
                }
            }),
            room_settings: None,
            icons: Default::default(),
            _icons_release: cx.on_release(|this, cx| {
                crate::room_settings::release_icons(this.icons.clear(), cx);
            }),
            playback: None,
            confirm_remove: None,
            in_call: None,
            account_open: false,
            active: true,
            _activation: cx.observe_window_activation(window, |this, window, cx| {
                this.active = window.is_window_active();
                if this.active {
                    Shell::global(cx).update(cx, |shell, cx| shell.refresh_account(cx));
                    if this.room_tab == RoomTab::People
                        && let Some(Selected {
                            room, call: None, ..
                        }) = &this.selected
                    {
                        let room = room.clone();
                        this.load_room_people(&room, true, cx);
                    }
                }
            }),
            account: AccountView {
                principal: store.rooms_principal.clone(),
                session: shell.read(cx).args.session.clone(),
            },
            _subscription: cx.observe(&shell, |this, shell, cx| {
                let s = shell.read(cx);
                if this.account.update(
                    s.args.session.as_deref(),
                    s.principal.as_ref().map(|p| p.id.as_str()),
                ) {
                    this.confirm_remove = None;
                    this.selected = None;
                    this.room_settings = None;
                    this.playback = None;
                    this.side = Side::Rooms;
                    this.tab = Tab::Transcript;
                    this.room_tab = RoomTab::History;
                    this.room_people = None;
                }
                if let Some(sel) = &mut this.selected
                    && let (Some(_), Some(key)) = (sel.call, sel.key.filter(|k| *k > 0))
                {
                    let at = shell
                        .read(cx)
                        .store
                        .calls_in(&sel.room)
                        .position(|i| i.key() == key);
                    sel.call = at;
                    // Gone from history (the oldest go): back to its room,
                    // or, for a room only its calls kept (a quick call)
                    // with none left, to the first room.
                    if at.is_none() {
                        sel.key = None;
                        this.playback = None;
                        let store = &shell.read(cx).store;
                        if !store.rooms.iter().any(|r| r.id == sel.room)
                            && store.calls_in(&sel.room).next().is_none()
                        {
                            this.selected = None;
                        }
                    }
                }
                if this.selected.is_none()
                    && let Some(room) = shell.read(cx).store.rooms.first()
                {
                    this.selected = Some(Selected {
                        room: room.id.clone(),
                        call: None,
                        key: None,
                    });
                }
                this.watch_call(shell.read(cx).call(), cx);
                cx.notify();
            }),
        };
        home.watch_call(call, cx);
        home
    }

    /// Follow the call you're in, or stop when it's over.
    fn watch_call(&mut self, call: Option<Entity<Call>>, cx: &mut Context<Self>) {
        if self.in_call.as_ref().map(|c| &c.line.call) == call.as_ref() {
            // Same call; its room may have been renamed here.
            if let Some(call) = call {
                self.refresh_call(&call, cx);
            }
            return;
        }
        self.in_call = call.map(|call| InCall {
            line: CallLine::of(&call, cx),
            _observe: cx.observe(&call, |this, call, cx| this.refresh_call(&call, cx)),
            // Minutes go by without the call changing.
            _tick: cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor()
                        .timer(std::time::Duration::from_secs(10))
                        .await;
                    let alive = this.update(cx, |this, cx| {
                        if let Some(call) = this.in_call.as_ref().map(|c| c.line.call.clone()) {
                            this.refresh_call(&call, cx);
                        }
                    });
                    if alive.is_err() {
                        break;
                    }
                }
            }),
        });
    }

    fn refresh_call(&mut self, call: &Entity<Call>, cx: &mut Context<Self>) {
        let line = CallLine::of(call, cx);
        if let Some(in_call) = &mut self.in_call
            && in_call.line != line
        {
            in_call.line = line;
            cx.notify();
        }
    }

    /// The call you just left, as when Home opens after one.
    pub fn select_latest(&mut self, cx: &mut Context<Self>) {
        let store = &Shell::global(cx).read(cx).store;
        let Some(item) = store.history.first() else {
            return;
        };
        let room = item.room_id.clone();
        self.side = if store.rooms.iter().any(|r| r.id == room) {
            Side::Rooms
        } else {
            Side::History
        };
        // The call just ended took index 0 of its room, which may be where
        // Home already was: start over, or the last call's player stays.
        self.selected = None;
        self.select(room, Some(0), cx);
    }

    pub fn forget_room(&mut self, id: &str, cx: &mut Context<Self>) {
        if self
            .room_settings
            .as_ref()
            .is_some_and(|(room, _, _)| room == id)
        {
            self.room_settings = None;
        }
        if self.room_people.as_ref().is_some_and(|rp| rp.room == id) {
            self.room_people = None;
        }
        if self.selected.as_ref().is_some_and(|s| s.room == id) {
            self.selected = None;
            self.playback = None;
            self.side = Side::Rooms;
            cx.notify();
        }
    }

    /// Apply fresh room detail loaded elsewhere (e.g. Invite modal).
    pub(crate) fn apply_room_detail(
        &mut self,
        detail: &crate::rooms::Detail,
        cx: &mut Context<Self>,
    ) {
        let room_id = &detail.room.id;
        if let Some(rp) = &mut self.room_people
            && &rp.room == room_id
        {
            if rp.busy_mutating() {
                return;
            }
            self.people_generation += 1;
            rp.generation = self.people_generation;
            rp.loading = false;
            rp.detail = Some(detail.clone());
            rp.load_error = None;
            cx.notify();
        } else if self
            .selected
            .as_ref()
            .is_some_and(|s| &s.room == room_id && s.call.is_none())
        {
            self.people_generation += 1;
            let mut rp = RoomPeople::new(room_id.clone(), false, self.people_generation);
            rp.detail = Some(detail.clone());
            self.room_people = Some(rp);
            cx.notify();
        }
    }

    /// Fetch the selected room's participants, live call presence and pending
    /// invitations for the room's People tab.
    fn load_room_people(&mut self, room_id: &str, force: bool, cx: &mut Context<Self>) {
        let args = Shell::global(cx).read(cx).args.clone();
        if args.session.is_none() {
            self.room_people = None;
            cx.notify();
            return;
        }
        let next_gen = self.people_generation + 1;
        if let Some(rp) = &mut self.room_people
            && rp.room == room_id
        {
            if !rp.begin_reload(force, next_gen) {
                return;
            }
            self.people_generation = next_gen;
        } else {
            self.people_generation = next_gen;
            self.room_people = Some(RoomPeople::new(room_id.to_owned(), true, next_gen));
        }
        let generation = self.people_generation;
        cx.notify();
        let room = room_id.to_owned();
        cx.spawn(async move |this, cx| {
            let result = crate::auth::request(
                &args.server,
                args.session.as_deref(),
                &format!("/rooms/{room}"),
                None,
                "GET",
            )
            .await
            .and_then(|v| Ok(serde_json::from_value::<crate::rooms::Detail>(v)?));
            let _ = this.update(cx, |this, cx| {
                if Shell::global(cx).read(cx).args.session != args.session {
                    return;
                }
                let Some(rp) = &mut this.room_people else {
                    return;
                };
                if rp.room != room || rp.generation != generation || rp.busy_mutating() {
                    return;
                }
                match result {
                    Ok(detail) => {
                        rp.finish_load(generation, Ok(detail));
                    }
                    Err(e) => {
                        let recovered = Shell::global(cx)
                            .update(cx, |s, cx| s.recover_auth(&e, args.session.as_deref(), cx));
                        if recovered {
                            rp.loading = false;
                        } else {
                            rp.finish_load(generation, Err(format!("Couldn't load people: {e}")));
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn revoke_invite(&mut self, room_id: String, hash: String, cx: &mut Context<Self>) {
        let Some(rp) = &mut self.room_people else {
            return;
        };
        if rp.room != room_id || rp.busy_mutating() {
            return;
        }
        let args = Shell::global(cx).read(cx).args.clone();
        if args.session.is_none() {
            return;
        }
        self.people_generation += 1;
        let generation = self.people_generation;
        rp.generation = generation;
        rp.loading = false;
        rp.revoking = Some(hash.clone());
        rp.action_error = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = crate::auth::request(
                &args.server,
                args.session.as_deref(),
                &format!("/rooms/{room_id}/invites/{hash}"),
                None,
                "DELETE",
            )
            .await;
            let _ = this.update(cx, |this, cx| {
                if Shell::global(cx).read(cx).args.session != args.session {
                    return;
                }
                let Some(rp) = &mut this.room_people else {
                    return;
                };
                if rp.room != room_id || rp.generation != generation {
                    return;
                }
                rp.revoking = None;
                match result {
                    Ok(_) => {
                        if let Some(detail) = &mut rp.detail {
                            detail.invites.retain(|i| i.hash != hash);
                        }
                        rp.action_error = None;
                        this.load_room_people(&room_id, true, cx);
                        Shell::global(cx).update(cx, |s, cx| s.refresh_rooms(cx));
                    }
                    Err(e) => {
                        let recovered = Shell::global(cx)
                            .update(cx, |s, cx| s.recover_auth(&e, args.session.as_deref(), cx));
                        if !recovered {
                            rp.action_error = Some(format!("Couldn't revoke invitation: {e}"));
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn remove_member(&mut self, room_id: String, member_id: String, cx: &mut Context<Self>) {
        let Some(rp) = &mut self.room_people else {
            return;
        };
        if rp.room != room_id || rp.busy_mutating() {
            return;
        }
        let args = Shell::global(cx).read(cx).args.clone();
        if args.session.is_none() {
            return;
        }
        self.people_generation += 1;
        let generation = self.people_generation;
        rp.generation = generation;
        rp.loading = false;
        rp.confirm_remove = None;
        rp.removing = Some(member_id.clone());
        rp.action_error = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = crate::auth::request(
                &args.server,
                args.session.as_deref(),
                &format!("/rooms/{room_id}/members/{member_id}"),
                Some(serde_json::json!({})),
                "DELETE",
            )
            .await;
            // Access may have been revoked even when LiveKit disconnect failed:
            // reload room detail either way so a revoked member stays visible
            // with "Disconnect again".
            let refreshed = if result.as_ref().is_err_and(crate::auth::unauthorized) {
                None
            } else {
                crate::auth::request(
                    &args.server,
                    args.session.as_deref(),
                    &format!("/rooms/{room_id}"),
                    None,
                    "GET",
                )
                .await
                .ok()
                .and_then(|v| serde_json::from_value::<crate::rooms::Detail>(v).ok())
            };
            let _ = this.update(cx, |this, cx| {
                if Shell::global(cx).read(cx).args.session != args.session {
                    return;
                }
                let Some(rp) = &mut this.room_people else {
                    return;
                };
                if rp.room != room_id || rp.generation != generation {
                    return;
                }
                rp.removing = None;
                if let Some(detail) = refreshed {
                    rp.detail = Some(detail);
                    rp.load_error = None;
                }
                match result {
                    Ok(_) => {
                        rp.failed_disconnects.remove(&member_id);
                        rp.action_error = None;
                        Shell::global(cx).update(cx, |s, cx| s.refresh_rooms(cx));
                    }
                    Err(e) => {
                        let recovered = Shell::global(cx)
                            .update(cx, |s, cx| s.recover_auth(&e, args.session.as_deref(), cx));
                        if !recovered {
                            rp.failed_disconnects.insert(member_id);
                            rp.action_error = Some(e.to_string());
                            Shell::global(cx).update(cx, |s, cx| s.refresh_rooms(cx));
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn select_room(&mut self, room: String, cx: &mut Context<Self>) {
        self.side = Side::Rooms;
        self.select(room, None, cx);
    }

    /// Show a room's page (`call: None`) or one of its calls.
    fn select(&mut self, room: String, call: Option<usize>, cx: &mut Context<Self>) {
        let key = call.and_then(|n| {
            let shell = Shell::global(cx).read(cx);
            shell.store.calls_in(&room).nth(n).map(HistoryItem::key)
        });
        let selected = Selected { room, call, key };
        if self.selected.as_ref() != Some(&selected) {
            let other_room = self
                .selected
                .as_ref()
                .is_none_or(|s| s.room != selected.room);
            self.confirm_remove = None;
            self.selected = Some(selected);
            self.tab = Tab::Transcript;
            if other_room {
                self.room_tab = RoomTab::History;
                self.room_settings = None;
                self.room_people = None;
            }
            self.playback = None;
            cx.notify();
        }
    }

    /// Play the call from `at_ms` (since it connected), in the recording
    /// that holds that moment, or from the start of the first.
    fn play_from(
        &mut self,
        recordings: &[store::RecordingFile],
        at_ms: i64,
        cx: &mut Context<Self>,
    ) {
        let Some(rec) = recordings
            .iter()
            .find(|r| r.covers(at_ms))
            .or_else(|| recordings.first())
        else {
            return;
        };
        if self
            .playback
            .as_ref()
            .is_none_or(|p| p.player.path() != rec.path)
        {
            let Some(player) = cubie_core::player::Player::open(&rec.path) else {
                return;
            };
            // Follows the sound, and notices when it ends.
            let tick = cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(250))
                        .await;
                    let alive = this.update(cx, |home, cx| {
                        if let Some(p) = &mut home.playback {
                            let playing = p.player.is_playing();
                            if playing || p.playing != playing {
                                p.playing = playing;
                                cx.notify();
                            }
                        }
                    });
                    if alive.is_err() {
                        break;
                    }
                }
            });
            self.playback = Some(Playback {
                player,
                start_ms: rec.start_ms(),
                playing: false,
                _tick: tick,
            });
        }
        if let Some(p) = &mut self.playback {
            let offset = (at_ms - p.start_ms).max(0) as u64;
            p.player.seek(std::time::Duration::from_millis(offset));
            p.player.play();
            p.playing = true;
        }
        cx.notify();
    }

    fn toggle_play(&mut self, recordings: &[store::RecordingFile], cx: &mut Context<Self>) {
        match &mut self.playback {
            Some(p) if p.player.is_playing() => {
                p.player.pause();
                p.playing = false;
            }
            Some(p) => {
                p.player.play();
                p.playing = true;
            }
            None => {
                let start = recordings.first().map_or(0, |r| r.start_ms());
                self.play_from(recordings, start, cx);
            }
        }
        cx.notify();
    }

    /// Where the player is, in its call's time.
    fn playing_at(&self) -> Option<i64> {
        let p = self.playback.as_ref()?;
        Some(p.start_ms + p.player.position().as_millis() as i64)
    }

    /// Under the transcript: ▶, the time, and a bar to jump along.
    fn player_bar(&self, item: &HistoryItem, cx: &mut Context<Self>) -> Div {
        let (playing, position, duration) = match &self.playback {
            Some(p) => (p.playing, p.player.position(), p.player.duration()),
            None => (
                false,
                std::time::Duration::ZERO,
                item.recordings
                    .first()
                    .map(|r| std::time::Duration::from_secs(r.duration_secs)),
            ),
        };
        let total = duration.unwrap_or_default().as_secs_f32().max(0.001);
        let done = (position.as_secs_f32() / total).clamp(0.0, 1.0);
        let recordings = item.recordings.clone();
        // A hundred slices: click one to go there.
        let slices: Vec<_> = (0..100usize)
            .map(|i| {
                let recordings = recordings.clone();
                let at = i as f32 / 100.0;
                div()
                    .id(("seek", i))
                    .flex_1()
                    .h_full()
                    .cursor_pointer()
                    .bg(if at < done {
                        rgb(TEXT_DIM)
                    } else {
                        rgb(RAISED_2)
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let start = this
                            .playback
                            .as_ref()
                            .map(|p| p.start_ms)
                            .or_else(|| recordings.first().map(|r| r.start_ms()))
                            .unwrap_or(0);
                        this.play_from(&recordings, start + (at * total * 1000.0) as i64, cx);
                    }))
            })
            .collect();
        let play_recordings = item.recordings.clone();
        div()
            .flex_none()
            .h(px(52.0))
            .px(px(28.0))
            .flex()
            .items_center()
            .gap(px(12.0))
            .border_t_1()
            .border_color(rgb(LINE))
            .child(
                ui::round_button(
                    "play",
                    if playing { Icon::Pause } else { Icon::Play },
                    32.0,
                    ui::Tone::Plain,
                )
                .on_click(
                    cx.listener(move |this, _, _, cx| this.toggle_play(&play_recordings, cx)),
                ),
            )
            .child(
                div()
                    .flex_none()
                    .w(px(96.0))
                    .text_size(px(12.0))
                    .text_color(rgb(TEXT_DIM))
                    .child(format!(
                        "{} / {}",
                        crate::capsule::clock(position),
                        crate::capsule::clock(duration.unwrap_or_default())
                    )),
            )
            .child(
                div()
                    .flex_1()
                    .h(px(6.0))
                    .rounded_full()
                    .overflow_hidden()
                    .flex()
                    .children(slices),
            )
    }

    fn new_room(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        crate::rooms::open(None, cx);
    }

    pub(crate) fn open_room_settings(
        &mut self,
        room: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let saved = Shell::global(cx)
            .read(cx)
            .store
            .rooms
            .iter()
            .find(|r| r.id == room)
            .cloned();
        let Some(saved) = saved else {
            return;
        };
        let modal = cx.new(|cx| crate::room_settings::RoomSettings::new(saved, window, cx));
        let subscription = cx.subscribe_in(
            &modal,
            window,
            |this, _, _: &crate::room_settings::Closed, _, cx| {
                this.room_settings = None;
                cx.notify();
            },
        );
        self.room_settings = Some((room, modal, subscription));
        cx.notify();
    }
}

/// The calls in a room, newest first.
fn calls<'a>(store: &'a Store, room: &'a str) -> Vec<&'a HistoryItem> {
    store.calls_in(room).collect()
}

/// "Quick call with Lee", "Quick call".
fn quick_title(item: Option<&HistoryItem>) -> String {
    match item.and_then(|i| i.people.first()) {
        Some(name) => format!("Quick call with {}", first_name(name)),
        None => "Quick call".into(),
    }
}

/// Date, time and length: "Today 10:02 · 32 min".
fn when(item: &HistoryItem, short: bool) -> String {
    if item.started == 0 {
        return "Didn't connect".into();
    }
    let day = if short {
        store::day_short(item.started)
    } else {
        store::day(item.started)
    };
    format!(
        "{day} {} · {}",
        store::clock(item.started),
        store::duration(item.duration_secs)
    )
}

impl Render for Home {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let removed = {
            let shell = Shell::global(cx);
            self.icons.sync(&shell.read(cx).store.rooms)
        };
        crate::room_settings::release_icons(removed, cx);
        div()
            .relative()
            .size_full()
            .flex()
            .bg(rgb(BG))
            .text_color(rgb(TEXT))
            .text_size(px(13.0))
            .child(self.sidebar(cx))
            .child(self.detail(cx))
            .when_some(self.room_settings.as_ref(), |el, (_, modal, _)| {
                el.child(
                    div()
                        .absolute()
                        .inset_0()
                        .bg(gpui::black().opacity(0.5))
                        .flex()
                        .items_center()
                        .justify_center()
                        .occlude()
                        .child(
                            div()
                                .w(px(400.0))
                                .max_h_full()
                                .id("room-settings-scroll")
                                .overflow_y_scroll()
                                .p(px(24.0))
                                .bg(rgb(BG))
                                .border_1()
                                .border_color(rgb(LINE))
                                .rounded(px(20.0))
                                .child(modal.clone()),
                        ),
                )
            })
    }
}

impl Home {
    fn sidebar(&self, cx: &mut Context<Self>) -> Div {
        let shell = Shell::global(cx);
        let s = shell.read(cx);
        let store = &s.store;
        let me = s.args.name.clone();
        let line = self.in_call.as_ref().map(|c| &c.line);

        let list: Vec<AnyElement> = match self.side {
            Side::Rooms => {
                let mut rows: Vec<AnyElement> = store
                    .rooms
                    .iter()
                    .enumerate()
                    .map(|(ix, room)| {
                        let latest = store.calls_in(&room.id).next();
                        let recent =
                            latest.map_or_else(|| "No calls yet".to_owned(), |i| when(i, true));
                        // The room's type is on its page; here, its last call.
                        let meta = if room.owner.is_empty() {
                            format!("Saved link · {recent}")
                        } else {
                            recent
                        };
                        let selected = self.selected.as_ref().is_some_and(|s| s.room == room.id);
                        let id = room.id.clone();
                        let join = room.id.clone();
                        // Who's in its call now: in it yourself, you know best.
                        let live = match line {
                            Some(line) if line.room == room.id => line.people.len(),
                            _ => room.live_now(now_secs()).map_or(0, |l| l.count),
                        };
                        let counts = div()
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .children(room.people().map(|n| {
                                count_badge(("people", ix), Icon::Users, n as usize, false)
                                    .tooltip(tooltip(people_tooltip(n, room.invited)))
                            }))
                            .when(live > 0, |el| {
                                el.child(
                                    count_badge(("live", ix), Icon::Phone, live, true).tooltip(
                                        tooltip(format!(
                                            "In the call now: {}",
                                            match line {
                                                Some(line) if line.room == room.id => people_line(
                                                    line.people.get(1..).unwrap_or_default()
                                                ),
                                                _ => room
                                                    .live_now(now_secs())
                                                    .map(live_line)
                                                    .unwrap_or_default(),
                                            }
                                        )),
                                    ),
                                )
                            });
                        row(("room", ix), selected)
                            .child(room_face(
                                self.icons.get(&room.id),
                                avatar(&room.name, 36.0),
                                36.0,
                            ))
                            .child(row_text(room.name.clone(), meta))
                            .child(match line {
                                // In a call: no phones.
                                Some(_) => counts.into_any_element(),
                                // The phone takes the counts' place on hover.
                                None => div()
                                    .relative()
                                    .flex_none()
                                    .min_w(px(28.0))
                                    .h(px(28.0))
                                    .flex()
                                    .items_center()
                                    .justify_end()
                                    .child(counts.group_hover("row", |s| s.invisible()))
                                    .child(
                                        icon_button(("call-room", ix), Icon::Phone, 28.0)
                                            .absolute()
                                            .right_0()
                                            .top_0()
                                            .invisible()
                                            .group_hover("row", |s| s.visible())
                                            // It covers the counts: say who's there.
                                            .tooltip(tooltip(match room.live_now(now_secs()) {
                                                Some(l) => {
                                                    format!("Join {}", live_line(l))
                                                }
                                                None => "Start a call".to_owned(),
                                            }))
                                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                cx.stop_propagation()
                                            })
                                            .on_click(move |_, _, cx| {
                                                Shell::global(cx)
                                                    .update(cx, |s, cx| s.join_saved(&join, cx))
                                            }),
                                    )
                                    .into_any_element(),
                            })
                            .on_click(
                                cx.listener(move |this, _, _, cx| {
                                    this.select(id.clone(), None, cx)
                                }),
                            )
                            .into_any_element()
                    })
                    .collect();
                if rows.is_empty() {
                    rows.push(
                        div()
                            .px(px(8.0))
                            .py(px(10.0))
                            .text_size(px(12.0))
                            .text_color(rgb(TEXT_FAINT))
                            .child("No rooms yet. + makes one you can come back to.")
                            .into_any_element(),
                    );
                }
                rows
            }
            Side::History => {
                let mut rows: Vec<AnyElement> = Vec::new();
                let mut last_day = String::new();
                let mut per_room: Vec<(&str, usize)> = Vec::new();
                for (ix, item) in store.history.iter().take(100).enumerate() {
                    let day = if item.started == 0 {
                        "Didn't connect".to_owned()
                    } else {
                        store::day(item.started)
                    };
                    if day != last_day {
                        rows.push(day_heading(day.clone()).into_any_element());
                        last_day = day;
                    }
                    // Which of its room's calls this is.
                    let nth = match per_room.iter_mut().find(|(r, _)| *r == item.room_id) {
                        Some((_, n)) => {
                            *n += 1;
                            *n
                        }
                        None => {
                            per_room.push((&item.room_id, 0));
                            0
                        }
                    };
                    let saved = store.rooms.iter().find(|r| r.id == item.room_id);
                    let title = match saved {
                        Some(room) => room.name.clone(),
                        None if item.one_time => quick_title(Some(item)),
                        None => item.room_name.clone(),
                    };
                    let meta = if item.started == 0 {
                        "Didn't connect".to_owned()
                    } else {
                        format!(
                            "{} · {} · {}",
                            store::clock(item.started),
                            store::duration(item.duration_secs),
                            match item.people.len() {
                                0 => "just you".to_owned(),
                                n => format!("{} people", n + 1),
                            }
                        )
                    };
                    let selected = self
                        .selected
                        .as_ref()
                        .is_some_and(|s| s.room == item.room_id && s.call == Some(nth));
                    let room = item.room_id.clone();
                    rows.push(
                        row(("call", ix), selected)
                            .child(room_face(
                                self.icons.get(&item.room_id),
                                avatar(&title, 36.0),
                                36.0,
                            ))
                            .child(row_text(title, meta))
                            .when(!item.transcript.is_empty(), |el| {
                                el.child(icon(Icon::Captions, 12.0, rgb(TEXT_FAINT)))
                            })
                            .when(!item.recordings.is_empty(), |el| {
                                el.child(icon(Icon::CircleDot, 12.0, rgb(TEXT_FAINT)))
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.select(room.clone(), Some(nth), cx)
                            }))
                            .into_any_element(),
                    );
                }
                if rows.is_empty() {
                    rows.push(
                        div()
                            .px(px(8.0))
                            .py(px(10.0))
                            .text_size(px(12.0))
                            .text_color(rgb(TEXT_FAINT))
                            .child("No calls yet.")
                            .into_any_element(),
                    );
                }
                rows
            }
        };

        let segment = |id: &'static str, side: Side, label: &'static str| {
            let on = self.side == side;
            div()
                .id(id)
                .flex_1()
                .h(px(24.0))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(6.0))
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .cursor_pointer()
                .when(on, |el| el.bg(rgb(RAISED_2)).text_color(rgb(TEXT)))
                .when(!on, |el| {
                    el.text_color(rgb(TEXT_DIM))
                        .hover(|s| s.text_color(rgb(TEXT)))
                })
                .child(label)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.side = side;
                    cx.notify();
                }))
        };

        div()
            .w(px(SIDEBAR))
            .h_full()
            .flex_none()
            .flex()
            .flex_col()
            .bg(rgb(SIDE))
            .border_r_1()
            .border_color(rgb(LINE))
            .child(
                div()
                    .h(px(52.0))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_end()
                    .px(px(12.0))
                    .child(match line {
                        Some(line) => call_status(line).into_any_element(),
                        None => button("quick", "Quick call", Some(Icon::Zap), Kind::Primary, true)
                            .tooltip(tooltip(
                                "Start a 1-to-1 call; unused links expire after 24 hours",
                            ))
                            .on_click(|_, _, cx| {
                                Shell::global(cx).update(cx, |s, cx| s.quick_call(cx))
                            })
                            .into_any_element(),
                    }),
            )
            .when(s.store.has_hidden_rooms(), |v| {
                v.child(
                    button(
                        "restore-rooms",
                        "Restore hidden rooms",
                        None,
                        Kind::Secondary,
                        true,
                    )
                    .on_click(|_, _, cx| {
                        Shell::global(cx).update(cx, |s, cx| {
                            s.store.restore_hidden_rooms();
                            s.store.save();
                            s.refresh_account(cx);
                            cx.notify();
                        })
                    }),
                )
            })
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .pl(px(12.0))
                    .pr(px(10.0))
                    .pb(px(6.0))
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .p(px(2.0))
                            .rounded(px(8.0))
                            .bg(rgb(FIELD))
                            .border_1()
                            .border_color(white(0.06))
                            .child(segment("side-rooms", Side::Rooms, "Rooms"))
                            .child(segment("side-history", Side::History, "History")),
                    )
                    .child(
                        icon_button("join-link", Icon::Link, 28.0)
                            .tooltip(tooltip("Join with a link"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                if this.link_open {
                                    this.close_link(cx);
                                } else {
                                    this.link_open = true;
                                    this.link_input
                                        .update(cx, |input, cx| input.focus(window, cx));
                                    cx.notify();
                                }
                            })),
                    )
                    .child(
                        icon_button("new-room", Icon::Plus, 28.0)
                            .tooltip(tooltip("New room"))
                            .on_click(cx.listener(|this, _, window, cx| this.new_room(window, cx))),
                    ),
            )
            .when(self.link_open, |el| {
                el.child(self.link_panel(line.is_some(), cx))
            })
            .when(self.account_open || !s.auth_message.is_empty(), |el| {
                el.child(
                    div()
                        .px(px(12.0))
                        .py(px(6.0))
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .when(s.args.session.is_none(), |el| {
                            el.child(
                                button("sign-in", "Sign in", None, Kind::Secondary, true)
                                    .when(s.room_creation.pending(), |button| button.opacity(0.45))
                                    .on_click(|_, _, cx| {
                                        Shell::global(cx).update(cx, |s, cx| s.sign_in(None, cx))
                                    }),
                            )
                        })
                        .when(s.args.session.is_some(), |el| {
                            el.child(
                                button(
                                    "edit-name",
                                    "Change your name",
                                    None,
                                    Kind::Secondary,
                                    true,
                                )
                                .on_click(|_, _, cx| crate::onboarding::open_profile(cx)),
                            )
                            .child(match line {
                                Some(_) => held(
                                    "sign-out",
                                    "Sign out",
                                    None,
                                    Kind::Secondary,
                                    true,
                                    "Leave the call to sign out",
                                ),
                                None => button("sign-out", "Sign out", None, Kind::Secondary, true)
                                    .on_click(|_, _, cx| {
                                        Shell::global(cx).update(cx, |s, cx| s.sign_out(cx))
                                    }),
                            })
                        })
                        .when(!s.auth_message.is_empty(), |el| {
                            el.child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(rgb(TEXT_DIM))
                                    .child(s.auth_message.clone()),
                            )
                        }),
                )
            })
            .child(
                div()
                    .id("list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px(px(8.0))
                    .pt(px(4.0))
                    .pb(px(8.0))
                    .children(list),
            )
            .child(
                div()
                    .id("me")
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .pl(px(14.0))
                    .pr(px(10.0))
                    .py(px(10.0))
                    .border_t_1()
                    .border_color(rgb(LINE))
                    .child(avatar(&me, 26.0))
                    .child(row_text(
                        me.clone(),
                        match &s.principal {
                            Some(p) => p.email.clone().unwrap_or_else(|| "Signed in".into()),
                            None if s.args.session.is_some() => "Signed in".into(),
                            None => "Signed out".into(),
                        },
                    ))
                    .child(
                        icon_button("edit-me", Icon::Pencil, 28.0)
                            .tooltip(tooltip("Account"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.account_open = !this.account_open;
                                if !this.account_open {
                                    Shell::global(cx).update(cx, |s, _| s.auth_message.clear());
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        icon_button("settings", Icon::Settings, 28.0)
                            .tooltip(tooltip(if cfg!(windows) {
                                "Settings (Ctrl+,)"
                            } else {
                                "Settings (⌘,)"
                            }))
                            .on_click(|_, _, cx| crate::settings::open(cx)),
                    ),
            )
    }

    /// A field for a link someone sent: the site's (`https://…/?room=…`, an
    /// invitation) or the app's (`cubie://…`), alone or in their message.
    fn link_panel(&self, in_call: bool, cx: &Context<Self>) -> Div {
        let text = self.link_input.read(cx).text().trim().to_owned();
        let link = Shell::global(cx).read(cx).find_link(&text);
        let join = if in_call {
            held(
                "join-pasted",
                "Join",
                None,
                Kind::Primary,
                true,
                "Leave the call to join another",
            )
        } else if link.is_some() {
            button("join-pasted", "Join", None, Kind::Primary, true)
                .on_click(cx.listener(|this, _, _, cx| this.join_pasted(cx)))
        } else {
            ui::dimmed_button("join-pasted", "Join", None, Kind::Primary, true)
        };
        div()
            .px(px(12.0))
            .py(px(6.0))
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .id("link-field")
                            .flex_1()
                            .min_w_0()
                            .h(px(30.0))
                            .px(px(10.0))
                            .flex()
                            .items_center()
                            .rounded(px(8.0))
                            .bg(rgb(FIELD))
                            .border_1()
                            .border_color(rgb(LINE))
                            .overflow_hidden()
                            .child(self.link_input.clone()),
                    )
                    .child(join),
            )
            .when(!text.is_empty() && link.is_none(), |el| {
                el.child(
                    div()
                        .text_size(px(11.0))
                        .text_color(rgb(TEXT_DIM))
                        .child("That isn’t a link to a Cubie call."),
                )
            })
    }

    fn join_pasted(&mut self, cx: &mut Context<Self>) {
        let text = self.link_input.read(cx).text().to_owned();
        let shell = Shell::global(cx);
        let Some(link) = shell.read(cx).find_link(&text) else {
            return;
        };
        if shell.read(cx).in_call() {
            return;
        }
        self.close_link(cx);
        // You pasted it and pressed Join: that's the yes.
        shell.update(cx, |s, cx| s.open_link(link, false, cx));
    }

    fn close_link(&mut self, cx: &mut Context<Self>) {
        self.link_open = false;
        self.link_input
            .update(cx, |input, cx| input.set_text("", cx));
        cx.notify();
    }

    fn detail(&self, cx: &mut Context<Self>) -> Div {
        match self.selected.clone() {
            None => pane().child(div().h(px(52.0))).child(empty_state(
                Icon::Users,
                "No calls yet",
                "Start a quick call, or create a public or private room with +.",
            )),
            Some(Selected {
                room, call: None, ..
            }) => self.room_page(&room, cx),
            Some(Selected {
                room,
                call: Some(n),
                ..
            }) => self.call_page(&room, n, cx),
        }
    }

    /// Why Call waits, during a call: joining another waits until you
    /// leave it.
    fn busy(&self, room: &str) -> Option<&'static str> {
        self.in_call.as_ref().map(|c| {
            if c.line.room == room {
                "You're in this call"
            } else {
                "You're in a call; leave it first"
            }
        })
    }

    /// Keep as room and Call again, for a call in a room that isn't in
    /// your list (a quick call, a link you joined).
    fn unsaved_actions(&self, room: &str, title: &str, one_time: bool) -> Vec<AnyElement> {
        let (keep, keep_name) = (room.to_owned(), title.to_owned());
        let (again, again_name) = (room.to_owned(), title.to_owned());
        vec![
            button(
                "keep",
                "Keep as room",
                Some(Icon::Plus),
                Kind::Secondary,
                false,
            )
            .tooltip(tooltip("Save this link; your Quick call becomes reusable"))
            .on_click(move |_, _, cx| {
                Shell::global(cx).update(cx, |s, cx| s.keep_room(&keep, &keep_name, cx));
            })
            .into_any_element(),
            match self.busy(room) {
                Some(why) => held(
                    "again",
                    "Call again",
                    Some(Icon::Phone),
                    Kind::Primary,
                    false,
                    why,
                ),
                None => button(
                    "again",
                    "Call again",
                    Some(Icon::Phone),
                    Kind::Primary,
                    false,
                )
                .on_click(move |_, _, cx| {
                    Shell::global(cx)
                        .update(cx, |s, cx| s.join_again(&again, &again_name, one_time, cx))
                }),
            }
            .into_any_element(),
        ]
    }

    /// A room: what it is, who's in its call now, and its calls. A call's
    /// transcript, summary and recordings are on that call's page.
    fn room_page(&self, room_id: &str, cx: &mut Context<Self>) -> Div {
        let shell = Shell::global(cx);
        let s = shell.read(cx);
        let store = &s.store;
        let me = s.args.name.clone();
        let saved = store.rooms.iter().find(|r| r.id == room_id).cloned();
        let room_calls = calls(store, room_id);
        let latest = room_calls.first().copied();
        let title = title_of(saved.as_ref(), latest);
        let line = self
            .in_call
            .as_ref()
            .map(|c| &c.line)
            .filter(|l| l.room == room_id);
        // Who's in its call now: in it yourself, you know best.
        let live: Option<(Vec<String>, String, Option<u64>)> = match line {
            Some(line) => Some((
                line.people.clone(),
                people_line(line.people.get(1..).unwrap_or_default()),
                line.minutes,
            )),
            None => saved.as_ref().and_then(|r| {
                let now = now_secs();
                let l = r.live_now(now)?;
                let minutes = l.since.map(|t| now.saturating_sub(t.max(0) as u64) / 60);
                Some((l.names.clone().unwrap_or_default(), live_line(l), minutes))
            }),
        };
        let mine = saved
            .as_ref()
            .is_some_and(|r| s.principal.as_ref().is_some_and(|p| p.id == r.owner));
        let editable = saved
            .as_ref()
            .is_some_and(|r| mine || store.is_bookmarked(&r.id));

        let actions: Vec<AnyElement> = match &saved {
            Some(room) => {
                let copy = s.link_for(&room.id);
                let manage = room.id.clone();
                let settings = room.id.clone();
                let join = room.id.clone();
                let remove = room.id.clone();
                let confirming = self.confirm_remove.as_deref() == Some(&room.id);
                let label = if live.is_some() && line.is_none() {
                    "Join"
                } else {
                    "Call"
                };
                let mut actions = vec![
                    icon_button("copy-link", Icon::Link, 28.0)
                        .tooltip(tooltip("Copy the room's link"))
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()))
                        })
                        .into_any_element(),
                ];
                if mine && room.kind == store::RoomKind::Private {
                    actions.push(
                        icon_button("room-access", Icon::UserPlus, 28.0)
                            .tooltip(tooltip("Invite people"))
                            .on_click(move |_, _, cx| crate::rooms::open(Some(manage.clone()), cx))
                            .into_any_element(),
                    );
                }
                if editable {
                    actions.push(
                        icon_button("room-settings", Icon::Settings, 28.0)
                            .tooltip(tooltip("Room settings"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_room_settings(settings.clone(), window, cx)
                            }))
                            .into_any_element(),
                    );
                }
                actions.push(
                    if confirming {
                        button(
                            "remove-room",
                            "Remove?",
                            Some(Icon::Trash),
                            Kind::Danger,
                            true,
                        )
                        .bg(rgb(RAISED_2))
                    } else {
                        icon_button("remove-room", Icon::Trash, 28.0)
                    }
                    .tooltip(tooltip(if confirming {
                        "Click again to remove; Restore hidden rooms can undo this"
                    } else {
                        "Remove from your rooms on this computer"
                    }))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !confirming {
                            this.confirm_remove = Some(remove.clone());
                            cx.notify();
                            return;
                        }
                        this.confirm_remove = None;
                        Shell::global(cx).update(cx, |s, cx| {
                            s.store.remove_room(&remove);
                            s.store.save();
                            cx.notify();
                        });
                        this.forget_room(&remove, cx);
                    }))
                    .into_any_element(),
                );
                actions.push(
                    match self.busy(room_id) {
                        Some(why) => {
                            held("call", label, Some(Icon::Phone), Kind::Primary, false, why)
                        }
                        None => button("call", label, Some(Icon::Phone), Kind::Primary, false)
                            .ml(px(4.0))
                            .on_click(move |_, _, cx| {
                                Shell::global(cx).update(cx, |s, cx| s.join_saved(&join, cx))
                            }),
                    }
                    .into_any_element(),
                );
                actions
            }
            None => self.unsaved_actions(room_id, &title, latest.is_none_or(|i| i.one_time)),
        };

        // What the room is and who's in it.
        let facts = match &saved {
            Some(r) if r.owner.is_empty() => "Saved link".to_owned(),
            Some(r) => {
                let mut facts = vec![r.kind.label().to_owned()];
                match r.people() {
                    Some(1) => facts.push("Just you".into()),
                    Some(n) => facts.push(format!("{n} people")),
                    None => {}
                }
                if let Some(n) = r.invited.filter(|n| *n > 0) {
                    facts.push(format!("{n} invited"));
                }
                facts.join(" · ")
            }
            None if latest.is_none_or(|i| i.one_time) => "Quick call".to_owned(),
            None => "A link you joined".to_owned(),
        };
        let header = div()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(12.0))
            .pt(px(14.0))
            .pl(px(28.0))
            .pr(px(16.0))
            .child(room_face(
                saved.as_ref().and_then(|r| self.icons.get(&r.id)),
                avatar(&title, 40.0),
                40.0,
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .text_size(px(19.0))
                            .font_weight(FontWeight::BOLD)
                            .truncate()
                            .child(title.clone()),
                    )
                    .child(
                        div()
                            .text_size(px(12.5))
                            .text_color(rgb(TEXT_DIM))
                            .truncate()
                            .child(facts),
                    ),
            )
            .child(div().flex().items_center().gap(px(4.0)).children(actions));

        // The call going on in it.
        let now = live.map(|(names, who, minutes)| {
            let window = line.is_some_and(|l| l.window);
            let call = line.map(|l| l.call.clone());
            div()
                .flex_none()
                .mx(px(28.0))
                .mt(px(16.0))
                .p(px(12.0))
                .flex()
                .items_center()
                .gap(px(12.0))
                .rounded(px(10.0))
                .bg(rgb(RAISED))
                .child(avatar_stack(&names, 26.0, 4, RAISED))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(7.0))
                                .child(live_dot())
                                .child(div().font_weight(FontWeight::SEMIBOLD).child(
                                    if line.is_some() {
                                        "You're in this call"
                                    } else {
                                        "Call in progress"
                                    },
                                ))
                                .children(minutes.map(|m| {
                                    div().text_color(rgb(TEXT_DIM)).child(match m {
                                        0 => "just started".to_owned(),
                                        m => format!("{m} min"),
                                    })
                                })),
                        )
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(rgb(TEXT_DIM))
                                .truncate()
                                .child(who),
                        ),
                )
                .when_some(call.filter(|_| window), |el, call| {
                    el.child(
                        button("show-call", "Show call", None, Kind::Secondary, true)
                            .on_click(move |_, _, cx| call.update(cx, |c, cx| c.show_window(cx))),
                    )
                })
        });

        let people_count = self
            .room_people
            .as_ref()
            .filter(|rp| rp.room == room_id)
            .and_then(|rp| rp.detail.as_ref())
            .and_then(|d| {
                let n = d.resolved_participants(s.principal.as_ref(), &me).len();
                (n > 0).then_some(n)
            })
            .or_else(|| saved.as_ref().and_then(|r| r.people()).map(|n| n as usize));
        let people_room = room_id.to_owned();
        let tabs = div()
            .flex_none()
            .flex()
            .gap(px(20.0))
            .mt(px(16.0))
            .px(px(28.0))
            .border_b_1()
            .border_color(rgb(LINE))
            .child(
                tab("tab-history", "History", Some(room_calls.len()), {
                    self.room_tab == RoomTab::History
                })
                .on_click(cx.listener(|this, _, _, cx| {
                    this.room_tab = RoomTab::History;
                    cx.notify();
                })),
            )
            .child(
                tab("tab-people", "People", people_count, {
                    self.room_tab == RoomTab::People
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    let already = this.room_tab == RoomTab::People;
                    this.room_tab = RoomTab::People;
                    this.load_room_people(&people_room, !already, cx);
                    cx.notify();
                })),
            )
            .child(
                tab("tab-files", "Files", None, self.room_tab == RoomTab::Files).on_click(
                    cx.listener(|this, _, _, cx| {
                        this.room_tab = RoomTab::Files;
                        cx.notify();
                    }),
                ),
            );

        let body: AnyElement = match self.room_tab {
            RoomTab::History if room_calls.is_empty() => empty_state(
                Icon::Phone,
                "No calls in this room yet",
                "Press Call to start one. Invite people with the person button above.",
            )
            .into_any_element(),
            RoomTab::History => {
                let mut rows: Vec<AnyElement> = Vec::new();
                let mut last_day = String::new();
                for (n, item) in room_calls.iter().enumerate() {
                    let day = if item.started == 0 {
                        "Didn't connect".to_owned()
                    } else {
                        store::day(item.started)
                    };
                    if day != last_day {
                        rows.push(day_heading(day.clone()).into_any_element());
                        last_day = day;
                    }
                    let room = room_id.to_owned();
                    rows.push(
                        call_row(("room-call", n), item, &me)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.select(room.clone(), Some(n), cx)
                            }))
                            .into_any_element(),
                    );
                }
                div().flex().flex_col().children(rows).into_any_element()
            }
            RoomTab::People => self.room_people_view(
                room_id,
                &title,
                latest.is_none_or(|i| i.one_time),
                line,
                now.is_some(),
                mine,
                cx,
            ),
            RoomTab::Files => empty_state(
                Icon::Upload,
                "No files",
                "Soon you'll drop files on a call to share them with the room; they'll stay here.",
            )
            .into_any_element(),
        };

        pane().child(header).children(now).child(tabs).child(
            div()
                .id("room-body")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .px(px(20.0))
                .pt(px(6.0))
                .pb(px(24.0))
                .child(body),
        )
    }

    /// A room's People tab: participants (with live call status and Poke) and
    /// pending invitations (invitees, for the room owner).
    #[allow(clippy::too_many_arguments)]
    fn room_people_view(
        &self,
        room_id: &str,
        title: &str,
        one_time: bool,
        line: Option<&CallLine>,
        live_active: bool,
        mine: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        use crate::call::Poked;

        let shell = Shell::global(cx);
        let s = shell.read(cx);
        if s.args.session.is_none() {
            return empty_state(
                Icon::Users,
                "Sign in to see people",
                "Sign in with your account to see who's in this room and poke them into a call.",
            )
            .into_any_element();
        }
        let rp = self.room_people.as_ref().filter(|rp| rp.room == room_id);
        let Some(detail) = rp.and_then(|rp| rp.detail.as_ref()) else {
            if let Some(error) = rp.and_then(|rp| rp.visible_error()) {
                let retry_room = room_id.to_owned();
                return div()
                    .px(px(8.0))
                    .pt(px(16.0))
                    .flex()
                    .flex_col()
                    .items_start()
                    .gap(px(10.0))
                    .child(
                        div()
                            .text_size(px(12.5))
                            .text_color(rgb(DANGER))
                            .child(error.to_owned()),
                    )
                    .child(
                        button("retry-people", "Try again", None, Kind::Secondary, true).on_click(
                            cx.listener(move |this, _, _, cx| {
                                this.load_room_people(&retry_room, true, cx);
                            }),
                        ),
                    )
                    .into_any_element();
            }
            return div()
                .px(px(8.0))
                .pt(px(16.0))
                .text_size(px(12.5))
                .text_color(rgb(TEXT_DIM))
                .child("Loading people…")
                .into_any_element();
        };

        let me_id = s.principal.as_ref().map(|p| p.id.clone());
        let me_name = s.args.name.clone();
        let owner = mine || me_id.as_deref() == Some(detail.room.owner.as_str());
        let participants = detail.resolved_participants(s.principal.as_ref(), &me_name);

        if detail.room.kind == store::RoomKind::Public && !owner && participants.is_empty() {
            return empty_state(
                Icon::Users,
                "Anyone with the link can join",
                "Only the room owner sees who joined this public room before.",
            )
            .into_any_element();
        }
        if detail.participants.is_none() && participants.is_empty() {
            return empty_state(
                Icon::Users,
                "People unavailable",
                "This server doesn't list room participants yet.",
            )
            .into_any_element();
        }

        let other_call = self.in_call.is_some() && line.is_none();
        let mut rows: Vec<AnyElement> = Vec::new();
        if let Some(error) = rp.and_then(|rp| rp.visible_error()) {
            rows.push(
                div()
                    .px(px(8.0))
                    .pt(px(10.0))
                    .text_size(px(12.0))
                    .text_color(rgb(DANGER))
                    .child(error.to_owned())
                    .into_any_element(),
            );
        }

        // Participants section header.
        rows.push(
            day_heading(if participants.is_empty() {
                "Participants".to_owned()
            } else {
                format!("Participants · {}", participants.len())
            })
            .into_any_element(),
        );

        let confirm_remove = rp.and_then(|rp| rp.confirm_remove.as_deref());
        let removing = rp.and_then(|rp| rp.removing.as_deref());
        let mut any_pokeable = false;
        for (ix, person) in participants.iter().enumerate() {
            let is_me = me_id.as_deref() == Some(person.id.as_str());
            let (in_call, away, poked) = match line {
                Some(line) => (
                    line.present_ids.contains(&person.id),
                    line.away_ids.contains(&person.id),
                    line.poke_state(&person.id),
                ),
                None => (
                    detail
                        .in_call
                        .as_ref()
                        .is_some_and(|ids| ids.contains(&person.id)),
                    detail
                        .away
                        .as_ref()
                        .is_some_and(|ids| ids.contains(&person.id)),
                    None,
                ),
            };
            let can_poke = !is_me
                && person.kind == "user"
                && !in_call
                && (detail.room.kind != store::RoomKind::Public || owner || away);
            if can_poke {
                any_pokeable = true;
            }
            let display_name = if is_me {
                format!("{} (you)", person.name)
            } else {
                person.name.clone()
            };
            let subtitle = match poked {
                Some(Poked::Reached) => {
                    "Poked · they can join from the card by their call".to_owned()
                }
                Some(Poked::NotInACall) => "Not in a call now · send them the room link".to_owned(),
                _ if away => "Stepped away into another call".to_owned(),
                _ if in_call && person.owner => "Owner · in the call".to_owned(),
                _ if in_call => "In the call".to_owned(),
                _ if person.owner => "Owner".to_owned(),
                _ if person.kind == "guest" => "Guest".to_owned(),
                _ => "Member".to_owned(),
            };
            let mut trailing: Vec<AnyElement> = Vec::new();
            if in_call {
                trailing.push(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(SPEAKING))
                        .child(live_dot())
                        .child("In call")
                        .into_any_element(),
                );
            } else if can_poke {
                let poke_el = if other_call {
                    ui::dimmed_button(
                        ("room-poke", ix),
                        "Poke",
                        Some(Icon::BellRing),
                        Kind::Secondary,
                        true,
                    )
                    .tooltip(tooltip("You're in another call; leave it first"))
                } else {
                    let label = match poked {
                        None => "Poke",
                        Some(Poked::Sending) => "Poking…",
                        Some(Poked::Reached) => "Poked",
                        Some(Poked::NotInACall) => "Not reached",
                    };
                    let glyph = if poked == Some(Poked::Reached) {
                        Icon::Check
                    } else {
                        Icon::BellRing
                    };
                    let tip = if line.is_some() {
                        "Poke to invite into this call"
                    } else if live_active {
                        "Join this call and poke them into it"
                    } else {
                        "Start a call here and poke them into it"
                    };
                    let room = room_id.to_owned();
                    let room_title = title.to_owned();
                    let person_id = person.id.clone();
                    let person_name = person.name.clone();
                    button(("room-poke", ix), label, Some(glyph), Kind::Secondary, true)
                        .when(poked.is_none(), |b| b.tooltip(tooltip(tip)))
                        .on_click(move |_, _, cx| {
                            if poked.is_none() {
                                Shell::global(cx).update(cx, |s, cx| {
                                    s.join_and_poke(
                                        &room,
                                        &room_title,
                                        one_time,
                                        &person_id,
                                        &person_name,
                                        cx,
                                    )
                                });
                            }
                        })
                };
                trailing.push(poke_el.into_any_element());
            }
            if owner && !person.owner && !is_me {
                let confirming = confirm_remove == Some(person.id.as_str());
                let is_removing = removing == Some(person.id.as_str());
                let room = room_id.to_owned();
                let member_id = person.id.clone();
                let remove_el = if is_removing {
                    ui::dimmed_button(
                        ("room-remove-member", ix),
                        "Removing…",
                        None,
                        Kind::Secondary,
                        true,
                    )
                } else if confirming {
                    button(
                        ("room-remove-member", ix),
                        "Remove?",
                        None,
                        Kind::Danger,
                        true,
                    )
                    .tooltip(tooltip("Click again to remove access and disconnect them"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.remove_member(room.clone(), member_id.clone(), cx);
                    }))
                } else {
                    icon_button(("room-remove-member", ix), Icon::X, 24.0)
                        .tooltip(tooltip("Remove from room"))
                        .when(removing.is_some(), |b| b.opacity(0.45))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(rp) = &mut this.room_people
                                && rp.removing.is_none()
                            {
                                rp.confirm_remove = Some(member_id.clone());
                                cx.notify();
                            }
                        }))
                };
                trailing.push(remove_el.into_any_element());
            }

            rows.push(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .px(px(8.0))
                    .py(px(7.0))
                    .rounded(px(9.0))
                    .child(avatar(&person.name, 30.0).when(away, |el| el.opacity(0.45)))
                    .child(row_text(display_name, subtitle))
                    .children(trailing)
                    .into_any_element(),
            );
        }

        // Revoked members stay visible for retry only when their live
        // disconnect failed in this session or they are still in the call.
        if owner && let Some(rp) = rp {
            for (ix, m) in detail
                .members
                .iter()
                .filter(|m| {
                    m.revoked && m.id != detail.room.owner && rp.show_revoked(&m.id, detail, line)
                })
                .enumerate()
            {
                let is_removing = removing == Some(m.id.as_str());
                let room = room_id.to_owned();
                let member_id = m.id.clone();
                rows.push(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(10.0))
                        .px(px(8.0))
                        .py(px(7.0))
                        .rounded(px(9.0))
                        .child(avatar(&m.name, 30.0).opacity(0.45))
                        .child(row_text(
                            m.name.clone(),
                            format!(
                                "{} · access removed",
                                if m.kind == "guest" { "Guest" } else { "Member" }
                            ),
                        ))
                        .child(
                            button(
                                ("room-disconnect-member", ix),
                                if is_removing {
                                    "Disconnecting…"
                                } else {
                                    "Disconnect again"
                                },
                                None,
                                Kind::Secondary,
                                true,
                            )
                            .when(removing.is_some(), |b| b.opacity(0.45))
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.remove_member(room.clone(), member_id.clone(), cx);
                                },
                            )),
                        )
                        .into_any_element(),
                );
            }
        }

        if any_pokeable {
            rows.push(
                div()
                    .px(px(8.0))
                    .pt(px(4.0))
                    .pb(px(4.0))
                    .text_size(px(11.5))
                    .text_color(rgb(TEXT_FAINT))
                    .child(
                        "A poke reaches someone who is in another call: their Cubie chimes and offers to bring them here.",
                    )
                    .into_any_element(),
            );
        } else if participants.len() <= 1 && detail.invites.is_empty() {
            let hint = if detail.room.kind == store::RoomKind::Public {
                "Anyone with the link can join this room."
            } else if owner {
                "Invite people to add them to this room."
            } else {
                "Nobody else has access to this room yet."
            };
            rows.push(
                div()
                    .px(px(8.0))
                    .pt(px(6.0))
                    .text_size(px(12.0))
                    .text_color(rgb(TEXT_DIM))
                    .child(hint)
                    .into_any_element(),
            );
        }

        // Pending invitations (invitees) — visible to the room owner.
        if owner && !detail.invites.is_empty() {
            let revoking = rp.and_then(|rp| rp.revoking.as_deref());
            rows.push(
                day_heading(format!("Invited · {}", detail.invites.len())).into_any_element(),
            );
            for (ix, invite) in detail.invites.iter().enumerate() {
                let is_revoking = revoking == Some(invite.hash.as_str());
                let room = room_id.to_owned();
                let hash = invite.hash.clone();
                let label = invite
                    .email
                    .clone()
                    .unwrap_or_else(|| "One-time link".to_owned());
                let meta = format!(
                    "{} · expires {}",
                    if invite.email.is_some() {
                        "Invited by email"
                    } else {
                        "For whoever opens it first"
                    },
                    store::day(invite.expires.max(0) as u64)
                );
                rows.push(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(12.0))
                        .px(px(8.0))
                        .py(px(7.0))
                        .rounded(px(9.0))
                        .child(
                            div()
                                .size(px(30.0))
                                .flex_none()
                                .rounded_full()
                                .bg(rgb(RAISED))
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(icon(
                                    if invite.email.is_some() {
                                        Icon::Mail
                                    } else {
                                        Icon::Link
                                    },
                                    14.0,
                                    rgb(TEXT_DIM),
                                )),
                        )
                        .child(row_text(label, meta))
                        .child(
                            button(
                                ("room-revoke", ix),
                                if is_revoking { "Revoking…" } else { "Revoke" },
                                None,
                                Kind::Secondary,
                                true,
                            )
                            .when(revoking.is_some(), |b| b.opacity(0.45))
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.revoke_invite(room.clone(), hash.clone(), cx);
                                },
                            )),
                        )
                        .into_any_element(),
                );
            }
        }

        div().flex().flex_col().children(rows).into_any_element()
    }

    /// One call: who was there, and what it left (its transcript, summary
    /// and recordings).
    fn call_page(&self, room_id: &str, n: usize, cx: &mut Context<Self>) -> Div {
        let shell = Shell::global(cx);
        let s = shell.read(cx);
        let store = &s.store;
        let me = s.args.name.clone();
        let saved = store.rooms.iter().find(|r| r.id == room_id).cloned();
        let room_calls = calls(store, room_id);
        let Some(item) = room_calls.get(n).copied().cloned() else {
            return self.room_page(room_id, cx);
        };
        let data_used = store
            .history_data_used(&item)
            .map(|data| div().flex_none().child(format!("Your data · {data}")));
        let older = n + 1 < room_calls.len();
        let newer = n > 0;
        let title = title_of(saved.as_ref(), Some(&item));

        // Back to the room, then which call this is.
        let back = saved.as_ref().map(|room| {
            let id = room.id.clone();
            div()
                .id("back")
                .flex_none()
                .flex()
                .items_center()
                .gap(px(2.0))
                .ml(px(-6.0))
                .pl(px(2.0))
                .pr(px(8.0))
                .h(px(24.0))
                .rounded(px(6.0))
                .text_size(px(12.5))
                .text_color(rgb(TEXT_DIM))
                .cursor_pointer()
                .hover(|s| s.text_color(rgb(TEXT)).bg(white(0.05)))
                .child(icon(Icon::ChevronLeft, 14.0, rgb(TEXT_DIM)))
                .child(div().truncate().child(room.name.clone()))
                .on_click(cx.listener(move |this, _, _, cx| this.select(id.clone(), None, cx)))
        });
        let heading = if saved.is_some() {
            when(&item, false)
        } else {
            title.clone()
        };
        let room = room_id.to_owned();
        let room_back = room_id.to_owned();
        let nav = div()
            .h(px(26.0))
            .flex_none()
            .flex()
            .items_center()
            .px(px(2.0))
            .rounded(px(8.0))
            .bg(rgb(RAISED))
            .child(
                nav_button("older", Icon::ChevronLeft, older)
                    .tooltip(tooltip("Earlier call"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if older {
                            this.select(room.clone(), Some(n + 1), cx)
                        }
                    })),
            )
            .child(
                nav_button("newer", Icon::ChevronRight, newer)
                    .tooltip(tooltip("Later call"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if newer {
                            this.select(room_back.clone(), Some(n - 1), cx)
                        }
                    })),
            );
        let actions = match saved {
            Some(_) => Vec::new(),
            None => self.unsaved_actions(room_id, &title, item.one_time),
        };
        let header = div()
            .flex_none()
            .flex()
            .flex_col()
            .pt(px(10.0))
            .pl(px(28.0))
            .pr(px(16.0))
            .children(back)
            .child(
                div()
                    .h(px(40.0))
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(19.0))
                            .font_weight(FontWeight::BOLD)
                            .truncate()
                            .child(heading),
                    )
                    .child(nav)
                    .children(actions),
            );

        // Who was there.
        let mut people = item.people.clone();
        people.push(me.clone());
        let names = if item.people.is_empty() {
            "Nobody else joined".to_owned()
        } else {
            people_line(&item.people)
        };
        let sub = div()
            .h(px(24.0))
            .flex_none()
            .flex()
            .items_center()
            .gap(px(8.0))
            .pl(px(28.0))
            .pr(px(20.0))
            .text_size(px(12.5))
            .text_color(rgb(TEXT_DIM))
            .child(avatar_stack(&people, 18.0, 5, BG))
            .child(div().min_w_0().truncate().child(names))
            .when(saved.is_none(), |el| {
                el.child(div().flex_none().child(format!("· {}", when(&item, false))))
            })
            .child(div().flex_1())
            .children(data_used);

        let tab_of = |id: &'static str, this: Tab, label: &'static str, count: Option<usize>| {
            tab(id, label, count, self.tab == this).on_click(cx.listener(move |view, _, _, cx| {
                view.tab = this;
                cx.notify();
            }))
        };
        let tabs = div()
            .flex_none()
            .flex()
            .gap(px(20.0))
            .mt(px(10.0))
            .px(px(28.0))
            .border_b_1()
            .border_color(rgb(LINE))
            .child(tab_of(
                "tab-transcript",
                Tab::Transcript,
                "Transcript",
                None,
            ))
            .child(tab_of("tab-summary", Tab::Summary, "Summary", None))
            .child(tab_of(
                "tab-recordings",
                Tab::Recordings,
                "Recordings",
                Some(item.recordings.len()),
            ));

        let body: AnyElement = match self.tab {
            Tab::Transcript if item.started == 0 => empty_state(
                Icon::PhoneOff,
                "This call didn't connect",
                "Nobody was in it. The link still works.",
            )
            .into_any_element(),
            Tab::Transcript => div()
                .flex()
                .flex_col()
                .when(item.transcript.is_empty(), |el| {
                    el.child(ui::note(
                        Icon::Captions,
                        "This call wasn't transcribed. Press Transcribe in a call, and what everyone says shows up on its page.",
                    ))
                })
                .children(self.transcript_items(&item, &me, cx))
                .into_any_element(),
            Tab::Summary if item.started == 0 => empty_state(
                Icon::PhoneOff,
                "This call didn't connect",
                "There's nothing to summarize.",
            )
            .into_any_element(),
            Tab::Summary => self.summary_view(&item, cx),
            Tab::Recordings if item.recordings.is_empty() => empty_state(
                Icon::CircleDot,
                "No recordings of this call",
                if crate::call::RECORDS_HERE {
                    "Press Record during a call to keep its audio on this Mac. Everyone in the call sees that it's recorded."
                } else {
                    "Recording comes to Windows later. Someone on a Mac can record the call meanwhile."
                },
            )
            .into_any_element(),
            Tab::Recordings => div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .children(
                    item.recordings
                        .iter()
                        .enumerate()
                        .map(|(ix, r)| recording_row(ix, r, item.started)),
                )
                .into_any_element(),
        };

        // The call's sound under its transcript, when you recorded it.
        let player = (self.tab == Tab::Transcript && !item.recordings.is_empty())
            .then(|| self.player_bar(&item, cx));
        pane()
            .child(header)
            .child(sub)
            .child(tabs)
            .child(
                div()
                    .id("detail-body")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px(px(28.0))
                    .pt(px(14.0))
                    .pb(px(24.0))
                    .child(body),
            )
            .children(player)
    }
}

impl Home {
    /// A call's summary, or what it takes to have one: Summarize, the
    /// work going on, or what's missing.
    fn summary_view(&self, item: &HistoryItem, cx: &mut Context<Self>) -> AnyElement {
        use crate::summaries::{Blocked, Stage, Summaries, key_of};
        let key = key_of(item);
        let summaries = Summaries::global(cx);
        let stage = summaries.read(cx).stage(&key).cloned();
        let failure = summaries.read(cx).failure(&key).map(str::to_owned);
        let blocked = summaries.update(cx, |s, cx| s.blocked(item, cx));
        let start = {
            let (summaries, key) = (summaries.clone(), key.clone());
            move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
                summaries.update(cx, |s, cx| s.start(key.clone(), cx))
            }
        };

        if let Some(stage) = stage {
            let (summaries, key) = (summaries.clone(), key.clone());
            let what = match stage {
                Stage::Transcribing(p) => format!(
                    "Transcribing the recording on {} · {}%",
                    ui::THIS_COMPUTER,
                    (p * 100.0).round() as u32
                ),
                Stage::Summarizing { model } => format!("{model} is writing the summary…"),
            };
            return div()
                .flex()
                .flex_col()
                .gap(px(10.0))
                .child(ui::note(Icon::Zap, what))
                .child(
                    div().flex().child(
                        button("summary-cancel", "Cancel", None, Kind::Secondary, true).on_click(
                            move |_, _, cx| summaries.update(cx, |s, cx| s.cancel(&key, cx)),
                        ),
                    ),
                )
                .into_any_element();
        }

        let mut out = div().flex().flex_col().gap(px(12.0));
        if let Some(why) = failure {
            out = out.child(
                div()
                    .p(px(10.0))
                    .rounded(px(10.0))
                    .bg(rgb(RAISED))
                    .text_size(px(12.0))
                    .text_color(rgb(0xff8a80))
                    .child(why),
            );
        }
        if let Some(summary) = &item.summary {
            let text = summary.text.clone();
            let effort = summary
                .effort
                .as_ref()
                .map(|e| match e.as_str() {
                    "none" => " · no thinking".to_owned(),
                    e => format!(
                        " · {} effort",
                        crate::summaries::effort_label(e).to_lowercase()
                    ),
                })
                .unwrap_or_default();
            let meta = format!(
                "{} · {}{effort} · {} {}",
                summary.by,
                summary.model,
                store::day(summary.made),
                store::clock(summary.made)
            );
            let actions = div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(11.5))
                        .text_color(rgb(TEXT_FAINT))
                        .child(meta),
                )
                .child(
                    button(
                        "summary-copy",
                        "Copy",
                        Some(Icon::Copy),
                        Kind::Secondary,
                        true,
                    )
                    .on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(text.clone()))
                    }),
                )
                .child(match blocked {
                    None => button(
                        "summary-again",
                        "Summarize again",
                        None,
                        Kind::Secondary,
                        true,
                    )
                    .on_click(start)
                    .into_any_element(),
                    Some(_) => ui::dimmed_button(
                        "summary-again",
                        "Summarize again",
                        None,
                        Kind::Secondary,
                        true,
                    )
                    .into_any_element(),
                });
            return out
                .child(actions)
                .child(summary_text(&summary.text))
                .into_any_element();
        }

        let from_recording = item.transcript.is_empty();
        let model_name = Shell::global(cx)
            .read(cx)
            .store
            .summaries
            .summarizer()
            .map(|c| c.setup.model);
        match blocked {
            Some(Blocked::Nothing) => empty_state(
                Icon::Zap,
                "Nothing to summarize",
                "Transcribe or record a call, and a summary of it can be written here.",
            )
            .into_any_element(),
            Some(Blocked::NoProvider) => out
                .child(ui::note(
                    Icon::Zap,
                    "A language model of your choice writes the summary: Claude, OpenAI, \
                     DeepSeek, GLM or another. Set one up in Settings.",
                ))
                .child(
                    div().flex().child(
                        button(
                            "summary-setup",
                            "Set up summaries",
                            Some(Icon::Settings),
                            Kind::Primary,
                            false,
                        )
                        .on_click(|_, _, cx| crate::settings::open_summaries(cx)),
                    ),
                )
                .into_any_element(),
            Some(Blocked::NoSpeechModel(model)) => {
                let models = crate::models::Models::global(cx);
                let state = models.read(cx).state(model);
                let downloading = matches!(state, crate::models::State::Downloading { .. });
                out.child(ui::note(
                    Icon::Captions,
                    format!(
                        "This call was recorded but not transcribed. {} turns the recording \
                         into text on {}, then it's summarized.",
                        model.name,
                        ui::THIS_COMPUTER
                    ),
                ))
                .child(div().flex().child(if downloading {
                    ui::dimmed_button(
                        "summary-download",
                        format!("Downloading {}…", model.name),
                        Some(Icon::Download),
                        Kind::Secondary,
                        false,
                    )
                } else {
                    button(
                        "summary-download",
                        format!(
                            "Download {} · {}",
                            model.name,
                            store::file_size(model.bytes)
                        ),
                        Some(Icon::Download),
                        Kind::Primary,
                        false,
                    )
                    .on_click(move |_, _, cx| models.update(cx, |m, cx| m.fetch(model, cx)))
                }))
                .into_any_element()
            }
            None => out
                .child(ui::note(
                    Icon::Zap,
                    match (from_recording, model_name) {
                        (true, Some(model)) => format!(
                            "The recording is transcribed on {}, then {model} summarizes it: \
                             decisions, action items, and who said what.",
                            ui::THIS_COMPUTER
                        ),
                        (_, Some(model)) => format!(
                            "{model} summarizes the transcript: decisions, action items, and \
                             who said what."
                        ),
                        _ => String::new(),
                    },
                ))
                .child(
                    div().flex().child(
                        button(
                            "summary-start",
                            "Summarize",
                            Some(Icon::Zap),
                            Kind::Primary,
                            false,
                        )
                        .on_click(start),
                    ),
                )
                .into_any_element(),
        }
    }

    /// A past call: its timeline with what was said between, in time order.
    /// With a recording, a line plays from where it was said, and the line
    /// playing is outlined.
    fn transcript_items(
        &self,
        item: &HistoryItem,
        me: &str,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        enum Entry<'a> {
            Event(&'a store::CallEvent),
            Said(&'a store::SaidLine),
        }
        let mut entries: Vec<(i64, Entry)> = item
            .events
            .iter()
            .map(|e| (e.at as i64 * 1000, Entry::Event(e)))
            .chain(item.transcript.iter().map(|s| (s.at_ms, Entry::Said(s))))
            .collect();
        entries.sort_by_key(|(at, _)| *at);
        let mut out: Vec<AnyElement> = Vec::new();
        if item.started > 0 {
            out.push(timeline::started(item.started).into_any_element());
        }
        // The line the player is on: the last begun before where it is.
        let playing_at = self.playing_at();
        let playing = playing_at.and_then(|at| {
            entries
                .iter()
                .enumerate()
                .filter(|(_, (_, e))| matches!(e, Entry::Said(_)))
                .take_while(|(_, (start, _))| *start <= at)
                .last()
                .map(|(ix, _)| ix)
        });
        let mut last: Option<(&str, bool)> = None;
        for (ix, (_, entry)) in entries.iter().enumerate() {
            match entry {
                Entry::Event(e) => {
                    last = None;
                    out.push(timeline::event_line(e, item.started, me).into_any_element());
                }
                Entry::Said(s) => {
                    let first = last != Some((s.who.as_str(), s.mine));
                    last = Some((s.who.as_str(), s.mine));
                    let header = first.then(|| {
                        let when = crate::transcript::clock_at(item.started, s.at_ms);
                        if s.mine {
                            when
                        } else {
                            format!("{} · {when}", first_name(&s.who))
                        }
                    });
                    let bubble = crate::transcript::bubble(
                        &s.text,
                        s.mine,
                        false,
                        playing == Some(ix),
                        header,
                    );
                    if item.recordings.iter().any(|r| r.covers(s.at_ms)) {
                        let (recordings, at) = (item.recordings.clone(), s.at_ms);
                        out.push(
                            div()
                                .id(("said", ix))
                                .cursor_pointer()
                                .child(bubble)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.play_from(&recordings, at, cx)
                                }))
                                .into_any_element(),
                        );
                    } else {
                        out.push(bubble.into_any_element());
                    }
                }
            }
        }
        if item.started > 0 {
            out.push(timeline::ended(item.started, item.duration_secs).into_any_element());
        }
        out
    }
}

/// A summary as the model laid it out: `## ` headings and `• ` items.
fn summary_text(text: &str) -> Div {
    let mut out = div()
        .flex()
        .flex_col()
        .gap(px(4.0))
        .text_size(px(13.0))
        .line_height(px(19.0))
        .text_color(rgb(TEXT));
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        out = out.child(if let Some(heading) = line.strip_prefix('#') {
            div()
                .mt(px(10.0))
                .font_weight(FontWeight::SEMIBOLD)
                .child(heading.trim_start_matches('#').trim().to_owned())
        } else if let Some(item) = line.strip_prefix('•') {
            div()
                .flex()
                .gap(px(8.0))
                .child(div().flex_none().text_color(rgb(TEXT_FAINT)).child("•"))
                .child(div().flex_1().min_w_0().child(item.trim().to_owned()))
        } else {
            div().child(line.to_owned())
        });
    }
    out
}

/// One of a call's recordings: opens in QuickTime Player, or shows in Finder.
fn recording_row(ix: usize, r: &store::RecordingFile, call_started: u64) -> Stateful<Div> {
    let size = std::fs::metadata(&r.path).ok().map(|m| m.len());
    let name = r
        .path
        .file_stem()
        .map_or_else(|| "Recording".into(), |n| n.to_string_lossy().into_owned());
    let mut meta = Vec::new();
    if call_started > 0 {
        meta.push(store::clock(call_started + r.at));
    }
    meta.push(store::duration(r.duration_secs));
    meta.push(
        if r.screen {
            "audio and screen"
        } else {
            "audio"
        }
        .into(),
    );
    let voices = r.voices.clone().filter(|d| d.is_dir());
    if voices.is_some() {
        meta.push("each voice too".into());
    }
    match size {
        Some(bytes) => meta.push(store::file_size(bytes)),
        None => meta.push("moved or deleted".into()),
    }
    let (open, reveal) = (r.path.clone(), r.path.clone());
    div()
        .id(("recording", ix))
        .flex()
        .items_center()
        .gap(px(12.0))
        .p(px(8.0))
        .mx(px(-8.0))
        .rounded(px(9.0))
        .hover(|s| s.bg(white(0.04)))
        .child(
            div()
                .size(px(36.0))
                .flex_none()
                .rounded(px(9.0))
                .bg(rgb(RAISED))
                .flex()
                .items_center()
                .justify_center()
                .child(icon(
                    if r.screen {
                        Icon::Monitor
                    } else {
                        Icon::CircleDot
                    },
                    16.0,
                    rgb(crate::theme::RECORDING),
                )),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .truncate()
                        .child(name),
                )
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(rgb(TEXT_DIM))
                        .child(meta.join(" · ")),
                ),
        )
        .when(size.is_some(), |row| {
            row.child(
                button(("open", ix), "Open", None, Kind::Secondary, true)
                    .on_click(move |_, _, _| open_file(&open)),
            )
            .child(
                button(
                    ("reveal", ix),
                    "Show in Finder",
                    None,
                    Kind::Secondary,
                    true,
                )
                .on_click(move |_, _, _| show_in_finder(&reveal)),
            )
        })
        .when_some(voices, |row, dir| {
            row.child(
                button(("voices", ix), "Voices", None, Kind::Secondary, true)
                    .on_click(move |_, _, _| open_file(&dir)),
            )
        })
}

/// Open `path` in its app (QuickTime Player for recordings).
pub fn open_file(path: &std::path::Path) {
    #[cfg(windows)]
    let opened = std::process::Command::new("explorer").arg(path).spawn();
    #[cfg(not(windows))]
    let opened = std::process::Command::new("open").arg(path).spawn();
    if let Err(e) = opened {
        tracing::warn!("open {}: {e}", path.display());
    }
}

/// A Finder (or Explorer) window with `path` selected.
pub fn show_in_finder(path: &std::path::Path) {
    // Explorer reads `/select,"…"` only unquoted before the path, and Rust
    // would quote the whole argument once the path has a space.
    #[cfg(windows)]
    let shown = {
        use std::os::windows::process::CommandExt as _;
        std::process::Command::new("explorer")
            .raw_arg(format!("/select,\"{}\"", path.display()))
            .spawn()
    };
    #[cfg(not(windows))]
    let shown = std::process::Command::new("open")
        .arg("-R")
        .arg(path)
        .spawn();
    if let Err(e) = shown {
        tracing::warn!("show {}: {e}", path.display());
    }
}

/// "Anna, Max and Lee", "Anna, Max, Lee and 2 others" (you're implied).
fn people_line(others: &[String]) -> String {
    let names: Vec<&str> = others.iter().map(|n| first_name(n)).collect();
    match names.len() {
        0 => "just you".into(),
        1 => format!("{} and you", names[0]),
        2 | 3 => format!("{} and you", names.join(", ")),
        n => format!("{} and {} others", names[..3].join(", "), n - 3 + 1),
    }
}

/// The green dot of the call you're in.
fn live_dot() -> Div {
    div()
        .size(px(8.0))
        .flex_none()
        .rounded_full()
        .bg(rgb(SPEAKING))
}

/// Where Quick call is, during a call: which call, and for how long. Says
/// who's in it on hover; a click brings the call window forward if it's
/// open, and otherwise changes nothing.
fn call_status(line: &CallLine) -> Stateful<Div> {
    let call = line.call.clone();
    let window = line.window;
    div()
        .id("in-call")
        .h(px(28.0))
        // Clear of the window's buttons.
        .max_w(px(SIDEBAR - 96.0))
        .min_w_0()
        .px(px(10.0))
        .flex()
        .items_center()
        .gap(px(7.0))
        .rounded(px(8.0))
        .bg(rgb(RAISED))
        .text_size(px(12.0))
        .child(live_dot())
        .child(
            div()
                .min_w_0()
                .truncate()
                .font_weight(FontWeight::SEMIBOLD)
                .child(line.name.clone()),
        )
        .child(
            div()
                .flex_none()
                .text_color(rgb(TEXT_DIM))
                .child(line.time()),
        )
        .tooltip(tooltip(format!(
            "In this call: {}",
            people_line(line.people.get(1..).unwrap_or_default())
        )))
        .when(window, |el| {
            el.cursor_pointer()
                .hover(|s| s.bg(rgb(RAISED_2)))
                .on_click(move |_, _, cx| call.update(cx, |c, cx| c.show_window(cx)))
        })
}

/// A button that waits until you've left the call, saying why on hover.
fn held(
    id: &'static str,
    label: &'static str,
    leading: Option<Icon>,
    kind: Kind,
    small: bool,
    why: &'static str,
) -> Stateful<Div> {
    ui::dimmed_button(id, label, leading, kind, small).tooltip(tooltip(why))
}

/// Unix seconds now.
fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// The right pane.
fn pane() -> Div {
    div().flex_1().min_w_0().h_full().flex().flex_col()
}

/// A room's name: as it's saved here, else what its calls were called.
fn title_of(saved: Option<&store::SavedRoom>, latest: Option<&HistoryItem>) -> String {
    match (saved, latest) {
        (Some(room), _) => room.name.clone(),
        (None, Some(item)) if !item.one_time => item.room_name.clone(),
        (None, _) => quick_title(latest),
    }
}

/// "Anna", "Anna and Max", "Anna, Max and Lee", "Anna, Max, Lee and 2
/// others": who's in a call you're not in.
fn names_line(names: &[String]) -> String {
    let names: Vec<&str> = names.iter().map(|n| first_name(n)).collect();
    match names.len() {
        0 => "Nobody".into(),
        1 => names[0].into(),
        2 | 3 => format!(
            "{} and {}",
            names[..names.len() - 1].join(", "),
            names[names.len() - 1]
        ),
        n => format!("{} and {} others", names[..3].join(", "), n - 3),
    }
}

/// Who's in a call you're not in: their names, or how many where you may
/// not see who (someone else's public room).
fn live_line(live: &store::Live) -> String {
    match &live.names {
        Some(names) if !names.is_empty() => names_line(names),
        _ if live.count == 1 => "1 person".into(),
        _ => format!("{} people", live.count),
    }
}

/// "3 people can join · 2 invitations not accepted yet".
fn people_tooltip(people: u32, invited: Option<u32>) -> String {
    let can = match people {
        1 => "Only you can join".to_owned(),
        n => format!("{n} people can join, you included"),
    };
    match invited.filter(|n| *n > 0) {
        Some(1) => format!("{can} · 1 invitation not accepted yet"),
        Some(n) => format!("{can} · {n} invitations not accepted yet"),
        None => can,
    }
}

/// A small count in a room's row: its people, or who's in its call now
/// (green).
fn count_badge(id: impl Into<gpui::ElementId>, glyph: Icon, n: usize, live: bool) -> Stateful<Div> {
    let color = if live { rgb(SPEAKING) } else { rgb(TEXT_FAINT) };
    div()
        .id(id)
        .h(px(20.0))
        .px(px(6.0))
        .flex()
        .flex_none()
        .items_center()
        .gap(px(4.0))
        .rounded(px(6.0))
        .when(live, |el| el.bg(gpui::rgba(0x3fd07a26)))
        .text_size(px(11.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(color)
        .child(icon(glyph, 11.0, color))
        .child(n.to_string())
}

/// A day's name over its calls.
fn day_heading(day: String) -> Div {
    div()
        .px(px(8.0))
        .pt(px(12.0))
        .pb(px(4.0))
        .text_size(px(11.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(TEXT_FAINT))
        .child(day)
}

/// A tab over a page's body, with a count after its name.
fn tab(id: &'static str, label: &'static str, count: Option<usize>, on: bool) -> Stateful<Div> {
    div()
        .id(id)
        .relative()
        .pt(px(7.0))
        .pb(px(9.0))
        .flex()
        .items_center()
        .gap(px(5.0))
        .cursor_pointer()
        .font_weight(FontWeight::MEDIUM)
        .text_color(if on { rgb(TEXT) } else { rgb(TEXT_DIM) })
        .hover(|s| s.text_color(rgb(TEXT)))
        .child(label)
        .children(count.map(|n| {
            div()
                .text_size(px(11.0))
                .text_color(rgb(TEXT_FAINT))
                .child(n.to_string())
        }))
        .when(on, |el| {
            el.child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom(px(-1.0))
                    .h(px(2.0))
                    .rounded_full()
                    .bg(rgb(TEXT)),
            )
        })
}

/// One of a room's calls, in its History: when, who, how long, and what
/// it left.
fn call_row(id: impl Into<gpui::ElementId>, item: &HistoryItem, me: &str) -> Stateful<Div> {
    let mut people = item.people.clone();
    people.push(me.to_owned());
    let connected = item.started != 0;
    div()
        .id(id)
        .flex()
        .items_center()
        .gap(px(12.0))
        .px(px(8.0))
        .py(px(7.0))
        .rounded(px(9.0))
        .cursor_pointer()
        .hover(|s| s.bg(white(0.05)))
        .child(
            div()
                .w(px(44.0))
                .flex_none()
                .font_weight(FontWeight::SEMIBOLD)
                .child(if connected {
                    store::clock(item.started)
                } else {
                    "–".to_owned()
                }),
        )
        .child(avatar_stack(&people, 20.0, 4, BG))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_color(rgb(TEXT_DIM))
                .child(match (connected, item.people.is_empty()) {
                    (false, _) => "Didn't connect".to_owned(),
                    (true, true) => "Nobody else joined".to_owned(),
                    (true, false) => people_line(&item.people),
                }),
        )
        .when(!item.transcript.is_empty(), |el| {
            el.child(icon(Icon::Captions, 13.0, rgb(TEXT_FAINT)))
        })
        .when(!item.recordings.is_empty(), |el| {
            el.child(icon(Icon::CircleDot, 13.0, rgb(TEXT_FAINT)))
        })
        .when(connected, |el| {
            el.child(
                div()
                    .flex_none()
                    .text_size(px(12.0))
                    .text_color(rgb(TEXT_FAINT))
                    .child(store::duration(item.duration_secs)),
            )
        })
        .child(icon(Icon::ChevronRight, 14.0, rgb(TEXT_FAINT)))
}

fn row(id: impl Into<gpui::ElementId>, selected: bool) -> Stateful<Div> {
    div()
        .id(id)
        .group("row")
        .flex()
        .items_center()
        .gap(px(12.0))
        .p(px(8.0))
        .rounded(px(9.0))
        .cursor_pointer()
        .when(selected, |el| el.bg(white(0.09)))
        .when(!selected, |el| el.hover(|s| s.bg(white(0.05))))
}

fn row_text(title: impl Into<SharedString>, meta: impl Into<SharedString>) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .child(
            div()
                .font_weight(FontWeight::SEMIBOLD)
                .truncate()
                .child(title.into()),
        )
        .child(
            div()
                .mt(px(1.0))
                .text_size(px(12.0))
                .text_color(rgb(TEXT_DIM))
                .truncate()
                .child(meta.into()),
        )
}

fn nav_button(id: &'static str, glyph: Icon, enabled: bool) -> Stateful<Div> {
    div()
        .id(id)
        .size(px(22.0))
        .rounded(px(6.0))
        .flex()
        .items_center()
        .justify_center()
        .when(enabled, |el| {
            el.cursor_pointer().hover(|s| s.bg(white(0.07)))
        })
        .child(icon(
            glyph,
            14.0,
            if enabled {
                rgb(TEXT_DIM)
            } else {
                rgb(RAISED_2)
            },
        ))
}

fn room_face(image: Option<std::sync::Arc<gpui::RenderImage>>, fallback: Div, size: f32) -> Div {
    match image {
        Some(image) => div()
            .size(px(size))
            .flex_none()
            .rounded_full()
            .overflow_hidden()
            .child(gpui::img(image).size_full().rounded_full()),
        None => fallback,
    }
}

#[cfg(test)]
mod account_tests {
    use super::AccountView;
    #[test]
    fn initial_identity_load_preserves_home_but_account_changes_reset_it() {
        let mut first = AccountView {
            session: Some("token-a".into()),
            ..Default::default()
        };
        assert!(!first.update(Some("token-a"), None));
        assert!(!first.update(Some("token-a"), Some("a")));
        assert!(!first.update(Some("token-a"), Some("a")));
        assert!(first.update(Some("token-b"), Some("b")));
        assert!(first.update(None, None));
        assert!(!first.update(None, None));
        assert!(first.update(Some("token-a"), Some("a")));
        let mut cached = AccountView {
            session: Some("token-a".into()),
            principal: Some("a".into()),
        };
        assert!(!cached.update(Some("token-a"), None));
        assert!(!cached.update(Some("token-a"), Some("a")));
        assert!(!cached.update(Some("renewed-token-a"), Some("a")));
        assert!(cached.update(Some("token-b"), Some("b")));
        let mut unknown = AccountView {
            session: Some("unloaded-a".into()),
            ..Default::default()
        };
        assert!(unknown.update(Some("token-b"), Some("b")));
    }

    #[test]
    fn room_people_refresh_preserves_confirmation_and_action_errors_and_drops_stale_replies() {
        use super::RoomPeople;
        use crate::rooms::{Detail, Participant};
        use crate::store::SavedRoom;

        let detail = |participants: Vec<&str>, in_call: Option<Vec<&str>>| Detail {
            room: SavedRoom {
                id: "r1".into(),
                name: "Family".into(),
                owner: "owner".into(),
                ..Default::default()
            },
            participants: Some(
                participants
                    .into_iter()
                    .map(|id| Participant {
                        id: id.into(),
                        name: id.into(),
                        kind: "user".into(),
                        owner: id == "owner",
                    })
                    .collect(),
            ),
            in_call: in_call.map(|v| v.into_iter().map(str::to_owned).collect()),
            away: Some(vec![]),
            people: None,
            members: vec![],
            invites: vec![],
        };

        let mut rp = RoomPeople::new("r1".into(), true, 1);
        assert!(rp.finish_load(1, Ok(detail(vec!["owner", "max"], Some(vec![])))));
        rp.confirm_remove = Some("max".into());
        rp.action_error = Some("Access revoked, but disconnection failed.".into());
        rp.failed_disconnects.insert("lena".into());

        // Forced poll keeps confirmation, action_error, and failed_disconnects intact.
        assert!(rp.begin_reload(true, 2));
        assert_eq!(rp.confirm_remove.as_deref(), Some("max"));
        assert!(rp.action_error.is_some());
        assert!(rp.failed_disconnects.contains("lena"));

        // Older generation reply is ignored.
        assert!(!rp.finish_load(1, Ok(detail(vec!["owner"], Some(vec![])))));
        assert!(rp.loading);

        // Matching reply keeps confirmation when member still present, keeps action_error.
        assert!(rp.finish_load(2, Ok(detail(vec!["owner", "max"], Some(vec![])))));
        assert_eq!(rp.confirm_remove.as_deref(), Some("max"));
        assert!(rp.visible_error().is_some());

        // Refresh is blocked while a removal or revoke is in flight.
        rp.removing = Some("max".into());
        assert!(!rp.begin_reload(true, 3));
        rp.removing = None;

        // Refresh disarms confirmation if the member was removed elsewhere.
        assert!(rp.begin_reload(true, 4));
        assert!(rp.finish_load(4, Ok(detail(vec!["owner"], Some(vec![])))));
        assert!(rp.confirm_remove.is_none());

        // Revoked rows only show when disconnect failed or the member is still in the call.
        let d_absent = detail(vec!["owner"], Some(vec![]));
        assert!(rp.show_revoked("lena", &d_absent, None));
        assert!(!rp.show_revoked("old-removed", &d_absent, None));

        let d_still_in = detail(vec!["owner"], Some(vec!["old-removed"]));
        assert!(rp.show_revoked("old-removed", &d_still_in, None));
    }
}
