//! The microphone outside a call, through the system's own capture (48 kHz
//! float mono, 10 ms at a time): "Try it with your voice" in Settings, and
//! the level meter when you choose a microphone.
//!
//! Test instances (`CUBIE_NO_MIC`) never open a microphone: [`fake`] reads a
//! 48 kHz float WAV from `CUBIE_FAKE_MIC` instead, in real time.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::Context as _;

#[cfg(target_os = "macos")]
pub(crate) use mac::open;
#[cfg(not(target_os = "macos"))]
pub(crate) use other::open;

/// A WAV played as if spoken, 10 ms at a time.
pub(crate) fn fake(
    frames: std::sync::mpsc::SyncSender<Vec<f32>>,
    stop: Arc<AtomicBool>,
) -> anyhow::Result<std::thread::JoinHandle<()>> {
    let path = std::env::var_os("CUBIE_FAKE_MIC")
        .or_else(|| std::env::var_os("QUIPCALL_FAKE_MIC"))
        .context("CUBIE_FAKE_MIC: a WAV to speak")?;
    let wav = std::fs::read(&path)?;
    let at = wav
        .windows(4)
        .position(|w| w == b"data")
        .context("not a WAV")?
        + 8;
    let (samples, _) = wav[at..].as_chunks::<4>();
    let samples: Vec<f32> = samples.iter().map(|b| f32::from_le_bytes(*b)).collect();
    Ok(std::thread::spawn(move || {
        for frame in samples.chunks(480) {
            if stop.load(Ordering::Relaxed) || frames.send(frame.to_vec()).is_err() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }))
}

#[cfg(target_os = "macos")]
mod mac {
    use std::sync::mpsc::SyncSender;

    use anyhow::Context as _;
    use dispatch2::{DispatchQueue, DispatchQueueAttr, DispatchRetained};
    use objc2::rc::Retained;
    use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject};
    use objc2::{AnyThread, DefinedClass, define_class, msg_send};
    use objc2_av_foundation::{
        AVCaptureAudioDataOutput, AVCaptureAudioDataOutputSampleBufferDelegate,
        AVCaptureConnection, AVCaptureDevice, AVCaptureDeviceInput, AVCaptureOutput,
        AVCaptureSession, AVMediaTypeAudio,
    };
    use objc2_core_media::CMSampleBuffer;
    use objc2_foundation::{NSDictionary, NSNumber, NSString};

    define_class!(
        // SAFETY: NSObject has no subclassing requirements; no Drop.
        #[unsafe(super(NSObject))]
        #[name = "CubieMicDelegate"]
        #[ivars = SyncSender<Vec<f32>>]
        struct Delegate;

        unsafe impl NSObjectProtocol for Delegate {}

        unsafe impl AVCaptureAudioDataOutputSampleBufferDelegate for Delegate {
            #[unsafe(method(captureOutput:didOutputSampleBuffer:fromConnection:))]
            fn did_output(
                &self,
                _output: &AVCaptureOutput,
                sample_buffer: &CMSampleBuffer,
                _connection: &AVCaptureConnection,
            ) {
                // Float32 mono at 48 kHz, as asked for below.
                // SAFETY: a valid sample buffer from AVFoundation.
                let Some(block) = (unsafe { sample_buffer.data_buffer() }) else {
                    return;
                };
                let len = unsafe { block.data_length() };
                let mut bytes = vec![0u8; len];
                let ok = unsafe {
                    block.copy_data_bytes(0, len, std::ptr::NonNull::new_unchecked(bytes.as_mut_ptr().cast()))
                };
                if ok != 0 {
                    return;
                }
                let (samples, _) = bytes.as_chunks::<4>();
                let samples = samples.iter().map(|b| f32::from_ne_bytes(*b)).collect();
                // Falling behind drops audio rather than block capture.
                let _ = self.ivars().try_send(samples);
            }
        }
    );

    struct Capture {
        session: Retained<AVCaptureSession>,
        _delegate: Retained<Delegate>,
        _queue: DispatchRetained<DispatchQueue>,
    }

    // SAFETY: as the camera's: only `stopRunning` after setup.
    unsafe impl Send for Capture {}

    impl Drop for Capture {
        fn drop(&mut self) {
            // SAFETY: valid session; no callbacks once it has stopped.
            unsafe { self.session.stopRunning() };
        }
    }

    /// `name`: the microphone's, as WebRTC and the system show it; `None`,
    /// or one that isn't here, is the system's default.
    pub(crate) fn open(
        frames: SyncSender<Vec<f32>>,
        name: Option<&str>,
    ) -> anyhow::Result<Box<dyn Send>> {
        // SAFETY: plain AVFoundation setup with valid arguments; the
        // delegate and queue live as long as the capture.
        unsafe {
            let media = AVMediaTypeAudio.context("AVMediaTypeAudio")?;
            #[allow(deprecated)] // The discovery session's types differ by macOS version.
            let named = name.and_then(|name| {
                AVCaptureDevice::devicesWithMediaType(media)
                    .iter()
                    .find(|d| d.localizedName().to_string() == name)
            });
            let device = named
                .or_else(|| AVCaptureDevice::defaultDeviceWithMediaType(media))
                .context("no microphone found")?;
            let input = AVCaptureDeviceInput::deviceInputWithDevice_error(&device)
                .map_err(|e| anyhow::anyhow!("open microphone: {}", e.localizedDescription()))?;
            let output = AVCaptureAudioDataOutput::new();
            let number = |n: u32| NSNumber::new_u32(n);
            let keys = [
                NSString::from_str("AVFormatIDKey"),
                NSString::from_str("AVSampleRateKey"),
                NSString::from_str("AVNumberOfChannelsKey"),
                NSString::from_str("AVLinearPCMBitDepthKey"),
                NSString::from_str("AVLinearPCMIsFloatKey"),
                NSString::from_str("AVLinearPCMIsNonInterleaved"),
                NSString::from_str("AVLinearPCMIsBigEndianKey"),
            ];
            let values = [
                number(u32::from_be_bytes(*b"lpcm")),
                number(48_000),
                number(1),
                number(32),
                NSNumber::new_bool(true),
                NSNumber::new_bool(false),
                NSNumber::new_bool(false),
            ];
            let key_refs: Vec<&NSString> = keys.iter().map(|k| &**k).collect();
            let value_refs: Vec<&AnyObject> = values.iter().map(|v| v.as_ref()).collect();
            let settings = NSDictionary::<NSString, AnyObject>::from_slices(&key_refs, &value_refs);
            output.setAudioSettings(Some(&settings));

            let queue = DispatchQueue::new("cubie.mic", DispatchQueueAttr::SERIAL);
            let delegate: Retained<Delegate> = {
                let this = Delegate::alloc().set_ivars(frames);
                msg_send![super(this), init]
            };
            output.setSampleBufferDelegate_queue(
                Some(ProtocolObject::from_ref(&*delegate)),
                Some(&queue),
            );
            let session = AVCaptureSession::new();
            session.beginConfiguration();
            anyhow::ensure!(session.canAddInput(&input), "microphone input rejected");
            session.addInput(&input);
            anyhow::ensure!(session.canAddOutput(&output), "microphone output rejected");
            session.addOutput(&output);
            session.commitConfiguration();
            session.startRunning();
            anyhow::ensure!(session.isRunning(), "the microphone did not start");
            Ok(Box::new(Capture {
                session,
                _delegate: delegate,
                _queue: queue,
            }))
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod other {
    pub(crate) fn open(
        _: std::sync::mpsc::SyncSender<Vec<f32>>,
        _: Option<&str>,
    ) -> anyhow::Result<Box<dyn Send>> {
        anyhow::bail!("trying your voice needs macOS for now")
    }
}
