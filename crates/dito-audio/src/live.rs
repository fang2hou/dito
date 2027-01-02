//! Streaming 16 kHz mono input for transcription: the Mac's output through a system audio tap, or a microphone.

use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait};
use dito_core::audio::SAMPLE_RATE;
use dito_core::controller::RecorderError;
use dito_core::transcription::{AudioSource, ChunkSink, LiveAudio, LiveInput};

use crate::capture::{AutoOverrides, Microphone, resolve_input};
use crate::output_tap::OutputSource;
use crate::resample::Resampler;
use crate::stream::{Ended, OPEN_TIMEOUT, Pace, StreamThread, device_error, hold, keep_current, open_stream};
use crate::transport;

/// A system audio stream checks once a second that it still records the device the sound goes to. The session shows a
/// banner when it gives up.
const OUTPUT_PACE: Pace = Pace { check: Duration::from_secs(1), retry: Duration::from_secs(1), tries: 5 };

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
    let on_mono = move |mono: &[f32], _| {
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
    output: cpal::DeviceId,
    sample_rate: Option<f64>,
    ended: Ended,
    /// Dropped before the device it reads.
    _stream: cpal::Stream,
    _source: OutputSource,
}

impl OutputTap {
    fn open(sink: &SharedSink) -> Result<Self, RecorderError> {
        let output = cpal::default_host().default_output_device().ok_or(RecorderError::NoInputDevice)?;
        let start = |device: &_, config, ended| open_into(sink, device, config, ended);
        Self::of(output.id().map_err(device_error)?, start)
    }

    fn of(
        output: cpal::DeviceId,
        start: impl FnOnce(&cpal::Device, cpal::SupportedStreamConfig, Ended) -> Result<cpal::Stream, RecorderError>,
    ) -> Result<Self, RecorderError> {
        // Read first, so a change while the tap opens is noticed at the next look.
        let sample_rate = transport::sample_rate_of(output.id());
        let source = OutputSource::new(output.id())?;
        let config = source.device().default_input_config().map_err(device_error)?;
        let ended = Ended::default();
        let stream = start(source.device(), config, ended.clone())?;
        Ok(Self { output, sample_rate, ended, _stream: stream, _source: source })
    }

    /// Whether it still runs, on the device the sound goes to. The stream reports only what happens to the tap, so the
    /// output itself is looked at here.
    fn is_current(&self) -> bool {
        let output = cpal::default_host().default_output_device().and_then(|device| device.id().ok());
        output.as_ref() == Some(&self.output)
            && transport::is_alive(self.output.id())
            && transport::sample_rate_of(self.output.id()).is_none_or(|rate| Some(rate) == self.sample_rate)
            && self.ended.lock().is_ok_and(|ended| ended.is_none())
    }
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
                    let open = || {
                        let tap = OutputTap::open(&reopen_into)?;
                        tracing::info!("the system audio stream was opened again on the current output");
                        Ok(tap)
                    };
                    if let Some(error) = keep_current(stop, &OUTPUT_PACE, tap, OutputTap::is_current, open)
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
    use super::*;
    use crate::output_tap::tests::{Headset, assert_exist};

    /// Builds the stream of a tap but never starts it, so nothing is recorded. Any error ends it.
    fn unstarted(
        device: &cpal::Device,
        config: cpal::SupportedStreamConfig,
        ended: Ended,
    ) -> Result<cpal::Stream, RecorderError> {
        let on_error = move |error: cpal::Error| *ended.lock().unwrap() = Some(error.to_string());
        device.build_input_stream(config.into(), |_: &[f32], _: &_| {}, on_error, None).map_err(device_error)
    }

    fn assert_no_error_follows(tap: &OutputTap) {
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(*tap.ended.lock().unwrap(), None);
    }

    #[test]
    #[ignore = "creates private devices in Core Audio; needs a Mac with a sound output"]
    fn a_tap_that_fails_to_start_or_is_closed_leaves_nothing_behind() {
        let headset = Headset::new();
        for fails in [true, false] {
            let mut uid = String::new();
            let tap = OutputTap::of(headset.device().id().unwrap(), |device, config, ended| {
                uid = device.id().unwrap().id().to_owned();
                assert_exist(&uid, true);
                if fails { Err(RecorderError::OpenTimeout) } else { unstarted(device, config, ended) }
            });
            assert_eq!(tap.is_err(), fails);
            if let Ok(tap) = &tap {
                assert_no_error_follows(tap);
            }
            drop(tap);
            assert_exist(&uid, false);
        }
    }

    #[test]
    #[ignore = "creates private devices in Core Audio; needs a Mac with a sound output"]
    fn a_tap_of_another_device_is_opened_again_on_the_current_output() {
        const PACE: Pace = Pace { check: Duration::from_millis(1), retry: Duration::from_millis(1), tries: 5 };
        let output = || cpal::default_host().default_output_device().unwrap().id().unwrap();
        let headset = Headset::new();
        let first = OutputTap::of(headset.device().id().unwrap(), unstarted).unwrap();
        assert_no_error_follows(&first);
        assert!(!first.is_current());

        let (stop, stopped) = mpsc::channel::<()>();
        let stop = std::cell::Cell::new(Some(stop));
        let opened = std::cell::RefCell::new(Vec::new());
        let is_current = |tap: &OutputTap| {
            let current = tap.is_current();
            if current {
                drop(stop.take());
            }
            current
        };
        let open = || {
            opened.borrow_mut().push(output());
            OutputTap::of(output(), unstarted)
        };
        assert!(keep_current(&stopped, &PACE, first, is_current, open).is_none());
        assert_eq!(*opened.borrow(), [output()], "once, on the output the sound goes to now");
    }

    #[test]
    fn stopping_does_not_wait_for_a_stream_that_is_still_opening() {
        const EVERY: Duration = Duration::from_millis(1);
        const PACE: Pace = Pace { check: EVERY, retry: EVERY, tries: 5 };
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
            kept.send(keep_current(stop, &PACE, stream, |_| false, open).is_none()).unwrap();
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
