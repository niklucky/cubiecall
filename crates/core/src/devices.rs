//! Which microphone, speaker and camera a call uses, and a look at them
//! before it starts (a camera preview, the microphone's level).
//!
//! Microphones and speakers are WebRTC's audio device module's, which plays
//! and records the call. They're known by the system's id for them where
//! WebRTC has one (Windows), else by name: its indices move when a device
//! comes or goes. Cameras are the system's, known by its id for them.
//! Nothing chosen is the system's default, followed as it changes.
//!
//! Test instances (`CUBIE_NO_MIC`) list made-up microphones and speakers and
//! open none of them.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::Duration;

use livekit::PlatformAudio;
use livekit::webrtc::prelude::VideoResolution;
use livekit::webrtc::video_source::native::NativeVideoSource;
use parking_lot::Mutex;

use crate::FrameSink;
use crate::permissions::{self, MediaDevice};

/// A microphone, speaker or camera.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    /// What a [`Choice`] keeps: the system's id, or for sound without one
    /// the name.
    pub id: String,
    /// As the system calls it. Two of the same kind can share one.
    pub name: String,
}

/// What's connected now.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Devices {
    pub microphones: Vec<Device>,
    pub speakers: Vec<Device>,
    pub cameras: Vec<Device>,
}

impl Devices {
    /// The same devices, in any order: what's remembered to tell whether
    /// anything came or went since you last chose.
    pub fn fingerprint(&self) -> Vec<String> {
        let mut all: Vec<String> = [
            ("mic", &self.microphones),
            ("speaker", &self.speakers),
            ("camera", &self.cameras),
        ]
        .iter()
        .flat_map(|(kind, list)| list.iter().map(move |d| format!("{kind}:{}", d.id)))
        .collect();
        all.sort();
        all.dedup();
        all
    }

    /// Whether there's anything to choose: more than one of something.
    pub fn any_choice(&self) -> bool {
        self.microphones.len() > 1 || self.speakers.len() > 1 || self.cameras.len() > 1
    }
}

/// The devices to use; `None` is the system's default.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Choice {
    pub microphone: Option<String>,
    pub speaker: Option<String>,
    pub camera: Option<String>,
}

static CHOICE: Mutex<Choice> = Mutex::new(Choice {
    microphone: None,
    speaker: None,
    camera: None,
});

/// How many times another camera was chosen: a camera that started opening
/// before the last change opens again as the one chosen now.
static CAMERA_CHOICES: AtomicU64 = AtomicU64::new(0);

/// Use these from now on: for every call's audio from its start, and for
/// every camera as it opens. A call already going changes its sound with
/// [`crate::Engine::use_chosen_devices`]; its camera, with
/// [`crate::Engine::restart_camera`] (one still starting changes by itself).
pub fn choose(choice: Choice) {
    let mut chosen = CHOICE.lock();
    if chosen.camera != choice.camera {
        CAMERA_CHOICES.fetch_add(1, Ordering::Relaxed);
    }
    *chosen = choice;
}

pub(crate) fn camera_choices() -> u64 {
    CAMERA_CHOICES.load(Ordering::Relaxed)
}

pub fn chosen() -> Choice {
    CHOICE.lock().clone()
}

/// Lists the devices. Holds WebRTC's audio device module while it lives
/// (the call reuses it), so asking again is cheap. Make it off the UI
/// thread: the first one can take a moment.
pub struct Lister {
    audio: Option<PlatformAudio>,
}

impl Lister {
    pub fn new() -> Self {
        let audio = if crate::no_mic() {
            None
        } else {
            PlatformAudio::new()
                .inspect_err(|e| tracing::warn!("audio devices: {e}"))
                .ok()
        };
        Self { audio }
    }

