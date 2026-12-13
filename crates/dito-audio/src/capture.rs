use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{Device, Sample, SampleFormat};
use dito_core::audio::{AudioClip, SAMPLE_RATE};
use dito_core::controller::{Recorder, RecorderError, SampleTap};

use crate::resample::Resampler;
use crate::transport;

/// Hard cap so a forgotten recording cannot eat memory (10 minutes).
const MAX_SAMPLES: usize = SAMPLE_RATE as usize * 60 * 10;

const PROBE_WINDOW: Duration = Duration::from_millis(700);
/// A candidate must beat the current device by this factor to take over mid-recording.
const SWITCH_THRESHOLD: f32 = 3.0;
/// Below this peak level a probe counts as silence, so noise floors never win.
const SILENCE_FLOOR: f32 = 0.004;

/// A Bluetooth headset in its call profile (HFP) buffers the link, so its last syllable arrives after the key is
/// released. A finished recording waits for this much more audio, at most `BLUETOOTH_TAIL_TIMEOUT`.
const BLUETOOTH_TAIL: Duration = Duration::from_millis(150);
const BLUETOOTH_TAIL_TIMEOUT: Duration = Duration::from_millis(200);
/// The same profile opens with up to several hundred milliseconds of exact digital zeros while the link comes up.
const MAX_LEADING_TRIM_MS: u64 = 1_500;
/// Kept before the first nonzero sample, so the resampler's ramp and the first sound stay whole.
const LEAD_IN_MS: u64 = 20;

