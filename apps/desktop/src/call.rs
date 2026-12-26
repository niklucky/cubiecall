//! The call model, shared by every window of a call: the floating capsule,
//! screen-share windows and the regular window.
//!
//! Windows are views onto this model. Which windows exist follows from the
//! mode and the participants; `sync_windows` opens and closes them.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use cubie_core::{
    Engine, Event, Handover, MediaDevice, ModelInfo, ScreenSharePreset, SourceId, TrackKey,
    TranscribeOptions, VideoKind, VideoQuality, VideoSubscription,
};
use gpui::{
    App, AppContext as _, Bounds, ClipboardItem, Context, DisplayId, Entity, EventEmitter, Pixels,
    Task, WindowHandle, point, px, size,
};

use crate::capsule::{self, Capsule};
use crate::fullscreen::{self, Fullscreen};
use crate::models::{self, Models};
use crate::platform;
use crate::regular::Regular;
use crate::screen_window::{self, ScreenWindow};
#[cfg(target_os = "macos")]
use crate::share_picker::{self, Purpose, SharePicker};
use crate::store::{self, CallEvent, Happened, RecordingFile, SaidLine};
use crate::theme::first_name;
use crate::transcript::{self, Said, Transcript, TranscriptWindow};
use crate::video::SurfaceSink;
use crate::{Args, Shell};

/// Your own screen preview repaints at most this often: enough to see what
/// you share, without redrawing at 60 fps.
const PREVIEW_FPS: u32 = 15;
/// How long "Anna started recording" and similar notices stay.
const FLASH: Duration = Duration::from_secs(6);
/// How long the "you're muted" reminder shows.
const NUDGE: Duration = Duration::from_millis(2800);
/// The reminder's beep comes at most this often.
const BEEP_EVERY: Duration = Duration::from_secs(300);
/// Recordings are written by AVFoundation, so only a Mac records for now.
/// Elsewhere you still see who records, and stopping is theirs.
pub const RECORDS_HERE: bool = cfg!(target_os = "macos");
/// How often the key is looked at while you're muted, while you aren't,
/// and while hold to talk is off in Settings.
const KEY_POLL: Duration = Duration::from_millis(50);
const KEY_IDLE: Duration = Duration::from_millis(400);
const KEY_OFF: Duration = Duration::from_secs(2);
/// The key talks once it has been held this long by itself: Option is also
/// how "@" and "é" are typed, and how files are copied with a drag.
const KEY_HOLD_AFTER: Duration = Duration::from_millis(200);

/// The hold-to-talk key, as last looked at.
#[derive(Default)]
struct HoldKey {
    /// When it was first seen down.
    since: Option<Instant>,
    /// Another key or a mouse button went down meanwhile: it's typing or an
    /// Option-click, until the key comes up.
    typed: bool,
}

impl HoldKey {
    /// Whether to talk now. `down`: the key is held. `since_press`: how
    /// long ago any ordinary key or mouse button last went down.
    fn talk(&mut self, down: bool, since_press: Duration, now: Instant) -> bool {
        if !down {
            *self = Self::default();
            return false;
        }
        let held = now.duration_since(*self.since.get_or_insert(now));
        // The key was seen down up to one look after it went down: a press
        // just before that look counts as after it.
        if since_press <= held + KEY_POLL {
            self.typed = true;
        }
        !self.typed && held >= KEY_HOLD_AFTER
    }

    /// The key is down for something else now (the mic was clicked): it
    /// doesn't talk again until it has come up.
    fn spoil(&mut self) {
        if self.since.is_some() {
            self.typed = true;
        }
    }
}

#[derive(Clone, Debug)]
pub struct RoomRef {
    pub id: String,
    pub name: String,
    /// Quick call: not kept in the rooms list, only in history.
    pub one_time: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Joining,
    Connected,
    Ended,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Everyone in one floating glass capsule; no call window.
    Minimal,
    /// One window with tiles.
    Regular,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Camera {
    Off,
    Starting,
    On,
}

/// A video stream shown somewhere in the UI. Each frame repaints the entity
/// that owns it, and with it only the windows that show that entity.
pub struct Video {
    pub sink: Arc<SurfaceSink>,
    key: Option<TrackKey>,
    quality: Option<VideoQuality>,
    _subscription: Option<VideoSubscription>,
    _repaint: Task<()>,
}

impl Video {
    /// `max_fps` caps repaints (your own previews); remote video repaints on
    /// every frame.
    pub(crate) fn new<T: 'static>(
        label: &str,
        key: Option<TrackKey>,
        max_fps: Option<u32>,
        cx: &mut Context<T>,
    ) -> (Self, Arc<SurfaceSink>) {
        let (tx, rx) = async_channel::bounded::<()>(1);
        let sink = SurfaceSink::new(label.to_owned().into(), tx);
        let sink = Arc::new(match max_fps {
            Some(fps) => sink.with_max_fps(fps),
            None => sink,
        });
        let repaint = cx.spawn(async move |this, cx| {
            while rx.recv().await.is_ok() {
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        });
        let video = Self {
            sink: sink.clone(),
            key,
            quality: None,
            _subscription: None,
            _repaint: repaint,
        };
        (video, sink)
    }
}

pub struct Member {
    pub identity: String,
    pub name: String,
    pub is_local: bool,
    pub video: Option<Video>,
    /// What you're sharing, while you share (your own member only; other
    /// people's shares are [`Screen`]s with windows of their own).
    pub screen: Option<Video>,
    pub speaking: bool,
    pub mic_muted: bool,
    /// When they last joined, unmuted or spoke: the capsule shows whoever
    /// was active last.
    pub last_active: Option<Instant>,
    /// Their Mac could transcribe the call, with this model.
    pub can_transcribe: Option<&'static ModelInfo>,
    /// They stepped away into another call, without leaving this one.
    pub away: bool,
}

impl Member {
    /// Speaking now, or active within `quiet`, and not muted or away.
    pub fn is_active(&self, quiet: Duration) -> bool {
        !self.mic_muted
            && !self.away
            && (self.speaking || self.last_active.is_some_and(|t| t.elapsed() <= quiet))
    }
}

pub struct Screen {
    pub key: TrackKey,
    pub owner: String,
    pub video: Video,
}

#[derive(Clone, Debug)]
pub struct Ended {
    pub room: RoomRef,
    pub started: Option<SystemTime>,
    pub duration: Duration,
    pub people: Vec<String>,
    pub traffic_principal: Option<String>,
    pub traffic: Vec<store::Traffic>,
    pub events: Vec<CallEvent>,
    /// What you recorded in this call.
    pub recordings: Vec<RecordingFile>,
    /// What was said, if it was transcribed.
    pub transcript: Vec<SaidLine>,
}

/// Someone's Mac transcribes the call, yours or another's. One per call.
#[derive(Clone, Debug)]
pub struct Transcription {
    pub identity: String,
    pub name: String,
    pub model: Option<&'static ModelInfo>,
    pub mine: bool,
}

/// A question for you in the call, until answered.
#[derive(Clone, Debug, PartialEq)]
pub struct Prompt {
    /// Who it's about.
    pub identity: String,
    pub name: String,
    pub kind: PromptKind,
    /// Asked to take over: their claim when they asked.
    claim: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PromptKind {
    /// They ask your Mac to transcribe; `handover`: theirs does now.
    Asked { handover: bool },
    /// Their Mac transcribed and they left: carry on with yours?
    TakeOver,
}

/// Someone wants you in another call: the server passed it on to this one.
/// By the pill (or in the call window's title bar) until you answer, its
/// call ends, or [`POKE_LIFETIME`] is up.
#[derive(Clone, Debug, PartialEq)]
pub struct Poke {
    /// The room to join.
    pub room: String,
    pub room_name: String,
    /// Who asks, by name.
    pub from: String,
    /// It's the call you stepped away from: joining takes you back.
    pub back: bool,
    /// When it was sent, by the server's clock (unix ms): the same poke
    /// comes once per call you're in, and "over" takes back the ones before it.
    pub at: u64,
}

/// "Anna wants you in Family", or back in it.
pub fn poke_question(poke: &Poke) -> String {
    let who = first_name(&poke.from);
    if poke.back {
        format!("{who} wants you back in {}", poke.room_name)
    } else {
        format!("{who} wants you in {}", poke.room_name)
    }
}

/// What saying yes to a poke is called.
pub fn poke_yes(poke: &Poke) -> &'static str {
    if poke.back { "Go back" } else { "Join" }
}

/// What became of a poke you sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Poked {
    /// On its way to the server.
    Sending,
    /// They're in another call, and have been told.
    Reached,
    /// They aren't in any call: nothing can reach them there yet.
    NotInACall,
}

/// How long "Poked" stays on a button before they can be poked again: the
/// server takes one poke per person every ten seconds.
const POKED_FOR: Duration = Duration::from_secs(12);

/// Who a call identity belongs to: the server names each connection
/// "<account>:<connection>".
pub fn principal_of(identity: &str) -> &str {
    identity.split_once(':').map_or(identity, |(p, _)| p)
}

/// How long a poke stays if nothing takes it away.
const POKE_LIFETIME: Duration = Duration::from_millis(cubie_core::protocol::POKE_LIFETIME_MS);

/// Getting ready to transcribe on this Mac.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Preparing {
    /// The model is downloading; transcription starts when it's here.
    Download(&'static ModelInfo),
    /// The model is loading.
    Loading,
}

/// Someone is recording the call. There's one recording per call (two only
/// if two people press Record at once), and only whoever started it can
/// stop it.
#[derive(Clone, Debug)]
pub struct Recording {
    /// The recorder's identity; yours when `file` is set.
    pub identity: String,
    pub name: String,
    pub since: Instant,
    /// Your own recording: where it goes.
    pub file: Option<PathBuf>,
    /// The recorder's screen is in it too.
    pub screen: bool,
    /// When it started, since you connected.
    at: Duration,
}

impl Recording {
    pub fn is_mine(&self) -> bool {
        self.file.is_some()
    }
}

