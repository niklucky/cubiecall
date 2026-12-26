// Release builds on Windows are a GUI app: no console window beside it.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

/// A shortcut with the system's main modifier: ⌘ on the Mac, Ctrl on
/// Windows. GPUI's `cmd-` is the Windows key there.
macro_rules! primary {
    ($key:literal) => {
        if cfg!(target_os = "macos") {
            concat!("cmd-", $key)
        } else {
            concat!("ctrl-", $key)
        }
    };
}

mod assets;
mod auth;
mod bubble;
mod call;
mod capsule;
mod devices;
mod fullscreen;
mod geometry;
mod handle;
mod home;
mod keys;
#[cfg(target_os = "macos")]
mod menus;
mod models;
mod onboarding;
/// Window shapes and placement, the cursor and system sounds: what GPUI
/// doesn't expose, from AppKit or Win32.
#[cfg_attr(target_os = "macos", path = "platform_mac.rs")]
#[cfg_attr(windows, path = "platform_win.rs")]
mod platform;
/// Cmd+Q's hold or second press. Windows apps quit from their windows.
#[cfg(target_os = "macos")]
mod quit;
mod regular;
mod room_settings;
mod rooms;
mod screen_window;
mod settings;
/// ScreenCaptureKit's screens and windows, with previews. Elsewhere sharing
/// takes the main screen (`Call::toggle_share`).
#[cfg(target_os = "macos")]
mod share_picker;
mod sign_in;
#[cfg(feature = "snapshot")]
mod snapshot;
mod store;
mod summaries;
#[cfg(test)]
mod test_support;
mod text_input;
mod theme;
mod timeline;
mod transcript;
mod ui;
#[cfg(target_os = "macos")]
mod update;
/// Decoded video frames, as each platform's GPUI draws them.
#[cfg_attr(target_os = "macos", path = "video_mac.rs")]
#[cfg_attr(windows, path = "video_win.rs")]
mod video;

use std::io::IsTerminal as _;

use gpui::{App, AppContext as _, Context, Entity, Global, Subscription, Task, WindowHandle};
use tracing_subscriber::EnvFilter;
use tracing_subscriber::layer::SubscriberExt as _;
use tracing_subscriber::util::SubscriberInitExt as _;

use crate::call::{Call, Ended, RoomRef};
use crate::home::Home;
use crate::store::Store;

/// Launch options. Login and contacts replace the dev parts in Stage 4.
#[derive(Clone)]
pub struct Args {
    pub session: Option<String>,
    pub server: String,
    /// Base URL of the web client, for call links.
    pub web: String,
    pub name: String,
    /// `--name` was given: don't ask for a name on first launch.
    pub name_given: bool,
    /// Join this room right away instead of showing home (dev and tests).
    pub room: Option<String>,
    /// Turn the camera on as soon as the call starts.
    pub camera: bool,
    /// Start calls in regular mode instead of minimal.
    pub regular: bool,
}

impl Args {
    fn web_origin(&self) -> &str {
        auth::web_origin(&self.server, &self.web)
    }
}

/// The release build's primary server.
const SERVER: &str = match option_env!("CUBIE_SERVER") {
    Some(url) => url,
    None => "http://127.0.0.1:8080",
};

/// Where call links point. Deployed, the web client shares the server's origin.
const WEB: &str = match (option_env!("CUBIE_WEB"), option_env!("CUBIE_SERVER")) {
    (Some(url), _) | (None, Some(url)) => url,
    (None, None) => "http://127.0.0.1:5173",
};