fn device_name(d: &Device) -> Option<String> {
    d.description().ok().map(|x| x.name().to_string())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputDevice {
    pub name: String,
    /// `false` for Bluetooth, iPhone (Continuity) and other non-wired devices: opening them has side effects, so
    /// unless the user opts in they are only used when selected, even while the system makes them the default input.
    pub auto_default: bool,
}

pub type AutoOverrides = BTreeMap<String, bool>;

impl InputDevice {
    pub fn auto(&self, overrides: &AutoOverrides) -> bool {
        overrides.get(&self.name).copied().unwrap_or(self.auto_default)
    }
}

/// One enumeration pass. Reads device properties only; opens nothing.
fn connected_inputs() -> Vec<(Device, String)> {
    let Ok(devices) = cpal::default_host().input_devices() else { return Vec::new() };
    devices.filter_map(|d| device_name(&d).map(|name| (d, name))).collect()
}

fn input_device(device: &Device, name: &str) -> InputDevice {
    let transport = device.id().ok().and_then(|id| transport::transport_of(id.id()));
    InputDevice { name: name.to_string(), auto_default: transport::allows_auto_probe(transport) }
}

fn take_named(inputs: Vec<(Device, String)>, name: &str) -> Option<Device> {
    inputs.into_iter().find(|(_, n)| n == name).map(|(device, _)| device)
}

pub fn list_input_devices() -> Vec<InputDevice> {
    connected_inputs().iter().map(|(device, name)| input_device(device, name)).collect()
}

/// An internal microphone needs no notice bubble.
fn is_builtin_name(name: &str) -> bool {
    let n = name.to_lowercase();
    ["macbook", "imac", "built-in", "builtin", "built in", "内蔵", "内置"].iter().any(|k| n.contains(k))
}

pub(crate) fn device_error(error: impl std::fmt::Display) -> RecorderError {
    RecorderError::Device(error.to_string())
}

fn find_device(name: &str) -> Result<Device, RecorderError> {
    let host = cpal::default_host();
    let mut it = host.input_devices().map_err(device_error)?;
    it.find(|d| device_name(d).as_deref() == Some(name)).ok_or(RecorderError::NoInputDevice)
}

fn default_input_name() -> Option<String> {
    cpal::default_host().default_input_device().and_then(|d| device_name(&d))
}

/// The device a recording opens. `configured` (empty means automatic) wins while it is connected; otherwise the
/// system default is used only when automatic picking allows it, then a built-in microphone, then any other allowed
/// device. Nothing is returned rather than open a device the user kept out of automatic picking.
fn pick_input(
    configured: &str,
    default: Option<&str>,
    devices: &[InputDevice],
    overrides: &AutoOverrides,
) -> Option<String> {
    if !configured.trim().is_empty() && devices.iter().any(|d| d.name == configured) {
        return Some(configured.to_string());
    }
    let allowed: Vec<&InputDevice> = devices.iter().filter(|d| d.auto(overrides)).collect();
    allowed
        .iter()
        .find(|d| Some(d.name.as_str()) == default)
        .or_else(|| allowed.iter().find(|d| is_builtin_name(&d.name)))
        .or_else(|| allowed.first())
        .map(|d| d.name.clone())
}

/// A sticky pick survives only while its device stays connected and automatic picking still allows it.
fn sticky_still_allowed(sticky: &str, devices: &[InputDevice], overrides: &AutoOverrides) -> bool {
    devices.iter().any(|d| d.name == sticky && d.auto(overrides))
}

/// Applies [`pick_input`] to one enumeration and hands back the picked device with its name, so the caller opens it
/// without enumerating again.
fn resolve_among(
    inputs: Vec<(Device, String)>,
    configured: &str,
    default: Option<&str>,
    overrides: &AutoOverrides,
) -> Result<(Device, String), RecorderError> {
    if inputs.is_empty() {
        return Err(RecorderError::NoInputDevice);
    }
    let devices: Vec<InputDevice> = inputs.iter().map(|(device, name)| input_device(device, name)).collect();
    let name = pick_input(configured, default, &devices, overrides).ok_or(RecorderError::NoAutoInputDevice)?;
    let device = take_named(inputs, &name).ok_or(RecorderError::NoInputDevice)?;
    Ok((device, name))
}

pub(crate) fn resolve_input(configured: &str, overrides: &AutoOverrides) -> Result<Device, RecorderError> {
    resolve_among(connected_inputs(), configured, default_input_name().as_deref(), overrides).map(|(device, _)| device)
}

fn pick_switch(current: f32, probes: &[(String, f32)]) -> Option<&str> {
    let audible = |l: f32| l > SILENCE_FLOOR;
    let best = probes.iter().filter(|(_, l)| audible(*l)).max_by(|a, b| a.1.total_cmp(&b.1))?;
    if !audible(current) {
        // The current device hears nothing; any audible device is an upgrade.
        return Some(best.0.as_str());
    }
    (best.1 > current * SWITCH_THRESHOLD).then_some(best.0.as_str())
}

/// One recording, shared with the probes it launched: they close with it and never act on a later recording.
#[derive(Default)]
struct Recording {
    over: Mutex<bool>,
    changed: Condvar,
}

impl Recording {
    fn end(&self) {
        *self.over.lock().expect("audio state lock") = true;
        self.changed.notify_all();
    }

    fn is_over(&self) -> bool {
        *self.over.lock().expect("audio state lock")
    }

    /// Waits for `timeout`, or less when the recording ends first; `true` once it has ended.
    fn ended_within(&self, timeout: Duration) -> bool {
        let over = self.over.lock().expect("audio state lock");
        *self.changed.wait_timeout_while(over, timeout, |over| !*over).expect("audio state lock").0
    }
}

fn probe_one(name: String, window: Duration, recording: &Recording) -> (String, f32) {
    if recording.is_over() {
        return (name, 0.0);
    }
    let peak = Arc::new(Mutex::new(0f32));
    let p2 = peak.clone();
    let build = || -> Result<cpal::Stream, RecorderError> {
        let device = find_device(&name)?;
        let stream = open_mono_stream(&device, move |mono| {
            if mono.is_empty() {
                return;
            }
            let rms = (mono.iter().map(|s| s * s).sum::<f32>() / mono.len() as f32).sqrt();
            let mut p = p2.lock().expect("audio state lock");
            if rms > *p {
                *p = rms;
            }
        })?;
        stream.play().map_err(device_error)?;
        Ok(stream)
    };
    if let Ok(stream) = build() {
        recording.ended_within(window);
        drop(stream);
    }
    (name, *peak.lock().expect("audio state lock"))
}

fn probe_levels(
    skip: &str,
    window: Duration,
    overrides: &AutoOverrides,
    recording: &Arc<Recording>,
) -> Vec<(String, f32)> {
    let names: Vec<String> =
        list_input_devices().into_iter().filter(|d| d.auto(overrides) && d.name != skip).map(|d| d.name).collect();
    let handles: Vec<JoinHandle<_>> = names
        .into_iter()
        .map(|n| {
            let recording = recording.clone();
            std::thread::Builder::new()
                .name("dito-probe".into())
                .spawn(move || probe_one(n, window, &recording))
                .expect("spawn probe thread")
        })
        .collect();
    handles.into_iter().filter_map(|h| h.join().ok()).collect()
}

/// The returned stream is not started.
fn open_mono_stream<F>(device: &Device, on_mono: F) -> Result<cpal::Stream, RecorderError>
where
    F: FnMut(&[f32]) + Send + 'static,
{
    let config = device.default_input_config().map_err(device_error)?;
    open_mono_stream_with(device, config, on_mono)
}

/// An input stream in `config`. For an output device, Core Audio records what it plays through a process tap. Stream
/// errors are only logged; [`open_mono_stream_reporting`] also hands them over.
pub(crate) fn open_mono_stream_with<F>(
    device: &Device,
    config: cpal::SupportedStreamConfig,
    on_mono: F,
) -> Result<cpal::Stream, RecorderError>
where
    F: FnMut(&[f32]) + Send + 'static,
{
    open_mono_stream_reporting(device, config, on_mono, |_| {})
}

pub(crate) fn open_mono_stream_reporting<F, E>(
    device: &Device,
    config: cpal::SupportedStreamConfig,
    on_mono: F,
    on_error: E,
) -> Result<cpal::Stream, RecorderError>
where
    F: FnMut(&[f32]) + Send + 'static,
    E: FnMut(cpal::Error) + Send + 'static,
{
    match config.sample_format() {
        SampleFormat::F32 => build_stream::<f32, F, E>(device, config, on_mono, on_error),
        SampleFormat::I16 => build_stream::<i16, F, E>(device, config, on_mono, on_error),
        SampleFormat::I32 => build_stream::<i32, F, E>(device, config, on_mono, on_error),
        other => Err(RecorderError::UnsupportedSampleFormat(other.to_string())),
    }
}

/// Whether the error ended the stream: Core Audio pauses it when its device goes away or changes, while an overload
/// only drops a buffer.
pub(crate) fn ends_stream(error: &cpal::Error) -> bool {
    matches!(
        error.kind(),
        cpal::ErrorKind::DeviceNotAvailable | cpal::ErrorKind::DeviceChanged | cpal::ErrorKind::StreamInvalidated
    )
}

fn build_stream<T, F, E>(
    device: &Device,
    config: cpal::SupportedStreamConfig,
    mut on_mono: F,
    mut on_error: E,
) -> Result<cpal::Stream, RecorderError>
where
    T: cpal::SizedSample + 'static,
    f32: cpal::FromSample<T>,
    F: FnMut(&[f32]) + Send + 'static,
    E: FnMut(cpal::Error) + Send + 'static,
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
            move |e: cpal::Error| {
                tracing::warn!("audio stream error: {e}");
                on_error(e);
            },
            None,
        )
        .map_err(device_error)
}