/// A line under the widget's row, or in the call window's title.
#[derive(Clone, Debug, PartialEq)]
pub struct Notice {
    pub text: String,
    pub error: bool,
    /// A button that goes with it.
    pub action: Option<NoticeAction>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum NoticeAction {
    /// A recording, saved.
    ShowInFinder(PathBuf),
    /// Where a model that failed to download (or load) can be tried again.
    Settings,
}

/// A notice that goes away by itself.
#[derive(Clone, Debug)]
struct Flash {
    notice: Notice,
    until: Instant,
}

#[derive(Default)]
struct Windows {
    capsule: Option<WindowHandle<Capsule>>,
    screens: HashMap<TrackKey, WindowHandle<ScreenWindow>>,
    fullscreen: HashMap<TrackKey, WindowHandle<Fullscreen>>,
    regular: Option<WindowHandle<Regular>>,
    transcript: Option<WindowHandle<TranscriptWindow>>,
}

pub struct Call {
    pub room: RoomRef,
    pub web_url: String,
    engine: Engine,
    traffic_principal: Option<String>,
    pub status: Status,
    pub me: Entity<Member>,
    pub others: Vec<Entity<Member>>,
    pub screens: Vec<Entity<Screen>>,
    /// Screen shares shown fullscreen, each on the display it was on.
    fullscreen: HashMap<TrackKey, Option<DisplayId>>,
    /// Where a share's floating window was when it last closed (it went
    /// fullscreen, or the call changed mode), to open it there again. In
    /// AppKit's coordinates: GPUI's are relative to a window's own display.
    screen_frames: HashMap<TrackKey, platform::Rect>,
    pub mic_on: bool,
    /// Unmuted only while a key or the mic button is held.
    pub held: bool,
    /// The hold is the key's: letting the key go ends it.
    key_held: bool,
    hold_key: HoldKey,
    /// When you were last told you're talking while muted, and when that
    /// last came with a beep.
    nudged: Option<Instant>,
    beeped: Option<Instant>,
    /// Hold to talk was on when the reminder came: it says so.
    nudge_hold: bool,
    pub camera: Camera,
    pub sharing: Option<ScreenSharePreset>,
    /// Preset to preselect next time you share.
    share_preset: ScreenSharePreset,
    #[cfg(target_os = "macos")]
    picker: Option<WindowHandle<SharePicker>>,
    /// When the call link was last copied (for the "copied" tick).
    pub copied_at: Option<Instant>,
    /// The recording the widget shows: yours, or the first of the others'.
    pub recording: Option<Recording>,
    /// Everyone else recording the call, in the order they started. Two
    /// Macs that press Record at once both record: the notice stays while
    /// any of them does.
    others_recording: Vec<Recording>,
    /// Asked to record; the engine hasn't answered yet.
    record_starting: bool,
    /// Your recordings in this call, saved or still going.
    recordings: Vec<RecordingFile>,
    /// Whose Mac transcribes the call, if anyone's.
    pub transcription: Option<Transcription>,
    pub preparing: Option<Preparing>,
    /// What was said, and what happened, in order.
    pub transcript: Entity<Transcript>,
    /// The transcript window is open (minimal mode).
    pub transcript_open: bool,
    /// Asked to transcribe, or to take over: waits for your answer.
    pub prompt: Option<Prompt>,
    /// Someone wants you in another call: waits for your answer.
    pub poke: Option<Poke>,
    /// The people you poked (by account), and what became of it.
    pub poked: HashMap<String, Poked>,
    /// People to poke as soon as this call connects (poked from a room before joining).
    poke_on_connect: Vec<(String, String)>,
    /// You stepped away into another call: this one waits, with no window,
    /// nothing of it heard or seen, and everyone in it told you're away.
    pub away: bool,
    /// The shares that were on as you stepped away: back, they're shown
    /// again without the timeline saying they started.
    shared_before_away: HashSet<TrackKey>,
    /// How you come back: unmuted, and with your camera on.
    back_unmuted: bool,
    back_with_camera: bool,
    /// The call you stepped away from to be in this one (its room's name):
    /// leaving this one takes you back there.
    pub waiting: Option<String>,
    /// The next start takes over from the Mac that asked.
    handover: Option<Handover>,
    /// Left while your Mac transcribed: the call goes into history once its
    /// last words are in. How long it lasted, and a timeout in case they
    /// never come.
    ending: Option<(Duration, Task<()>)>,
    flash: Option<Flash>,
    pub mode: Mode,
    pub waiting_for: Option<MediaDevice>,
    pub error: Option<String>,
    /// What the error's button does, if it has one.
    error_action: Option<NoticeAction>,
    /// Turn the camera on once connected (`--camera`).
    camera_on_connect: bool,
    /// Your Mac transcribed when the connection was lost: it carries on
    /// once you're back.
    transcribe_on_connect: bool,
    /// That start is under way: if another Mac took the transcript over
    /// meanwhile, it gives way without a word.
    resuming_transcript: bool,
    /// Which of your transcripts runs (the engine's id), and those of lost
    /// connections still finishing their last words.
    transcript_id: Option<u64>,
    draining: Vec<u64>,
    connected_at: Option<(SystemTime, Instant)>,
    people: BTreeSet<String>,
    /// Who joined, left, shared and recorded, for the call's timeline.
    pub events: Vec<CallEvent>,
    windows: Windows,
    /// How to reach the server, to join again.
    args: Args,
    /// Asking the server to let you in.
    joining: Option<Task<()>>,
    /// The connection was lost and you're joining again: the tries that
    /// failed so far.
    rejoin: Option<usize>,
    _tasks: Vec<Task<()>>,
    _models: gpui::Subscription,
    _settings: gpui::Subscription,
}

impl EventEmitter<Ended> for Call {}

/// Seconds between tries to join again after the connection was lost.
const REJOIN_BACKOFF: [u64; 6] = [1, 2, 4, 8, 15, 30];

impl Call {
    /// Join `room` and show the call in minimal mode.
    pub fn start(room: RoomRef, args: &Args, cx: &mut App) -> Entity<Call> {
        let args = args.clone();
        let call = cx.new(|cx| Call::new(room, &args, cx));
        schedule_sync(&call, cx);
        call
    }

    fn new(room: RoomRef, args: &Args, cx: &mut Context<Self>) -> Self {
        let (engine, events) = Engine::new().expect("start call engine");
        engine.enable_call_traffic();
        let events_task = cx.spawn(async move |this, cx| {
            while let Ok(event) = events.recv().await {
                if this
                    .update(cx, |call, cx| call.on_event(event, cx))
                    .is_err()
                {
                    break;
                }
            }
        });

        let identity = String::new();
        let transcript = cx.new(|_| Transcript::new(args.name.clone()));
        // Hold to talk: nothing tells an app without focus that a key went
        // down, so the key's state is looked at, often only while it matters.
        let key_task = cx.spawn(async move |this, cx| {
            let mut wait = KEY_IDLE;
            loop {
                cx.background_executor().timer(wait).await;
                let next = this.update(cx, |call, cx| {
                    let on = Shell::global(cx).read(cx).store.call.hold_to_talk;
                    let watching = on && call.status == Status::Connected && !call.away;
                    if watching || call.key_held {
                        let down = watching && crate::platform::key_down(crate::platform::HOLD_KEY);
                        let since_press = crate::platform::since_press();
                        let talk = call.hold_key.talk(down, since_press, Instant::now());
                        call.key_hold(talk, cx);
                    }
                    if !on {
                        KEY_OFF
                    } else if watching && (!call.mic_on || call.key_held) {
                        KEY_POLL
                    } else {
                        KEY_IDLE
                    }
                });
                match next {
                    Ok(next) => wait = next,
                    Err(_) => break,
                }
            }
        });
        // A download finishing starts the transcription waiting for it.
        let models = Models::global(cx);
        let models_task = cx.observe(&models, |call, models, cx| {
            call.advertise(cx);
            // Tried again from Settings: the error has had its say.
            if call.error_action == Some(NoticeAction::Settings) {
                let model = Shell::global(cx).read(cx).store.transcription.model();
                if matches!(
                    models.read(cx).state(model),
                    models::State::Downloading { .. } | models::State::Ready
                ) {
                    call.dismiss_error(cx);
                }
            }
            if let Some(Preparing::Download(model)) = call.preparing {
                match models.read(cx).state(model) {
                    models::State::Ready => call.start_engine(model, cx),
                    models::State::Failed(e) => {
                        call.preparing = None;
                        call.resuming_transcript = false;
                        // Short: the widget is narrow, and Settings says why.
                        tracing::warn!("downloading {}: {e}", model.name);
                        call.fail_with("Download failed".into(), Some(NoticeAction::Settings), cx);
                    }
                    models::State::Missing => call.preparing = None,
                    models::State::Downloading { .. } => {}
                }
                cx.notify();
            }
        });
        let me = cx.new(|_| Member {
            identity: identity.clone(),
            name: args.name.clone(),
            is_local: true,
            video: None,
            screen: None,
            speaking: false,
            mic_muted: true,
            last_active: None,
            can_transcribe: None,
            away: false,
        });

        let mut call = Self {
            room,
            web_url: args.web_origin().to_owned(),
            engine,
            traffic_principal: None,
            status: Status::Joining,
            me,
            others: Vec::new(),
            screens: Vec::new(),
            fullscreen: HashMap::new(),
            screen_frames: HashMap::new(),
            mic_on: false,
            held: false,
            key_held: false,
            hold_key: HoldKey::default(),
            nudged: None,
            beeped: None,
            nudge_hold: false,
            camera: Camera::Off,
            sharing: None,
            share_preset: ScreenSharePreset::PRESETS[1],
            #[cfg(target_os = "macos")]
            picker: None,
            copied_at: None,
            recording: None,
            others_recording: Vec::new(),
            record_starting: false,
            recordings: Vec::new(),
            transcription: None,
            preparing: None,
            transcript,
            transcript_open: false,
            prompt: None,
            poke: None,
            poked: HashMap::new(),
            poke_on_connect: Vec::new(),
            away: false,
            shared_before_away: HashSet::new(),
            back_unmuted: false,
            back_with_camera: false,
            waiting: None,
            handover: None,
            ending: None,
            flash: None,
            mode: if args.regular {
                Mode::Regular
            } else {
                Mode::Minimal
            },
            waiting_for: None,
            error: None,
            error_action: None,
            camera_on_connect: args.camera,
            transcribe_on_connect: false,
            resuming_transcript: false,
            transcript_id: None,
            draining: Vec::new(),
            connected_at: None,
            people: BTreeSet::new(),
            events: Vec::new(),
            windows: Windows::default(),
            args: args.clone(),
            joining: None,
            rejoin: None,
            _tasks: vec![events_task, key_task],
            _models: models_task,
            // Settings may change the model, and with it what this Mac can do.
            _settings: cx.observe(&Shell::global(cx), |call, _, cx| call.advertise(cx)),
        };
        call.join(Duration::ZERO, cx);
        call
    }

    /// Ask the server to let you in, after `delay`, then connect.
    fn join(&mut self, delay: Duration, cx: &mut Context<Self>) {
        let args = self.args.clone();
        let room = self.room.id.clone();
        self.joining = Some(cx.spawn(async move |this, cx| {
            if !delay.is_zero() {
                cx.background_executor().timer(delay).await;
            }
            let Ok(Some(join)) = this.update(cx, |call, _| {
                (call.status == Status::Joining).then(|| {
                    call.engine.join_at(
                        crate::auth::endpoint(&args.server),
                        &room,
                        args.session.as_deref().unwrap_or_default(),
                    )
                })
            }) else {
                return;
            };
            let result = join.await;
            let _ = this.update(cx, |call, cx| {
                if call.status != Status::Joining {
                    return;
                }
                call.waiting_for = None;
                match result {
                    Ok(info) => {
                        call.web_url = args.web_origin().to_owned();
                        call.traffic_principal = Some(principal_of(&info.identity).to_owned());
                        if let Some(name) = info
                            .room_name
                            .as_deref()
                            .filter(|name| !name.trim().is_empty())
                        {
                            // Preserve an explicitly saved local alias, otherwise
                            // use the authoritative name for header and history.
                            if call.room.one_time {
                                call.room.name = name.to_owned();
                            }
                        }
                        call.me.update(cx, |me, cx| {
                            me.identity = info.identity.clone();
                            cx.notify();
                        });
                        call.engine.connect(info);
                    }
                    Err(e) if crate::auth::unauthorized(&e) => {
                        let room = call.room.id.clone();
                        let expected_session = args.session.clone();
                        call.leave_now(cx);
                        // Ended first returns Home; then recover the exact failed
                        // session, without overwriting a newer account switch.
                        cx.defer(move |cx| {
                            Shell::global(cx).update(cx, |shell, cx| {
                                if shell.expire_session(expected_session.as_deref(), cx) {
                                    shell.sign_in(Some(room), cx);
                                }
                            })
                        });
                    }
                    // Still waking up: the network isn't back yet.
                    Err(e) if call.rejoin.is_some() && cubie_core::http::transient(&e) => {
                        tracing::info!("joining again: {e:#}");
                        call.try_rejoin_later(cx);
                    }
                    Err(e) => call.fail(format!("{e:#}"), cx),
                }
                cx.notify();
            });
        }));
    }

