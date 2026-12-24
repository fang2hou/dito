use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use cpal::Device;
use cpal::traits::{DeviceTrait, HostTrait};
use dito_core::audio::{AudioClip, SAMPLE_RATE};
use dito_core::controller::{Recorder, RecorderError, SampleTap};

use crate::delivery::{Blocks, Delivery, OPENING, Watch};
use crate::resample::Resampler;
use crate::stream::{Ended, OPEN_TIMEOUT, Pace, StreamThread, device_error, keep_current, open_stream};
use crate::transport;

/// Hard cap so a forgotten recording cannot eat memory (10 minutes).
const MAX_SAMPLES: usize = SAMPLE_RATE as usize * 60 * 10;

const PROBE_WINDOW: Duration = Duration::from_millis(700);
/// A candidate must beat the current device by this factor to take over mid-recording.
const SWITCH_THRESHOLD: f32 = 3.0;
/// Below this peak level a probe counts as silence, so noise floors never win.
const SILENCE_FLOOR: f32 = 0.004;

/// A recording without a microphone tries to open one until it ends: the user is still speaking and sees only a flat
/// waveform.
const MICROPHONE_PACE: Pace =
    Pace { check: Duration::from_millis(100), retry: Duration::from_millis(250), tries: None };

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

/// Gives the configured input device (empty for automatic) and the automatic picking overrides. It is read at every
/// open, so a saved choice takes effect from the next one.
pub(crate) type Microphone = Box<dyn Fn() -> (String, AutoOverrides) + Send + Sync>;

impl InputDevice {
    pub fn auto(&self, overrides: &AutoOverrides) -> bool {
        overrides.get(&self.name).copied().unwrap_or(self.auto_default)
    }
}

/// One enumeration pass. Reads device properties only; opens nothing.
fn connected_inputs() -> Vec<(Device, String)> {
    let Ok(devices) = cpal::default_host().input_devices() else { return Vec::new() };
    let is_alive = |device: &Device| device.id().map_or(true, |id| transport::is_alive(id.id()));
    devices.filter(is_alive).filter_map(|d| device_name(&d).map(|name| (d, name))).collect()
}

fn transport_of(device: &Device) -> Option<u32> {
    device.id().ok().and_then(|id| transport::transport_of(id.id()))
}

fn is_muted(device: &Device) -> bool {
    let channels = device.default_input_config().map_or(0, |config| config.channels());
    device.id().is_ok_and(|id| transport::is_muted(id.id(), channels))
}

