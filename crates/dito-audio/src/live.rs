//! Streaming 16 kHz mono input for transcription: the Mac's output through a system audio tap, or a microphone.

use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use dito_core::audio::SAMPLE_RATE;
use dito_core::controller::RecorderError;
use dito_core::transcription::{AudioSource, ChunkSink, LiveAudio, LiveInput};

use crate::capture::{AutoOverrides, device_error, ends_stream, open_mono_stream_reporting, resolve_input};
use crate::resample::Resampler;

const OPEN_TIMEOUT: Duration = Duration::from_secs(5);
/// How often a system audio stream checks that it still records the device the sound goes to.
const OUTPUT_CHECK: Duration = Duration::from_secs(1);
/// A Bluetooth output is not ready the moment it becomes the default, so opening it is tried this often.
const REOPEN_TRIES: u32 = 5;

/// `microphone` gives the configured input device (empty for automatic) and the automatic picking overrides; it is
/// read at every open.
pub struct LiveCapture {
    microphone: Box<dyn Fn() -> (String, AutoOverrides) + Send + Sync>,
}

impl LiveCapture {
    pub fn new(microphone: impl Fn() -> (String, AutoOverrides) + Send + Sync + 'static) -> Self {
        Self { microphone: Box::new(microphone) }
    }
}

/// The stream lives on its own thread; dropping this stops it and waits, so the chunk callback is gone by then.
struct LiveStream {
    stop: Option<mpsc::Sender<()>>,
    thread: Option<JoinHandle<()>>,
    /// Set once the stream has stopped and does not come back.
    lost: Ended,
}

impl LiveInput for LiveStream {
    fn lost(&self) -> Option<String> {
        self.lost.lock().ok()?.clone()
    }
}