    pub fn list(&self) -> Devices {
        let (microphones, speakers) = match &self.audio {
            Some(audio) => (
                real(
                    audio
                        .recording_devices()
                        .map(|d| (d.index, d.id.to_string(), d.name)),
                ),
                real(
                    audio
                        .playout_devices()
                        .map(|d| (d.index, d.id.to_string(), d.name)),
                ),
            ),
            None if crate::no_mic() => (
                fake(&["MacBook Pro Microphone", "Studio Display Microphone"]),
                fake(&["MacBook Pro Speakers", "Studio Display Speakers"]),
            ),
            None => Default::default(),
        };
        Devices {
            microphones,
            speakers,
            cameras: crate::camera::list(),
        }
    }
}

impl Default for Lister {
    fn default() -> Self {
        Self::new()
    }
}

fn fake(names: &[&str]) -> Vec<Device> {
    names
        .iter()
        .map(|n| Device {
            id: (*n).to_owned(),
            name: (*n).to_owned(),
        })
        .collect()
}

/// WebRTC's list without the entries that stand for the system's default
/// (a Mac's first is "default (…)", Windows' are "Default - …" and
/// "Communication - …"): "System default" is a choice of its own.
fn real(devices: impl Iterator<Item = (usize, String, String)>) -> Vec<Device> {
    let mut list: Vec<Device> = Vec::new();
    for (index, id, name) in devices {
        tracing::debug!(index, %id, %name, "audio device");
        if name.is_empty() || default_alias(&name) {
            continue;
        }
        let id = key(&id, &name).to_owned();
        if list.iter().any(|d| d.id == id) {
            continue;
        }
        list.push(Device { id, name });
    }
    list
}

/// What a sound device is known by: WebRTC's id for it, unless that's only
/// its place in the list (`index:…`, a Mac's), then its name.
fn key<'a>(id: &'a str, name: &'a str) -> &'a str {
    if id.is_empty() || id.starts_with("index:") {
        name
    } else {
        id
    }
}

fn default_alias(name: &str) -> bool {
    name.starts_with("default (")
        || name.starts_with("Default - ")
        || name.starts_with("Communication - ")
}

/// What WebRTC's audio device module (one for the whole app, shared by
/// every call) was last pointed at: each device's [`key`], so a list that
/// moved doesn't fool it. Its lock also keeps changes in order: each
/// applies the latest choice, and one already applied changes nothing.
struct Applied {
    microphone: Option<String>,
    speaker: Option<String>,
}

static APPLIED: Mutex<Applied> = Mutex::new(Applied {
    microphone: None,
    speaker: None,
});

/// A microphone or speaker that didn't start, in words.
pub(crate) struct Failed {
    /// The speaker: what played may have stopped (LiveKit can't start it
    /// again from here; the call does, by taking its voices again).
    pub speaker: bool,
    pub text: String,
}

/// Before a call's sound starts (the module may be a new one): points
/// `audio` at the chosen devices.
pub(crate) fn apply_first(audio: &PlatformAudio) -> Vec<Failed> {
    let mut applied = APPLIED.lock();
    *applied = Applied {
        microphone: None,
        speaker: None,
    };
    apply(audio, &mut applied)
}

/// While a call's sound runs: only the one that changed is stopped,
/// changed and started again. One that fails goes back to what it was, and
/// the choice with it (unless something else was chosen meanwhile). Blocks
/// while it does.
pub(crate) fn apply_live(audio: &PlatformAudio) -> Vec<Failed> {
    apply(audio, &mut APPLIED.lock())
}