struct Running {
    stop: mpsc::Sender<()>,
    thread: JoinHandle<()>,
    samples: Arc<Mutex<Vec<f32>>>,
    recording: Arc<Recording>,
    /// The stream runs on a Bluetooth device.
    bluetooth: bool,
    /// The recording opened on a Bluetooth device, so its buffer may start with the link's digital zeros.
    opened_on_bluetooth: bool,
}

/// How long a stopping stream waits for audio still on its way: only a finished recording on Bluetooth waits, so a
/// cancel and every wired microphone stop at once.
fn tail_drain(bluetooth: bool, finishing: bool) -> Option<Duration> {
    (bluetooth && finishing).then_some(BLUETOOTH_TAIL)
}

/// Waits until `tail` more audio has arrived in `samples` or `timeout` has passed; returns the time waited.
fn drain_tail(samples: &Mutex<Vec<f32>>, tail: Duration, timeout: Duration) -> Duration {
    let started = Instant::now();
    let tail_samples = (tail.as_millis() as usize) * SAMPLE_RATE as usize / 1000;
    let target = samples.lock().expect("audio state lock").len() + tail_samples;
    while started.elapsed() < timeout && samples.lock().expect("audio state lock").len() < target {
        std::thread::sleep(Duration::from_millis(5));
    }
    started.elapsed()
}

#[derive(Debug, PartialEq, Eq)]
struct LeadingTrim {
    /// `None` when every sample is zero.
    first_nonzero_ms: Option<u64>,
    trimmed_ms: u64,
}

/// Drops the exact digital zeros a Bluetooth link opens with, keeping `LEAD_IN_MS` before the first nonzero sample
/// and dropping no more than `max_trim_ms`. A buffer of zeros only is kept whole for the silence gate to judge.
fn trim_leading_digital_silence(samples: &mut Vec<f32>, sample_rate: u32, max_trim_ms: u64) -> LeadingTrim {
    let samples_in = |ms: u64| (ms * sample_rate as u64 / 1000) as usize;
    let ms_of = |n: usize| n as u64 * 1000 / sample_rate as u64;
    let Some(first) = samples.iter().position(|s| *s != 0.0) else {
        return LeadingTrim { first_nonzero_ms: None, trimmed_ms: 0 };
    };
    let cut = first.saturating_sub(samples_in(LEAD_IN_MS)).min(samples_in(max_trim_ms));
    samples.drain(..cut);
    LeadingTrim { first_nonzero_ms: Some(ms_of(first)), trimmed_ms: ms_of(cut) }
}