impl Drop for LiveStream {
    fn drop(&mut self) {
        self.stop.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

type SharedSink = Arc<Mutex<ChunkSink>>;

/// Why Core Audio stopped a stream, set from its error callback.
type Ended = Arc<Mutex<Option<String>>>;

fn open_stream(
    device: &cpal::Device,
    config: cpal::SupportedStreamConfig,
    sink: &SharedSink,
    ended: Ended,
) -> Result<cpal::Stream, RecorderError> {
    let sink = sink.clone();
    let mut resampler = Resampler::new(config.sample_rate(), SAMPLE_RATE);
    let mut out = Vec::new();
    let stream = open_mono_stream_reporting(
        device,
        config,
        move |mono| {
            out.clear();
            resampler.push(mono, &mut out);
            if !out.is_empty()
                && let Ok(mut on_chunk) = sink.lock()
            {
                on_chunk(&out);
            }
        },
        move |error| {
            if ends_stream(&error)
                && let Ok(mut ended) = ended.lock()
            {
                ended.get_or_insert_with(|| error.to_string());
            }
        },
    )?;
    stream.play().map_err(device_error)?;
    Ok(stream)
}

fn open_microphone(
    (configured, overrides): &(String, AutoOverrides),
    sink: &SharedSink,
    lost: Ended,
) -> Result<cpal::Stream, RecorderError> {
    let device = resolve_input(configured, overrides)?;
    let config = device.default_input_config().map_err(device_error)?;
    open_stream(&device, config, sink, lost)
}

/// A recording of what one output device plays. Core Audio binds the tap to that device, so it hears nothing once the
/// sound goes to another one.
struct OutputTap {
    device: cpal::DeviceId,
    ended: Ended,
    _stream: cpal::Stream,
}

impl OutputTap {
    /// Loopback needs macOS 14.6; the tap is created when the stream is built.
    fn open(sink: &SharedSink) -> Result<Self, RecorderError> {
        let device = cpal::default_host().default_output_device().ok_or(RecorderError::NoInputDevice)?;
        // cpal opens the microphone of such a device instead of a tap on its output.
        if device.supports_input() {
            return Err(RecorderError::OutputHasMicrophone);
        }
        let config = device.default_output_config().map_err(device_error)?;
        let ended = Ended::default();
        let stream = open_stream(&device, config, sink, ended.clone())?;
        Ok(Self { device: device.id().map_err(device_error)?, ended, _stream: stream })
    }

    /// Whether it still runs, on the device the sound goes to.
    fn is_current(&self) -> bool {
        let output = cpal::default_host().default_output_device().and_then(|device| device.id().ok());
        output.as_ref() == Some(&self.device) && self.ended.lock().is_ok_and(|ended| ended.is_none())
    }
}

/// Opens `stream` again whenever it is no longer current, until `stop` closes. Returns why it gave up, if it did.
fn keep_current<S>(
    stop: &mpsc::Receiver<()>,
    every: Duration,
    stream: S,
    is_current: impl Fn(&S) -> bool,
    open: impl Fn() -> Result<S, RecorderError>,
) -> Option<RecorderError> {
    let (mut stream, mut failures) = (Some(stream), 0);
    while let Err(mpsc::RecvTimeoutError::Timeout) = stop.recv_timeout(every) {
        if stream.as_ref().is_some_and(&is_current) {
            continue;
        }
        drop(stream.take());
        match open() {
            Ok(opened) => {
                tracing::info!("the system audio stream was opened again on the current output");
                (stream, failures) = (Some(opened), 0);
            }
            Err(error) => {
                failures += 1;
                if failures == REOPEN_TRIES {
                    return Some(error);
                }
            }
        }
    }
    None
}

impl LiveAudio for LiveCapture {
    fn open(&self, source: AudioSource, on_chunk: ChunkSink) -> Result<Box<dyn LiveInput>, RecorderError> {
        let microphone = (self.microphone)();
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), RecorderError>>();
        let lost = Ended::default();
        let report = lost.clone();
        let thread = std::thread::Builder::new().name("dito-live-audio".into()).spawn(move || {
            let sink: SharedSink = Arc::new(Mutex::new(on_chunk));
            match source {
                AudioSource::System => match OutputTap::open(&sink) {
                    Ok(tap) => {
                        let _ = ready_tx.send(Ok(()));
                        let open = || OutputTap::open(&sink);
                        if let Some(error) = keep_current(&stop_rx, OUTPUT_CHECK, tap, OutputTap::is_current, open)
                            && let Ok(mut lost) = report.lock()
                        {
                            *lost = Some(error.to_string());
                        }
                    }
                    Err(error) => drop(ready_tx.send(Err(error))),
                },
                AudioSource::Microphone => match open_microphone(&microphone, &sink, report) {
                    Ok(_stream) => {
                        let _ = ready_tx.send(Ok(()));
                        let _ = stop_rx.recv();
                    }
                    Err(error) => drop(ready_tx.send(Err(error))),
                },
            }
        })?;
        let mut live = LiveStream { stop: Some(stop_tx), thread: Some(thread), lost };
        match ready_rx.recv_timeout(OPEN_TIMEOUT) {
            Ok(Ok(())) => Ok(Box::new(live)),
            Ok(Err(e)) => Err(e),
            Err(_) => {
                // A stuck open is abandoned rather than joined.
                live.thread.take();
                Err(RecorderError::OpenTimeout)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    const EVERY: Duration = Duration::from_millis(1);

    /// Runs `keep_current` over numbered streams. `current` says which are still current, `opens` answers each open in
    /// turn, and the stop comes with the last of them.
    fn keep(current: impl Fn(&u32) -> bool, opens: Vec<Option<u32>>) -> Option<String> {
        let (stop, stopped) = mpsc::channel::<()>();
        let (stop, opens) = (RefCell::new(Some(stop)), RefCell::new(opens.into_iter()));
        let lost = keep_current(&stopped, EVERY, 0, current, || {
            let next = opens.borrow_mut().next().expect("no further open is expected");
            if opens.borrow().len() == 0 {
                stop.take();
            }
            next.ok_or(RecorderError::NoInputDevice)
        });
        lost.map(|error| error.to_string())
    }

    #[test]
    fn a_stream_that_is_no_longer_current_is_opened_again() {
        assert_eq!(keep(|stream| *stream == 3, vec![Some(1), Some(2), Some(3)]), None);
    }

    #[test]
    fn a_device_that_takes_a_moment_is_waited_for_and_one_that_never_opens_is_lost() {
        assert_eq!(keep(|_| false, vec![None, None, None, None, Some(1), None, None, None, None, Some(2)]), None);
        assert_eq!(keep(|_| false, vec![None; 5]), Some(RecorderError::NoInputDevice.to_string()));
    }
}
