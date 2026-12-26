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
#[cfg(not(any(target_os = "macos", windows)))]
pub(crate) use other::open;
#[cfg(windows)]
pub(crate) use win::open;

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
    /// `name`: the microphone's id or name; `None`, the system's default.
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
                    .find(|d| {
                        d.uniqueID().to_string() == name || d.localizedName().to_string() == name
                    })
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

/// Media Foundation's capture, read on a thread of its own: one blocking
/// `ReadSample` per packet (about 10 ms), as floats however the device
/// sends them, mixed to mono.
#[cfg(windows)]
mod win {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::SyncSender;
    use std::time::Duration;

    use anyhow::Context as _;
    use parking_lot::Mutex;
    use windows::Win32::Media::MediaFoundation::{
        IMFMediaSource, IMFSample, IMFSourceReader, MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME,
        MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE, MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_AUDCAP_ENDPOINT_ID,
        MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_AUDCAP_GUID,
        MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_AUDCAP_ROLE, MF_MT_AUDIO_BITS_PER_SAMPLE,
        MF_MT_AUDIO_NUM_CHANNELS, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE,
        MF_SOURCE_READER_FIRST_AUDIO_STREAM, MF_SOURCE_READERF_ENDOFSTREAM,
        MF_SOURCE_READERF_ERROR, MFAudioFormat_Float, MFCreateAttributes, MFCreateDeviceSource,
        MFCreateMediaType, MFCreateSourceReaderFromMediaSource, MFEnumDeviceSources,
        MFMediaType_Audio,
    };

    use crate::camera::platform::{Com, MediaFoundation, string_attribute, take_devices};

    const STREAM: u32 = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;
    /// How long opening may take before it counts as failed.
    const OPEN_WAIT: Duration = Duration::from_secs(5);

    /// How long dropping [`Capture`] waits for the device to be let go,
    /// before it shuts the device down under a read that's stuck (which
    /// makes the read return), and then again.
    const STOP_WAIT: Duration = Duration::from_millis(500);

    /// The source, for [`Capture`]'s drop to shut down from another thread.
    /// Media Foundation's objects are free-threaded, as in `camera_win`.
    struct Stuck(IMFMediaSource);
    // SAFETY: see above; only `Shutdown` is called on it, under the lock.
    unsafe impl Send for Stuck {}

    type Unblock = Arc<Mutex<Option<Stuck>>>;

    /// Capture runs while it's held. Dropped, it waits (briefly) for the
    /// thread to let go of the device after the read under way (~10 ms).
    struct Capture {
        stop: Arc<AtomicBool>,
        unblock: Unblock,
        done: std::sync::mpsc::Receiver<()>,
    }

