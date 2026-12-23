//! Streaming 16 kHz mono input for transcription: the Mac's output through a system audio tap, or a microphone.

use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait};
use dito_core::audio::SAMPLE_RATE;
use dito_core::controller::RecorderError;
use dito_core::transcription::{AudioSource, ChunkSink, LiveAudio, LiveInput};

use crate::capture::{AutoOverrides, Microphone, resolve_input};
use crate::resample::Resampler;
use crate::stream::{Ended, OPEN_TIMEOUT, StreamThread, device_error, hold, open_stream};

/// How often a system audio stream checks that it still records the device the sound goes to.
const OUTPUT_CHECK: Duration = Duration::from_secs(1);
/// A Bluetooth output is not ready the moment it becomes the default, so opening it is tried this often.
const REOPEN_TRIES: u32 = 5;

/// `microphone` gives the configured input device (empty for automatic) and the automatic picking overrides; it is
/// read at every open.
pub struct LiveCapture {
    microphone: Microphone,
}

impl LiveCapture {
    pub fn new(microphone: impl Fn() -> (String, AutoOverrides) + Send + Sync + 'static) -> Self {
        Self { microphone: Box::new(microphone) }
    }
}

/// Dropping this ends the chunks at once and lets the thread close its stream by itself.
struct LiveStream {
    /// Held only for their drops, which end the chunks and the thread.
    _sink: SinkOwner,
    _thread: StreamThread,
    /// Set once the stream has stopped and does not come back.
    lost: Ended,
}

impl LiveInput for LiveStream {
    fn lost(&self) -> Option<String> {
        self.lost.lock().ok()?.clone()
    }
}

/// Empties the sink when it is dropped, so a stream that is still opening then delivers nothing.
struct SinkOwner(SharedSink);

impl Drop for SinkOwner {
    fn drop(&mut self) {
        if let Ok(mut sink) = self.0.lock() {
            sink.take();
        }
    }
}

/// Empty once the input is dropped.
type SharedSink = Arc<Mutex<Option<ChunkSink>>>;

fn open_into(
    sink: &SharedSink,
    device: &cpal::Device,
    config: cpal::SupportedStreamConfig,
    ended: Ended,
) -> Result<cpal::Stream, RecorderError> {
    let sink = sink.clone();
    let mut resampler = Resampler::new(config.sample_rate(), SAMPLE_RATE);
    let mut out = Vec::new();
    let on_mono = move |mono: &[f32]| {
        out.clear();
        resampler.push(mono, &mut out);
        if !out.is_empty()
            && let Ok(mut sink) = sink.lock()
            && let Some(on_chunk) = sink.as_mut()
        {
            on_chunk(&out);
        }
    };
    open_stream(device, config, on_mono, ended)
}

fn open_microphone(
    (configured, overrides): &(String, AutoOverrides),
    sink: &SharedSink,
    lost: Ended,
) -> Result<cpal::Stream, RecorderError> {
    let device = resolve_input(configured, overrides)?;
    let config = device.default_input_config().map_err(device_error)?;
    open_into(sink, &device, config, lost)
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
        let stream = open_into(sink, &device, config, ended.clone())?;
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
        const NAME: &str = "dito-live-audio";
        let sink: SharedSink = Arc::new(Mutex::new(Some(on_chunk)));
        let owner = SinkOwner(sink.clone());
        let lost = Ended::default();
        let (into, report) = (sink.clone(), lost.clone());
        let thread = match source {
            AudioSource::System => {
                let reopen_into = sink;
                let keep = move |tap, stop: &mpsc::Receiver<()>| {
                    let open = || OutputTap::open(&reopen_into);
                    if let Some(error) = keep_current(stop, OUTPUT_CHECK, tap, OutputTap::is_current, open)
                        && let Ok(mut lost) = report.lock()
                    {
                        *lost = Some(error.to_string());
                    }
                };
                StreamThread::open(NAME, OPEN_TIMEOUT, move || OutputTap::open(&into), keep)?
            }
            AudioSource::Microphone => {
                let microphone = (self.microphone)();
                StreamThread::open(NAME, OPEN_TIMEOUT, move || open_microphone(&microphone, &into, report), hold)?
            }
        };
        Ok(Box::new(LiveStream { _sink: owner, _thread: thread, lost }))
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    const EVERY: Duration = Duration::from_millis(1);

    /// Runs `keep_current` over numbered streams, from 0. `current` says which are still current, `opens` answers each
    /// open in turn, and the stop comes with the first look at a current stream, so opening after that one fails.
    fn keep(current: impl Fn(&u32) -> bool, opens: Vec<Option<u32>>) -> Option<String> {
        let (stop, stopped) = mpsc::channel::<()>();
        let (stop, opens) = (RefCell::new(Some(stop)), RefCell::new(opens.into_iter()));
        let is_current = |stream: &u32| {
            let current = current(stream);
            if current {
                stop.take();
            }
            current
        };
        let open = || {
            let next = opens.borrow_mut().next().expect("no further open is expected");
            next.ok_or(RecorderError::NoInputDevice)
        };
        let lost = keep_current(&stopped, EVERY, 0, is_current, open);
        assert_eq!(opens.borrow().len(), 0, "an expected open did not happen");
        lost.map(|error| error.to_string())
    }

    #[test]
    fn only_a_stream_that_is_no_longer_current_is_opened_again() {
        assert_eq!(keep(|_| true, vec![]), None);
        assert_eq!(keep(|stream| *stream == 3, vec![Some(1), Some(2), Some(3)]), None);
    }

    #[test]
    fn a_device_that_takes_a_moment_is_waited_for_and_one_that_never_opens_is_lost() {
        let second_try = vec![None, None, None, None, Some(1), None, None, None, None, Some(2)];
        assert_eq!(keep(|stream| *stream == 2, second_try), None);
        assert_eq!(keep(|_| false, vec![None; 5]), Some(RecorderError::NoInputDevice.to_string()));
    }

    #[test]
    fn stopping_does_not_wait_for_a_stream_that_is_still_opening() {
        let (chunks, heard) = mpsc::channel::<Vec<f32>>();
        let on_chunk: ChunkSink = Box::new(move |chunk| drop(chunks.send(chunk.to_vec())));
        let sink: SharedSink = Arc::new(Mutex::new(Some(on_chunk)));
        let (opening, is_opening) = mpsc::channel();
        let (opened, open_done) = mpsc::channel::<()>();
        let (kept, is_kept) = mpsc::channel();
        let keep = move |stream, stop: &mpsc::Receiver<()>| {
            let open = || {
                opening.send(()).unwrap();
                let _ = open_done.recv();
                Ok(1)
            };
            kept.send(keep_current(stop, EVERY, stream, |_| false, open).is_none()).unwrap();
        };
        let thread = StreamThread::open("test", OPEN_TIMEOUT, || Ok(0), keep).unwrap();
        let live = LiveStream { _sink: SinkOwner(sink), _thread: thread, lost: Ended::default() };
        is_opening.recv().unwrap();

        drop(live);
        assert_eq!(heard.try_recv(), Err(mpsc::TryRecvError::Disconnected), "the source has ended");

        drop(opened);
        assert_eq!(is_kept.recv_timeout(OPEN_TIMEOUT), Ok(true), "the late stream is closed, not kept");
    }
}
