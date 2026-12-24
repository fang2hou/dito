//! One Core Audio stream: opening it, and the thread it lives on.

use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use cpal::traits::{DeviceTrait, StreamTrait};
use cpal::{Device, Sample, SampleFormat};
use dito_core::controller::RecorderError;

pub(crate) const OPEN_TIMEOUT: Duration = Duration::from_secs(5);

/// How [`keep_current`] looks after a stream.
pub(crate) struct Pace {
    /// Between two looks at a running stream.
    pub(crate) check: Duration,
    /// Between two tries to open another one: a Bluetooth device is not ready the moment it becomes the default, and a
    /// lost one may still be listed for a moment.
    pub(crate) retry: Duration,
    /// Failed tries in a row before it gives up; `None` goes on until it is stopped.
    pub(crate) tries: Option<u32>,
}

/// Why Core Audio stopped a stream, set from its error callback.
pub(crate) type Ended = Arc<Mutex<Option<String>>>;

pub(crate) fn device_error(error: impl std::fmt::Display) -> RecorderError {
    RecorderError::Device(error.to_string())
}

/// cpal streams are not `Send`, so each one lives on the thread that opened it. Dropping this ends the thread without
/// waiting for it: Core Audio may keep it opening a stream for a long time.
pub(crate) struct StreamThread {
    stop: mpsc::Sender<()>,
    /// Disconnects once the stream is closed.
    closed: mpsc::Receiver<()>,
}

impl StreamThread {
    /// Blocks until `open` is done. `keep` then holds the stream until its receiver disconnects, which it already has
    /// when `open` took longer than `timeout`.
    pub(crate) fn open<S>(
        name: &str,
        timeout: Duration,
        open: impl FnOnce() -> Result<S, RecorderError> + Send + 'static,
        keep: impl FnOnce(S, &mpsc::Receiver<()>) + Send + 'static,
    ) -> Result<Self, RecorderError> {
        let (stop, stopped) = mpsc::channel();
        let (ready, is_ready) = mpsc::channel();
        let (closing, closed) = mpsc::channel();
        std::thread::Builder::new().name(name.into()).spawn(move || {
            let _closing = closing;
            match open() {
                Ok(stream) => {
                    let _ = ready.send(Ok(()));
                    keep(stream, &stopped);
                }
                Err(error) => drop(ready.send(Err(error))),
            }
        })?;
        is_ready.recv_timeout(timeout).unwrap_or(Err(RecorderError::OpenTimeout))?;
        Ok(Self { stop, closed })
    }

    /// Returns once the stream is closed, or after [`OPEN_TIMEOUT`] when the thread is stuck opening another one.
    pub(crate) fn close(self) {
        drop(self.stop);
        let _ = self.closed.recv_timeout(OPEN_TIMEOUT);
    }
}

/// Holds a stream until `stop` disconnects.
pub(crate) fn hold<S>(_stream: S, stop: &mpsc::Receiver<()>) {
    let _ = stop.recv();
}

/// Opens `stream` again whenever it is no longer current, and at once when there is none, until `stop` closes. Returns
/// why it gave up, if it did.
pub(crate) fn keep_current<S>(
    stop: &mpsc::Receiver<()>,
    pace: &Pace,
    mut stream: Option<S>,
    is_current: impl Fn(&S) -> bool,
    mut open: impl FnMut() -> Result<S, RecorderError>,
) -> Option<RecorderError> {
    let mut failures = 0;
    let mut wait = if stream.is_some() { pace.check } else { Duration::ZERO };
    while let Err(mpsc::RecvTimeoutError::Timeout) = stop.recv_timeout(wait) {
        if stream.as_ref().is_some_and(&is_current) {
            continue;
        }
        drop(stream.take());
        match open() {
            Ok(opened) => (stream, failures, wait) = (Some(opened), 0, pace.check),
            Err(error) => {
                failures += 1;
                if Some(failures) == pace.tries {
                    return Some(error);
                }
                wait = pace.retry;
            }
        }
    }
    None
}

/// Starts an input stream in `config` that hands over mono samples, and whether any sample of the device was not
/// exactly zero, which the mono mix of opposite channels no longer tells. For an output device, Core Audio records what it
/// plays through a process tap.
pub(crate) fn open_stream(
    device: &Device,
    config: cpal::SupportedStreamConfig,
    on_mono: impl FnMut(&[f32], bool) + Send + 'static,
    ended: Ended,
) -> Result<cpal::Stream, RecorderError> {
    let stream = match config.sample_format() {
        SampleFormat::F32 => build_stream::<f32>(device, config, on_mono, ended),
        SampleFormat::I16 => build_stream::<i16>(device, config, on_mono, ended),
        SampleFormat::I32 => build_stream::<i32>(device, config, on_mono, ended),
        other => Err(RecorderError::UnsupportedSampleFormat(other.to_string())),
    }?;
    stream.play().map_err(device_error)?;
    Ok(stream)
}