fn parse_args() -> Args {
    let mut args = Args {
        session: None,
        server: SERVER.into(),
        web: WEB.into(),
        name: default_name(),
        name_given: false,
        room: None,
        camera: false,
        regular: false,
    };
    let mut it = std::env::args().skip(1);
    let mut explicit_server = false;
    let mut explicit_web = false;
    let mut reserve = None;
    while let Some(flag) = it.next() {
        match flag.as_str() {
            "--camera" => args.camera = true,
            "--regular" => args.regular = true,
            "--server" | "--reserve" | "--web" | "--room" | "--name" => {
                let Some(value) = it.next() else { usage() };
                match flag.as_str() {
                    "--server" => {
                        args.server = value;
                        explicit_server = true;
                    }
                    "--reserve" => reserve = Some(value),
                    "--web" => {
                        args.web = value;
                        explicit_web = true;
                    }
                    "--room" => args.room = Some(value),
                    _ => {
                        args.name = value;
                        args.name_given = true;
                    }
                }
            }
            _ => usage(),
        }
    }
    if explicit_server && !explicit_web {
        args.web = args.server.clone();
    }
    if !explicit_server && reserve.is_none() {
        reserve = option_env!("CUBIE_RESERVE_URL")
            .filter(|value| !value.is_empty())
            .map(str::to_owned);
    }
    if let Some(reserve) = reserve {
        let primary = args.server.trim_end_matches('/');
        let reserve = reserve.trim_end_matches('/');
        if !https_origin(primary) || !https_origin(reserve) || primary.eq_ignore_ascii_case(reserve)
        {
            eprintln!("Failover requires two distinct HTTPS origins.");
            usage();
        }
        let _ = auth::FAILOVER.set(cubie_core::http::Failover::new(primary, reserve));
    }
    args.session = auth::load(&args.server);
    #[cfg(feature = "snapshot")]
    if let Ok(path) = std::env::var("CUBIE_TEST_SESSION_FILE") {
        let url = cubie_core::http::Url::parse(&args.server).expect("test server URL");
        assert!(
            matches!(url.host_str(), Some("127.0.0.1" | "localhost")),
            "test sessions are local only"
        );
        args.session = Some(
            std::fs::read_to_string(path)
                .expect("test session")
                .trim()
                .into(),
        );
    }
    args
}

fn https_origin(value: &str) -> bool {
    cubie_core::http::Url::parse(value).is_ok_and(|url| {
        url.scheme() == "https"
            && url.path() == "/"
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && value.eq_ignore_ascii_case(&url.origin().ascii_serialization())
    })
}

/// The account's full name ("Jane Appleseed"), else the login name.
pub(crate) fn default_name() -> String {
    #[cfg(target_os = "macos")]
    {
        let full = objc2_foundation::NSFullUserName().to_string();
        if !full.trim().is_empty() {
            return full.trim().to_owned();
        }
    }
    std::env::var("USER")
        .or_else(|_| std::env::var("USERNAME"))
        .unwrap_or_else(|_| "desktop".into())
}

/// The room in a call link: `cubie://join/<room>`.
fn room_from_link(url: &str) -> Option<String> {
    let (scheme, path) = url.split_once("://")?;
    if !matches!(scheme, "cubie" | "quipcall") {
        return None;
    }
    let room = path
        .strip_prefix("join/")
        .or_else(|| path.strip_prefix("open/"))?;
    let room = room.split(['/', '?', '#']).next()?;
    cubie_protocol::is_valid_room_id(room).then(|| room.to_owned())
}

fn usage() -> ! {
    eprintln!(
        "usage: cubie-desktop [--server URL] [--reserve URL] [--web URL] [--name NAME] [--room ROOM] [--camera] [--regular]"
    );
    std::process::exit(2);
}

/// App-wide state: the home window, the current call and local data.
pub struct Shell {
    pub principal: Option<auth::Principal>,
    pub room_creation: auth::PendingOperation,
    pub auth_attempt: auth::SignInAttempt,
    pub auth_message: String,
    /// The call a link asked for, joined once signed in and named.
    pending_room: Option<String>,
    pub args: Args,
    pub store: Store,
    call: Option<(Entity<Call>, Subscription)>,
    /// The call you stepped away from to be in `call`: it waits, with
    /// everyone in it told you're away, and leaving `call` takes you back.
    /// One at most.
    waiting: Option<(Entity<Call>, Subscription)>,
    /// Calls you left for another, until they're in history (a transcript's
    /// last words may still be on the way).
    leaving: Vec<(Entity<Call>, Subscription)>,
    /// Per room, up to when (the server's clock, unix ms) the pokes into
    /// its call were said to be over: one from before that, arriving late,
    /// isn't shown.
    pokes_over: std::collections::HashMap<String, u64>,
    home: Option<WindowHandle<Home>>,
    home_pending: bool,
    /// Asks for who's in calls (`refresh_presence`) sent so far: each room
    /// keeps which one it heard from last (`store::Live::ask`).
    presence_asks: u64,
    /// Room lists asked for (`refresh_rooms`, `refresh_account`), and the
    /// latest one used: an older list arriving after a newer one isn't.
    room_lists: (u64, u64),
    /// A save of the store a moment from now (see [`Shell::save_soon`]).
    save_soon: Option<Task<()>>,
    /// Signed in with an account that has no name yet: Home waits for
    /// "What should people call you?".
    naming: bool,
    quitting: bool,
    /// Before a call starts: looking at what's connected, asking which
    /// microphone and camera to use, or letting go of the preview's. Until
    /// it starts (or isn't joined after all), no other call does.
    checking_devices: bool,
    /// Which check that is: one cancelled (or left behind by signing out)
    /// starts nothing when it finishes. And for which room.
    preflight: u64,
    preflight_room: Option<String>,
    /// People to poke (room, account, name) once the call about to start
    /// is there: it may wait for the microphone and camera to be chosen.
    poke_after_join: Vec<(String, String, String)>,
}