fn apply(audio: &PlatformAudio, applied: &mut Applied) -> Vec<Failed> {
    let choice = chosen();
    let mut failed = Vec::new();
    // The same for both sides; their types differ. `$restarted`: whether
    // what was running runs again after going back.
    macro_rules! side {
        ($what:literal, $field:ident, $list:ident, $switch:ident, $restarted:expr) => {{
            let want = &choice.$field;
            let found = audio
                .$list()
                .find(|d| match want {
                    Some(want) => key(d.id.as_str(), &d.name) == want,
                    None => d.index == 0,
                })
                .or_else(|| audio.$list().next());
            let target = found.map(|d| (key(d.id.as_str(), &d.name).to_owned(), d));
            if let Some((target, device)) = target
                && applied.$field.as_deref() != Some(target.as_str())
            {
                let running = audio.is_recording_initialized();
                match audio.$switch(&device.id) {
                    Ok(()) => {
                        tracing::info!(device = %device.name, $what);
                        applied.$field = Some(target);
                    }
                    Err(e) => {
                        tracing::warn!(device = %device.name, "choose {}: {e}", $what);
                        failed.push(Failed {
                            speaker: $what == "speaker",
                            text: format!("The {} {} didn't start: {e}", $what, device.name),
                        });
                        // The one before, if it's still here and starts
                        // again; else unknown, so the next choice is applied
                        // whatever it is.
                        let before = applied.$field.take().and_then(|k| {
                            audio.$list().find(|d| key(d.id.as_str(), &d.name) == k)
                        });
                        let back = before.filter(|before| {
                            audio.$switch(&before.id).is_ok() && $restarted(running)
                        });
                        applied.$field = back.as_ref().map(|d| key(d.id.as_str(), &d.name).to_owned());
                        // What's chosen is what's in use, as far as it's known.
                        let mut chosen = CHOICE.lock();
                        if chosen.$field == *want {
                            chosen.$field = applied.$field.clone();
                        }
                    }
                }
            }
        }};
    }
    // Recording that ran before runs again: switching back only sets the
    // device when the failed switch left it stopped.
    let recording = |running: bool| {
        !running || audio.is_recording_initialized() || audio.start_recording().is_ok()
    };
    // LiveKit has no way to restart playout from here: the call does
    // ([`Failed::speaker`]).
    let playout = |_: bool| true;
    side!(
        "microphone",
        microphone,
        recording_devices,
        switch_recording_device,
        recording
    );
    side!(
        "speaker",
        speaker,
        playout_devices,
        switch_playout_device,
        playout
    );
    failed
}

/// How long a device waits for another to let go of it: a camera that's
/// still opening finishes first, and on Windows that may take ten seconds
/// (its first frame).
const RELEASE_WAIT: Duration = Duration::from_secs(12);

/// Ends when its thread does: it holds the other end.
type Done = std::sync::mpsc::Receiver<()>;

fn wait_for(done: Option<Done>) {
    if let Some(done) = done {
        let _ = done.recv_timeout(RELEASE_WAIT);
    }
}

/// How many previews (or meters) hold a device now. Whatever opens one of
/// the same kind next waits until none does: a preview just closed may
/// still be letting go, and some systems give a device to one at a time.
struct Holders {
    count: Mutex<usize>,
    changed: parking_lot::Condvar,
}

impl Holders {
    const fn new() -> Self {
        Self {
            count: Mutex::new(0),
            changed: parking_lot::Condvar::new(),
        }
    }

    /// Waits (at most [`RELEASE_WAIT`]) until none holds one.
    fn released(&self) {
        let mut count = self.count.lock();
        self.wait(&mut count);
    }

    /// Waits until none holds one, then holds one itself until it's dropped.
    fn hold(&'static self) -> Held {
        let mut count = self.count.lock();
        self.wait(&mut count);
        *count += 1;
        Held(self)
    }

    fn wait(&self, count: &mut parking_lot::MutexGuard<'_, usize>) {
        let until = std::time::Instant::now() + RELEASE_WAIT;
        while **count > 0 {
            if self.changed.wait_until(count, until).timed_out() {
                tracing::warn!("a device wasn't let go in time: opening it anyway");
                break;
            }
        }
    }
}