/// The clip records how many samples were trimmed, so offsets into the live buffer still map onto it.
fn bluetooth_clip(mut samples: Vec<f32>) -> AudioClip {
    let live_len = samples.len();
    let trim = trim_leading_digital_silence(&mut samples, SAMPLE_RATE, MAX_LEADING_TRIM_MS);
    tracing::debug!(
        first_nonzero_ms = ?trim.first_nonzero_ms,
        trimmed_ms = trim.trimmed_ms,
        "bluetooth leading zeros trimmed"
    );
    let trimmed = live_len - samples.len();
    AudioClip::new(samples).with_lead_trimmed(trimmed)
}

/// Takes the stream only while it still belongs to `recording`: by the time a probe has decided, that recording may
/// have ended and the next one started.
fn take_recording(running: &mut Option<Running>, recording: &Arc<Recording>) -> Option<Running> {
    running.take_if(|r| Arc::ptr_eq(&r.recording, recording))
}

struct Inner {
    /// Empty means automatic.
    device: Mutex<String>,
    auto_overrides: Mutex<AutoOverrides>,
    running: Mutex<Option<Running>>,
    level: Arc<AtomicU32>,
    sticky: Mutex<Option<String>>,
    /// Samples rescued from a recording whose stream could not be restarted after a switch.
    salvage: Mutex<Option<Arc<Mutex<Vec<f32>>>>>,
    notice: Mutex<Option<(String, Instant)>>,
}

impl Inner {
    fn set_notice_if_notable(&self, effective: &str, default_name: Option<&str>) {
        let notable = !is_builtin_name(effective) && default_name != Some(effective);
        if notable {
            *self.notice.lock().expect("audio state lock") = Some((effective.to_string(), Instant::now()));
        }
    }

    /// `selector` names a connected device; `device` is that device when the caller already holds it, otherwise it is
    /// looked up by name on the stream thread. Blocks until the stream is live.
    fn spawn_stream(
        &self,
        selector: &str,
        device: Option<Device>,
        samples: Arc<Mutex<Vec<f32>>>,
        recording: Arc<Recording>,
    ) -> Result<(Running, String), RecorderError> {
        self.level.store(0, Ordering::Relaxed);
        let (stop_tx, stop_rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel();
        let (s2, l2) = (samples.clone(), self.level.clone());
        let sel = selector.to_string();
        let thread = std::thread::Builder::new()
            .name("dito-audio".into())
            .spawn(move || stream_thread(sel, device, s2, l2, ready_tx, stop_rx))?;
        match ready_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok((name, bluetooth))) => Ok((
                Running { stop: stop_tx, thread, samples, recording, bluetooth, opened_on_bluetooth: bluetooth },
                name,
            )),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => Err(RecorderError::OpenTimeout),
        }
    }

    /// Returns the effective device and its recording only when automatic picking should run for it.
    fn begin(&self) -> Result<Option<(String, Arc<Recording>)>, RecorderError> {
        let mut running = self.running.lock().expect("audio state lock");
        if running.is_some() {
            return Ok(None);
        }
        *self.salvage.lock().expect("audio state lock") = None;
        let configured = self.device.lock().expect("audio state lock").clone();
        let auto = configured.trim().is_empty();
        // The only enumeration of this start: every pass costs many Core Audio property reads while the shortcut
        // waits for the stream.
        let inputs = connected_inputs();
        let sticky = {
            let mut s = self.sticky.lock().expect("audio state lock");
            if let Some(n) = s.as_deref() {
                // Only the devices of that name are described: each description costs Core Audio property reads.
                let named: Vec<InputDevice> = inputs
                    .iter()
                    .filter(|(_, name)| name == n)
                    .map(|(device, name)| input_device(device, name))
                    .collect();
                let overrides = self.auto_overrides.lock().expect("audio state lock");
                if !sticky_still_allowed(n, &named, &overrides) {
                    *s = None;
                }
            }
            s.clone()
        };
        let default_name = default_input_name();
        let (device, selector) = match sticky.clone().filter(|_| auto) {
            Some(s) => (take_named(inputs, &s), s),
            None => {
                let overrides = self.auto_overrides.lock().expect("audio state lock").clone();
                let (device, name) = resolve_among(inputs, &configured, default_name.as_deref(), &overrides)?;
                (Some(device), name)
            }
        };
        let samples = Arc::new(Mutex::new(Vec::new()));
        let recording = Arc::new(Recording::default());
        let (r, effective) = self.spawn_stream(&selector, device, samples, recording.clone())?;
        if effective != configured {
            self.set_notice_if_notable(&effective, default_name.as_deref());
        }
        *running = Some(r);
        Ok((auto && sticky.is_none()).then_some((effective, recording)))
    }

    fn auto_probe(self: &Arc<Self>, current: String, recording: Arc<Recording>) {
        let level = self.level.clone();
        let probes = {
            let current = current.clone();
            let overrides = self.auto_overrides.lock().expect("audio state lock").clone();
            let recording = recording.clone();
            std::thread::spawn(move || probe_levels(&current, PROBE_WINDOW, &overrides, &recording))
        };
        let deadline = Instant::now() + PROBE_WINDOW;
        let mut current_peak = 0f32;
        while Instant::now() < deadline {
            current_peak = current_peak.max(f32::from_bits(level.load(Ordering::Relaxed)));
            if recording.ended_within(Duration::from_millis(40)) {
                return;
            }
        }
        let probes = probes.join().unwrap_or_default();
        tracing::debug!("auto mic: current peak {current_peak:.4}, probes {probes:?}");
        let Some(winner) = pick_switch(current_peak, &probes) else { return };

        let mut running = self.running.lock().expect("audio state lock");
        // Strict switch: stop the old stream, then start the winner appending into the same
        // buffer, so the two sources never interleave.
        let Some(old) = take_recording(&mut running, &recording) else { return };
        tracing::info!("auto mic: switching from {current} to {winner}");
        let recorded = old.samples.clone();
        let opened_on_bluetooth = old.opened_on_bluetooth;
        let _ = old.stop.send(());
        let _ = old.thread.join();
        match self.spawn_stream(winner, None, old.samples, recording.clone()) {
            Ok((r, effective)) => {
                tracing::info!("auto mic: live on {effective}");
                *self.sticky.lock().expect("audio state lock") = Some(effective.clone());
                self.set_notice_if_notable(&effective, default_input_name().as_deref());
                *running = Some(Running { opened_on_bluetooth, ..r });
            }
            Err(_) => match self.spawn_stream(&current, None, recorded.clone(), recording) {
                // The winner refused to open; fall back to re-opening the current device.
                Ok((r, _)) => *running = Some(Running { opened_on_bluetooth, ..r }),
                Err(_) => *self.salvage.lock().expect("audio state lock") = Some(recorded),
            },
        }
    }

    /// `finishing`: the recording goes on to be processed, so a Bluetooth stream waits for its last audio first.
    fn stop(&self, finishing: bool) -> AudioClip {
        // Taken out first, so the lock is not held while the tail drains.
        let running = self.running.lock().expect("audio state lock").take();
        let (samples_arc, trim_leading) = match running {
            Some(r) => {
                r.recording.end();
                if let Some(tail) = tail_drain(r.bluetooth, finishing) {
                    let waited = drain_tail(&r.samples, tail, BLUETOOTH_TAIL_TIMEOUT);
                    tracing::debug!(waited_ms = waited.as_millis() as u64, "bluetooth tail drained");
                }
                let _ = r.stop.send(());
                let _ = r.thread.join();
                (r.samples, r.opened_on_bluetooth)
            }
            None => match self.salvage.lock().expect("audio state lock").take() {
                Some(s) => (s, false),
                None => return AudioClip::default(),
            },
        };
        self.level.store(0, Ordering::Relaxed);
        let samples = std::mem::take(&mut *samples_arc.lock().expect("audio state lock"));
        if trim_leading { bluetooth_clip(samples) } else { AudioClip::new(samples) }
    }
}