struct GlobalShell(Entity<Shell>);
impl Global for GlobalShell {}

impl Shell {
    pub fn global(cx: &App) -> Entity<Shell> {
        cx.global::<GlobalShell>().0.clone()
    }

    pub fn in_call(&self) -> bool {
        self.call.is_some()
    }

    pub fn call(&self) -> Option<Entity<Call>> {
        self.call.as_ref().map(|(call, _)| call.clone())
    }

    pub fn quick_call(&mut self, cx: &mut Context<Self>) {
        self.create_room("direct", true, cx);
    }

    pub fn join_saved(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(room) = self.store.rooms.iter().find(|r| r.id == id) {
            let room = RoomRef {
                id: room.id.clone(),
                name: room.name.clone(),
                one_time: false,
            };
            self.start_call(room, cx);
        }
    }

    /// Join the room of a call link someone sent.
    pub fn join_link(&mut self, id: String, cx: &mut Context<Self>) {
        if self.in_call() {
            tracing::info!("ignoring link to {id}: already in a call");
            return;
        }
        let saved = self.store.rooms.iter().find(|r| r.id == id);
        let room = RoomRef {
            name: saved.map_or_else(|| "Call".into(), |r| r.name.clone()),
            one_time: saved.is_none(),
            id,
        };
        self.start_call(room, cx);
    }

    pub fn rename_room(&mut self, id: &str, name: &str, cx: &mut Context<Self>) {
        if self.store.is_bookmarked(id) && !self.store.owns_room(id) {
            self.store.rename_bookmark(id, name);
            self.store.save();
            cx.notify();
        } else {
            self.rename_remote_room(id, name, cx);
        }
    }

