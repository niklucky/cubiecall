//! A call's recording turned into its transcript after the call, on this
//! Mac: each voice's file when the recording kept them (so every line has
//! its speaker), else the mix. The audio is decoded by the OS (AVAssetReader,
//! resampled to 16 kHz there) and goes through the speech model one voice at
//! a time, streamed, so an hour's call takes no more memory than a minute's.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use cubie_stt::{BATCH_RATE, Batch, Options};

use crate::models::{self, ModelInfo, catalog};

/// One file to transcribe.
#[derive(Clone, Debug)]
pub struct Voice {
    /// Who speaks in it; empty for a mix of everyone.
    pub who: String,
    pub path: PathBuf,
    /// When the file starts, in milliseconds since the call connected.
    pub at_ms: i64,
}

/// A line of the transcript.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Said {
    pub who: String,
    /// In milliseconds since the call connected.
    pub at_ms: i64,
    pub text: String,
}

#[derive(Clone, Debug)]
pub enum RecordedEvent {
    /// How far through the audio, 0 to 1.
    Progress(f32),
    /// Everything said, in time order.
    Done(Vec<Said>),
    Failed(String),
}

/// A transcription in progress. Dropping it stops it.
pub struct Recorded {
    pub events: async_channel::Receiver<RecordedEvent>,
    stop: Arc<AtomicBool>,
}

impl Drop for Recorded {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// Transcribe `voices` with `model` from `dir` (the VAD too) on a thread
/// of its own.
pub fn transcribe(
    model: &'static ModelInfo,
    dir: PathBuf,
    language: Option<String>,
    voices: Vec<Voice>,
) -> Recorded {
    let (tx, events) = async_channel::unbounded();
    let stop = Arc::new(AtomicBool::new(false));
    let stopping = stop.clone();
    std::thread::Builder::new()
        .name("stt-recorded".into())
        .spawn(move || {
            // One at a time: each would load its own copy of the model.
            // A waiting one that's cancelled gives up its place.
            static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
            let _one = loop {
                if stopping.load(Ordering::Relaxed) {
                    return;
                }
                match ONE.try_lock() {
                    Ok(one) => break one,
                    Err(std::sync::TryLockError::Poisoned(e)) => break e.into_inner(),
                    Err(std::sync::TryLockError::WouldBlock) => {
                        std::thread::sleep(std::time::Duration::from_millis(250))
                    }
                }
            };
            let last = match run(model, dir, language, voices, &stopping, &tx) {
                Ok(said) => RecordedEvent::Done(said),
                Err(e) => RecordedEvent::Failed(format!("{e:#}")),
            };
            let _ = tx.try_send(last);
        })
        .expect("recording transcription thread");
    Recorded { events, stop }
}

fn run(
    model: &'static ModelInfo,
    dir: PathBuf,
    language: Option<String>,
    voices: Vec<Voice>,
    stop: &AtomicBool,
    tx: &async_channel::Sender<RecordedEvent>,
) -> anyhow::Result<Vec<Said>> {
    let mut opened = Vec::with_capacity(voices.len());
    for voice in voices {
        let decoder = decode::Decoder::open(&voice.path)?;
        opened.push((voice, decoder));
    }
    let total: f64 = opened.iter().map(|(_, d)| d.seconds).sum::<f64>().max(1.0);
    let mut batch = Batch::load(Options {
        model: models::path(model, &dir),
        vad: models::path(&catalog::VAD, &dir),
        language,
    })?;
    let mut said = Vec::new();
    let mut done = 0u64;
    let mut shown = 0.0f32;
    for (voice, mut decoder) in opened {
        let chunks = std::iter::from_fn(|| {
            if stop.load(Ordering::Relaxed) {
                return None;
            }
            let chunk = decoder.next()?;
            done += chunk.len() as u64;
            let now = (done as f64 / BATCH_RATE as f64 / total) as f32;
            if now - shown >= 0.01 {
                shown = now;
                let _ = tx.try_send(RecordedEvent::Progress(now.min(1.0)));
            }
            Some(chunk)
        });
        batch.voice(chunks, |heard| {
            said.push(Said {
                who: voice.who.clone(),
                at_ms: voice.at_ms + heard.start.as_millis() as i64,
                text: heard.text,
            });
        })?;
        anyhow::ensure!(!stop.load(Ordering::Relaxed), "stopped");
        decoder.finished()?;
    }
    said.sort_by_key(|s| s.at_ms);
    Ok(said)
}

#[cfg(target_os = "macos")]
mod decode {
    use std::path::Path;
    use std::ptr::NonNull;