/// The cpal stream lives on its own thread (streams are not `Send`).
pub struct Capture(Arc<Inner>);

impl Default for Capture {
    fn default() -> Self {
        Self::new("")
    }
}

impl Capture {
    /// `device` is a device name; empty selects the system default.
    pub fn new(device: &str) -> Self {
        Self(Arc::new(Inner {
            device: Mutex::new(device.to_string()),
            auto_overrides: Mutex::new(AutoOverrides::new()),
            running: Mutex::new(None),
            level: Arc::new(AtomicU32::new(0)),
            sticky: Mutex::new(None),
            salvage: Mutex::new(None),
            notice: Mutex::new(None),
        }))
    }

    pub fn set_device(&self, device: &str) {
        *self.0.device.lock().expect("audio state lock") = device.to_string();
    }

    /// Takes effect from the next recording.
    pub fn set_auto_overrides(&self, overrides: &AutoOverrides) {
        *self.0.auto_overrides.lock().expect("audio state lock") = overrides.clone();
    }

    pub fn device_notice(&self) -> Option<(String, Instant)> {
        self.0.notice.lock().expect("audio state lock").clone()
    }
}

impl Recorder for Capture {
    fn start(&self) -> Result<(), RecorderError> {
        if let Some((effective, recording)) = self.0.begin()? {
            let inner = self.0.clone();
            std::thread::Builder::new()
                .name("dito-auto-probe".into())
                .spawn(move || inner.auto_probe(effective, recording))?;
        }
        Ok(())
    }

    fn stop(&self) -> AudioClip {
        self.0.stop(true)
    }

    fn abort(&self) -> AudioClip {
        self.0.stop(false)
    }