    /// Save a link locally, first making an owned Quick call reusable.
    pub fn keep_room(&mut self, id: &str, name: &str, cx: &mut Context<Self>) {
        let Some(principal) = self.store.rooms_principal.clone() else {
            self.auth_message = "Sign in before saving a room.".into();
            cx.notify();
            return;
        };
        let args = self.args.clone();
        let id = id.to_owned();
        let name = name.to_owned();
        cx.spawn(async move |this, cx| {
            let result: anyhow::Result<crate::store::SavedRoom> = async {
                let detail = auth::request(
                    &args.server,
                    args.session.as_deref(),
                    &format!("/rooms/{id}"),
                    None,
                    "GET",
                )
                .await?;
                let mut room: crate::store::SavedRoom =
                    serde_json::from_value(detail["room"].clone())?;
                if room.owner == principal && room.expires.is_some() {
                    room = serde_json::from_value(
                        auth::request(
                            &args.server,
                            args.session.as_deref(),
                            &format!("/rooms/{id}/keep"),
                            Some(serde_json::json!({})),
                            "POST",
                        )
                        .await?,
                    )?;
                }
                Ok(room)
            }
            .await;
            let _ = this.update(cx, |s, cx| {
                if s.args.session != args.session {
                    return;
                }
                match result {
                    Ok(room) => {
                        s.store.keep_room(&id, &name);
                        s.store.cache_room(room);
                        s.store.save();
                        s.auth_message.clear();
                        home::with_home(cx, move |home, window, cx| {
                            home.select_room(id.clone(), cx);
                            home.open_room_settings(id.clone(), window, cx);
                        });
                    }
                    Err(e) => {
                        if !s.recover_auth(&e, args.session.as_deref(), cx) {
                            s.auth_message = format!("Could not save room: {e}");
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Call a room from history again (same room, same link).
    pub fn join_again(&mut self, id: &str, name: &str, one_time: bool, cx: &mut Context<Self>) {
        self.start_call(
            RoomRef {
                id: id.to_owned(),
                name: name.to_owned(),
                one_time,
            },
            cx,
        );
    }

    /// Poke `principal` into `room_id`'s call. Already in that call, pokes
    /// immediately; not in any call yet, joins the room and pokes once connected.
    pub fn join_and_poke(
        &mut self,
        room_id: &str,
        title: &str,
        one_time: bool,
        principal: &str,
        name: &str,
        cx: &mut Context<Self>,
    ) {
        if let Some(call) = self.call() {
            if call.read(cx).room.id == room_id {
                call.update(cx, |c, cx| c.poke_or_queue(principal, name, cx));
            }
            return;
        }
        if self.checking_devices {
            // Into the room being asked about: the poke goes once it starts.
            if self.preflight_room.as_deref() == Some(room_id) {
                self.poke_later(room_id, principal, name);
            }
            devices::focus(cx);
            return;
        }
        // The call may start later (asking about devices first): the poke
        // goes once it's there.
        self.poke_after_join.clear();
        self.poke_later(room_id, principal, name);
        if self.store.rooms.iter().any(|r| r.id == room_id) {
            self.join_saved(room_id, cx);
        } else {
            self.join_again(room_id, title, one_time, cx);
        }
    }

    fn poke_later(&mut self, room_id: &str, principal: &str, name: &str) {
        if !self
            .poke_after_join
            .iter()
            .any(|(r, p, _)| r == room_id && p == principal)
        {
            self.poke_after_join
                .push((room_id.to_owned(), principal.to_owned(), name.to_owned()));
        }
    }

    /// Not joining after all (devices not chosen): nobody is poked, and
    /// another call can start.
    pub fn cancel_join(&mut self) {
        self.poke_after_join.clear();
        self.checking_devices = false;
        self.preflight += 1;
    }

    /// Whether the check `attempt` is still the one under way.
    pub fn preflight_is(&self, attempt: u64) -> bool {
        self.checking_devices && self.preflight == attempt
    }

    /// The call link for a room.
    pub fn link_for(&self, id: &str) -> String {
        call::link(self.args.web_origin(), id)
    }

    pub fn set_name(&mut self, name: &str, cx: &mut Context<Self>) {
        let name = name.trim();
        if name.is_empty() {
            return;
        }
        if self.args.session.is_some() {
            // Shown at once: a call that starts now already carries it.
            self.args.name = name.to_owned();
            self.rename_profile(name, cx);
            cx.notify();
            return;
        }
        self.args.name = name.to_owned();
        self.store.name = Some(name.to_owned());
        self.store.save();
        cx.notify();
    }

    /// Into `room`'s call, asking first which microphone and camera to use
    /// if that's never been asked, or what's connected has changed since.
    fn start_call(&mut self, room: RoomRef, cx: &mut Context<Self>) {
        if self.args.session.is_none() {
            self.poke_after_join.clear();
            self.sign_in(Some(room.id), cx);
            return;
        }
        if self.checking_devices {
            // The one being asked about shows itself.
            devices::focus(cx);
            return;
        }
        if self.call.is_some() {
            self.poke_after_join.clear();
            return;
        }
        self.preflight_room = Some(room.id.clone());
        if self.store.devices.seen.is_none() {
            if devices::should_ask(&self.store.devices, &Default::default()) {
                self.checking_devices = true;
                self.preflight += 1;
                devices::open_before_call(room, None, self.preflight, cx);
                return;
            }
            return self.start_call_now(room, None, None, cx);
        }
        // Listing opens the audio device module, which the call is about
        // to open anyway: it's handed on, so it opens once.
        self.checking_devices = true;
        self.preflight += 1;
        let attempt = self.preflight;
        cx.spawn(async move |shell, cx| {
            let (lister, now) = cx
                .background_spawn(async move {
                    let lister = std::sync::Arc::new(cubie_core::devices::Lister::new());
                    let now = lister.list();
                    (lister, now)
                })
                .await;
            let _ = shell.update(cx, |shell, cx| {
                if !shell.preflight_is(attempt) {
                    return;
                }
                if devices::should_ask(&shell.store.devices, &now) {
                    devices::open_before_call(room, Some(lister), attempt, cx);
                } else {
                    shell.start_call_now(room, None, Some(lister), cx);
                }
            });
        })
        .detach();
    }

    /// Into `room`'s call now. `camera`: on or off as chosen before it;
    /// `lister` keeps the audio device module open until the call has it.
    pub fn start_call_now(
        &mut self,
        room: RoomRef,
        camera: Option<bool>,
        lister: Option<std::sync::Arc<cubie_core::devices::Lister>>,
        cx: &mut Context<Self>,
    ) {
        self.checking_devices = false;
        if self.call.is_some() {
            self.poke_after_join.clear();
            return;
        }
        let pokes: Vec<_> = std::mem::take(&mut self.poke_after_join)
            .into_iter()
            .filter(|(id, _, _)| *id == room.id)
            .collect();
        if let Some(lister) = lister {
            cx.spawn(async move |_, cx| {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(20))
                    .await;
                drop(lister);
            })
            .detach();
        }
        let call = Call::start(room, &self.args, cx);
        if let Some(camera) = camera {
            call.update(cx, |c, _| c.set_camera_on_join(camera));
        }
        for (_, principal, name) in pokes {
            call.update(cx, |c, cx| c.poke_or_queue(&principal, &name, cx));
        }
        let subscription = cx.subscribe(&call, |shell, call, ended: &Ended, cx| {
            shell.call_ended(&call, ended.clone(), cx)
        });
        self.call = Some((call, subscription));
        self.name_waiting(cx);
        #[cfg(target_os = "macos")]
        menus::set(true);
        // The call's windows open first (deferred), then home goes away.
        if let Some(home) = self.home.take() {
            cx.defer(move |cx| {
                let _ = home.update(cx, |_, window, _| window.remove_window());
            });
        }
        cx.notify();
    }

    fn call_ended(&mut self, call: &Entity<Call>, ended: Ended, cx: &mut Context<Self>) {
        self.store.record(&ended);
        self.store.save();
        let is = |slot: &Option<(Entity<Call>, Subscription)>| {
            slot.as_ref().is_some_and(|(c, _)| c == call)
        };
        // Keep the model alive until its windows have closed.
        if !is(&self.call) {
            let ended = if is(&self.waiting) {
                // The call you stepped away from ended without you: the
                // one you're in says so.
                let name = ended.room.name.clone();
                if let Some(current) = self.call() {
                    current.update(cx, |c, cx| c.waiting_ended(&name, cx));
                }
                self.waiting.take()
            } else {
                let at = self.leaving.iter().position(|(c, _)| c == call);
                at.map(|at| self.leaving.swap_remove(at))
            };
            cx.defer(move |_| drop(ended));
            self.name_waiting(cx);
            // Its history is new; Home shows what it showed.
            cx.notify();
            return;
        }
        let call = self.call.take();
        cx.defer(move |_| drop(call));
        self.forget_ended_waiting(cx);
        // Back to the call that waited for you.
        if let Some(waiting) = self.waiting.take() {
            waiting.0.update(cx, |c, cx| c.come_back(cx));
            self.call = Some(waiting);
            self.name_waiting(cx);
            cx.notify();
            return;
        }
        // Home opens on the call you left; one opened during it turns to it.
        if self.home.is_some() {
            home::with_home(cx, |home, window, cx| {
                home.select_latest(cx);
                window.activate_window();
            });
        } else {
            // Its first frame shows the room; this runs once it's open.
            self.open_home(cx);
            home::with_home(cx, |home, _, cx| home.select_latest(cx));
        }
        #[cfg(target_os = "macos")]
        menus::set(false);
        cx.notify();
    }

    /// Someone wants you in `room`'s call: the call you're in says so,
    /// unless that's the one.
    pub fn poked(
        &mut self,
        room: String,
        room_name: String,
        from: String,
        at: u64,
        cx: &mut Context<Self>,
    ) {
        let Some(call) = self.call() else {
            return;
        };
        if call.read(cx).room.id == room {
            return;
        }
        // It was on its way while its call ended: said to be over already.
        if self.pokes_over.get(&room).is_some_and(|over| at <= *over) {
            return;
        }
        self.forget_ended_waiting(cx);
        let back = self
            .waiting
            .as_ref()
            .is_some_and(|(waiting, _)| waiting.read(cx).room.id == room);
        let poke = call::Poke {
            room,
            room_name,
            from,
            back,
            at,
        };
        call.update(cx, |c, cx| c.show_poke(poke, cx));
    }

    /// The call in `room` you were poked into is over.
    pub fn poke_over(&mut self, room: &str, at: u64, cx: &mut Context<Self>) {
        // Remembered: a poke from before it may still be on its way.
        let over = self.pokes_over.entry(room.to_owned()).or_insert(at);
        *over = at.max(*over);
        if let Some(call) = self.call() {
            call.update(cx, |c, cx| c.poke_over(room, at, cx));
        }
    }

    /// Step from the call you're in into `room`'s. The one you're in waits
    /// for you, with everyone told you're away, if there's anyone in it
    /// and no other call waits already; otherwise you leave it. Into the
    /// call that waits, the two change places.
    pub fn switch_to(&mut self, room: RoomRef, cx: &mut Context<Self>) {
        if self.args.session.is_none() {
            return;
        }
        let Some(current) = self.call.take() else {
            return self.start_call(room, cx);
        };
        if current.0.read(cx).room.id == room.id {
            self.call = Some(current);
            return;
        }
        self.forget_ended_waiting(cx);
        let back = self
            .waiting
            .take_if(|(waiting, _)| waiting.read(cx).room.id == room.id);
        let waits = current.0.read(cx).can_wait() && self.waiting.is_none();
        let mode = current.0.read(cx).mode;
        current.0.update(
            cx,
            |c, cx| {
                if waits { c.step_away(cx) } else { c.leave(cx) }
            },
        );
        if waits {
            self.waiting = Some(current);
        } else {
            self.leaving.push(current);
        }
        match back {
            Some(waiting) => {
                waiting.0.update(cx, |c, cx| c.come_back(cx));
                self.call = Some(waiting);
                self.name_waiting(cx);
            }
            None => {
                // Straight in, with the devices of the call you were in:
                // asking now would leave that one on hold behind a window.
                self.start_call_now(room, None, None, cx);
                // As the call you were looking at: the pill, or its window.
                if let Some(call) = self.call() {
                    call.update(cx, |c, cx| c.set_mode(mode, cx));
                }
            }
        }
        cx.notify();
    }

    /// Leave the call that waits for you; you stay in the one you're in.
    pub fn leave_waiting(&mut self, cx: &mut Context<Self>) {
        if let Some(waiting) = self.waiting.take() {
            waiting.0.update(cx, |c, cx| c.leave(cx));
            self.leaving.push(waiting);
            self.name_waiting(cx);
            cx.notify();
        }
    }

    /// The call on hold may have ended and still be here: it keeps its
    /// place until its last words are in (your Mac transcribed it). It's
    /// no call to come back to, so it goes with the ones being left.
    fn forget_ended_waiting(&mut self, cx: &mut Context<Self>) {
        let ended = self
            .waiting
            .take_if(|(waiting, _)| waiting.read(cx).status == call::Status::Ended);
        if let Some(ended) = ended {
            self.leaving.push(ended);
            self.name_waiting(cx);
        }
    }

    /// The call you're in knows which one waits for you.
    fn name_waiting(&mut self, cx: &mut Context<Self>) {
        let name = self
            .waiting
            .as_ref()
            .map(|(waiting, _)| waiting.read(cx).room.name.clone());
        if let Some(call) = self.call() {
            call.update(cx, |c, cx| {
                if c.waiting != name {
                    c.waiting = name;
                    cx.notify();
                }
            });
        }
    }

    /// Home in front, opened if it isn't open. A call goes on as it is:
    /// the pill or the call window stays where it was.
    pub fn show_home(&mut self, cx: &mut Context<Self>) {
        // Signed out, the sign-in window is the app's one window.
        if self.args.session.is_none() && !self.args.name_given {
            return;
        }
        cx.activate(true);
        if self.naming {
            cx.defer(onboarding::open_first_run);
            return;
        }
        match self.home {
            Some(home) => {
                let _ = home.update(cx, |_, window, _| window.activate_window());
            }
            None => self.open_home(cx),
        }
    }

    /// Save the store a moment from now: typing doesn't write the whole
    /// file for every key, and closing the window that typed loses nothing.
    pub fn save_soon(&mut self, cx: &mut Context<Self>) {
        self.save_soon = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(600))
                .await;
            let _ = this.update(cx, |this, _| {
                this.save_soon = None;
                this.store.save();
            });
        }));
    }

    /// Quitting mid-call: leave properly, or the server shows a ghost of you
    /// in the room for another 20 s. Resolves once it has heard you leave.
    fn leave_for_quit(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<impl Future<Output = ()> + use<>> {
        self.quitting = true;
        if self.save_soon.take().is_some() {
            self.store.save();
        }
        // The call that waits for you too, and any still saying goodbye.
        let calls: Vec<Entity<Call>> = [&self.call, &self.waiting]
            .into_iter()
            .flatten()
            .chain(&self.leaving)
            .map(|(call, _)| call.clone())
            .collect();
        if calls.is_empty() {
            return None;
        }
        let closed: Vec<_> = calls
            .iter()
            .map(|call| {
                call.update(cx, |call, cx| {
                    call.leave_now(cx);
                    call.closed()
                })
            })
            .collect();
        Some(async move {
            for closed in closed {
                closed.await;
            }
        })
    }

    /// Deferred: the home window reads the shell while it's being built.
    pub fn open_home(&mut self, cx: &mut Context<Self>) {
        if self.home.is_some() || self.home_pending || self.quitting {
            return;
        }
        self.home_pending = true;
        let shell = cx.entity();
        cx.defer(move |cx| {
            let home = home::open(cx);
            let failed = home.is_none();
            shell.update(cx, |s, _| {
                s.home = home;
                s.home_pending = false;
            });
            if failed {
                quit_if_idle(cx);
            }
        });
    }
}

/// Quit once home is closed and there's no call. Not merely when no window
/// is open: switching call modes swaps windows. Checked when a window closes
/// and when one fails to open (which closes nothing).
pub fn quit_if_idle(cx: &mut App) {
    let s = Shell::global(cx).read(cx);
    if cx.windows().is_empty() && !s.in_call() && !s.home_pending && !s.checking_devices {
        cx.quit();
    }
}

/// Logs go to the terminal, or to ~/Library/Logs/Cubie/cubie.log when
/// started from Finder (`%LOCALAPPDATA%\Cubie\Logs\cubie.log` on Windows).
/// Each launch starts a fresh file; the last one is kept.
fn init_logging() {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| "cubie_desktop=debug,cubie_core=debug,livekit=info,warn".into());
    // DeepFilterNet warns of "clipping" on every frame above full scale, from
    // the audio thread. Our input gain puts loud voices there on purpose, and
    // the model works in floating point, so nothing clips. A separate filter,
    // so no RUST_LOG directive brings it back.
    let quiet_model = tracing_subscriber::filter::filter_fn(|meta| {
        let model = meta.target() == "df" || meta.target().starts_with("df::");
        !model || *meta.level() <= tracing::Level::ERROR
    });
    let builder = tracing_subscriber::fmt().with_env_filter(filter);
    let file = if std::io::stderr().is_terminal() {
        None
    } else {
        log_file()
    };
    match file {
        Some(file) => builder
            .with_ansi(false)
            .with_writer(std::sync::Mutex::new(file))
            .finish()
            .with(quiet_model)
            .init(),
        None => builder.finish().with(quiet_model).init(),
    }
    // Panics would otherwise vanish with stderr.
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        tracing::error!("{info}");
        default_hook(info);
    }));
}