    /// The connection was lost (the Mac slept, say) and LiveKit gave up
    /// reconnecting: join again with a new token, as you were. Your mic
    /// opens as it was, your camera comes back; a screen share needs its
    /// picker, so it stops. Your recording stops (what it has is saved),
    /// and so does your transcript: start them again once you're back.
    fn rejoin(&mut self, reason: &str, cx: &mut Context<Self>) {
        tracing::warn!(reason, "connection lost: joining again");
        if let Some(recording) = self.recording.take().filter(Recording::is_mine) {
            self.keep_recording(&recording, recording.since.elapsed(), cx);
        }
        // A transcript still getting ready was for the old connection: the
        // engine drops it without a word. Yours stops with it: another
        // Mac may carry on, and you'd hear of it before it's done. Yours
        // starts again once you're back.
        self.transcribe_on_connect =
            self.preparing.take().is_some() || self.transcription.as_ref().is_some_and(|t| t.mine);
        self.resuming_transcript = false;
        self.handover = None;
        if let Some(t) = self.transcription.take_if(|t| t.mine) {
            self.draining.extend(self.transcript_id.take());
            self.log(t.name, Happened::StoppedTranscribing, cx);
        }
        let mic = self.mic_on && !self.held;
        self.held = false;
        self.key_held = false;
        self.hold_key.spoil();
        self.camera_on_connect |= self.camera != Camera::Off;
        // What's left of the old connection (camera, screen, audio device)
        // goes; the next one opens its own.
        self.engine.disconnect();
        self.engine.set_mic_opens_muted(!mic);
        // Coming back: it says so until it's on.
        self.camera = if self.camera_on_connect {
            Camera::Starting
        } else {
            Camera::Off
        };
        self.me.update(cx, |me, cx| {
            me.video = None;
            me.speaking = false;
            cx.notify();
        });
        if self.sharing.take().is_some() {
            let me = self.me.read(cx).name.clone();
            self.log(me, Happened::StoppedSharing, cx);
        }
        // A share still starting has its preview already.
        self.drop_preview(cx);
        // Nothing can be shared or recorded until you're back.
        #[cfg(target_os = "macos")]
        if let Some(picker) = self.picker.take() {
            close(&picker, cx);
        }
        // Their videos went with the connection; they come again once
        // you're back, and whoever left meanwhile goes then.
        for member in &self.others {
            member.update(cx, |m, cx| {
                m.video = None;
                m.speaking = false;
                cx.notify();
            });
        }
        self.screens.clear();
        self.status = Status::Joining;
        self.waiting_for = None;
        self.error = None;
        self.error_action = None;
        self.rejoin = Some(0);
        self.join(Duration::ZERO, cx);
    }

    /// Your Mac transcribed when the connection was lost: carry on, unless
    /// another Mac has taken over since.
    fn resume_transcript(&mut self, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.transcribe_on_connect) && self.can_transcribe() {
            self.resuming_transcript = true;
            self.start_transcribing(cx);
        }
    }

    /// Joining again failed for now: try again a little later, and ever
    /// less often, until you're back or you leave.
    fn try_rejoin_later(&mut self, cx: &mut Context<Self>) {
        let Some(failed) = &mut self.rejoin else {
            return;
        };
        let delay = REJOIN_BACKOFF[(*failed).min(REJOIN_BACKOFF.len() - 1)];
        *failed += 1;
        self.join(Duration::from_secs(delay), cx);
    }

    pub fn link(&self) -> String {
        link(&self.web_url, &self.room.id)
    }

    /// A notice for the capsule or the call window's title, if there's
    /// something to say.
    pub fn notice(&self) -> Option<Notice> {
        let plain = |text: String, error| Notice {
            text,
            error,
            action: None,
        };
        if let Some(device) = self.waiting_for {
            return Some(plain(
                format!("Allow {} access in the macOS prompt", device.label()),
                false,
            ));
        }
        if let Some(error) = &self.error {
            return Some(Notice {
                text: error.clone(),
                error: true,
                action: self.error_action.clone(),
            });
        }
        if self.status == Status::Joining {
            let what = if self.rejoin.is_some() {
                "Reconnecting…"
            } else {
                "Joining…"
            };
            return Some(plain(what.into(), false));
        }
        if self.nudging() {
            let how = if self.nudge_hold {
                "You're muted: click the mic, or hold it to talk."
            } else {
                "You're muted: click the mic to unmute."
            };
            return Some(plain(how.into(), false));
        }
        self.flash
            .as_ref()
            .filter(|f| f.until > Instant::now())
            .map(|f| f.notice.clone())
    }