fn build_stream<T>(
    device: &Device,
    config: cpal::SupportedStreamConfig,
    mut on_mono: impl FnMut(&[f32], bool) + Send + 'static,
    ended: Ended,
) -> Result<cpal::Stream, RecorderError>
where
    T: cpal::SizedSample + 'static,
    f32: cpal::FromSample<T>,
{
    let channels = config.channels() as usize;
    let mut mono = Vec::new();
    device
        .build_input_stream(
            config.into(),
            move |data: &[T], _: &_| {
                downmix_into(data, channels, &mut mono);
                on_mono(&mono, is_sounding(data));
            },
            move |error: cpal::Error| {
                tracing::warn!("audio stream error: {error}");
                if ends_stream(&error)
                    && let Ok(mut ended) = ended.lock()
                {
                    ended.get_or_insert_with(|| error.to_string());
                }
            },
            None,
        )
        .map_err(device_error)
}

fn is_sounding<T: Sample>(data: &[T]) -> bool {
    data.iter().any(|sample| *sample != T::EQUILIBRIUM)
}

/// Whether the error ended the stream: Core Audio pauses it when its device goes away or changes, while an overload
/// only drops a buffer.
fn ends_stream(error: &cpal::Error) -> bool {
    matches!(
        error.kind(),
        cpal::ErrorKind::DeviceNotAvailable | cpal::ErrorKind::DeviceChanged | cpal::ErrorKind::StreamInvalidated
    )
}

fn downmix_into<T: Sample>(data: &[T], channels: usize, mono: &mut Vec<f32>)
where
    f32: cpal::FromSample<T>,
{
    mono.clear();
    for frame in data.chunks(channels) {
        let sum: f32 = frame.iter().map(|s| s.to_sample::<f32>()).sum();
        mono.push(sum / frame.len() as f32);
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    /// Runs `keep_current` over numbered streams, from 0. `current` says which are still current, `opens` answers each
    /// open in turn, and the stop comes with the first look at a current stream, so opening after that one fails.
    fn keep(tries: Option<u32>, current: impl Fn(&u32) -> bool, opens: Vec<Option<u32>>) -> Option<String> {
        const EVERY: Duration = Duration::from_millis(1);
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
        let lost = keep_current(&stopped, &Pace { check: EVERY, retry: EVERY, tries }, Some(0), is_current, open);
        assert_eq!(opens.borrow().len(), 0, "an expected open did not happen");
        lost.map(|error| error.to_string())
    }

    #[test]
    fn only_a_stream_that_is_no_longer_current_is_opened_again() {
        assert_eq!(keep(Some(5), |_| true, vec![]), None);
        assert_eq!(keep(Some(5), |stream| *stream == 3, vec![Some(1), Some(2), Some(3)]), None);
    }

    #[test]
    fn a_device_that_takes_a_moment_is_waited_for_and_one_that_never_opens_is_lost() {
        let second_try = vec![None, None, None, None, Some(1), None, None, None, None, Some(2)];
        assert_eq!(keep(Some(5), |stream| *stream == 2, second_try), None);
        assert_eq!(keep(Some(5), |_| false, vec![None; 5]), Some(RecorderError::NoInputDevice.to_string()));
    }

    #[test]
    fn only_exact_zeros_are_silent_and_opposite_channels_are_not() {
        assert!(!is_sounding(&[0.0f32, -0.0]));
        assert!(!is_sounding(&[0i16; 4]));
        assert!(is_sounding(&[0.0f32, 1e-9]), "far quieter than any room");
        assert!(is_sounding(&[0.5f32, -0.5]), "their mix is zero");
    }

    /// Its drop says that the stream was closed.
    struct Stream(mpsc::Sender<()>);

    impl Drop for Stream {
        fn drop(&mut self) {
            let _ = self.0.send(());
        }
    }

    #[test]
    fn a_stream_stays_open_until_its_thread_is_closed() {
        let (closed, is_closed) = mpsc::channel();
        let thread = StreamThread::open("test", OPEN_TIMEOUT, move || Ok(Stream(closed)), hold).unwrap();
        assert_eq!(is_closed.recv_timeout(Duration::from_millis(20)), Err(mpsc::RecvTimeoutError::Timeout));
        thread.close();
        assert_eq!(is_closed.try_recv(), Ok(()), "close waits for the stream");
    }

    #[test]
    fn a_stream_that_opens_too_late_is_closed_at_once() {
        let (closed, is_closed) = mpsc::channel();
        let (opened, open_done) = mpsc::channel::<()>();
        let open = move || {
            let _ = open_done.recv();
            Ok(Stream(closed))
        };
        let thread = StreamThread::open("test", Duration::from_millis(1), open, hold);
        assert!(matches!(thread, Err(RecorderError::OpenTimeout)));
        assert_eq!(is_closed.try_recv(), Err(mpsc::TryRecvError::Empty), "it is still opening");
        drop(opened);
        assert_eq!(is_closed.recv_timeout(OPEN_TIMEOUT), Ok(()));
    }
}