fn input_device(device: &Device, name: &str) -> InputDevice {
    InputDevice { name: name.to_string(), auto_default: transport::allows_auto_probe(transport_of(device)) }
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

fn pick_switch<D>(current: f32, probes: &[(D, f32)]) -> Option<&D> {
    let audible = |l: f32| l > SILENCE_FLOOR;
    let best = probes.iter().filter(|(_, l)| audible(*l)).max_by(|a, b| a.1.total_cmp(&b.1))?;
    // A current device that hears nothing yields to any audible one.
    (!audible(current) || best.1 > current * SWITCH_THRESHOLD).then_some(&best.0)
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

/// The peak level `device` hears within `window`, or less when the recording ends first.
fn probe_one(device: &Device, window: Duration, recording: &Recording) -> f32 {
    if recording.is_over() {
        return 0.0;
    }
    let peak = Arc::new(Mutex::new(0f32));
    let heard = peak.clone();
    let on_mono = move |mono: &[f32], _| {
        let mut peak = heard.lock().expect("audio state lock");
        *peak = peak.max(rms(mono));
    };
    let stream = device
        .default_input_config()
        .map_err(device_error)
        .and_then(|config| open_stream(device, config, on_mono, Ended::default()));
    if let Ok(stream) = stream {
        recording.ended_within(window);
        drop(stream);
    }
    *peak.lock().expect("audio state lock")
}

/// What every device allowed for automatic picking hears, except `skip`.
fn probe_levels(
    skip: &str,
    window: Duration,
    overrides: &AutoOverrides,
    recording: &Arc<Recording>,
) -> Vec<((Device, String), f32)> {
    let handles: Vec<JoinHandle<_>> = connected_inputs()
        .into_iter()
        .filter(|(device, name)| name != skip && input_device(device, name).auto(overrides))
        .map(|(device, name)| {
            let recording = recording.clone();
            std::thread::Builder::new()
                .name("dito-probe".into())
                .spawn(move || {
                    let level = probe_one(&device, window, &recording);
                    ((device, name), level)
                })
                .expect("spawn probe thread")
        })
        .collect();
    handles.into_iter().filter_map(|h| h.join().ok()).collect()
}

fn rms(mono: &[f32]) -> f32 {
    if mono.is_empty() { 0.0 } else { (mono.iter().map(|s| s * s).sum::<f32>() / mono.len() as f32).sqrt() }
}

struct Running {
    stream: StreamThread,
    samples: Arc<Mutex<Vec<f32>>>,
    recording: Arc<Recording>,
    /// The stream runs on a Bluetooth device now; a lost microphone may have been replaced.
    bluetooth: Arc<AtomicBool>,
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

/// What a recording opens now.
struct Pick {
    device: Device,
    name: String,
    default_name: Option<String>,
    /// It is the device the user chose in Settings.
    chosen: bool,
    /// Automatic picking has not settled on a device yet.
    probe: bool,
}

/// A microphone that adds to the buffer of a recording.
struct OpenMicrophone {
    device: Device,
    ended: Ended,
    blocks: Arc<Blocks>,
    watch: RefCell<Watch>,
    zeros_mean_dead: bool,
    _stream: cpal::Stream,
}

impl OpenMicrophone {
    fn state(&self) -> MicrophoneState {
        if self.ended.lock().map_or(true, |ended| ended.is_some()) {
            return MicrophoneState::Ended;
        }
        let muted = || is_muted(&self.device);
        let delivery = self.watch.borrow_mut().look(Instant::now(), &self.blocks, self.zeros_mean_dead, muted);
        MicrophoneState::Open(delivery)
    }
}

enum MicrophoneState {
    /// Core Audio stopped it; it may be opened again at once, as after a change of its sample rate.
    Ended,
    Open(Delivery),
}

/// How a recording looks for another microphone.
struct Search {
    /// The microphone it records with, or had last.
    name: String,
    /// The ones found dead since a microphone last delivered sound. They are skipped while others are left.
    dead: Vec<String>,
    /// How long the next one may take to deliver sound.
    opening: Duration,
    /// None opened at the last try.
    waiting: bool,
    /// The user has not been told about `name` yet. That waits for its sound, so a row of dead ones shows nothing.
    unannounced: bool,
}

impl Search {
    fn new(name: String) -> Self {
        Self { name, dead: Vec::new(), opening: OPENING, waiting: false, unannounced: false }
    }
}

struct Inner {
    microphone: Microphone,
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
            self.set_notice(effective);
        }
    }

    fn set_notice(&self, name: &str) {
        *self.notice.lock().expect("audio state lock") = Some((name.to_string(), Instant::now()));
    }

    /// Blocks until the stream is live.
    fn spawn_stream(
        self: &Arc<Self>,
        device: &Device,
        name: &str,
        samples: Arc<Mutex<Vec<f32>>>,
        recording: Arc<Recording>,
    ) -> Result<Running, RecorderError> {
        let open = {
            let (device, samples, level) = (device.clone(), samples.clone(), self.level.clone());
            move || open_microphone(&device, samples, level, OPENING).map(Some)
        };
        self.spawn_recording(name, transport::is_bluetooth(transport_of(device)), samples, recording, open)
    }

    /// Keeps a recording going with the microphone `open` returns, or looks for one at once when it returns none.
    fn spawn_recording(
        self: &Arc<Self>,
        name: &str,
        on_bluetooth: bool,
        samples: Arc<Mutex<Vec<f32>>>,
        recording: Arc<Recording>,
        open: impl FnOnce() -> Result<Option<OpenMicrophone>, RecorderError> + Send + 'static,
    ) -> Result<Running, RecorderError> {
        self.level.store(0, Ordering::Relaxed);
        let bluetooth = Arc::new(AtomicBool::new(on_bluetooth));
        let keep = {
            let (inner, name, samples, bluetooth) =
                (self.clone(), name.to_string(), samples.clone(), bluetooth.clone());
            move |microphone, stop: &mpsc::Receiver<()>| {
                let replace = |dead: &[String], opening| {
                    let Pick { device, name, .. } = inner.pick(dead)?;
                    let microphone = open_microphone(&device, samples.clone(), inner.level.clone(), opening)?;
                    Ok((microphone, name, transport::is_bluetooth(transport_of(&device))))
                };
                inner.keep_recording(name, &bluetooth, stop, microphone, OpenMicrophone::state, replace);
            }
        };
        let stream = StreamThread::open("dito-audio", OPEN_TIMEOUT, open, keep)?;
        Ok(Running { stream, samples, recording, bluetooth, opened_on_bluetooth: on_bluetooth })
    }

    /// Goes on with what `replace` opens, its name and whether it is a Bluetooth device, whenever the microphone of a
    /// recording is lost or found dead, until `stop` disconnects. `replace` gets the names to skip and how long the new
    /// one may take to deliver sound. The level stays at 0 until one opens.
    fn keep_recording<S>(
        &self,
        name: String,
        bluetooth: &AtomicBool,
        stop: &mpsc::Receiver<()>,
        microphone: Option<S>,
        state: impl Fn(&S) -> MicrophoneState,
        replace: impl Fn(&[String], Duration) -> Result<(S, String, bool), RecorderError>,
    ) {
        let search = RefCell::new(Search::new(name));
        let is_live = |microphone: &S| {
            let mut search = search.borrow_mut();
            match state(microphone) {
                MicrophoneState::Ended => false,
                MicrophoneState::Open(Delivery::Pending) => true,
                MicrophoneState::Open(Delivery::Sounding) => {
                    if std::mem::take(&mut search.unannounced) {
                        self.set_notice(&search.name);
                    }
                    search.dead.clear();
                    search.opening = OPENING;
                    true
                }
                MicrophoneState::Open(Delivery::Dead(silence)) => {
                    tracing::warn!("{} is open but delivers nothing ({silence:?})", search.name);
                    let name = search.name.clone();
                    search.dead.push(name);
                    false
                }
            }
        };
        let open = || {
            self.level.store(0, Ordering::Relaxed);
            bluetooth.store(false, Ordering::Relaxed);
            let mut search = search.borrow_mut();
            let (microphone, opened, on_bluetooth) = replace(&search.dead, search.opening).inspect_err(|error| {
                if !std::mem::replace(&mut search.waiting, true) {
                    tracing::warn!("the recording lost {} and no microphone opens yet: {error}", search.name);
                }
                if !search.dead.is_empty() {
                    // Each one left has had its turn: they all get another, with more time for a slow link.
                    search.dead.clear();
                    search.opening = OPEN_TIMEOUT;
                }
            })?;
            bluetooth.store(on_bluetooth, Ordering::Relaxed);
            tracing::info!("the recording lost {} and goes on with {opened}", search.name);
            // A device that only changed its sample rate comes back at once under its own name.
            search.unannounced |= std::mem::take(&mut search.waiting) || opened != search.name;
            search.name = opened;
            Ok(microphone)
        };
        keep_current(stop, &MICROPHONE_PACE, microphone, is_live, open);
    }

    /// Enumerates the devices once: every pass costs many Core Audio property reads while the user is already
    /// speaking. The devices named in `skip` count as not connected, which also ends an automatic pick of one.
    fn pick(&self, skip: &[String]) -> Result<Pick, RecorderError> {
        let (configured, overrides) = (self.microphone)();
        let auto = configured.trim().is_empty();
        let mut inputs = connected_inputs();
        inputs.retain(|(_, name)| !skip.contains(name));
        let sticky = {
            let mut s = self.sticky.lock().expect("audio state lock");
            if let Some(n) = s.as_deref() {
                // Only the devices of that name are described: each description costs Core Audio property reads.
                let named: Vec<InputDevice> = inputs
                    .iter()
                    .filter(|(_, name)| name == n)
                    .map(|(device, name)| input_device(device, name))
                    .collect();
                if !sticky_still_allowed(n, &named, &overrides) {
                    *s = None;
                }
            }
            s.clone().filter(|_| auto)
        };
        let default_name = default_input_name();
        let probe = auto && sticky.is_none();
        let (device, name) = match sticky {
            Some(name) => (take_named(inputs, &name).ok_or(RecorderError::NoInputDevice)?, name),
            None => resolve_among(inputs, &configured, default_name.as_deref(), &overrides)?,
        };
        let chosen = name == configured;
        Ok(Pick { device, name, default_name, chosen, probe })
    }

    /// Returns the opened device and its recording only when automatic picking should run for it.
    fn begin(self: &Arc<Self>) -> Result<Option<(Device, String, Arc<Recording>)>, RecorderError> {
        let mut running = self.running.lock().expect("audio state lock");
        if running.is_some() {
            return Ok(None);
        }
        *self.salvage.lock().expect("audio state lock") = None;
        let Pick { device, name, default_name, chosen, probe } = self.pick(&[])?;
        let recording = Arc::new(Recording::default());
        *running = Some(self.spawn_stream(&device, &name, Arc::default(), recording.clone())?);
        if !chosen {
            self.set_notice_if_notable(&name, default_name.as_deref());
        }
        Ok(probe.then_some((device, name, recording)))
    }

    fn auto_probe(self: &Arc<Self>, current: Device, current_name: String, recording: Arc<Recording>) {
        let probes = {
            let (_, overrides) = (self.microphone)();
            let (skip, recording) = (current_name.clone(), recording.clone());
            std::thread::spawn(move || probe_levels(&skip, PROBE_WINDOW, &overrides, &recording))
        };
        let deadline = Instant::now() + PROBE_WINDOW;
        let mut current_peak = 0f32;
        while Instant::now() < deadline {
            current_peak = current_peak.max(f32::from_bits(self.level.load(Ordering::Relaxed)));
            if recording.ended_within(Duration::from_millis(40)) {
                return;
            }
        }
        let probes = probes.join().unwrap_or_default();
        let levels: Vec<(&str, f32)> = probes.iter().map(|((_, name), level)| (name.as_str(), *level)).collect();
        tracing::debug!("auto mic: current peak {current_peak:.4}, probes {levels:?}");
        let Some((winner, name)) = pick_switch(current_peak, &probes) else { return };
        if is_muted(&current) {
            tracing::info!("auto mic: {current_name} is muted, {name} is not used instead");
            return;
        }

        let mut running = self.running.lock().expect("audio state lock");
        // Strict switch: stop the old stream, then start the winner appending into the same
        // buffer, so the two sources never interleave.
        let Some(old) = take_recording(&mut running, &recording) else { return };
        tracing::info!("auto mic: switching from {current_name} to {name}");
        let Running { stream, samples, opened_on_bluetooth, .. } = old;
        stream.close();
        match self.spawn_stream(winner, name, samples.clone(), recording.clone()) {
            Ok(r) => {
                tracing::info!("auto mic: live on {name}");
                *self.sticky.lock().expect("audio state lock") = Some(name.clone());
                self.set_notice_if_notable(name, default_input_name().as_deref());
                *running = Some(Running { opened_on_bluetooth, ..r });
            }
            // The winner refused to open: the recording has no microphone now and looks for one.
            Err(_) => match self.spawn_recording(&current_name, false, samples.clone(), recording, || Ok(None)) {
                Ok(r) => *running = Some(Running { opened_on_bluetooth, ..r }),
                Err(_) => *self.salvage.lock().expect("audio state lock") = Some(samples),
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
                if let Some(tail) = tail_drain(r.bluetooth.load(Ordering::Relaxed), finishing) {
                    let waited = drain_tail(&r.samples, tail, BLUETOOTH_TAIL_TIMEOUT);
                    tracing::debug!(waited_ms = waited.as_millis() as u64, "bluetooth tail drained");
                }
                r.stream.close();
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

impl Capture {
    /// `microphone` gives the configured input device (empty for automatic) and the automatic picking overrides; it
    /// is read every time a recording opens one.
    pub fn new(microphone: impl Fn() -> (String, AutoOverrides) + Send + Sync + 'static) -> Self {
        Self(Arc::new(Inner {
            microphone: Box::new(microphone),
            running: Mutex::new(None),
            level: Arc::new(AtomicU32::new(0)),
            sticky: Mutex::new(None),
            salvage: Mutex::new(None),
            notice: Mutex::new(None),
        }))
    }

    pub fn device_notice(&self) -> Option<(String, Instant)> {
        self.0.notice.lock().expect("audio state lock").clone()
    }
}

impl Recorder for Capture {
    fn start(&self) -> Result<(), RecorderError> {
        if let Some((device, name, recording)) = self.0.begin()? {
            let inner = self.0.clone();
            std::thread::Builder::new()
                .name("dito-auto-probe".into())
                .spawn(move || inner.auto_probe(device, name, recording))?;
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

/// Appends what `device` hears to `samples` and keeps `level` up to date. `opening`: how long the first sound may take.
fn open_microphone(
    device: &Device,
    samples: Arc<Mutex<Vec<f32>>>,
    level: Arc<AtomicU32>,
    opening: Duration,
) -> Result<OpenMicrophone, RecorderError> {
    let config = device.default_input_config().map_err(device_error)?;
    let mut resampler = Resampler::new(config.sample_rate(), SAMPLE_RATE);
    let mut out = Vec::new();
    let blocks = Arc::new(Blocks::default());
    let counted = blocks.clone();
    let on_mono = move |mono: &[f32], sounding| {
        counted.count(sounding);
        out.clear();
        resampler.push(mono, &mut out);
        let rms = rms(mono);
        let prev = f32::from_bits(level.load(Ordering::Relaxed));
        // Fast attack, slow release reads well as a waveform height.
        let next = if rms > prev { rms } else { prev * 0.85 + rms * 0.15 };
        level.store(next.to_bits(), Ordering::Relaxed);
        let mut s = samples.lock().expect("audio state lock");
        if s.len() < MAX_SAMPLES {
            s.extend_from_slice(&out);
        }
    };
    let ended = Ended::default();
    let stream = open_stream(device, config, on_mono, ended.clone())?;
    let (transport, maker) = (transport_of(device), device.id().ok().and_then(|id| transport::maker_of(id.id())));
    let zeros_mean_dead = transport::zeros_mean_dead(transport, maker.as_deref());
    tracing::debug!(?maker, zeros_mean_dead, "microphone opened");
    let watch = RefCell::new(Watch::new(Instant::now(), opening));
    Ok(OpenMicrophone { device: device.clone(), ended, blocks, watch, zeros_mean_dead, _stream: stream })
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use super::*;

    fn idle_stream() -> StreamThread {
        StreamThread::open("test", OPEN_TIMEOUT, || Ok(()), crate::stream::hold).unwrap()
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
        let probes = [("C922", 0.3), ("MacBook Pro Microphone", 0.02)];
        assert_eq!(pick_switch(0.05, &probes), Some(&"C922"));
    }

    #[test]
    fn a_merely_louder_device_does_not() {
        let probes = [("C922", 0.12)];
        assert_eq!(pick_switch(0.05, &probes), None, "0.12 < 3×0.05");
    }

    #[test]
    fn a_silent_current_yields_to_any_audible_device() {
        let probes = [("C922", 0.01)];
        assert_eq!(pick_switch(0.0, &probes), Some(&"C922"));
    }

    #[test]
    fn all_silent_stays_put() {
        let probes = [("C922", 0.001)];
        assert_eq!(pick_switch(0.0, &probes), None);
    }

    #[test]
    fn a_probe_of_an_ended_recording_leaves_the_next_one_alone() {
        let stream_of = |recording: &Arc<Recording>| Running {
            stream: idle_stream(),
            samples: Arc::default(),
            recording: recording.clone(),
            bluetooth: Arc::default(),
            opened_on_bluetooth: false,
        };
        let capture = Capture::new(Default::default);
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

    /// Loses the AirPods in the middle of a recording, on Bluetooth and with a frozen level, and opens `replacement`
    /// after `failures` failed tries. The recording ends with the first look at it, or already while it opens.
    /// Returns the level, whether the tail would wait for Bluetooth, and the name in the notice.
    fn lose_airpods(replacement: &str, failures: u32, ends_while_opening: bool) -> (f32, bool, Option<String>) {
        const LOST: u32 = 0;
        const LIVE: u32 = 1;
        let capture = Capture::new(Default::default);
        capture.0.level.store(0.4f32.to_bits(), Ordering::Relaxed);
        let bluetooth = AtomicBool::new(true);
        let (stop, stopped) = mpsc::channel::<()>();
        let (stop, failed) = (RefCell::new(Some(stop)), Cell::new(0));
        let state = |microphone: &u32| {
            if *microphone == LOST {
                return MicrophoneState::Ended;
            }
            stop.take();
            MicrophoneState::Open(Delivery::Sounding)
        };
        let replace = |_: &[String], _| {
            if failed.get() < failures {
                failed.set(failed.get() + 1);
                return Err(RecorderError::NoInputDevice);
            }
            if ends_while_opening {
                stop.take();
            }
            Ok((LIVE, replacement.to_string(), false))
        };
        capture.0.keep_recording("AirPods".into(), &bluetooth, &stopped, Some(LOST), state, replace);
        let notice = capture.device_notice().map(|(name, _)| name);
        (capture.level(), bluetooth.load(Ordering::Relaxed), notice)
    }

    #[test]
    fn a_lost_microphone_is_replaced_and_the_new_one_is_named() {
        let built_in = "MacBook Pro Microphone";
        assert_eq!(lose_airpods(built_in, 0, false), (0.0, false, Some(built_in.to_string())));
        assert_eq!(lose_airpods("AirPods", 0, false), (0.0, false, None), "it only changed its sample rate");
        assert_eq!(lose_airpods(built_in, 0, true), (0.0, false, None), "it opened after the recording had ended");
    }

    #[test]
    fn a_microphone_that_comes_back_after_many_tries_is_recorded_again() {
        assert_eq!(lose_airpods("AirPods", 6, false), (0.0, false, Some("AirPods".to_string())));
    }

    const BUILT_IN: &str = "MacBook Pro Microphone";

    /// Records with the chosen AirPods, or with no microphone at first, next to a built-in one that is allowed and an
    /// iPhone that is not. `sounds` says whether a microphone delivers sound the nth time it is open; one that does not
    /// is dead, and the recording ends with the first that does. Returns what was opened after the start, with the
    /// time each got to deliver sound, and the name in the notice.
    fn record_with_dead(
        start: Option<&str>,
        listed: &[&str],
        sounds: impl Fn(&str, usize) -> bool,
    ) -> (Vec<(String, Duration)>, Option<String>) {
        let capture = Capture::new(Default::default);
        let (stop, stopped) = mpsc::channel::<()>();
        let (stop, opened) = (RefCell::new(Some(stop)), RefCell::new(Vec::new()));
        let times_open = RefCell::new(BTreeMap::<String, usize>::new());
        let open = |name: &str| {
            let mut times = times_open.borrow_mut();
            let nth = times.entry(name.to_string()).or_default();
            *nth += 1;
            sounds(name, *nth)
        };
        let state = |sounding: &bool| {
            assert_eq!(capture.device_notice(), None, "a dead microphone is not announced");
            MicrophoneState::Open(if *sounding {
                stop.take();
                Delivery::Sounding
            } else {
                Delivery::Dead(crate::delivery::Silence::ExactZeros)
            })
        };
        let replace = |dead: &[String], opening| {
            let left: Vec<InputDevice> = listed
                .iter()
                .filter(|name| !dead.iter().any(|dead| dead == *name))
                .map(|name| device(name, *name == BUILT_IN))
                .collect();
            let name =
                pick_input("AirPods", None, &left, &AutoOverrides::new()).ok_or(RecorderError::NoAutoInputDevice)?;
            assert!(opened.borrow().len() < 8, "it goes round in circles");
            opened.borrow_mut().push((name.clone(), opening));
            Ok((open(&name), name, false))
        };
        let microphone = start.map(open);
        capture.0.keep_recording("AirPods".into(), &AtomicBool::new(true), &stopped, microphone, state, replace);
        let notice = capture.device_notice().map(|(name, _)| name);
        (opened.into_inner(), notice)
    }

    fn opened(names: &[(&str, Duration)]) -> Vec<(String, Duration)> {
        names.iter().map(|(name, opening)| (name.to_string(), *opening)).collect()
    }

    #[test]
    fn a_dead_microphone_that_is_still_listed_gives_way_to_another_allowed_one() {
        let (after, notice) =
            record_with_dead(Some("AirPods"), &["AirPods", "iPhone", BUILT_IN], |name, _| name == BUILT_IN);
        assert_eq!(after, opened(&[(BUILT_IN, OPENING)]), "neither the dead one again nor the iPhone");
        assert_eq!(notice.as_deref(), Some(BUILT_IN));
    }

    #[test]
    fn two_dead_microphones_take_turns_unannounced_until_one_comes_back() {
        let (after, notice) =
            record_with_dead(Some("AirPods"), &["AirPods", BUILT_IN], |name, nth| name == "AirPods" && nth == 3);
        let expected =
            [(BUILT_IN, OPENING), ("AirPods", OPEN_TIMEOUT), (BUILT_IN, OPEN_TIMEOUT), ("AirPods", OPEN_TIMEOUT)];
        assert_eq!(after, opened(&expected), "after a round without sound each one gets more time");
        assert_eq!(notice.as_deref(), Some("AirPods"));
    }

    #[test]
    fn the_only_microphone_is_tried_again_and_a_disallowed_one_never() {
        let (after, notice) = record_with_dead(Some("AirPods"), &["AirPods", "iPhone"], |_, nth| nth == 2);
        assert_eq!(after, opened(&[("AirPods", OPEN_TIMEOUT)]));
        assert_eq!(notice.as_deref(), Some("AirPods"));
    }

    #[test]
    fn a_recording_left_without_a_microphone_looks_for_one() {
        let (after, _) = record_with_dead(None, &["AirPods", BUILT_IN], |_, _| true);
        assert_eq!(after, opened(&[("AirPods", OPENING)]));
    }

    #[test]
    fn ending_a_recording_while_no_microphone_opens_returns_the_words_so_far() {
        let capture = Capture::new(Default::default);
        let (tried, is_trying) = mpsc::channel();
        let inner = capture.0.clone();
        let keep = move |microphone, stop: &mpsc::Receiver<()>| {
            let replace = |_: &[String], _| {
                let _ = tried.send(());
                Err(RecorderError::NoInputDevice)
            };
            let ended = |_: &()| MicrophoneState::Ended;
            inner.keep_recording("C922".into(), &AtomicBool::new(false), stop, Some(microphone), ended, replace);
        };
        *capture.0.running.lock().expect("audio state lock") = Some(Running {
            stream: StreamThread::open("test", OPEN_TIMEOUT, || Ok(()), keep).unwrap(),
            samples: Arc::new(Mutex::new(vec![0.1; 4])),
            recording: Arc::default(),
            bluetooth: Arc::default(),
            opened_on_bluetooth: false,
        });
        is_trying.recv().unwrap();
        let asked = Instant::now();
        assert_eq!(capture.stop().samples, [0.1; 4]);
        assert!(asked.elapsed() < OPEN_TIMEOUT / 2, "it does not wait for a microphone");
        assert_eq!(capture.device_notice(), None);
    }

    #[test]
    fn the_tap_reads_the_running_recording_and_nothing_once_it_stops() {
        let capture = Capture::new(Default::default);
        assert!(capture.tap().is_none(), "nothing is recording");
        let samples = Arc::new(Mutex::new(vec![0.1; 4]));
        *capture.0.running.lock().expect("audio state lock") = Some(Running {
            stream: idle_stream(),
            samples: samples.clone(),
            recording: Arc::default(),
            bluetooth: Arc::default(),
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
        let capture = Capture::new(Default::default);
        let live: Vec<f32> = [vec![0.0; 8_000], (1..=16_000).map(|i| i as f32 / 16_000.0).collect()].concat();
        let samples = Arc::new(Mutex::new(live.clone()));
        *capture.0.running.lock().expect("audio state lock") = Some(Running {
            stream: idle_stream(),
            samples,
            recording: Arc::default(),
            bluetooth: Arc::default(),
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