    use anyhow::Context as _;
    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2_av_foundation::{
        AVAsset, AVAssetReader, AVAssetReaderStatus, AVAssetReaderTrackOutput, AVMediaTypeAudio,
        AVURLAsset,
    };
    use objc2_core_audio_types::kAudioFormatLinearPCM;
    use objc2_foundation::{NSDictionary, NSNumber, NSString, NSURL};

    use super::BATCH_RATE;

    /// A recording's sound, as mono float32 at [`BATCH_RATE`].
    pub(super) struct Decoder {
        reader: Retained<AVAssetReader>,
        output: Retained<AVAssetReaderTrackOutput>,
        pub(super) seconds: f64,
        /// A buffer that couldn't be copied: the rest isn't read.
        broken: Option<i32>,
    }

    impl Decoder {
        pub(super) fn open(path: &Path) -> anyhow::Result<Self> {
            crate::autorelease_pool(|| {
                // SAFETY: AVFoundation calls with valid arguments.
                unsafe { Self::open_inner(path) }
            })
            .with_context(|| format!("reading {}", path.display()))
        }

        #[allow(deprecated)] // The synchronous track and duration getters.
        unsafe fn open_inner(path: &Path) -> anyhow::Result<Self> {
            anyhow::ensure!(path.exists(), "it was moved or deleted");
            let url = NSURL::fileURLWithPath(&NSString::from_str(
                path.to_str().context("the path isn't UTF-8")?,
            ));
            let asset = unsafe { AVURLAsset::URLAssetWithURL_options(&url, None) };
            let asset: &AVAsset = &asset;
            let media = unsafe { AVMediaTypeAudio }.context("no audio media type")?;
            let tracks = unsafe { asset.tracksWithMediaType(media) };
            let track = tracks.firstObject().context("no sound in it")?;
            // AVAudioSettings' keys (AVFAudio), spelled out.
            let keys = [
                NSString::from_str("AVFormatIDKey"),
                NSString::from_str("AVSampleRateKey"),
                NSString::from_str("AVNumberOfChannelsKey"),
                NSString::from_str("AVLinearPCMBitDepthKey"),
                NSString::from_str("AVLinearPCMIsFloatKey"),
                NSString::from_str("AVLinearPCMIsBigEndianKey"),
                NSString::from_str("AVLinearPCMIsNonInterleaved"),
            ];
            let values = [
                NSNumber::new_u32(kAudioFormatLinearPCM),
                NSNumber::new_f64(BATCH_RATE as f64),
                NSNumber::new_u32(1),
                NSNumber::new_u32(32),
                NSNumber::new_bool(true),
                NSNumber::new_bool(false),
                NSNumber::new_bool(false),
            ];
            let keys: Vec<&NSString> = keys.iter().map(|k| &**k).collect();
            let values: Vec<&AnyObject> = values.iter().map(|v| v.as_ref()).collect();
            let settings = NSDictionary::<NSString, AnyObject>::from_slices(&keys, &values);
            let output = unsafe {
                AVAssetReaderTrackOutput::assetReaderTrackOutputWithTrack_outputSettings(
                    &track,
                    Some(&settings),
                )
            };
            // The buffers are copied out at once; no need for a copy each.
            unsafe { output.setAlwaysCopiesSampleData(false) };
            let reader = unsafe { AVAssetReader::assetReaderWithAsset_error(asset) }
                .map_err(|e| anyhow::anyhow!("{}", e.localizedDescription()))?;
            anyhow::ensure!(
                unsafe { reader.canAddOutput(&output) },
                "its sound can't be read"
            );
            unsafe { reader.addOutput(&output) };
            anyhow::ensure!(unsafe { reader.startReading() }, failure(&reader));
            let seconds = unsafe { asset.duration().seconds() };
            Ok(Self {
                reader,
                output,
                seconds: if seconds.is_finite() { seconds } else { 0.0 },
                broken: None,
            })
        }