    /// Show `notice` for a few seconds.
    fn flash(&mut self, notice: Notice, cx: &mut Context<Self>) {
        self.flash = Some(Flash {
            notice,
            until: Instant::now() + FLASH,
        });
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(FLASH).await;
            let _ = this.update(cx, |call, cx| {
                if call
                    .flash
                    .as_ref()
                    .is_some_and(|f| f.until <= Instant::now())
                {
                    call.flash = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn dismiss_notice(&mut self, cx: &mut Context<Self>) {
        self.error = None;
        self.error_action = None;
        self.flash = None;
        cx.notify();
    }

    pub fn members(&self) -> impl Iterator<Item = &Entity<Member>> {
        std::iter::once(&self.me).chain(self.others.iter())
    }

    /// How long you've been connected.
    pub fn elapsed(&self) -> Option<Duration> {
        self.connected_at.map(|(_, at)| at.elapsed())
    }

    pub fn data_used(&self, cx: &App) -> String {
        Shell::global(cx)
            .read(cx)
            .store
            .live_data_used(
                &self.room.id,
                self.traffic_principal.as_deref(),
                &self.traffic(),
            )
            .unwrap_or_else(|| "—".to_owned())
    }

    fn traffic(&self) -> Vec<store::Traffic> {
        self.engine
            .call_traffic()
            .into_iter()
            .map(Into::into)
            .collect()
    }

    /// When you connected, on the wall clock.
    pub fn connected_since(&self) -> Option<SystemTime> {
        self.connected_at.map(|(wall, _)| wall)
    }

    fn log(&mut self, who: String, what: Happened, cx: &mut Context<Self>) {
        let at = self.elapsed().map_or(0, |e| e.as_secs());
        let event = CallEvent { at, who, what };
        self.events.push(event.clone());
        self.transcript.update(cx, |t, cx| t.event(event, cx));
    }

    // ---- actions (called from any window) ---------------------------------

    pub fn toggle_mic(&mut self, cx: &mut Context<Self>) {
        // Held to talk counts as on, even before the engine has said so; and
        // a key still down mustn't turn it back on.
        let on = self.mic_on || self.held;
        self.held = false;
        self.key_held = false;
        self.hold_key.spoil();
        self.nudged = None;
        self.engine.set_mic_enabled(!on);
        // Joining again, there's no mic to tell yet: it opens as asked, and
        // the button says so now.
        if self.rejoin.is_some() {
            self.mic_on = !on;
            self.me.update(cx, |me, cx| {
                me.mic_muted = on;
                cx.notify();
            });
        }
        cx.notify();
    }

    /// Unmute while a key or the mic button is held, and mute again when
    /// it's let go. Nothing happens if you're unmuted anyway.
    pub fn hold_to_talk(&mut self, on: bool, cx: &mut Context<Self>) {
        // Nobody hears you while you're joining again.
        if on && self.rejoin.is_some() {
            return;
        }
        if on && !self.mic_on && !self.held {
            self.held = true;
            self.nudged = None;
            self.engine.set_mic_enabled(true);
        } else if !on && self.held {
            self.held = false;
            self.key_held = false;
            self.engine.set_mic_enabled(false);
        } else {
            return;
        }
        cx.notify();
    }

    /// The hold-to-talk key talks, or has stopped (see [`HoldKey`]).
    fn key_hold(&mut self, down: bool, cx: &mut Context<Self>) {
        if down && !self.mic_on && !self.held {
            self.key_held = true;
            self.hold_to_talk(true, cx);
        } else if !down && self.key_held {
            self.hold_to_talk(false, cx);
        }
    }

    /// You're talking while muted: say so for a moment, with one soft beep
    /// if Settings allows and the last one was long enough ago.
    pub fn talking_while_muted(&mut self, cx: &mut Context<Self>) {
        if self.mic_on || self.status != Status::Connected {
            return;
        }
        let now = Instant::now();
        self.nudged = Some(now);
        let settings = Shell::global(cx).read(cx).store.call.clone();
        self.nudge_hold = settings.hold_to_talk;
        if settings.muted_beep && self.beeped.is_none_or(|t| t.elapsed() >= BEEP_EVERY) {
            self.beeped = Some(now);
            crate::platform::soft_beep();
            tracing::info!("talking while muted: beep");
        }
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(NUDGE).await;
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }

    /// The "you're muted" reminder is showing.
    pub fn nudging(&self) -> bool {
        !self.mic_on && self.nudged.is_some_and(|t| t.elapsed() < NUDGE)
    }

    pub fn toggle_camera(&mut self, cx: &mut Context<Self>) {
        // Joining again: it starts once you're back, unless you change
        // your mind.
        if self.rejoin.is_some() {
            self.camera_on_connect = self.camera == Camera::Off;
            self.camera = if self.camera_on_connect {
                Camera::Starting
            } else {
                Camera::Off
            };
            cx.notify();
            return;
        }
        match self.camera {
            Camera::Off => {
                let (video, sink) = self
                    .me
                    .update(cx, |_, cx| Video::new("self-view", None, None, cx));
                self.engine.start_camera(Some(sink));
                self.me.update(cx, |me, cx| {
                    me.video = Some(video);
                    cx.notify();
                });
                self.camera = Camera::Starting;
            }
            Camera::On => {
                self.engine.stop_camera();
                self.me.update(cx, |me, cx| {
                    me.video = None;
                    cx.notify();
                });
                self.camera = Camera::Off;
            }
            Camera::Starting => {}
        }
        cx.notify();
    }

    /// Join with the camera on (or not), as chosen before the call.
    pub fn set_camera_on_join(&mut self, on: bool) {
        if self.status == Status::Joining {
            self.camera_on_connect = on;
        }
    }

    /// Another camera was chosen: yours, if it's on, changes over to it in
    /// one go (nothing says it went off meanwhile). Still starting, the
    /// engine opens the chosen one instead. Off, or joining again, it opens
    /// as the chosen one when it starts.
    pub fn camera_changed(&mut self, cx: &mut Context<Self>) {
        if self.rejoin.is_some() || self.away {
            return;
        }
        match self.camera {
            Camera::On => {
                if self.engine.restart_camera() {
                    self.camera = Camera::Starting;
                    cx.notify();
                }
            }
            Camera::Starting | Camera::Off => {}
        }
    }

    /// Another microphone or speaker was chosen: the call's sound changes over.
    pub fn use_chosen_devices(&self) {
        self.engine.use_chosen_devices();
    }

    /// Choose the microphone, speaker and camera.
    pub fn open_devices(&self, cx: &mut Context<Self>) {
        crate::devices::open_in_call(cx.entity(), cx);
    }

    /// Load picker choices and previews on the engine's worker pool.
    #[cfg(target_os = "macos")]
    pub fn screen_sources(
        &self,
        thumb_width: u32,
    ) -> async_channel::Receiver<anyhow::Result<cubie_core::ShareSourceUpdate>> {
        self.engine.screen_sources(thumb_width)
    }

    /// Stop sharing, or open the picker to start. Windows has no picker
    /// yet: libwebrtc's capturer shares the main screen, at the preset used
    /// last.
    pub fn toggle_share(&mut self, cx: &mut Context<Self>) {
        if self.sharing.is_some() {
            self.engine.stop_screen_share();
            return;
        }
        #[cfg(target_os = "macos")]
        self.open_picker(Purpose::Share, cx);
        #[cfg(not(target_os = "macos"))]
        self.share(SourceId::Display(0), self.share_preset, cx);
    }

    /// The share picker, to share or to record: brought to the front if it's
    /// open already.
    #[cfg(target_os = "macos")]
    fn open_picker(&mut self, purpose: Purpose, cx: &mut Context<Self>) {
        if let Some(picker) = self.picker
            && picker
                .update(cx, |_, window, _| window.activate_window())
                .is_ok()
        {
            return;
        }
        let call = cx.entity();
        let preset = self.share_preset;
        cx.defer(move |cx| {
            let picker = share_picker::open(call.clone(), preset, purpose, cx);
            call.update(cx, |c, _| c.picker = picker);
        });
    }

    pub fn share(&mut self, source: SourceId, preset: ScreenSharePreset, cx: &mut Context<Self>) {
        // Captured frames go straight to your circle, which turns into a
        // preview of the share: the same IOSurfaces, no copy.
        self.me.update(cx, |me, cx| {
            let (video, sink) = Video::new("self-screen", None, Some(PREVIEW_FPS), cx);
            self.engine
                .start_screen_share(Some(source), preset, Some(sink));
            me.screen = Some(video);
            cx.notify();
        });
        self.share_preset = preset;
        cx.notify();
    }

    /// Who is sharing their screen (identities), besides you.
    pub fn sharers(&self, cx: &App) -> Vec<String> {
        self.screens
            .iter()
            .map(|s| s.read(cx).key.participant.clone())
            .collect()
    }

    /// Someone's floating share window, to bring it to the front.
    pub fn share_window_of(&self, identity: &str) -> Option<WindowHandle<ScreenWindow>> {
        self.windows
            .screens
            .iter()
            .find(|(key, _)| key.participant == identity)
            .map(|(_, handle)| *handle)
    }

    pub fn is_fullscreen(&self, key: &TrackKey) -> bool {
        self.fullscreen.contains_key(key)
    }

    /// Show a screen share fullscreen on `display`. Its floating window
    /// comes back where it was afterwards.
    pub fn open_fullscreen(
        &mut self,
        key: TrackKey,
        display: Option<DisplayId>,
        cx: &mut Context<Self>,
    ) {
        if self.fullscreen.contains_key(&key) {
            return;
        }
        self.fullscreen.insert(key, display);
        cx.notify();
        schedule_sync(&cx.entity(), cx);
    }

    pub fn close_fullscreen(&mut self, key: &TrackKey, cx: &mut Context<Self>) {
        if self.fullscreen.remove(key).is_some() {
            cx.notify();
            schedule_sync(&cx.entity(), cx);
        }
    }

    pub fn invite(&self, cx: &mut Context<Self>) {
        crate::rooms::open(Some(self.room.id.clone()), cx);
    }

    pub fn copy_link(&mut self, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(self.link()));
        self.copied_at = Some(Instant::now());
        cx.notify();
        // Clear the tick after a moment.
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1600))
                .await;
            let _ = this.update(cx, |call, cx| {
                if call
                    .copied_at
                    .is_some_and(|t| t.elapsed() >= Duration::from_millis(1500))
                {
                    call.copied_at = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn set_mode(&mut self, mode: Mode, cx: &mut Context<Self>) {
        if self.mode != mode {
            self.mode = mode;
            cx.notify();
            schedule_sync(&cx.entity(), cx);
        }
    }

    /// The call window: brought to the front if it's open, else opened in
    /// place of the pill.
    pub fn show_window(&mut self, cx: &mut Context<Self>) {
        match self.windows.regular {
            Some(handle) if self.mode == Mode::Regular => cx.defer(move |cx| {
                let _ = handle.update(cx, |_, window, _| window.activate_window());
            }),
            _ => self.set_mode(Mode::Regular, cx),
        }
    }

    /// Home in front, opened if it isn't; the call stays as it is.
    pub fn show_home(&self, cx: &mut Context<Self>) {
        // Deferred: the shell reads the call while opening Home.
        cx.defer(|cx| crate::Shell::global(cx).update(cx, |s, cx| s.show_home(cx)));
    }

    pub fn dismiss_error(&mut self, cx: &mut Context<Self>) {
        self.error = None;
        self.error_action = None;
        cx.notify();
    }

    /// Start recording the call on this Mac, or stop your recording. Does
    /// nothing while someone else records: there's one recording per call,
    /// and only they can stop it.
    pub fn toggle_record(&mut self, cx: &mut Context<Self>) {
        match &self.recording {
            Some(r) if r.is_mine() => self.stop_recording(cx),
            _ => self.record_audio(cx),
        }
    }

    /// Nobody records yet, so you could.
    pub fn can_record(&self) -> bool {
        RECORDS_HERE
            && self.recording.is_none()
            && !self.record_starting
            && self.status == Status::Connected
    }

    /// Record everyone's voice on this Mac.
    pub fn record_audio(&mut self, cx: &mut Context<Self>) {
        self.start_recording(None, cx);
    }

    /// Pick a screen or window in the share picker, then record it with
    /// everyone's voice.
    pub fn choose_screen_to_record(&mut self, cx: &mut Context<Self>) {
        #[cfg(target_os = "macos")]
        if self.can_record() {
            self.open_picker(Purpose::Record, cx);
        }
        #[cfg(not(target_os = "macos"))]
        let _ = cx;
    }

    pub fn record_screen(
        &mut self,
        source: SourceId,
        preset: ScreenSharePreset,
        cx: &mut Context<Self>,
    ) {
        self.share_preset = preset;
        self.start_recording(Some((source, preset)), cx);
    }

    fn start_recording(
        &mut self,
        screen: Option<(SourceId, ScreenSharePreset)>,
        cx: &mut Context<Self>,
    ) {
        if !self.can_record() {
            return;
        }
        let ext = if screen.is_some() { "mp4" } else { "m4a" };
        let settings = Shell::global(cx).read(cx).store.recording.clone();
        let dir = store::recordings_dir(settings.folder.as_deref());
        self.engine.start_recording(
            recording_path(&dir, &self.room.name, ext),
            screen,
            settings.each_voice,
        );
        self.record_starting = true;
        cx.notify();
    }

    /// Stop your recording; only you can.
    pub fn stop_recording(&mut self, cx: &mut Context<Self>) {
        // One that's still starting never starts, and the engine says
        // nothing more about it.
        let starting = std::mem::take(&mut self.record_starting);
        if starting || self.recording.as_ref().is_some_and(Recording::is_mine) {
            self.engine.stop_recording();
            cx.notify();
        }
    }

    /// Nobody transcribes yet, so your Mac could.
    pub fn can_transcribe(&self) -> bool {
        self.transcription.is_none()
            && self.preparing.is_none()
            && self.status == Status::Connected
            && !self.away
    }

    /// Tell everyone whether this Mac could transcribe: its model is here.
    fn advertise(&self, cx: &mut Context<Self>) {
        let model = Shell::global(cx).read(cx).store.transcription.model();
        // Away, this Mac hears nothing of the call to transcribe.
        let ready = !self.away && Models::global(cx).read(cx).is_ready(model);
        self.engine.set_can_transcribe(ready.then_some(model));
    }

    /// Others whose Macs could transcribe: identity, name, model.
    pub fn capable(&self, cx: &App) -> Vec<(String, String, &'static ModelInfo)> {
        self.others
            .iter()
            .filter_map(|m| {
                let m = m.read(cx);
                Some((m.identity.clone(), m.name.clone(), m.can_transcribe?))
            })
            .collect()
    }

    /// Ask `identity`'s Mac to transcribe the call, or to take over from
    /// yours.
    pub fn ask_to_transcribe(&mut self, identity: &str, cx: &mut Context<Self>) {
        let handover = self.transcription.as_ref().is_some_and(|t| t.mine);
        if self.transcription.is_some() && !handover {
            return;
        }
        self.engine.ask_to_transcribe(identity, handover);
        let name = self
            .member(identity, cx)
            .map(|m| first_name(&m.read(cx).name).to_owned())
            .unwrap_or_default();
        self.flash(
            Notice {
                text: if handover {
                    format!("Asked {name} to take over")
                } else {
                    format!("Asked {name} to transcribe")
                },
                error: false,
                action: None,
            },
            cx,
        );
    }

    /// Yes to the prompt: transcribe on this Mac.
    pub fn accept_prompt(&mut self, cx: &mut Context<Self>) {
        let Some(prompt) = self.prompt.take() else {
            return;
        };
        match prompt.kind {
            PromptKind::Asked { handover } => {
                self.engine.answer_transcript_ask(&prompt.identity, true);
                self.handover = handover.then_some(Handover {
                    from: prompt.identity,
                    claim: prompt.claim,
                });
                self.start_transcribing(cx);
            }
            PromptKind::TakeOver => self.start_transcribing(cx),
        }
        cx.notify();
    }

    pub fn decline_prompt(&mut self, cx: &mut Context<Self>) {
        if let Some(prompt) = self.prompt.take() {
            if matches!(prompt.kind, PromptKind::Asked { .. }) {
                self.engine.answer_transcript_ask(&prompt.identity, false);
            }
            cx.notify();
        }
    }

    /// Transcribe the call on this Mac (downloading the model first if it
    /// isn't here), stop the transcript, or stop waiting for the download.
    pub fn toggle_transcribe(&mut self, cx: &mut Context<Self>) {
        match (&self.transcription, self.preparing) {
            (Some(_), _) => self.stop_transcribing(cx),
            (None, Some(Preparing::Download(model))) => {
                self.preparing = None;
                Models::global(cx).update(cx, |m, cx| m.cancel(model, cx));
                cx.notify();
            }
            (None, Some(Preparing::Loading)) => {}
            (None, None) => self.start_transcribing(cx),
        }
    }

    pub fn start_transcribing(&mut self, cx: &mut Context<Self>) {
        // Taking over from someone who asked: they transcribe until you do.
        let taking_over = self.handover.is_some()
            && self.preparing.is_none()
            && self.status == Status::Connected
            && !self.away
            && self.transcription.as_ref().is_some_and(|t| !t.mine);
        if !self.can_transcribe() && !taking_over {
            return;
        }
        let model = Shell::global(cx).read(cx).store.transcription.model();
        let models = Models::global(cx);
        if models.read(cx).is_ready(model) {
            self.start_engine(model, cx);
        } else {
            self.preparing = Some(Preparing::Download(model));
            models.update(cx, |m, cx| m.fetch(model, cx));
        }
        cx.notify();
    }

    fn start_engine(&mut self, model: &'static ModelInfo, cx: &mut Context<Self>) {
        let language = Shell::global(cx)
            .read(cx)
            .store
            .transcription
            .language
            .clone();
        self.engine.start_transcribing(TranscribeOptions {
            model,
            dir: store::models_dir(),
            language,
            handover: self.handover.take(),
            resume: self.resuming_transcript,
        });
        self.preparing = Some(Preparing::Loading);
        cx.notify();
    }

    /// Stop the transcript for everyone: anyone can, whoever's Mac does it.
    pub fn stop_transcribing(&mut self, cx: &mut Context<Self>) {
        match &self.transcription {
            Some(t) if t.mine => self.engine.stop_transcribing(),
            Some(t) => self.engine.ask_to_stop_transcript(&t.identity),
            None => return,
        }
        cx.notify();
    }

    /// Open or close the transcript window (minimal mode).
    pub fn set_transcript_open(&mut self, open: bool, cx: &mut Context<Self>) {
        if self.transcript_open != open {
            self.transcript_open = open;
            cx.notify();
            schedule_sync(&cx.entity(), cx);
        }
    }

    /// "On your Mac · Parakeet v3", "Anna's Mac · Parakeet v3", "Stopped"…
    pub fn transcript_status(&self, _cx: &App) -> String {
        let model =
            |m: Option<&'static ModelInfo>| m.map_or(String::new(), |m| format!(" · {}", m.name));
        match (&self.transcription, self.preparing) {
            (Some(t), _) if t.mine => format!("On {}{}", crate::ui::YOUR_COMPUTER, model(t.model)),
            (Some(t), _) => format!("On {}'s Mac{}", first_name(&t.name), model(t.model)),
            (None, Some(Preparing::Download(m))) => format!("Downloading {}…", m.name),
            (None, Some(Preparing::Loading)) => "Starting…".into(),
            (None, None) => "Stopped".into(),
        }
    }

    // ---- pokes, and stepping away ----------------------------------------

    /// Poke `principal` (an account with access to this room, called
    /// `name`), who isn't here: wherever they are in a call, their app says
    /// you want them in this one. What became of it shows here.
    pub fn poke_someone(&mut self, principal: &str, name: &str, cx: &mut Context<Self>) {
        self.send_poke(principal, name, false, cx);
    }

    fn send_poke(
        &mut self,
        principal: &str,
        name: &str,
        retry_once_after_connect: bool,
        cx: &mut Context<Self>,
    ) {
        if self.status != Status::Connected || self.away || self.poked.contains_key(principal) {
            return;
        }
        self.poked.insert(principal.to_owned(), Poked::Sending);
        cx.notify();
        let args = self.args.clone();
        let path = format!("/rooms/{}/poke", self.room.id);
        let (principal, first) = (principal.to_owned(), first_name(name).to_owned());
        cx.spawn(async move |this, cx| {
            let mut result = crate::auth::request(
                &args.server,
                args.session.as_deref(),
                &path,
                Some(serde_json::json!({"principal":principal})),
                "POST",
            )
            .await;
            // A poke queued before connect can arrive before LiveKit lists our
            // new participant; retry once after a short beat if still connected.
            if retry_once_after_connect
                && let Err(e) = &result
                && e.to_string().contains("Join the call to poke")
            {
                cx.background_executor()
                    .timer(Duration::from_millis(600))
                    .await;
                let still_in = this
                    .read_with(cx, |call, _| call.status == Status::Connected && !call.away)
                    .unwrap_or(false);
                if still_in {
                    result = crate::auth::request(
                        &args.server,
                        args.session.as_deref(),
                        &path,
                        Some(serde_json::json!({"principal":principal})),
                        "POST",
                    )
                    .await;
                }
            }
            let kept = this.update(cx, |call, cx| {
                let (state, text, error) = match &result {
                    Ok(v) if v["reached"] == true => {
                        (Some(Poked::Reached), format!("{first} is poked"), false)
                    }
                    Ok(v) if v["here"] == true => {
                        (None, format!("{first} is in the call already"), false)
                    }
                    Ok(_) => (
                        Some(Poked::NotInACall),
                        format!("Can't reach {first}: not in a call"),
                        false,
                    ),
                    Err(e) => (None, format!("Couldn't poke {first}: {e}"), true),
                };
                tracing::info!(%principal, ?state, "poke: {text}");
                match state {
                    Some(state) => call.poked.insert(principal.clone(), state),
                    None => call.poked.remove(&principal),
                };
                call.flash(
                    Notice {
                        text,
                        error,
                        action: None,
                    },
                    cx,
                );
                state.is_some()
            });
            if !matches!(kept, Ok(true)) {
                return;
            }
            cx.background_executor().timer(POKED_FOR).await;
            let _ = this.update(cx, |call, cx| {
                call.poked.remove(&principal);
                cx.notify();
            });
        })
        .detach();
    }

    /// Poke `principal` right away if connected, or as soon as this call connects.
    pub fn poke_or_queue(&mut self, principal: &str, name: &str, cx: &mut Context<Self>) {
        if self.away {
            return;
        }
        match self.status {
            Status::Connected => self.poke_someone(principal, name, cx),
            Status::Joining => {
                if !self.poked.contains_key(principal)
                    && !self.poke_on_connect.iter().any(|(id, _)| id == principal)
                {
                    self.poke_on_connect
                        .push((principal.to_owned(), name.to_owned()));
                    cx.notify();
                }
            }
            Status::Ended => {}
        }
    }

    /// Status of a poke for `principal`, including one waiting for connect.
    pub fn poke_state(&self, principal: &str) -> Option<Poked> {
        if self.poke_on_connect.iter().any(|(id, _)| id == principal) {
            Some(Poked::Sending)
        } else {
            self.poked.get(principal).copied()
        }
    }

    /// Sorted snapshot of all active/queued pokes, for Home change tracking.
    pub fn active_pokes(&self) -> Vec<(String, Poked)> {
        let mut out: Vec<(String, Poked)> =
            self.poked.iter().map(|(k, v)| (k.clone(), *v)).collect();
        for (id, _) in &self.poke_on_connect {
            if !self.poked.contains_key(id) {
                out.push((id.clone(), Poked::Sending));
            }
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    /// Someone wants you in another call: say so, with a chime, until you
    /// answer. The same poke again (it came by the call on hold too)
    /// changes nothing; pressed again, it chimes again.
    pub fn show_poke(&mut self, poke: Poke, cx: &mut Context<Self>) {
        // Shown already, or this call is over and has nowhere to show it.
        if self.poke.as_ref() == Some(&poke) || self.status == Status::Ended {
            return;
        }
        // Older than the one on show: it arrived late, and changes nothing.
        if self.poke.as_ref().is_some_and(|shown| poke.at < shown.at) {
            return;
        }
        tracing::info!(room = %poke.room, from = %poke.from, "poked");
        crate::platform::chime();
        let shown = poke.clone();
        self.poke = Some(poke);
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(POKE_LIFETIME).await;
            let _ = this.update(cx, |call, cx| {
                if call.poke.take_if(|p| *p == shown).is_some() {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// The call in `room` is over: a poke into it has nothing to join.
    pub fn poke_over(&mut self, room: &str, at: u64, cx: &mut Context<Self>) {
        // One sent since is for a call that's on again.
        if self
            .poke
            .take_if(|p| p.room == room && p.at <= at)
            .is_some()
        {
            tracing::info!(room, "the call you were poked into is over");
            cx.notify();
        }
    }

    /// Yes to the poke: step into that call. This one waits if there's
    /// anyone in it, and everyone here sees you're away.
    pub fn accept_poke(&mut self, cx: &mut Context<Self>) {
        let Some(poke) = self.poke.take() else {
            return;
        };
        cx.notify();
        let room = RoomRef {
            id: poke.room,
            name: poke.room_name,
            one_time: false,
        };
        // Deferred: the shell reads and changes this call.
        cx.defer(move |cx| Shell::global(cx).update(cx, |s, cx| s.switch_to(room, cx)));
    }

    pub fn decline_poke(&mut self, cx: &mut Context<Self>) {
        if self.poke.take().is_some() {
            cx.notify();
        }
    }

    /// There's a call to come back to: you're in it, with someone else.
    pub fn can_wait(&self) -> bool {
        self.status == Status::Connected && !self.away && !self.others.is_empty()
    }

    /// Step away into another call without leaving this one. Your
    /// microphone, camera and share stop here, your recording and your
    /// Mac's transcript too (it hears nothing more to keep), the call's
    /// windows close, and everyone sees you're away. [`Call::come_back`]
    /// undoes it.
    pub fn step_away(&mut self, cx: &mut Context<Self>) {
        if !self.can_wait() {
            return;
        }
        tracing::info!(room = %self.room.id, "stepping away");
        self.away = true;
        self.shared_before_away = self
            .screens
            .iter()
            .map(|s| s.read(cx).key.clone())
            .collect();
        self.back_unmuted = self.mic_on && !self.held;
        self.back_with_camera = self.camera != Camera::Off;
        self.held = false;
        self.key_held = false;
        self.hold_key.spoil();
        self.nudged = None;
        self.poke = None;
        self.poke_on_connect.clear();
        self.engine.set_mic_enabled(false);
        if self.camera != Camera::Off {
            self.engine.stop_camera();
            self.camera = Camera::Off;
            self.me.update(cx, |me, cx| {
                me.video = None;
                cx.notify();
            });
        }
        // One that's still starting too: it has its preview already.
        self.engine.stop_screen_share();
        self.drop_preview(cx);
        #[cfg(target_os = "macos")]
        if let Some(picker) = self.picker.take() {
            close(&picker, cx);
        }
        self.stop_recording(cx);
        // Yours stops for everyone; one still getting ready never starts
        // (a download goes on, for next time).
        if self.transcription.as_ref().is_some_and(|t| t.mine)
            || self.preparing == Some(Preparing::Loading)
        {
            self.engine.stop_transcribing();
        }
        self.preparing
            .take_if(|p| matches!(p, Preparing::Download(_)));
        self.transcribe_on_connect = false;
        self.handover = None;
        self.decline_prompt(cx);
        // Away, this Mac hears nothing of the call to transcribe.
        self.engine.set_can_transcribe(None);
        self.engine.set_away(true);
        let me = self.me.read(cx).name.clone();
        self.log(me, Happened::SteppedAway, cx);
        cx.notify();
        schedule_sync(&cx.entity(), cx);
    }

    /// The call you stepped away from has nobody else in it: leave it, in
    /// a moment, if that's still so. And not while the connection is being
    /// made anew, when everyone seems to go and is back once it's up. A
    /// connection that doesn't come back ends the call by itself.
    fn leave_if_alone(&mut self, cx: &mut Context<Self>) {
        if !self.away || !self.others.is_empty() || self.status == Status::Ended {
            return;
        }
        // Not at once: as a connection starts anew, the room empties a
        // moment before it says it's reconnecting.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(2)).await;
                let again = this.update(cx, |call, cx| {
                    let alone = call.away && call.others.is_empty() && call.status != Status::Ended;
                    if alone && !call.engine.reconnecting() {
                        call.leave(cx);
                    }
                    alone && call.status != Status::Ended
                });
                if !again.unwrap_or(false) {
                    return;
                }
            }
        })
        .detach();
    }

    /// Back in the call you stepped away from, as you were: its windows
    /// open, everyone is heard and seen again, your microphone and camera
    /// come back.
    pub fn come_back(&mut self, cx: &mut Context<Self>) {
        if !self.away || self.status == Status::Ended {
            return;
        }
        tracing::info!(room = %self.room.id, "back in the call");
        self.away = false;
        self.engine.set_away(false);
        self.engine
            .set_mic_enabled(std::mem::take(&mut self.back_unmuted));
        if std::mem::take(&mut self.back_with_camera) {
            self.toggle_camera(cx);
        }
        // Deferred: it reads the shell, which may be what brought you back.
        let call = cx.entity();
        cx.defer(move |cx| call.update(cx, |c, cx| c.advertise(cx)));
        let me = self.me.read(cx).name.clone();
        self.log(me, Happened::CameBack, cx);
        self.flash(
            Notice {
                text: format!("Back in {}", self.room.name),
                error: false,
                action: None,
            },
            cx,
        );
        schedule_sync(&cx.entity(), cx);
    }

    /// The call that waited for you ended while you were here.
    pub fn waiting_ended(&mut self, name: &str, cx: &mut Context<Self>) {
        if self.status != Status::Ended {
            self.flash(
                Notice {
                    text: format!("The call in {name} ended"),
                    error: false,
                    action: None,
                },
                cx,
            );
        }
    }

    /// Leave the call that waits for you, and stay in this one.
    pub fn leave_waiting(&self, cx: &mut Context<Self>) {
        cx.defer(|cx| Shell::global(cx).update(cx, |s, cx| s.leave_waiting(cx)));
    }

    /// Resolves once the server knows you left (see [`Call::leave`]).
    pub fn closed(&self) -> impl Future<Output = ()> + use<> {
        self.engine.closed()
    }

    pub fn leave(&mut self, cx: &mut Context<Self>) {
        self.end(true, cx);
    }

    /// Leave without waiting for your Mac's last words: the app quits.
    pub fn leave_now(&mut self, cx: &mut Context<Self>) {
        self.end(false, cx);
    }

    fn end(&mut self, wait_for_words: bool, cx: &mut Context<Self>) {
        if self.status == Status::Ended {
            // Quitting while the last words come: keep the call as it is.
            if !wait_for_words && let Some((duration, _)) = self.ending.take() {
                self.flush_traffic_before_quit(cx);
                self.ended(duration, cx);
            }
            return;
        }
        // Leaving finishes your recording too (the engine closes the file).
        if let Some(recording) = self.recording.take().filter(Recording::is_mine) {
            self.keep_recording(&recording, recording.since.elapsed(), cx);
        }
        self.joining = None;
        self.rejoin = None;
        self.poke_on_connect.clear();
        self.engine.disconnect();
        self.status = Status::Ended;
        #[cfg(target_os = "macos")]
        if let Some(picker) = self.picker.take() {
            close(&picker, cx);
        }
        let duration = self
            .connected_at
            .map_or(Duration::ZERO, |(_, mono)| mono.elapsed());
        // The windows close now. History may still need the last traffic
        // sample or the words already on their way from transcription.
        let flush = self.engine.traffic_flushed();
        if wait_for_words && (self.words_to_come() || flush.is_some()) {
            let timeout = cx.spawn(async move |this, cx| {
                if let Some(flush) = flush {
                    flush.await;
                    let _ = this.update(cx, |this, cx| this.words_are_in(cx));
                }
                cx.background_executor()
                    .timer(Duration::from_secs(10))
                    .await;
                let _ = this.update(cx, |this, cx| this.keep_ended(cx));
            });
            self.ending = Some((duration, timeout));
        } else {
            if !wait_for_words {
                self.flush_traffic_before_quit(cx);
            }
            self.ended(duration, cx);
        }
        cx.notify();
        schedule_sync(&cx.entity(), cx);
    }

    fn flush_traffic_before_quit(&self, cx: &App) {
        // The shutdown hook may still hold the app while it waits for the
        // goodbye. Keep the final sample before emitting history on that path.
        if let Some(flush) = self.engine.traffic_flushed() {
            let _ = cx
                .foreground_executor()
                .block_with_timeout(Duration::from_millis(300), flush);
        }
    }

    /// Your Mac's transcripts still have words on the way: yours now, or
    /// a lost connection's.
    fn words_to_come(&self) -> bool {
        !self.draining.is_empty() || self.transcription.as_ref().is_some_and(|t| t.mine)
    }

    /// After leaving, a transcript's last words are in: keep the call once
    /// all of them are.
    fn words_are_in(&mut self, cx: &mut Context<Self>) {
        if !self.words_to_come() && self.engine.traffic_flushed().is_none() {
            self.keep_ended(cx);
        }
    }

    fn keep_ended(&mut self, cx: &mut Context<Self>) {
        if let Some((duration, _)) = self.ending.take() {
            self.ended(duration, cx);
        }
    }

    fn ended(&mut self, duration: Duration, cx: &mut Context<Self>) {
        cx.emit(Ended {
            room: self.room.clone(),
            started: self.connected_at.map(|(wall, _)| wall),
            duration,
            people: self.people.iter().cloned().collect(),
            traffic_principal: self.traffic_principal.clone(),
            traffic: self.connected_at.map_or_else(Vec::new, |_| self.traffic()),
            events: self.events.clone(),
            recordings: self.recordings.clone(),
            transcript: self.transcript.read(cx).saved(),
        });
    }

    /// Ask for the simulcast layer that fits a view `pixel_height` device
    /// pixels tall, so small circles don't decode 720p.
    pub fn fit_video(&mut self, member: &Entity<Member>, pixel_height: f32, cx: &mut App) {
        let quality = match pixel_height {
            h if h >= 540.0 => VideoQuality::High,
            h if h >= 270.0 => VideoQuality::Medium,
            _ => VideoQuality::Low,
        };
        let engine = &self.engine;
        member.update(cx, |m, _| {
            if let Some(video) = &mut m.video
                && let Some(key) = &video.key
                && video.quality != Some(quality)
            {
                engine.set_video_quality(key, quality);
                video.quality = Some(quality);
            }
        });
    }

    // ---- engine events ----------------------------------------------------

    /// A transcript started: show it, unless Settings says not to.
    fn open_transcript_by_itself(&mut self, cx: &mut Context<Self>) {
        let keep_closed = Shell::global(cx)
            .read(cx)
            .store
            .transcription
            .keep_window_closed;
        if !keep_closed {
            self.set_transcript_open(true, cx);
        }
    }

    /// The widget shows your recording while you record, otherwise the
    /// first of the others' still going.
    fn show_recording(&mut self) {
        if self.recording.as_ref().is_none_or(|r| !r.is_mine()) {
            self.recording = self.others_recording.first().cloned();
        }
    }

    /// Remember your recording for the call's history.
    fn keep_recording(
        &mut self,
        recording: &Recording,
        duration: Duration,
        cx: &mut Context<Self>,
    ) {
        if let Some(file) = &recording.file {
            // The engine puts each voice's file there, if Settings asked.
            let voices = file
                .file_stem()
                .map(|stem| file.with_file_name(format!("{} voices", stem.to_string_lossy())))
                .filter(|dir| dir.is_dir());
            self.recordings.push(RecordingFile {
                path: file.clone(),
                at: recording.at.as_secs(),
                duration_secs: duration.as_secs(),
                screen: recording.screen,
                at_ms: Some(recording.at.as_millis() as i64),
                voices,
            });
            let me = self.me.read(cx).name.clone();
            self.log(me, Happened::StoppedRecording, cx);
        }
    }

    fn fail(&mut self, message: String, cx: &mut Context<Self>) {
        self.fail_with(message, None, cx);
    }

    /// An error with a button: Settings, say.
    fn fail_with(&mut self, message: String, action: Option<NoticeAction>, cx: &mut Context<Self>) {
        tracing::warn!("{message}");
        self.error = Some(message);
        self.error_action = action;
        cx.notify();
    }

    fn drop_preview(&mut self, cx: &mut Context<Self>) {
        self.me.update(cx, |me, cx| {
            if me.screen.take().is_some() {
                cx.notify();
            }
        });
    }

    fn member(&self, identity: &str, cx: &App) -> Option<Entity<Member>> {
        self.others
            .iter()
            .find(|m| m.read(cx).identity == identity)
            .cloned()
    }

    fn on_event(&mut self, event: Event, cx: &mut Context<Self>) {
        // You, from before joining again, still in the room for a while.
        if event
            .from_someone()
            .is_some_and(|id| self.engine.was_me(id))
        {
            return;
        }
        let mut windows_changed = false;
        match event {
            Event::Connected { others, .. } => {
                self.status = Status::Connected;
                self.waiting_for = None;
                if self.rejoin.take().is_some() {
                    // Back: whoever left meanwhile has gone.
                    let gone: Vec<String> = self
                        .others
                        .iter()
                        .map(|m| m.read(cx).identity.clone())
                        .filter(|id| !others.contains(id))
                        .collect();
                    for identity in gone {
                        self.on_event(Event::ParticipantLeft { identity }, cx);
                    }
                    windows_changed = true;
                } else {
                    let now = SystemTime::now();
                    self.connected_at = Some((now, Instant::now()));
                    self.transcript.update(cx, |t, _| t.connected(now));
                }
                self.resume_transcript(cx);
                if std::mem::take(&mut self.camera_on_connect) {
                    // Shown as starting while you joined again.
                    self.camera = Camera::Off;
                    self.toggle_camera(cx);
                }
                for (principal, name) in std::mem::take(&mut self.poke_on_connect) {
                    self.send_poke(&principal, &name, true, cx);
                }
            }
            // Away, there's nobody at this call to tell, and joining again
            // would bring its sound into the call you're in: it's left.
            Event::Disconnected { reason, .. } if self.away => {
                tracing::warn!(reason, "the call you stepped away from is gone");
                self.leave(cx);
                return;
            }
            Event::Disconnected { reason, lost } => {
                if lost && self.status == Status::Connected {
                    self.rejoin(&reason, cx);
                    windows_changed = true;
                } else if self.status != Status::Ended && self.waiting.is_some() {
                    // Gone for good (the room was closed, say), and a call
                    // waits for you: back to it, not stuck here until Leave.
                    tracing::warn!(reason, "the call is gone: back to the one on hold");
                    self.leave(cx);
                    return;
                } else if self.status != Status::Ended {
                    self.fail(format!("disconnected: {reason}"), cx);
                }
            }
            Event::WaitingForPermission(device) => self.waiting_for = Some(device),
            Event::ParticipantJoined { identity, name } => {
                let name = if name.trim().is_empty() {
                    identity.clone()
                } else {
                    name
                };
                self.people.insert(name.clone());
                if self.member(&identity, cx).is_none() {
                    self.log(name.clone(), Happened::Joined, cx);
                    let member = cx.new(|_| Member {
                        identity,
                        name,
                        is_local: false,
                        video: None,
                        screen: None,
                        speaking: false,
                        mic_muted: false,
                        last_active: Some(Instant::now()),
                        can_transcribe: None,
                        away: false,
                    });
                    self.others.push(member);
                    windows_changed = true;
                }
            }
            Event::ParticipantLeft { identity } => {
                if let Some(member) = self.member(&identity, cx) {
                    let name = member.read(cx).name.clone();
                    self.log(name, Happened::Left, cx);
                }
                // Their recording stops with them; it stays on their Mac.
                if let Some(ix) = self
                    .others_recording
                    .iter()
                    .position(|r| r.identity == identity)
                {
                    let r = self.others_recording.remove(ix);
                    self.show_recording();
                    let first = first_name(&r.name).to_owned();
                    self.log(r.name, Happened::StoppedRecording, cx);
                    self.flash(
                        Notice {
                            text: format!("{first} left; their recording stopped"),
                            error: false,
                            action: None,
                        },
                        cx,
                    );
                }
                if let Some(t) = self.transcription.take_if(|t| t.identity == identity) {
                    self.log(t.name.clone(), Happened::StoppedTranscribing, cx);
                    // Whoever's Mac can carry on is asked; the first to
                    // start wins.
                    let model = Shell::global(cx).read(cx).store.transcription.model();
                    if Models::global(cx).read(cx).is_ready(model)
                        && self.preparing.is_none()
                        && !self.away
                    {
                        self.prompt = Some(Prompt {
                            identity: t.identity.clone(),
                            name: t.name.clone(),
                            kind: PromptKind::TakeOver,
                            claim: None,
                        });
                    } else if self.flash.is_none() {
                        self.flash(
                            Notice {
                                text: format!(
                                    "{} left; the transcript stopped",
                                    first_name(&t.name)
                                ),
                                error: false,
                                action: None,
                            },
                            cx,
                        );
                    }
                }
                // Whoever asked you is gone.
                if self.prompt.as_ref().is_some_and(|p| {
                    p.identity == identity && matches!(p.kind, PromptKind::Asked { .. })
                }) {
                    self.prompt = None;
                }
                let before = self.others.len() + self.screens.len();
                self.others.retain(|m| m.read(cx).identity != identity);
                self.screens
                    .retain(|s| s.read(cx).key.participant != identity);
                windows_changed = before != self.others.len() + self.screens.len();
                // Everyone left the call you stepped away from: there's
                // nothing to come back to.
                if self.away && self.others.is_empty() {
                    self.leave_if_alone(cx);
                    return;
                }
            }
            Event::VideoTrackAdded { key, kind, track } => match kind {
                VideoKind::Camera => {
                    if let Some(member) = self.member(&key.participant, cx) {
                        let engine = &self.engine;
                        member.update(cx, |m, cx| {
                            let (mut video, sink) =
                                Video::new(&format!("{}/camera", m.identity), Some(key), None, cx);
                            video._subscription = Some(engine.attach_video(&track, sink));
                            m.video = Some(video);
                            cx.notify();
                        });
                    }
                }
                VideoKind::Screen => {
                    let owner = self
                        .member(&key.participant, cx)
                        .map(|m| m.read(cx).name.clone())
                        .unwrap_or_else(|| key.participant.clone());
                    // Back from away, a share that was on before you went
                    // didn't start now.
                    if !self.shared_before_away.remove(&key) {
                        self.log(owner.clone(), Happened::StartedSharing, cx);
                    }
                    let engine = &self.engine;
                    let screen = cx.new(|cx| {
                        let (mut video, sink) = Video::new(
                            &format!("{}/screen", key.participant),
                            Some(key.clone()),
                            None,
                            cx,
                        );
                        video._subscription = Some(engine.attach_video(&track, sink));
                        Screen { key, owner, video }
                    });
                    self.screens.push(screen);
                    windows_changed = true;
                }
            },
            Event::VideoTrackRemoved { key } => {
                // Away, it's you who stopped watching, not they who stopped.
                if !self.away
                    && let Some(screen) = self.screens.iter().find(|s| s.read(cx).key == key)
                {
                    let owner = screen.read(cx).owner.clone();
                    self.log(owner, Happened::StoppedSharing, cx);
                }
                let before = self.screens.len();
                self.screens.retain(|s| s.read(cx).key != key);
                windows_changed = before != self.screens.len();
                if let Some(member) = self.member(&key.participant, cx) {
                    member.update(cx, |m, cx| {
                        if m.video.as_ref().and_then(|v| v.key.as_ref()) == Some(&key) {
                            m.video = None;
                            cx.notify();
                        }
                    });
                }
            }
            Event::ActiveSpeakers(speakers) => {
                for member in self.members().cloned().collect::<Vec<_>>() {
                    member.update(cx, |m, cx| {
                        let speaking = speakers.contains(&m.identity);
                        if speaking {
                            m.last_active = Some(Instant::now());
                        }
                        if m.speaking != speaking {
                            m.speaking = speaking;
                            cx.notify();
                        }
                    });
                }
            }
            Event::ParticipantMic { identity, muted } => {
                if let Some(member) = self.member(&identity, cx) {
                    member.update(cx, |m, cx| {
                        if m.mic_muted && !muted {
                            m.last_active = Some(Instant::now());
                        }
                        m.mic_muted = muted;
                        cx.notify();
                    });
                }
            }
            Event::MicChanged { enabled } => {
                self.mic_on = enabled;
                self.me.update(cx, |me, cx| {
                    me.mic_muted = !enabled;
                    cx.notify();
                });
            }
            Event::CameraChanged { enabled } => {
                self.waiting_for = None;
                if enabled {
                    self.camera = Camera::On;
                } else {
                    self.camera = Camera::Off;
                    self.me.update(cx, |me, cx| {
                        me.video = None;
                        cx.notify();
                    });
                }
            }
            Event::ScreenShareChanged { active, preset } => {
                if active != self.sharing.is_some() {
                    let me = self.me.read(cx).name.clone();
                    self.log(
                        me,
                        if active {
                            Happened::StartedSharing
                        } else {
                            Happened::StoppedSharing
                        },
                        cx,
                    );
                }
                self.sharing = if active { preset } else { None };
                if !active {
                    self.drop_preview(cx);
                }
            }
            Event::RecordingStarted { path, screen } => {
                self.record_starting = false;
                let (identity, name) = {
                    let me = self.me.read(cx);
                    (me.identity.clone(), me.name.clone())
                };
                self.recording = Some(Recording {
                    identity,
                    name: name.clone(),
                    since: Instant::now(),
                    file: Some(path),
                    screen,
                    at: self.elapsed().unwrap_or_default(),
                });
                self.log(name, Happened::StartedRecording, cx);
            }
            Event::RecordingSaved(saved) => {
                // Its own: one from before you joined again may finish late.
                if let Some(recording) = self
                    .recording
                    .take_if(|r| r.is_mine() && r.file.as_ref() == Some(&saved.path))
                {
                    self.keep_recording(&recording, saved.duration, cx);
                }
                self.show_recording();
                // Short: the widget is narrow. Length and size are in Home.
                tracing::info!(
                    duration = %crate::capsule::clock(saved.duration),
                    size = %store::file_size(saved.bytes),
                    "recording saved"
                );
                self.flash(
                    Notice {
                        text: "Recording saved".into(),
                        error: false,
                        action: Some(NoticeAction::ShowInFinder(saved.path)),
                    },
                    cx,
                );
            }
            Event::RecordingFailed { message, path } => {
                // It never started.
                if path.is_none() {
                    self.record_starting = false;
                }
                // A recording that failed on the way keeps what it wrote;
                // one from before you joined again has been kept already.
                if let Some(recording) = self
                    .recording
                    .take_if(|r| r.is_mine() && path.is_some() && r.file == path)
                {
                    let duration = recording.since.elapsed();
                    self.keep_recording(&recording, duration, cx);
                }
                self.show_recording();
                self.fail(format!("recording: {message}"), cx);
            }
            Event::ParticipantRecording {
                identity,
                recording,
                screen,
            } => {
                let name = self
                    .member(&identity, cx)
                    .map(|m| m.read(cx).name.clone())
                    .unwrap_or_else(|| identity.clone());
                let known = self
                    .others_recording
                    .iter()
                    .position(|r| r.identity == identity);
                // Told again (you joined again): what they record may differ.
                if let Some(ix) = known.filter(|_| recording) {
                    self.others_recording[ix].screen = screen;
                } else if recording {
                    self.others_recording.push(Recording {
                        identity,
                        name: name.clone(),
                        since: Instant::now(),
                        file: None,
                        screen,
                        at: self.elapsed().unwrap_or_default(),
                    });
                    self.log(name.clone(), Happened::StartedRecording, cx);
                    let what = if screen {
                        "the call and their screen"
                    } else {
                        "this call"
                    };
                    self.flash(
                        Notice {
                            text: format!("{} started recording {what}", first_name(&name)),
                            error: false,
                            action: None,
                        },
                        cx,
                    );
                } else if !recording && let Some(ix) = known {
                    self.others_recording.remove(ix);
                    self.log(name, Happened::StoppedRecording, cx);
                }
                self.show_recording();
            }
            Event::TranscriptionStarted { id } => {
                self.preparing = None;
                self.resuming_transcript = false;
                self.transcript_id = Some(id);
                let (identity, name) = {
                    let me = self.me.read(cx);
                    (me.identity.clone(), me.name.clone())
                };
                let model = Shell::global(cx).read(cx).store.transcription.model();
                self.transcription = Some(Transcription {
                    identity,
                    name: name.clone(),
                    model: Some(model),
                    mine: true,
                });
                self.log(name, Happened::StartedTranscribing, cx);
                self.open_transcript_by_itself(cx);
            }
            Event::TranscriptLine { by, line, relayed } => {
                // On the wall clock, relative to when you connected.
                let connected_ms = self
                    .connected_since()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_millis() as i64);
                let me = self.me.read(cx);
                // You, now or before joining again.
                let (mine, name) =
                    if line.speaker == me.identity || self.engine.was_me(&line.speaker) {
                        (true, me.name.clone())
                    } else {
                        let name = self
                            .member(&line.speaker, cx)
                            .map(|m| m.read(cx).name.clone())
                            .unwrap_or_else(|| line.speaker.clone());
                        (false, name)
                    };
                let said = Said {
                    id: format!("{by}/{}", line.id),
                    identity: line.speaker,
                    name,
                    mine,
                    at_ms: line.at_ms as i64 - connected_ms,
                    text: line.text,
                    done: line.done,
                    relayed,
                };
                self.transcript.update(cx, |t, cx| t.said(said, cx));
                // Lines don't change anything else on screen.
                return;
            }
            // A lost connection's transcript, done: it was taken care of
            // when the connection went, and another may run now.
            Event::TranscriptionStopped { id, .. } if self.draining.contains(&id) => {
                self.draining.retain(|d| *d != id);
                self.words_are_in(cx);
            }
            // Not the transcript you run now.
            Event::TranscriptionStopped { id, .. }
                if self.transcript_id.is_some() && self.transcript_id != Some(id) => {}
            Event::TranscriptionStopped {
                by,
                handed_over: true,
                ..
            } => {
                self.transcript_id = None;
                // Their Mac carries on (we heard it start while ours ran).
                if self.transcription.take_if(|t| t.mine).is_some()
                    && let Some(member) = by.as_deref().and_then(|id| self.member(id, cx))
                {
                    let (identity, name, model) = {
                        let m = member.read(cx);
                        (m.identity.clone(), m.name.clone(), m.can_transcribe)
                    };
                    self.log(name.clone(), Happened::StartedTranscribing, cx);
                    self.flash(
                        Notice {
                            text: format!("{}'s Mac took over the transcript", first_name(&name)),
                            error: false,
                            action: None,
                        },
                        cx,
                    );
                    self.transcription = Some(Transcription {
                        identity,
                        name,
                        model,
                        mine: false,
                    });
                }
                self.words_are_in(cx);
            }
            Event::TranscriptionStopped { by, .. } => {
                self.resuming_transcript = false;
                self.transcript_id = None;
                // Or it was stopped while it got ready (taking over, say),
                // and never listened.
                let overtaken = self
                    .preparing
                    .take_if(|p| *p == Preparing::Loading)
                    .is_some();
                self.handover = None;
                let mine = self.transcription.take_if(|t| t.mine);
                if mine.is_some() || overtaken {
                    // Someone else stopped it: say who.
                    let name = by
                        .as_deref()
                        .and_then(|id| self.member(id, cx))
                        .map(|m| m.read(cx).name.clone());
                    match (name, mine) {
                        (Some(name), mine) => {
                            self.flash(
                                Notice {
                                    text: format!("{} stopped the transcript", first_name(&name)),
                                    error: false,
                                    action: None,
                                },
                                cx,
                            );
                            if mine.is_some() {
                                self.log(name, Happened::StoppedTranscribing, cx);
                            }
                        }
                        (None, Some(t)) => self.log(t.name, Happened::StoppedTranscribing, cx),
                        (None, None) => {}
                    }
                }
                self.words_are_in(cx);
            }
            Event::ParticipantCanTranscribe { identity, model } => {
                if let Some(member) = self.member(&identity, cx) {
                    let model = model.as_deref().and_then(cubie_core::catalog::model);
                    member.update(cx, |m, cx| {
                        m.can_transcribe = model;
                        cx.notify();
                    });
                }
            }
            Event::TranscriptAsked {
                from,
                handover,
                claim,
            } => {
                let name = self
                    .member(&from, cx)
                    .map(|m| m.read(cx).name.clone())
                    .unwrap_or_else(|| from.clone());
                let accept_asks = Shell::global(cx).read(cx).store.transcription.accept_asks;
                // Away, this Mac hears nothing of the call to transcribe.
                let free = self.can_transcribe()
                    || (handover
                        && !self.away
                        && self.transcription.as_ref().is_some_and(|t| !t.mine));
                if !free {
                    self.engine.answer_transcript_ask(&from, false);
                } else {
                    self.prompt = Some(Prompt {
                        identity: from,
                        name,
                        kind: PromptKind::Asked { handover },
                        claim,
                    });
                    // Settings can say yes for you.
                    if accept_asks {
                        self.accept_prompt(cx);
                    }
                }
            }
            Event::TranscriptAnswered { from, accepted } => {
                if !accepted {
                    let name = self
                        .member(&from, cx)
                        .map(|m| first_name(&m.read(cx).name).to_owned())
                        .unwrap_or_default();
                    self.flash(
                        Notice {
                            text: format!("{name} can't transcribe now"),
                            error: false,
                            action: None,
                        },
                        cx,
                    );
                }
            }
            // Another Mac carries on since you were away (or the start
            // failed): your transcript was the old connection's.
            Event::TranscriptionFailed(message)
                if std::mem::take(&mut self.resuming_transcript) =>
            {
                self.preparing = None;
                tracing::info!("the transcript didn't start again: {message}");
            }
            Event::TranscriptionFailed(message) => {
                self.preparing = None;
                self.handover = None;
                self.fail_with(
                    format!("transcript: {message}"),
                    Some(NoticeAction::Settings),
                    cx,
                );
            }
            Event::ParticipantTranscribing { identity, model } => {
                let name = self
                    .member(&identity, cx)
                    .map(|m| m.read(cx).name.clone())
                    .unwrap_or_else(|| identity.clone());
                match model {
                    Some(model) => {
                        // Someone carries on: nothing to take over.
                        if self
                            .prompt
                            .as_ref()
                            .is_some_and(|p| p.kind == PromptKind::TakeOver)
                        {
                            self.prompt = None;
                        }
                        // Told again (you joined again): the model may differ.
                        if let Some(t) = self
                            .transcription
                            .as_mut()
                            .filter(|t| !t.mine && t.identity == identity)
                        {
                            t.model = cubie_core::catalog::model(&model);
                        } else if self.transcription.as_ref().is_none_or(|t| !t.mine) {
                            let first = first_name(&name).to_owned();
                            self.transcription = Some(Transcription {
                                identity,
                                name: name.clone(),
                                model: cubie_core::catalog::model(&model),
                                mine: false,
                            });
                            self.log(name, Happened::StartedTranscribing, cx);
                            self.flash(
                                Notice {
                                    text: format!("{first}'s Mac is transcribing this call"),
                                    error: false,
                                    action: None,
                                },
                                cx,
                            );
                            self.open_transcript_by_itself(cx);
                        }
                    }
                    None => {
                        if self
                            .transcription
                            .take_if(|t| t.identity == identity)
                            .is_some()
                        {
                            self.log(name, Happened::StoppedTranscribing, cx);
                        }
                    }
                }
            }
            Event::ParticipantAway { identity, away } => {
                if let Some(member) = self.member(&identity, cx) {
                    let changed = member.update(cx, |m, cx| {
                        let changed = m.away != away;
                        m.away = away;
                        m.speaking &= !away;
                        if !away {
                            m.last_active = Some(Instant::now());
                        }
                        cx.notify();
                        changed
                    });
                    if changed {
                        let name = member.read(cx).name.clone();
                        let first = first_name(&name).to_owned();
                        let (what, text) = if away {
                            (Happened::SteppedAway, format!("{first} stepped away"))
                        } else {
                            (Happened::CameBack, format!("{first} is back"))
                        };
                        self.log(name, what, cx);
                        self.flash(
                            Notice {
                                text,
                                error: false,
                                action: None,
                            },
                            cx,
                        );
                    }
                }
            }
            // Pokes are the app's, not this call's: which call shows one
            // (the one you're in) is the shell's to say.
            Event::Poked {
                room,
                room_name,
                from,
                at,
            } => {
                cx.defer(move |cx| {
                    Shell::global(cx).update(cx, |s, cx| s.poked(room, room_name, from, at, cx))
                });
                return;
            }
            Event::PokeOver { room, at } => {
                cx.defer(move |cx| {
                    Shell::global(cx).update(cx, |s, cx| s.poke_over(&room, at, cx))
                });
                return;
            }
            // The network may still be waking up.
            Event::ConnectFailed { message, retry } => {
                if retry && self.rejoin.is_some() && self.status == Status::Joining {
                    tracing::info!("joining again: {message}");
                    self.try_rejoin_later(cx);
                } else {
                    self.waiting_for = None;
                    self.fail(message, cx);
                }
            }
            Event::Error(message) => {
                self.waiting_for = None;
                // A microphone or speaker that didn't start was switched
                // back: what's kept is what's in use, even if its window
                // closed before that was known.
                let now = cubie_core::devices::chosen();
                Shell::global(cx).update(cx, |shell, _| {
                    let kept = &mut shell.store.devices;
                    if (&kept.microphone, &kept.speaker) != (&now.microphone, &now.speaker) {
                        kept.microphone = now.microphone;
                        kept.speaker = now.speaker;
                        shell.store.save();
                    }
                });
                // A failed start leaves nothing shared (a previous share is
                // stopped before the new one starts).
                if message.starts_with("screen share") {
                    self.sharing = None;
                    self.drop_preview(cx);
                }
                if self.camera == Camera::Starting && message.starts_with("camera") {
                    self.camera = Camera::Off;
                    self.me.update(cx, |me, cx| {
                        me.video = None;
                        cx.notify();
                    });
                }
                self.fail(message, cx);
            }
        }
        cx.notify();
        if windows_changed {
            schedule_sync(&cx.entity(), cx);
        }
    }
}

/// A new file for a recording in `room`, e.g. "Design review 2026-11-09
/// 11.14.m4a" (`ext` "m4a" or "mp4"), in `dir`.
fn recording_path(dir: &std::path::Path, room: &str, ext: &str) -> PathBuf {
    let room: String = room
        .chars()
        .map(|c| {
            if matches!(c, '/' | ':' | '\\') || c.is_control() {
                '-'
            } else {
                c
            }
        })
        .collect();
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let base = format!("{} {}", room.trim(), store::file_stamp(now));
    // A name no other recording has, whatever its kind: the voices' folder
    // goes by the name alone.
    (1..)
        .map(|n| match n {
            1 => base.clone(),
            n => format!("{base} {n}"),
        })
        .find(|name| {
            ["m4a", "mp4", ext]
                .iter()
                .all(|e| !dir.join(format!("{name}.{e}")).exists())
                && !dir.join(format!("{name} voices")).exists()
        })
        .map(|name| dir.join(format!("{name}.{ext}")))
        .expect("unbounded range")
}

/// The call link for `room` on the web client at `web`.
pub fn link(web: &str, room: &str) -> String {
    format!("{}/?room={room}", web.trim_end_matches('/'))
}

/// Open and close windows to match the call's mode and participants. Runs
/// deferred, outside any entity update, because new windows read the model
/// while they're built.
fn schedule_sync(call: &Entity<Call>, cx: &mut App) {
    let call = call.clone();
    cx.defer(move |cx| sync_windows(&call, cx));
}

fn sync_windows(call: &Entity<Call>, cx: &mut App) {
    // Forget fullscreen and placement of shares that have ended.
    call.update(cx, |c, cx| {
        let live: Vec<TrackKey> = c.screens.iter().map(|s| s.read(cx).key.clone()).collect();
        c.fullscreen.retain(|key, _| live.contains(key));
        c.screen_frames.retain(|key, _| live.contains(key));
    });
    let (minimal, regular, transcript, screens, fullscreen, shares, mut screen_frames, mut windows) = {
        let c = call.read(cx);
        // A call you stepped away from has no windows until you're back.
        let live = c.status != Status::Ended && !c.away;
        let minimal = live && c.mode == Mode::Minimal;
        let regular = live && c.mode == Mode::Regular;
        // In the call window, the transcript is in the side panel.
        let transcript = minimal && c.transcript_open;
        // A share shown fullscreen has no floating window meanwhile.
        let screens: Vec<Entity<Screen>> = if minimal {
            c.screens
                .iter()
                .filter(|s| !c.is_fullscreen(&s.read(cx).key))
                .cloned()
                .collect()
        } else {
            Vec::new()
        };
        // Fullscreen works from both modes.
        let fullscreen: Vec<(Entity<Screen>, Option<DisplayId>)> = if live {
            c.screens
                .iter()
                .filter_map(|s| Some((s.clone(), *c.fullscreen.get(&s.read(cx).key)?)))
                .collect()
        } else {
            Vec::new()
        };
        // Shares still going, to tell a fullscreen you left from one that ended.
        let shares: Vec<TrackKey> = if live {
            c.screens.iter().map(|s| s.read(cx).key.clone()).collect()
        } else {
            Vec::new()
        };
        (
            minimal,
            regular,
            transcript,
            screens,
            fullscreen,
            shares,
            c.screen_frames.clone(),
            Windows::default(),
        )
    };
    call.update(cx, |c, _| std::mem::swap(&mut windows, &mut c.windows));

    let area = visible_area(cx);

    // The capsule.
    match (&windows.capsule, minimal) {
        (None, true) => windows.capsule = capsule::open(call.clone(), cx),
        (Some(handle), false) => {
            close(handle, cx);
            windows.capsule = None;
        }
        _ => {}
    }

    // Screen shares.
    let wanted: Vec<TrackKey> = screens.iter().map(|s| s.read(cx).key.clone()).collect();
    let mut closed_frames = Vec::new();
    windows.screens.retain(|key, handle| {
        let keep = wanted.contains(key);
        if !keep {
            // A share still going opens where it was, next time.
            if shares.contains(key)
                && let Ok(Some(frame)) = handle.update(cx, |_, window, _| {
                    platform::Native::of(window).map(|n| n.frame())
                })
            {
                closed_frames.push((key.clone(), frame));
            }
            close(handle, cx);
        }
        keep
    });
    if !closed_frames.is_empty() {
        screen_frames.extend(closed_frames.iter().cloned());
        call.update(cx, |c, _| c.screen_frames.extend(closed_frames));
    }
    for screen in &screens {
        let key = screen.read(cx).key.clone();
        if windows.screens.contains_key(&key) {
            continue;
        }
        // Where it was, unless that display is gone.
        let frame = screen_frames
            .get(&key)
            .copied()
            .filter(|f| platform::screen_at((f.x + f.w / 2.0, f.y + f.h / 2.0)).is_some());
        let offset = px(32.0) * windows.screens.len() as f32;
        let width = frame.map_or(screen_window::WIDTH, |f| f.w as f32);
        let bounds = Bounds::new(
            point(
                area.origin.x + px(48.0) + offset,
                area.origin.y + px(48.0) + offset,
            ),
            size(px(width), px(width * 9.0 / 16.0)),
        );
        if let Some(handle) = screen_window::open(call.clone(), screen.clone(), bounds, frame, cx) {
            windows.screens.insert(key, handle);
        }
    }

    // Fullscreen shares.
    let wanted: Vec<TrackKey> = fullscreen
        .iter()
        .map(|(s, _)| s.read(cx).key.clone())
        .collect();
    windows.fullscreen.retain(|key, handle| {
        let keep = wanted.contains(key);
        if !keep && shares.contains(key) {
            // You left it, from its own Space.
            close(handle, cx);
        } else if !keep {
            // The share or the call ended, maybe while you were on another
            // Space: it closes itself when it can.
            let handle = *handle;
            cx.spawn(async move |cx| {
                let _ = handle.update(cx, |view, window, cx| view.end(window, cx));
            })
            .detach();
        }
        keep
    });
    for (screen, display) in &fullscreen {
        let key = screen.read(cx).key.clone();
        if windows.fullscreen.contains_key(&key) {
            continue;
        }
        if let Some(handle) = fullscreen::open(call.clone(), screen.clone(), *display, cx) {
            windows.fullscreen.insert(key, handle);
        }
    }

    // Regular window.
    match (&windows.regular, regular) {
        (None, true) => windows.regular = crate::regular::open(call.clone(), cx),
        (Some(handle), false) => {
            close(handle, cx);
            windows.regular = None;
        }
        _ => {}
    }

    // The transcript window.
    match (&windows.transcript, transcript) {
        (None, true) => windows.transcript = transcript::open(call.clone(), cx),
        (Some(handle), false) => {
            close(handle, cx);
            windows.transcript = None;
        }
        _ => {}
    }

    tracing::debug!(
        "call windows: capsule {}, {} screen shares ({} fullscreen), call window {}",
        windows.capsule.is_some(),
        windows.screens.len(),
        windows.fullscreen.len(),
        windows.regular.is_some(),
    );
    call.update(cx, |c, _| c.windows = windows);
}

/// Closes on the next run-loop turn: the window may be the one handling the
/// click that got us here (the capsule's expand button, say).
fn close<V: 'static>(handle: &WindowHandle<V>, cx: &mut App) {
    let handle = *handle;
    cx.spawn(async move |cx| {
        let _ = handle.update(cx, |_, window, _| window.remove_window());
    })
    .detach();
}

/// The usable part of the main screen (no menu bar or Dock).
fn visible_area(cx: &App) -> Bounds<Pixels> {
    cx.primary_display()
        .map(|d| d.visible_bounds())
        .unwrap_or_else(|| Bounds::new(point(px(0.0), px(0.0)), size(px(1440.0), px(900.0))))
}

#[cfg(test)]
mod poke_tests {
    use super::*;

    #[test]
    fn a_connection_belongs_to_its_account() {
        assert_eq!(principal_of("272a1fc7:b4dd1125"), "272a1fc7");
        // An identity from before connections had their own.
        assert_eq!(principal_of("272a1fc7"), "272a1fc7");
    }

    #[test]
    fn a_poke_asks_by_first_name_and_says_where() {
        let mut poke = Poke {
            room: "family".into(),
            room_name: "Family".into(),
            from: "Anna Admin".into(),
            back: false,
            at: 0,
        };
        assert_eq!(poke_question(&poke), "Anna wants you in Family");
        assert_eq!(poke_yes(&poke), "Join");
        // The call you stepped away from.
        poke.back = true;
        assert_eq!(poke_question(&poke), "Anna wants you back in Family");
        assert_eq!(poke_yes(&poke), "Go back");
    }
}

#[cfg(test)]
mod hold_key_tests {
    use super::*;

    #[test]
    fn the_key_talks_only_held_by_itself() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let long_ago = Duration::from_secs(30);
        let mut key = HoldKey::default();
        // Down, but not yet long enough.
        assert!(!key.talk(true, long_ago, at(0)));
        assert!(!key.talk(true, long_ago, at(150)));
        // Held by itself: talk, until it comes up.
        assert!(key.talk(true, long_ago, at(250)));
        assert!(key.talk(true, long_ago, at(3000)));
        assert!(!key.talk(false, long_ago, at(3050)));

        // Option, then "2" within the hold: an "@", never talk.
        assert!(!key.talk(true, long_ago, at(4000)));
        assert!(!key.talk(true, Duration::from_millis(20), at(4100)));
        assert!(!key.talk(true, Duration::from_millis(900), at(5000)));
        assert!(!key.talk(false, long_ago, at(5050)));

        // A key typed while talking ends it, until the key comes up.
        assert!(!key.talk(true, long_ago, at(6000)));
        assert!(key.talk(true, long_ago, at(6300)));
        assert!(!key.talk(true, Duration::from_millis(10), at(6400)));
        assert!(!key.talk(true, Duration::from_millis(600), at(7000)));
        // The next press is a new one.
        assert!(!key.talk(false, long_ago, at(7050)));
        assert!(!key.talk(true, long_ago, at(8000)));
        assert!(key.talk(true, long_ago, at(8250)));
        assert!(!key.talk(false, long_ago, at(8300)));

        // A key that went down just before the key was first seen down
        // (between two looks) still counts.
        assert!(!key.talk(true, Duration::from_millis(30), at(9000)));
        assert!(!key.talk(true, Duration::from_millis(330), at(9300)));
        assert!(!key.talk(false, long_ago, at(9350)));

        // The mic clicked while the key talks: no more talk from this press.
        assert!(!key.talk(true, long_ago, at(10000)));
        assert!(key.talk(true, long_ago, at(10250)));
        key.spoil();
        assert!(!key.talk(true, long_ago, at(10300)));
        assert!(!key.talk(false, long_ago, at(10350)));
        key.spoil();
        assert!(!key.talk(true, long_ago, at(11000)));
        assert!(key.talk(true, long_ago, at(11250)));
    }
}
