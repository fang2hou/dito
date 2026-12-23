//! One Core Audio stream: opening it, and the thread it lives on.

use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use cpal::traits::{DeviceTrait, StreamTrait};
use cpal::{Device, Sample, SampleFormat};
use dito_core::controller::RecorderError;

pub(crate) const OPEN_TIMEOUT: Duration = Duration::from_secs(5);

/// Why Core Audio stopped a stream, set from its error callback.
pub(crate) type Ended = Arc<Mutex<Option<String>>>;

pub(crate) fn device_error(error: impl std::fmt::Display) -> RecorderError {
    RecorderError::Device(error.to_string())
}

/// cpal streams are not `Send`, so each one lives on the thread that opened it. Dropping this ends the thread without
/// waiting for it: Core Audio may keep it opening a stream for a long time.
pub(crate) struct StreamThread {
    stop: mpsc::Sender<()>,
    thread: JoinHandle<()>,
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
        let thread = std::thread::Builder::new().name(name.into()).spawn(move || match open() {
            Ok(stream) => {
                let _ = ready.send(Ok(()));
                keep(stream, &stopped);
            }
            Err(error) => drop(ready.send(Err(error))),
        })?;
        is_ready.recv_timeout(timeout).unwrap_or(Err(RecorderError::OpenTimeout))?;
        Ok(Self { stop, thread })
    }

    /// Returns once the stream is closed.
    pub(crate) fn close(self) {
        drop(self.stop);
        let _ = self.thread.join();
    }
}

/// Holds a stream until `stop` disconnects.
pub(crate) fn hold<S>(_stream: S, stop: &mpsc::Receiver<()>) {
    let _ = stop.recv();
}

/// Starts an input stream in `config` that hands over mono samples. For an output device, Core Audio records what it
/// plays through a process tap.
pub(crate) fn open_stream(
    device: &Device,
    config: cpal::SupportedStreamConfig,
    on_mono: impl FnMut(&[f32]) + Send + 'static,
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
    mut on_mono: impl FnMut(&[f32]) + Send + 'static,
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
                on_mono(&mono);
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
    use super::*;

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
