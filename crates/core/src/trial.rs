//! "Try it with your voice" in Settings: your microphone, outside a call,
//! through the speech model you picked, as live as in a call.
//!
//! Test instances (`CUBIE_NO_MIC`) never open a microphone: they read a
//! 48 kHz float WAV from `CUBIE_FAKE_MIC` instead, in real time.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use cubie_stt::{Line, Options, Transcriber};

use crate::models::{self, ModelInfo, catalog};
use crate::permissions::{self, MediaDevice};

/// The longest a try runs.
const MAX: Duration = Duration::from_secs(30);

#[derive(Debug, Clone)]
pub enum TrialEvent {
    /// The model has loaded and the microphone is on: speak.
    Listening,
    /// What you said, or a draft of it.
    Line(Line),
    /// Over: stopped, or [`MAX`] reached.
    Done,
    Failed(String),
}

/// A try in progress. Dropping it stops it.
pub struct Trial {
    pub events: async_channel::Receiver<TrialEvent>,
    stop: Arc<AtomicBool>,
}

impl Trial {
    /// Stop listening; the last words still come, then [`TrialEvent::Done`].
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Drop for Trial {
    fn drop(&mut self) {
        self.stop();
    }
}

pub fn start(model: &'static ModelInfo, dir: PathBuf, language: Option<String>) -> Trial {
    let (tx, events) = async_channel::unbounded();
    let stop = Arc::new(AtomicBool::new(false));
    let stopping = stop.clone();
    std::thread::Builder::new()
        .name("voice-trial".into())
        .spawn(move || {
            let last = match run(model, dir, language, stopping, &tx) {
                Ok(()) => TrialEvent::Done,
                Err(e) => TrialEvent::Failed(format!("{e:#}")),
            };
            let _ = tx.try_send(last);
        })
        .expect("voice trial thread");
    Trial { events, stop }
}

fn run(
    model: &'static ModelInfo,
    dir: PathBuf,
    language: Option<String>,
    stop: Arc<AtomicBool>,
    tx: &async_channel::Sender<TrialEvent>,
) -> anyhow::Result<()> {
    // Stopped while asking or loading: the microphone never opens.
    let stopped = || stop.load(Ordering::Relaxed);
    let fake = crate::no_mic();
    if stopped() {
        return Ok(());
    }
    if !fake {
        let rt = tokio::runtime::Builder::new_current_thread().build()?;
        anyhow::ensure!(
            rt.block_on(permissions::request(MediaDevice::Microphone)),
            "microphone access is off. Allow it in System Settings → Privacy & Security → Microphone"
        );
    }
    if stopped() {
        return Ok(());
    }
    let lines = tx.clone();
    let transcriber = Transcriber::start(
        Options {
            model: models::path(model, &dir),
            vad: models::path(&catalog::VAD, &dir),
            language,
        },
        move |line| {
            let _ = lines.try_send(TrialEvent::Line(line));
        },
    )?;
    let (frames, from_mic) = std::sync::mpsc::sync_channel::<Vec<f32>>(64);
    if stopped() {
        transcriber.stop();
        return Ok(());
    }
    let source: Box<dyn Send> = if fake {
        Box::new(crate::mic::fake(frames, stop.clone())?)
    } else {
        crate::mic::open(frames, None)?
    };
    let _ = tx.try_send(TrialEvent::Listening);
    let begun = Instant::now();
    while !stopped() && begun.elapsed() < MAX {
        match from_mic.recv_timeout(Duration::from_millis(100)) {
            Ok(samples) => transcriber.feed("you", samples),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(_) => break,
        }
    }
    drop(source);
    transcriber.stop();
    Ok(())
}