    impl Drop for Capture {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            if self.done.recv_timeout(STOP_WAIT).is_ok() {
                return;
            }
            if let Some(stuck) = self.unblock.lock().as_ref() {
                tracing::warn!("microphone read stuck: shutting it down");
                // SAFETY: a live source; see `Stuck`.
                let _ = unsafe { stuck.0.Shutdown() };
            }
            let _ = self.done.recv_timeout(STOP_WAIT);
        }
    }

    /// Shuts the device down however the thread ends, and takes it from
    /// [`Capture`]'s reach first.
    struct Shutdown(IMFMediaSource, Unblock);

    impl Drop for Shutdown {
        fn drop(&mut self) {
            self.1.lock().take();
            // SAFETY: a source we created; shutting it down twice only errs.
            let _ = unsafe { self.0.Shutdown() };
        }
    }

    /// How the reader's samples are laid out.
    struct Format {
        float: bool,
        bits: u32,
        channels: usize,
    }

    /// `microphone`: its endpoint id or name; `None`, the system's default.
    pub(crate) fn open(
        frames: SyncSender<Vec<f32>>,
        microphone: Option<&str>,
    ) -> anyhow::Result<Box<dyn Send>> {
        let stop = Arc::new(AtomicBool::new(false));
        let (ready_tx, ready) = std::sync::mpsc::sync_channel::<anyhow::Result<()>>(1);
        let (wanted, stopping) = (microphone.map(str::to_owned), stop.clone());
        let (finished, done) = std::sync::mpsc::channel::<()>();
        let unblock = Unblock::default();
        let slot = unblock.clone();
        std::thread::Builder::new()
            .name("mic-capture".into())
            .spawn(move || {
                let _finished = finished;
                let result = capture(wanted.as_deref(), &frames, &stopping, &ready_tx, slot);
                if let Err(e) = result {
                    let _ = ready_tx.try_send(Err(e));
                }
            })?;
        match ready.recv_timeout(OPEN_WAIT) {
            Ok(Ok(())) => Ok(Box::new(Capture {
                stop,
                unblock,
                done,
            })),
            Ok(Err(e)) => Err(e),
            Err(_) => {
                stop.store(true, Ordering::Relaxed);
                anyhow::bail!("the microphone didn't start")
            }
        }
    }

    fn capture(
        wanted: Option<&str>,
        frames: &SyncSender<Vec<f32>>,
        stop: &AtomicBool,
        ready: &SyncSender<anyhow::Result<()>>,
        unblock: Unblock,
    ) -> anyhow::Result<()> {
        let _com = Com::init()?;
        let _mf = MediaFoundation::start()?;
        // SAFETY: COM and Media Foundation are started on this thread, which
        // owns every object made here until it ends.
        let (reader, _source, format) = unsafe { reader(wanted, unblock)? };
        let _ = ready.try_send(Ok(()));
        while !stop.load(Ordering::Relaxed) {
            let mut flags = 0u32;
            let mut sample = None;
            // SAFETY: a live reader with its audio stream selected.
            unsafe {
                reader.ReadSample(STREAM, 0, None, Some(&mut flags), None, Some(&mut sample))
            }
            .context("read from the microphone")?;
            let has = |flag: i32| flags & flag as u32 != 0;
            if has(MF_SOURCE_READERF_ERROR.0) || has(MF_SOURCE_READERF_ENDOFSTREAM.0) {
                anyhow::bail!("the microphone stopped");
            }
            let Some(sample) = sample else { continue };
            // SAFETY: a sample the reader just delivered, in `format`.
            let samples = unsafe { mono(&sample, &format)? };
            // Full: the meter is behind, and a packet less changes nothing.
            if let Err(std::sync::mpsc::TrySendError::Disconnected(_)) = frames.try_send(samples) {
                break;
            }
        }
        Ok(())
    }

    /// A reader for the microphone, delivering floats where it can.
    ///
    /// # Safety
    /// COM and Media Foundation are started on this thread.
    unsafe fn reader(
        wanted: Option<&str>,
        unblock: Unblock,
    ) -> anyhow::Result<(IMFSourceReader, Shutdown, Format)> {
        unsafe {
            let mut attributes = None;
            MFCreateAttributes(&mut attributes, 2).context("device attributes")?;
            let attributes = attributes.context("device attributes")?;
            attributes.SetGUID(
                &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
                &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_AUDCAP_GUID,
            )?;
            let mut list = std::ptr::null_mut();
            let mut count = 0u32;
            MFEnumDeviceSources(&attributes, &mut list, &mut count).context("list microphones")?;
            let devices = take_devices(list, count);
            let found = wanted.and_then(|wanted| {
                devices.into_iter().find(|d| {
                    [
                        &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_AUDCAP_ENDPOINT_ID,
                        &MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME,
                    ]
                    .iter()
                    .any(|key| string_attribute(d, key).as_deref() == Some(wanted))
                })
            });
            let source: IMFMediaSource = match found {
                Some(device) => device.ActivateObject().context("open the microphone")?,
                None => {
                    // The system's default (eConsole), as the call's is.
                    attributes.SetUINT32(&MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_AUDCAP_ROLE, 0)?;
                    MFCreateDeviceSource(&attributes).context("open the microphone")?
                }
            };
            *unblock.lock() = Some(Stuck(source.clone()));
            let source = Shutdown(source, unblock);
            let reader = MFCreateSourceReaderFromMediaSource(&source.0, None)
                .context("start the microphone")?;
            let float = MFCreateMediaType()?;
            float.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
            float.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_Float)?;
            // Not every device converts: then its own format is read.
            if let Err(e) = reader.SetCurrentMediaType(STREAM, None, &float) {
                tracing::debug!("microphone as floats: {e}");
            }
            let current = reader.GetCurrentMediaType(STREAM)?;
            let format = Format {
                float: current.GetGUID(&MF_MT_SUBTYPE)? == MFAudioFormat_Float,
                bits: current
                    .GetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE)
                    .unwrap_or(16),
                channels: current
                    .GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS)
                    .unwrap_or(1)
                    .max(1) as usize,
            };
            anyhow::ensure!(
                format.float || matches!(format.bits, 16 | 32),
                "the microphone sends {}-bit sound",
                format.bits
            );
            Ok((reader, source, format))
        }
    }

    /// A packet's samples, one per frame (the channels' average).
    ///
    /// # Safety
    /// `sample` is in `format`.
    unsafe fn mono(sample: &IMFSample, format: &Format) -> anyhow::Result<Vec<f32>> {
        unsafe {
            let buffer = sample.ConvertToContiguousBuffer()?;
            let mut data = std::ptr::null_mut();
            let mut len = 0u32;
            buffer.Lock(&mut data, None, Some(&mut len))?;
            let bytes = std::slice::from_raw_parts(data, len as usize);
            let values: Vec<f32> = match (format.float, format.bits) {
                (true, _) => bytes
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|b| f32::from_le_bytes(*b))
                    .collect(),
                (false, 16) => bytes
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|b| f32::from(i16::from_le_bytes(*b)) / 32768.0)
                    .collect(),
                _ => bytes
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|b| i32::from_le_bytes(*b) as f32 / 2_147_483_648.0)
                    .collect(),
            };
            let _ = buffer.Unlock();
            Ok(values
                .chunks_exact(format.channels)
                .map(|frame| frame.iter().sum::<f32>() / format.channels as f32)
                .collect())
        }
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
mod other {
    pub(crate) fn open(
        _: std::sync::mpsc::SyncSender<Vec<f32>>,
        _: Option<&str>,
    ) -> anyhow::Result<Box<dyn Send>> {
        anyhow::bail!("the microphone can't be heard outside a call on this system yet")
    }
}