struct Held(&'static Holders);

impl Drop for Held {
    fn drop(&mut self) {
        let mut count = self.0.count.lock();
        *count = count.saturating_sub(1);
        self.0.changed.notify_all();
    }
}

static CAMERAS: Holders = Holders::new();
static MICROPHONES: Holders = Holders::new();

/// Waits until no preview holds a camera: for a call's to open.
pub(crate) fn cameras_released() {
    CAMERAS.released();
}

/// A camera shown only to you, before a call or to choose one. Dropping it
/// turns the camera off a moment later (and the next camera to open waits
/// for that); [`CameraPreview::wait`] until it is.
pub struct CameraPreview {
    stop: Arc<AtomicBool>,
    done: Option<Done>,
}

impl CameraPreview {
    /// Turns the camera off and blocks until it's let go (a frame or two),
    /// so something else can open it.
    pub fn wait(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        wait_for(self.done.take());
    }
}

impl Drop for CameraPreview {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// Opens `camera` (`None`: the system's default) and sends its frames to
/// `sink`, asking for access first, once no other preview holds a camera.
/// `failed` hears why it couldn't.
pub fn preview_camera(
    camera: Option<String>,
    sink: Arc<dyn FrameSink>,
    failed: impl FnOnce(String) + Send + 'static,
) -> CameraPreview {
    let stop = Arc::new(AtomicBool::new(false));
    let stopping = stop.clone();
    let (finished, done) = std::sync::mpsc::channel::<()>();
    let spawned = std::thread::Builder::new()
        .name("camera-preview".into())
        .spawn(move || {
            let _finished = finished;
            // The video source keeps itself alive with a task of its own.
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => return failed(format!("{e:#}")),
            };
            rt.block_on(async move {
                let stopped = || stopping.load(Ordering::Relaxed);
                if !crate::camera::synthetic() && !permissions::request(MediaDevice::Camera).await {
                    return failed(format!(
                        "Camera access is off. Allow it in {}",
                        permissions::where_to_allow(MediaDevice::Camera)
                    ));
                }
                let _held = CAMERAS.hold();
                if stopped() {
                    return;
                }
                // Its frames go nowhere but the preview.
                let source = NativeVideoSource::new(
                    VideoResolution {
                        width: 1280,
                        height: 720,
                    },
                    false,
                );
                let capture = match crate::camera::open(source, Some(sink), camera) {
                    Ok(capture) => capture,
                    Err(e) => return failed(format!("{e:#}")),
                };
                while !stopped() {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                drop(capture);
            });
        });
    if let Err(e) = spawned {
        tracing::warn!("camera preview thread: {e}");
    }
    CameraPreview {
        stop,
        done: Some(done),
    }
}

/// How loud a microphone is, while it's held: for a meter.
pub struct MicLevel {
    level: Arc<AtomicU32>,
    stop: Arc<AtomicBool>,
    done: Option<Done>,
}

impl MicLevel {
    /// Stops listening and blocks until the microphone is let go.
    pub fn wait(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        wait_for(self.done.take());
    }

    /// 0 (silence, or below -60 dBFS) to 1 (full scale), falling back
    /// gently after a peak.
    pub fn level(&self) -> f32 {
        f32::from_bits(self.level.load(Ordering::Relaxed))
    }
}

impl Drop for MicLevel {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// Listens to `microphone` (a [`Device::id`]; `None`: the system's default)
/// outside any call, once no other meter holds one. The system's own
/// capture, not WebRTC's, so it also works in a call.
/// Test instances read `CUBIE_FAKE_MIC` instead, if it's set.
pub fn listen_to_mic(
    microphone: Option<String>,
    failed: impl FnOnce(String) + Send + 'static,
) -> MicLevel {
    let level = Arc::new(AtomicU32::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let (out, stopping) = (level.clone(), stop.clone());
    let (finished, done) = std::sync::mpsc::channel::<()>();
    let spawned = std::thread::Builder::new()
        .name("mic-level".into())
        .spawn(move || {
            let _finished = finished;
            if let Err(e) = meter(microphone, &out, &stopping) {
                failed(format!("{e:#}"));
            }
        });
    if let Err(e) = spawned {
        tracing::warn!("mic level thread: {e}");
    }
    MicLevel {
        level,
        stop,
        done: Some(done),
    }
}

fn meter(microphone: Option<String>, out: &AtomicU32, stop: &AtomicBool) -> anyhow::Result<()> {
    let stopped = || stop.load(Ordering::Relaxed);
    let fake = crate::no_mic();
    if fake && std::env::var_os("CUBIE_FAKE_MIC").is_none() {
        return Ok(());
    }
    if !fake && !allowed(MediaDevice::Microphone) {
        anyhow::bail!(
            "Microphone access is off. Allow it in {}",
            permissions::where_to_allow(MediaDevice::Microphone)
        );
    }
    let _held = MICROPHONES.hold();
    if stopped() {
        return Ok(());
    }
    let (frames, from_mic) = std::sync::mpsc::sync_channel::<Vec<f32>>(64);
    let stop_flag = Arc::new(AtomicBool::new(false));
    let source: Box<dyn Send> = if fake {
        Box::new(crate::mic::fake(frames, stop_flag.clone())?)
    } else {
        crate::mic::open(frames, microphone.as_deref())?
    };
    let mut shown = 0f32;
    while !stopped() {
        match from_mic.recv_timeout(Duration::from_millis(100)) {
            Ok(samples) => {
                let now = loudness(&samples);
                // Up at once, down at about 12 dB a second (frames are ~10 ms).
                shown = if now > shown {
                    now
                } else {
                    (shown - 0.002 * samples.len() as f32 / 48.0).max(now)
                };
                out.store(shown.to_bits(), Ordering::Relaxed);
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            // A test's recording ends; a microphone stops only on failure
            // (unplugged, say).
            Err(_) if fake => break,
            Err(_) => {
                out.store(0f32.to_bits(), Ordering::Relaxed);
                anyhow::bail!("The microphone stopped. Is it still connected?");
            }
        }
    }
    stop_flag.store(true, Ordering::Relaxed);
    drop(source);
    Ok(())
}

/// RMS in dBFS, from -60 (0) to 0 (1).
fn loudness(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let mean = samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32;
    let db = 10.0 * mean.max(1e-12).log10();
    ((db + 60.0) / 60.0).clamp(0.0, 1.0)
}

/// Asks for access if it hasn't been answered; whether it's allowed.
fn allowed(device: MediaDevice) -> bool {
    match tokio::runtime::Builder::new_current_thread().build() {
        Ok(rt) => rt.block_on(permissions::request(device)),
        Err(e) => {
            tracing::warn!("permission runtime: {e}");
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_entries_are_not_devices() {
        let mac = |i: usize, name: &str| (i, format!("index:{i}"), name.to_owned());
        let list = real(
            [
                mac(0, "default (MacBook Pro Microphone)"),
                mac(1, "MacBook Pro Microphone"),
                mac(2, "Logitech BRIO"),
                mac(3, "Logitech BRIO"),
            ]
            .into_iter(),
        );
        let names: Vec<_> = list.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, ["MacBook Pro Microphone", "Logitech BRIO"]);
        assert_eq!(list[1].id, "Logitech BRIO");
    }

    #[test]
    fn devices_with_ids_keep_them_even_with_one_name() {
        let win = |i: usize, id: &str, name: &str| (i, id.to_owned(), name.to_owned());
        let list = real(
            [
                win(0, "{a}", "Default - Headset (USB)"),
                win(1, "{a}", "Headset (USB)"),
                win(2, "{b}", "Headset (USB)"),
            ]
            .into_iter(),
        );
        let ids: Vec<_> = list.iter().map(|d| d.id.as_str()).collect();
        assert_eq!(ids, ["{a}", "{b}"]);
    }

    #[test]
    fn the_same_devices_in_another_order_are_the_same() {
        let one = Devices {
            microphones: fake(&["A", "B"]),
            speakers: fake(&["C"]),
            cameras: vec![],
        };
        let two = Devices {
            microphones: fake(&["B", "A"]),
            speakers: fake(&["C"]),
            cameras: vec![],
        };
        assert_eq!(one.fingerprint(), two.fingerprint());
        let three = Devices {
            microphones: fake(&["A"]),
            ..two
        };
        assert_ne!(one.fingerprint(), three.fingerprint());
    }

    #[test]
    fn loudness_runs_from_quiet_to_full() {
        assert_eq!(loudness(&[0.0; 480]), 0.0);
        assert!((loudness(&[1.0; 480]) - 1.0).abs() < 1e-6);
        assert!((loudness(&[0.1; 480]) - (40.0 / 60.0)).abs() < 1e-3);
    }
}