    fn level(&self) -> f32 {
        f32::from_bits(self.0.level.load(Ordering::Relaxed))
    }

    /// The buffer of the running stream, which a device switch keeps appending to.
    fn tap(&self) -> Option<SampleTap> {
        let running = self.0.running.lock().expect("audio state lock");
        running.as_ref().map(|r| SampleTap::new(r.samples.clone()))
    }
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

fn stream_thread(
    device_name: String,
    device: Option<Device>,
    samples: Arc<Mutex<Vec<f32>>>,
    level: Arc<AtomicU32>,
    ready: mpsc::Sender<Result<(String, bool), RecorderError>>,
    stop: mpsc::Receiver<()>,
) {
    let build = || -> Result<(cpal::Stream, String, bool), RecorderError> {
        let device = match device {
            Some(device) => device,
            None => find_device(&device_name)?,
        };
        let bluetooth = transport::is_bluetooth(device.id().ok().and_then(|id| transport::transport_of(id.id())));
        let config = device.default_input_config().map_err(device_error)?;
        let mut resampler = Resampler::new(config.sample_rate(), SAMPLE_RATE);
        let mut out = Vec::new();
        let handle = move |mono: &[f32]| {
            out.clear();
            resampler.push(mono, &mut out);
            let rms = if mono.is_empty() {
                0.0
            } else {
                (mono.iter().map(|s| s * s).sum::<f32>() / mono.len() as f32).sqrt()
            };
            let prev = f32::from_bits(level.load(Ordering::Relaxed));
            // Fast attack, slow release reads well as a waveform height.
            let next = if rms > prev { rms } else { prev * 0.85 + rms * 0.15 };
            level.store(next.to_bits(), Ordering::Relaxed);
            let mut s = samples.lock().expect("audio state lock");
            if s.len() < MAX_SAMPLES {
                s.extend_from_slice(&out);
            }
        };
        let stream = open_mono_stream_with(&device, config, handle)?;
        stream.play().map_err(device_error)?;
        Ok((stream, device_name.clone(), bluetooth))
    };

    match build() {
        Ok((stream, name, bluetooth)) => {
            let _ = ready.send(Ok((name, bluetooth)));
            let _ = stop.recv();
            drop(stream);
        }
        Err(e) => {
            let _ = ready.send(Err(e));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn probe(name: &str, level: f32) -> (String, f32) {
        (name.to_string(), level)
    }

    fn device(name: &str, auto_default: bool) -> InputDevice {
        InputDevice { name: name.to_string(), auto_default }
    }

    #[test]
    fn a_default_kept_out_of_automatic_picking_is_skipped() {
        let devices = [device("AirPods", false), device("C922", true), device("MacBook Pro Microphone", true)];
        let none = AutoOverrides::new();
        assert_eq!(pick_input("", Some("C922"), &devices, &none).as_deref(), Some("C922"));
        assert_eq!(pick_input("", Some("AirPods"), &devices, &none).as_deref(), Some("MacBook Pro Microphone"));
        let opted_in = AutoOverrides::from([("AirPods".to_string(), true)]);
        assert_eq!(pick_input("", Some("AirPods"), &devices, &opted_in).as_deref(), Some("AirPods"));
    }

    #[test]
    fn only_devices_kept_out_of_automatic_picking_open_nothing() {
        let devices = [device("AirPods", false), device("iPhone", false)];
        assert_eq!(pick_input("", Some("AirPods"), &devices, &AutoOverrides::new()), None);
        assert_eq!(pick_input("C922", Some("AirPods"), &devices, &AutoOverrides::new()), None, "C922 is unplugged");
    }

    #[test]
    fn a_chosen_device_opens_even_when_kept_out_of_automatic_picking() {
        let devices = [device("AirPods", false), device("MacBook Pro Microphone", true)];
        assert_eq!(pick_input("AirPods", None, &devices, &AutoOverrides::new()).as_deref(), Some("AirPods"));
    }

    #[test]
    fn a_clearly_louder_device_takes_over() {
        let probes = [probe("C922", 0.3), probe("MacBook Pro Microphone", 0.02)];
        assert_eq!(pick_switch(0.05, &probes), Some("C922"));
    }

    #[test]
    fn a_merely_louder_device_does_not() {
        let probes = [probe("C922", 0.12)];
        assert_eq!(pick_switch(0.05, &probes), None, "0.12 < 3×0.05");
    }

    #[test]
    fn a_silent_current_yields_to_any_audible_device() {
        let probes = [probe("C922", 0.01)];
        assert_eq!(pick_switch(0.0, &probes), Some("C922"));
    }

    #[test]
    fn all_silent_stays_put() {
        let probes = [probe("C922", 0.001)];
        assert_eq!(pick_switch(0.0, &probes), None);
    }

    #[test]
    fn a_probe_of_an_ended_recording_leaves_the_next_one_alone() {
        let stream_of = |recording: &Arc<Recording>| Running {
            stop: mpsc::channel().0,
            thread: std::thread::spawn(|| {}),
            samples: Arc::default(),
            recording: recording.clone(),
            bluetooth: false,
            opened_on_bluetooth: false,
        };
        let capture = Capture::new("");
        let slot = || capture.0.running.lock().expect("audio state lock");
        let first = Arc::new(Recording::default());
        *slot() = Some(stream_of(&first));
        assert!(!first.is_over());

        capture.stop();
        assert!(first.ended_within(Duration::from_secs(5)), "its probes wake at once instead of finishing the window");
        let second = Arc::new(Recording::default());
        *slot() = Some(stream_of(&second));

        assert!(take_recording(&mut slot(), &first).is_none());
        assert!(slot().is_some(), "the next recording keeps its stream");
        assert!(take_recording(&mut slot(), &second).is_some(), "a probe still switches its own recording");
    }

    #[test]
    fn the_tap_reads_the_running_recording_and_nothing_once_it_stops() {
        let capture = Capture::new("");
        assert!(capture.tap().is_none(), "nothing is recording");
        let samples = Arc::new(Mutex::new(vec![0.1; 4]));
        *capture.0.running.lock().expect("audio state lock") = Some(Running {
            stop: mpsc::channel().0,
            thread: std::thread::spawn(|| {}),
            samples: samples.clone(),
            recording: Arc::default(),
            bluetooth: false,
            opened_on_bluetooth: false,
        });
        let tap = capture.tap().expect("a recording is running");
        samples.lock().expect("audio state lock").push(0.2);
        assert_eq!(tap.read_from(3), [0.1, 0.2]);
        assert_eq!(tap.read(1..3), Some(vec![0.1, 0.1]));
        assert_eq!(capture.stop().samples.len(), 5);
        assert!(tap.read_from(0).is_empty());
        assert_eq!(tap.read(0..1), None);
    }

    #[test]
    fn offsets_the_tap_read_on_a_bluetooth_recording_map_onto_its_trimmed_clip() {
        let capture = Capture::new("");
        let live: Vec<f32> = [vec![0.0; 8_000], (1..=16_000).map(|i| i as f32 / 16_000.0).collect()].concat();
        let samples = Arc::new(Mutex::new(live.clone()));
        *capture.0.running.lock().expect("audio state lock") = Some(Running {
            stop: mpsc::channel().0,
            thread: std::thread::spawn(|| {}),
            samples,
            recording: Arc::default(),
            bluetooth: false,
            opened_on_bluetooth: true,
        });
        let cut = capture.tap().expect("a recording is running").read_from(0).len() - 4_000;
        let clip = capture.stop();
        assert!(clip.lead_trimmed() > 0, "the link's zeros were trimmed");
        let offset = clip.live_to_trimmed_offset(cut).expect("a cut after the lead-in maps onto the clip");
        assert_eq!(clip.samples[offset..], live[cut..], "the tail from the cut is the same audio, not a later one");
        assert_eq!(clip.live_to_trimmed_offset(clip.lead_trimmed() - 1), None, "a cut inside the trim has no place");
    }

    #[test]
    fn user_choice_overrides_the_connection_default() {
        let wired = InputDevice { name: "C922".into(), auto_default: true };
        let headset = InputDevice { name: "AirPods".into(), auto_default: false };
        let none = AutoOverrides::new();
        assert!(wired.auto(&none));
        assert!(!headset.auto(&none));
        let chosen = AutoOverrides::from([("AirPods".to_string(), true), ("C922".to_string(), false)]);
        assert!(headset.auto(&chosen));
        assert!(!wired.auto(&chosen));
    }

    #[test]
    fn a_sticky_pick_ends_once_unplugged_or_kept_out_of_automatic_picking() {
        let devices = [device("C922", true), device("AirPods", false)];
        let none = AutoOverrides::new();
        assert!(sticky_still_allowed("C922", &devices, &none));
        assert!(!sticky_still_allowed("AirPods", &devices, &none), "its opt-in was withdrawn");
        assert!(!sticky_still_allowed("Yeti", &devices, &none), "unplugged");
        let chosen = AutoOverrides::from([("AirPods".to_string(), true), ("C922".to_string(), false)]);
        assert!(!sticky_still_allowed("C922", &devices, &chosen), "the user turned it off");
        assert!(sticky_still_allowed("AirPods", &devices, &chosen));
    }

    #[test]
    fn only_a_finished_bluetooth_recording_waits_for_its_tail() {
        assert_eq!(tail_drain(true, true), Some(BLUETOOTH_TAIL));
        assert_eq!(tail_drain(true, false), None, "a cancel stops at once");
        assert_eq!(tail_drain(false, true), None, "a wired microphone stops at once");
        assert_eq!(tail_drain(false, false), None);
    }

    #[test]
    fn a_tail_drain_ends_when_the_tail_arrives_or_at_its_timeout() {
        let samples = Arc::new(Mutex::new(vec![0.1; 1_000]));
        let feeder = {
            let samples = samples.clone();
            std::thread::spawn(move || {
                for _ in 0..10 {
                    samples.lock().unwrap().extend(vec![0.1; 1_600]);
                    std::thread::sleep(Duration::from_millis(2));
                }
            })
        };
        let waited = drain_tail(&samples, Duration::from_millis(150), Duration::from_secs(5));
        feeder.join().unwrap();
        assert!(waited < Duration::from_secs(5), "returns once 150 ms of audio arrived");
        assert!(samples.lock().unwrap().len() >= 1_000 + 2_400);

        let stalled = Mutex::new(vec![0.1; 1_000]);
        let waited = drain_tail(&stalled, Duration::from_millis(150), Duration::from_millis(30));
        assert!(
            waited >= Duration::from_millis(30) && waited < Duration::from_secs(1),
            "a stalled stream waits out its timeout"
        );
    }

    fn zeros_then_sound(zero_ms: usize, sound_ms: usize) -> Vec<f32> {
        let mut samples = vec![0.0; zero_ms * 16];
        samples.extend((0..sound_ms * 16).map(|i| if i % 2 == 0 { 0.2 } else { -0.2 }));
        samples
    }

    #[test]
    fn leading_zeros_are_trimmed_to_a_short_lead_in() {
        let mut samples = zeros_then_sound(400, 500);
        let trim = trim_leading_digital_silence(&mut samples, SAMPLE_RATE, MAX_LEADING_TRIM_MS);
        assert_eq!(trim, LeadingTrim { first_nonzero_ms: Some(400), trimmed_ms: 380 });
        assert_eq!(samples.len(), (20 + 500) * 16);
        assert!(samples[..20 * 16].iter().all(|s| *s == 0.0), "the lead-in stays");
        assert_eq!(samples[20 * 16], 0.2, "the first sound stays");
    }

    #[test]
    fn a_short_lead_in_is_left_alone() {
        let mut samples = zeros_then_sound(10, 200);
        let trim = trim_leading_digital_silence(&mut samples, SAMPLE_RATE, MAX_LEADING_TRIM_MS);
        assert_eq!(trim, LeadingTrim { first_nonzero_ms: Some(10), trimmed_ms: 0 });
        assert_eq!(samples.len(), 210 * 16);
    }

    #[test]
    fn leading_trim_stops_at_its_cap() {
        let mut samples = zeros_then_sound(3_000, 200);
        let trim = trim_leading_digital_silence(&mut samples, SAMPLE_RATE, MAX_LEADING_TRIM_MS);
        assert_eq!(trim, LeadingTrim { first_nonzero_ms: Some(3_000), trimmed_ms: 1_500 });
        assert_eq!(samples.len(), (1_500 + 200) * 16);
    }

    #[test]
    fn a_buffer_of_zeros_only_is_kept_whole() {
        let mut samples = vec![0.0; 16_000];
        let trim = trim_leading_digital_silence(&mut samples, SAMPLE_RATE, MAX_LEADING_TRIM_MS);
        assert_eq!(trim, LeadingTrim { first_nonzero_ms: None, trimmed_ms: 0 });
        assert_eq!(samples.len(), 16_000);
        let mut empty = Vec::new();
        assert_eq!(trim_leading_digital_silence(&mut empty, SAMPLE_RATE, MAX_LEADING_TRIM_MS).trimmed_ms, 0);
    }

    #[test]
    fn a_trimmed_bluetooth_clip_maps_live_offsets_onto_its_samples() {
        let live = zeros_then_sound(400, 500);
        let clip = bluetooth_clip(live.clone());
        assert_eq!(clip.lead_trimmed(), 380 * 16);
        assert_eq!(clip.lead_trimmed() + clip.samples.len(), live.len());
        let cut = 600 * 16 + 1;
        let mapped = clip.live_to_trimmed_offset(cut).expect("the cut lies in the kept audio");
        assert_eq!(clip.samples[mapped..], live[cut..], "the tail is the same audio, not shifted");
        assert_eq!(clip.live_to_trimmed_offset(100 * 16), None, "a cut in the trimmed lead falls back");

        let all_zeros = bluetooth_clip(vec![0.0; 16_000]);
        assert_eq!(all_zeros.lead_trimmed(), 0);
        assert_eq!(all_zeros.live_to_trimmed_offset(8_000), Some(8_000));
    }
}