fn log_file() -> Option<std::fs::File> {
    #[cfg(windows)]
    let dir = std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("Cubie\\Logs");
    #[cfg(not(windows))]
    let dir = std::path::PathBuf::from(std::env::var_os("HOME")?).join("Library/Logs/Cubie");
    std::fs::create_dir_all(&dir).ok()?;
    let path = dir.join("cubie.log");
    let _ = std::fs::rename(&path, dir.join("cubie.previous.log"));
    std::fs::File::create(path).ok()
}

fn finish_call_before_quit(
    closed: Option<impl Future<Output = ()>>,
    cx: &App,
) -> std::future::Ready<()> {
    // GPUI only gives the returned future 200 ms, but final transcripts
    // alone may take two seconds before LiveKit gets our goodbye. Wait
    // here, before returning that future, while the engine's own runtime
    // keeps working. Bound the wait so an offline server can't hold up quit.
    if let Some(closed) = closed {
        match cx
            .foreground_executor()
            .block_with_timeout(std::time::Duration::from_secs(3), closed)
        {
            Ok(()) => tracing::info!("left the call before quitting"),
            Err(_) => tracing::warn!("leaving the call before quitting timed out"),
        }
    }
    std::future::ready(())
}

fn main() {
    init_logging();
    let args = parse_args();
    tracing::info!(
        "cubie {} ({}), server {}",
        option_env!("CUBIE_VERSION").unwrap_or(env!("CARGO_PKG_VERSION")),
        std::env::consts::ARCH,
        args.server
    );

    // Cubie quits by its own rule (`on_window_closed` below), not GPUI's
    // on Windows of quitting with the last window: a call's windows swap,
    // and a call ending may have none open while its last words come in.
    let app = gpui_platform::application()
        .with_assets(assets::Assets)
        .with_quit_mode(gpui::QuitMode::Explicit);
    // Call links (`cubie://join/<room>`) arrive here, before or after launch.
    let (links_tx, links) = async_channel::unbounded::<String>();
    app.on_open_urls(move |urls| {
        for url in urls {
            let _ = links_tx.try_send(url);
        }
    });
    #[cfg(target_os = "macos")]
    app.on_reopen(menus::reopen);
    app.run(move |cx: &mut App| {
        let store = Store::load();
        cubie_core::devices::choose(store.devices.choice());
        let mut args = args.clone();
        // A Mac without an account starts at sign-in. `--name` is how tests
        // and development look at home without one.
        let signed_out = args.session.is_none() && !args.name_given && args.room.is_none();
        if !args.name_given
            && let Some(name) = &store.name
        {
            args.name = name.clone();
        }
        let shell = cx.new(|_| Shell {
            principal: None,
            room_creation: auth::PendingOperation::default(),
            auth_attempt: auth::SignInAttempt::default(),
            auth_message: String::new(),
            pending_room: None,
            args,
            store,
            call: None,
            waiting: None,
            leaving: Vec::new(),
            pokes_over: Default::default(),
            presence_asks: 0,
            room_lists: (0, 0),
            home: None,
            home_pending: false,
            naming: false,
            quitting: false,
            checking_devices: false,
            preflight: 0,
            preflight_room: None,
            poke_after_join: Vec::new(),
            save_soon: None,
        });
        cx.set_global(GlobalShell(shell.clone()));
        shell.update(cx, |s, cx| s.refresh_account(cx));
        #[cfg(target_os = "macos")]
        share_picker::bind_keys(cx);
        settings::bind_keys(cx);
        fullscreen::bind_keys(cx);
        text_input::bind_keys(cx);
        #[cfg(target_os = "macos")]
        quit::start(cx);
        #[cfg(target_os = "macos")]
        menus::start(cx);
        platform::log_window_events();

        shell.update(cx, |shell, cx| match shell.args.room.clone() {
            Some(id) => shell.start_call(
                RoomRef {
                    name: id.clone(),
                    id,
                    one_time: false,
                },
                cx,
            ),
            None if signed_out => shell.sign_in(None, cx),
            None => shell.open_home(cx),
        });

        // Quit once home is closed and there's no call. Not merely when no
        // window is open: switching call modes swaps windows.
        cx.on_window_closed(|cx, closed| {
            let shell = Shell::global(cx);
            // Home closed during a call: open a new one next time.
            shell.update(cx, |s, _| {
                if s.home.is_some_and(|h| h.window_id() == closed) {
                    s.home = None;
                }
            });
            quit_if_idle(cx);
        })
        .detach();

        cx.on_app_quit(|cx| {
            let closed = Shell::global(cx).update(cx, |shell, cx| shell.leave_for_quit(cx));
            finish_call_before_quit(closed, cx)
        })
        .detach();

        cx.spawn(async move |cx| {
            while let Ok(url) = links.recv().await {
                match room_from_link(&url) {
                    Some(room) => cx.update(|cx| {
                        Shell::global(cx).update(cx, |s, cx| {
                            if s.in_call() {
                                return;
                            }
                            s.join_link(room, cx);
                        })
                    }),
                    None => tracing::warn!("not a call link: {url}"),
                }
            }
        })
        .detach();

        #[cfg(target_os = "macos")]
        update::start(cx);
        #[cfg(feature = "snapshot")]
        snapshot::start(cx);
        cx.activate(true);
    });
}