        /// The next stretch of sound; `None` at the end, or on an error
        /// ([`Decoder::finished`] tells).
        pub(super) fn next(&mut self) -> Option<Vec<f32>> {
            crate::autorelease_pool(|| {
                // SAFETY: the buffer's bytes are copied into a Vec of
                // exactly their length, rounded down to whole samples.
                unsafe {
                    loop {
                        let buffer = self.output.copyNextSampleBuffer()?;
                        // A buffer with no sound in it (a marker): the next.
                        let Some(block) = buffer.data_buffer() else {
                            continue;
                        };
                        let len = block.data_length() / 4;
                        if len == 0 {
                            continue;
                        }
                        let mut samples = vec![0.0f32; len];
                        let status = block.copy_data_bytes(
                            0,
                            len * 4,
                            NonNull::new(samples.as_mut_ptr())?.cast(),
                        );
                        if status != 0 {
                            self.broken = Some(status);
                            return None;
                        }
                        return Some(samples);
                    }
                }
            })
        }

        /// The file was read to its end, not cut short by an error.
        pub(super) fn finished(&self) -> anyhow::Result<()> {
            if let Some(status) = self.broken {
                anyhow::bail!("its sound couldn't be copied out (error {status})");
            }
            // SAFETY: a property read.
            let status = unsafe { self.reader.status() };
            anyhow::ensure!(
                status == AVAssetReaderStatus::Completed,
                failure(&self.reader)
            );
            Ok(())
        }
    }

    fn failure(reader: &AVAssetReader) -> String {
        // SAFETY: a property read.
        unsafe { reader.error() }.map_or_else(
            || "reading the recording failed".to_owned(),
            |e| e.localizedDescription().to_string(),
        )
    }
}

/// Recordings are made on the Mac only, for now.
#[cfg(not(target_os = "macos"))]
mod decode {
    pub(super) struct Decoder {
        pub(super) seconds: f64,
    }

    impl Decoder {
        pub(super) fn open(_: &std::path::Path) -> anyhow::Result<Self> {
            anyhow::bail!("recordings are transcribed on a Mac")
        }

        pub(super) fn next(&mut self) -> Option<Vec<f32>> {
            None
        }

        pub(super) fn finished(&self) -> anyhow::Result<()> {
            Ok(())
        }
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    /// `CUBIE_STT_MODELS=<dir> cargo test -p cubie-core recorded -- --ignored`:
    /// two voices made with `say`, as AAC files like a recording's.
    #[test]
    #[ignore]
    fn two_recorded_voices_become_a_transcript() {
        let models = PathBuf::from(std::env::var_os("CUBIE_STT_MODELS").expect("CUBIE_STT_MODELS"));
        let dir = std::env::temp_dir().join(format!("cubie-recorded-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let say = |name: &str, voice: &str, text: &str| {
            let path = dir.join(format!("{name}.m4a"));
            let ok = std::process::Command::new("say")
                .args(["-v", voice, "-o"])
                .arg(&path)
                .args(["--file-format=m4af", "--data-format=aac", text])
                .status()
                .unwrap()
                .success();
            assert!(ok, "say");
            path
        };
        let anna = say(
            "Anna",
            "Samantha",
            "Let's ship the new version on Friday. I will write the release notes.",
        );
        let max = say(
            "Max",
            "Daniel",
            "Sounds good. I will test the Windows build tomorrow.",
        );
        let job = transcribe(
            catalog::for_language(Some("en")),
            models,
            Some("en".into()),
            vec![
                Voice {
                    who: "Anna".into(),
                    path: anna,
                    at_ms: 0,
                },
                Voice {
                    who: "Max".into(),
                    path: max,
                    at_ms: 6_000,
                },
            ],
        );
        let said = loop {
            match job.events.recv_blocking().unwrap() {
                RecordedEvent::Progress(_) => {}
                RecordedEvent::Done(said) => break said,
                RecordedEvent::Failed(e) => panic!("{e}"),
            }
        };
        std::fs::remove_dir_all(&dir).unwrap();
        eprintln!("{said:#?}");
        let anna: String = said
            .iter()
            .filter(|s| s.who == "Anna")
            .map(|s| s.text.as_str())
            .collect();
        let max: String = said
            .iter()
            .filter(|s| s.who == "Max")
            .map(|s| s.text.as_str())
            .collect();
        assert!(anna.to_lowercase().contains("friday"), "{anna}");
        assert!(max.to_lowercase().contains("windows"), "{max}");
        assert!(said.iter().find(|s| s.who == "Max").unwrap().at_ms >= 6_000);
    }
}