#[cfg(test)]
mod tests {
    use super::room_from_link;

    // The snapshot feature enables GPUI's test executor.
    #[cfg(feature = "snapshot")]
    #[gpui::test]
    fn quit_waits_for_a_leave_slower_than_gpuis_shutdown_budget(cx: &mut gpui::TestAppContext) {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };
        use std::time::Duration;

        // Shutdown uses a wall-clock deadline; don't fast-forward the timer.
        cx.executor().allow_parking();
        let left = Arc::new(AtomicBool::new(false));
        cx.update(|cx| {
            let left = left.clone();
            cx.on_app_quit(move |cx| {
                let timer = cx.background_executor().timer(Duration::from_millis(350));
                let left = left.clone();
                super::finish_call_before_quit(
                    Some(async move {
                        timer.await;
                        left.store(true, Ordering::SeqCst);
                    }),
                    cx,
                )
            })
            .detach();
            cx.shutdown();
        });
        assert!(
            left.load(Ordering::SeqCst),
            "quit cut off the leave message"
        );
    }

    #[cfg(feature = "snapshot")]
    #[gpui::test]
    fn quit_is_bounded_when_leaving_never_finishes(cx: &mut gpui::TestAppContext) {
        use std::time::{Duration, Instant};

        cx.executor().allow_parking();
        let started = Instant::now();
        cx.update(|cx| {
            cx.on_app_quit(|cx| {
                super::finish_call_before_quit(Some(std::future::pending::<()>()), cx)
            })
            .detach();
            cx.shutdown();
        });
        let elapsed = started.elapsed();
        assert!(elapsed >= Duration::from_secs(3));
        assert!(elapsed < Duration::from_secs(6), "quit took {elapsed:?}");
    }

    #[test]
    fn call_links() {
        let room = |url| room_from_link(url);
        assert_eq!(
            room("cubie://join/quick-1a2b3c4d").as_deref(),
            Some("quick-1a2b3c4d")
        );
        assert_eq!(
            room("cubie://join/room-1-ab12/").as_deref(),
            Some("room-1-ab12")
        );
        assert_eq!(room("cubie://join/spike?x=1").as_deref(), Some("spike"));
        assert_eq!(room("cubie://open/spike").as_deref(), Some("spike"));
        assert_eq!(room("quipcall://join/spike").as_deref(), Some("spike"));
        assert_eq!(room("quipcall://open/spike").as_deref(), Some("spike"));
        assert_eq!(room("cubie://open/"), None);
        assert_eq!(room("cubie://join/"), None);
        assert_eq!(room("cubie://join/a%20b"), None);
        assert_eq!(room("https://cubiecall.com/?room=spike"), None);
    }
}
