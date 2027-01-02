//! What one output device plays, as an input device of its own: a process tap inside a private aggregate device.
//!
//! cpal 0.18 makes such a tap itself, but only for an output without an input, and opens the microphone of any other.
//! This module can go once cpal has a loopback stream of its own.

use std::ffi::CStr;
use std::ptr::NonNull;
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait};
use dito_core::controller::RecorderError;
use objc2::AnyThread;
use objc2_core_audio::{
    AudioHardwareCreateAggregateDevice, AudioHardwareCreateProcessTap, AudioHardwareDestroyAggregateDevice,
    AudioHardwareDestroyProcessTap, AudioObjectID, CATapDescription, CATapMuteBehavior,
    kAudioAggregateDeviceIsPrivateKey, kAudioAggregateDeviceNameKey, kAudioAggregateDeviceTapAutoStartKey,
    kAudioAggregateDeviceTapListKey, kAudioAggregateDeviceUIDKey, kAudioHardwareNoError,
    kAudioSubTapDriftCompensationKey, kAudioSubTapUIDKey,
};
use objc2_core_foundation::{CFArray, CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_foundation::{NSArray, NSString};

use crate::stream::device_error;
use crate::transport;

const NAME: &str = "Dito system audio";
const UID_PREFIX: &str = "dito-output-tap-";

fn device_uid(tap_uid: &str) -> String {
    format!("{UID_PREFIX}{tap_uid}")
}

/// Whether the device is one of the private devices made here. To this process they look like any other input, but the
/// sound of the Mac must never be taken for a microphone.
pub(crate) fn is_own_device(uid: &str) -> bool {
    uid.starts_with(UID_PREFIX)
}

/// The fields are dropped in this order: the aggregate device goes before the tap it reads.
pub(crate) struct OutputSource {
    device: cpal::Device,
    _aggregate: Aggregate,
    _tap: Tap,
}

impl OutputSource {
    /// `output_uid` names the device whose sound is taken. Creating this starts no audio.
    ///
    /// A microphone among the streams would be recorded as the other side of a call, so a device with anything but
    /// the one stream of the tap is refused.
    pub(crate) fn new(output_uid: &str) -> Result<Self, RecorderError> {
        let tap = Tap::new(output_uid)?;
        let uid = device_uid(&tap.uid);
        let aggregate = Aggregate::new(&composition(&uid, &tap.uid))?;
        // cpal would tap a device without an input, which this one is until Core Audio has set it up.
        let ready = || {
            let (device, layout) = (listed(&uid)?, Layout::of(aggregate.id));
            (layout.is_only(&tap.uid) && device.supports_input()).then_some((device, layout))
        };
        let (device, layout) = soon(ready).ok_or_else(|| {
            device_error(format!("the system audio tap is not the only input: {:?}", Layout::of(aggregate.id)))
        })?;
        if layout.sub_devices.is_none() {
            tracing::debug!("Core Audio does not list the sub-devices of the system audio tap");
        }
        Ok(Self { device, _aggregate: aggregate, _tap: tap })
    }

    /// The input device that delivers the sound.
    pub(crate) fn device(&self) -> &cpal::Device {
        &self.device
    }
}

fn listed(uid: &str) -> Option<cpal::Device> {
    cpal::default_host().devices().ok()?.find(|device| device.id().is_ok_and(|id| id.id() == uid))
}

/// Core Audio updates its list of devices a moment after one is created or removed, so a tap that is opened right
/// after another one closed is not in it at once.
fn soon<T>(ready: impl Fn() -> Option<T>) -> Option<T> {
    const LONGEST: Duration = Duration::from_secs(1);
    const EVERY: Duration = Duration::from_millis(2);
    let started = Instant::now();
    loop {
        match ready() {
            None if started.elapsed() < LONGEST => std::thread::sleep(EVERY),
            result => return result,
        }
    }
}

/// What an aggregate device consists of; `None` when Core Audio does not say.
#[derive(Debug, PartialEq, Eq)]
struct Layout {
    input_streams: Option<usize>,
    sub_devices: Option<Vec<String>>,
    taps: Option<Vec<String>>,
}

impl Layout {
    fn of(aggregate: AudioObjectID) -> Self {
        Self {
            input_streams: transport::input_streams(aggregate),
            sub_devices: transport::sub_device_uids(aggregate),
            taps: transport::tap_uids(aggregate),
        }
    }

    /// An unknown list of sub-devices is accepted: the device is made without any, and the one stream is the tap's.
    fn is_only(&self, tap_uid: &str) -> bool {
        self.input_streams == Some(1)
            && self.sub_devices.as_ref().is_none_or(Vec::is_empty)
            && self.taps.as_ref().is_some_and(|taps| taps == &[tap_uid])
    }
}

struct Tap {
    id: AudioObjectID,
    uid: String,
}

impl Tap {
    /// Takes what every process, Dito included, sends to the first stream of the output, in the format of that stream.
    /// The sound still reaches the output.
    fn new(output_uid: &str) -> Result<Self, RecorderError> {
        // SAFETY: the array is empty, so it holds nothing but the process numbers the initializer expects, and both
        // arguments live through the call.
        let description = unsafe {
            CATapDescription::initExcludingProcesses_andDeviceUID_withStream(
                CATapDescription::alloc(),
                &NSArray::new(),
                &NSString::from_str(output_uid),
                0,
            )
        };
        // SAFETY: plain property accessors of an object that only this thread holds; the setters copy their values.
        let uid = unsafe {
            description.setName(&NSString::from_str(NAME));
            description.setMuteBehavior(CATapMuteBehavior::Unmuted);
            description.setPrivate(true);
            description.UUID().UUIDString().to_string()
        };
        let mut id: AudioObjectID = 0;
        // SAFETY: the description is complete, and `id` outlives the call, which writes one object id to it.
        let status = unsafe { AudioHardwareCreateProcessTap(Some(&description), &mut id) };
        created("tap", status)?;
        Ok(Self { id, uid })
    }
}

impl Drop for Tap {
    fn drop(&mut self) {
        // SAFETY: the call takes a plain id, which this value got from Core Audio and gives back only once.
        removed("tap", unsafe { AudioHardwareDestroyProcessTap(self.id) });
    }
}

struct Aggregate {
    id: AudioObjectID,
}

impl Aggregate {
    fn new(composition: &CFDictionary<CFString, CFType>) -> Result<Self, RecorderError> {
        let mut id: AudioObjectID = 0;
        // SAFETY: the dictionary holds the documented type for each of its keys, and `id` outlives the call, which
        // writes one object id to it.
        let status = unsafe { AudioHardwareCreateAggregateDevice(composition.as_opaque(), NonNull::from(&mut id)) };
        created("device", status)?;
        Ok(Self { id })
    }
}

impl Drop for Aggregate {
    fn drop(&mut self) {
        // SAFETY: the call takes a plain id, which this value got from Core Audio and gives back only once.
        removed("device", unsafe { AudioHardwareDestroyAggregateDevice(self.id) });
    }
}

fn created(what: &str, status: i32) -> Result<(), RecorderError> {
    if status == kAudioHardwareNoError {
        return Ok(());
    }
    Err(device_error(format!("the system audio {what} could not be created (Core Audio error {status})")))
}

fn removed(what: &str, status: i32) {
    if status != kAudioHardwareNoError {
        tracing::warn!("the system audio {what} could not be removed (Core Audio error {status})");
    }
}

/// The aggregate device holds the tap and no sub-device: the output as a sub-device would bring its microphone along.
fn composition(uid: &str, tap_uid: &str) -> CFRetained<CFDictionary<CFString, CFType>> {
    let yes = CFNumber::new_i32(1);
    let tap =
        dictionary(&[(kAudioSubTapUIDKey, &CFString::from_str(tap_uid)), (kAudioSubTapDriftCompensationKey, &yes)]);
    dictionary(&[
        (kAudioAggregateDeviceUIDKey, &CFString::from_str(uid)),
        (kAudioAggregateDeviceNameKey, &CFString::from_str(NAME)),
        (kAudioAggregateDeviceIsPrivateKey, &yes),
        (kAudioAggregateDeviceTapAutoStartKey, &yes),
        (kAudioAggregateDeviceTapListKey, &CFArray::from_retained_objects(&[tap])),
    ])
}

fn dictionary(entries: &[(&CStr, &CFType)]) -> CFRetained<CFDictionary<CFString, CFType>> {
    let keys: Vec<_> = entries.iter().map(|(key, _)| CFString::from_str(&key.to_string_lossy())).collect();
    let keys: Vec<&CFString> = keys.iter().map(|key| &**key).collect();
    let values: Vec<&CFType> = entries.iter().map(|(_, value)| *value).collect();
    CFDictionary::from_slices(&keys, &values)
}

#[cfg(test)]
pub(crate) mod tests {
    use objc2_core_audio::{
        kAudioAggregateDeviceSubDeviceListKey, kAudioHardwarePropertyTapList, kAudioObjectPropertyScopeGlobal,
        kAudioObjectSystemObject, kAudioSubDeviceUIDKey,
    };

    use super::*;
    use crate::capture::{AutoOverrides, list_input_devices, resolve_input};

    /// One private device with both directions, like a USB headset: the sound output of this Mac with a tap as its
    /// "microphone". It is never started and never becomes the output.
    pub(crate) struct Headset {
        uid: String,
        aggregate: Aggregate,
        microphone: Tap,
    }

    impl Headset {
        pub(crate) fn new() -> Self {
            let output = cpal::default_host().default_output_device().expect("a sound output");
            let output = CFString::from_str(output.id().unwrap().id());
            let microphone = Tap::new(&output.to_string()).unwrap();
            let uid = format!("dito-test-headset-{}", microphone.uid);
            let composition = dictionary(&[
                (kAudioAggregateDeviceUIDKey, &CFString::from_str(&uid)),
                (kAudioAggregateDeviceNameKey, &CFString::from_str("Dito test headset")),
                (kAudioAggregateDeviceIsPrivateKey, &CFNumber::new_i32(1)),
                (
                    kAudioAggregateDeviceSubDeviceListKey,
                    &CFArray::from_retained_objects(&[dictionary(&[(kAudioSubDeviceUIDKey, &output)])]),
                ),
                (
                    kAudioAggregateDeviceTapListKey,
                    &CFArray::from_retained_objects(&[dictionary(&[(
                        kAudioSubTapUIDKey,
                        &CFString::from_str(&microphone.uid),
                    )])]),
                ),
            ]);
            Self { aggregate: Aggregate::new(&composition).unwrap(), uid, microphone }
        }

        pub(crate) fn device(&self) -> cpal::Device {
            soon(|| listed(&self.uid)).expect("the headset is listed")
        }
    }

    fn tap_exists(uid: &str) -> bool {
        // SAFETY: the property is an array of object ids; the rest of `ids` stays 0 when there are fewer.
        let ids: [AudioObjectID; 32] = unsafe {
            let taps = transport::address(kAudioHardwarePropertyTapList, kAudioObjectPropertyScopeGlobal, 0);
            transport::read(kAudioObjectSystemObject as AudioObjectID, &taps).unwrap()
        };
        ids.into_iter().filter(|id| *id != 0).any(|id| transport::tap_uid(id).as_deref() == Some(uid))
    }

    /// The aggregate device of an [`OutputSource`] and its tap are both there, or both gone.
    pub(crate) fn assert_exist(aggregate_uid: &str, expected: bool) {
        let tap_uid = aggregate_uid.strip_prefix(UID_PREFIX).unwrap();
        let exist = || (listed(aggregate_uid).is_some(), tap_exists(tap_uid));
        assert!(soon(|| (exist() == (expected, expected)).then_some(())).is_some(), "{:?}", exist());
    }

    #[test]
    fn a_device_with_anything_but_the_tap_is_refused() {
        type Uids<'a> = Option<&'a [&'a str]>;
        let is_only = |input_streams, sub_devices: Uids, taps: Uids| {
            let owned = |uids: Uids| uids.map(|uids| uids.iter().map(|uid| (*uid).to_owned()).collect());
            Layout { input_streams, sub_devices: owned(sub_devices), taps: owned(taps) }.is_only("tap")
        };
        const NONE: Uids = Some(&[]);
        const TAP: Uids = Some(&["tap"]);
        assert!(is_only(Some(1), NONE, TAP));
        assert!(!is_only(Some(1), Some(&["headset"]), TAP), "the stream may be the microphone");
        for sub_devices in [NONE, None] {
            assert!(!is_only(Some(2), sub_devices, TAP), "a second input stream");
            assert!(!is_only(Some(0), sub_devices, TAP));
            assert!(!is_only(None, sub_devices, TAP));
            for taps in [Some(&["other"][..]), Some(&["tap", "other"]), NONE, None] {
                assert!(!is_only(Some(1), sub_devices, taps), "{taps:?}");
            }
        }
        assert!(is_only(Some(1), None, TAP), "macOS may not list the sub-devices of a device without any");
    }

    #[test]
    fn only_the_devices_made_here_are_kept_from_the_microphones() {
        assert!(is_own_device(&device_uid("AB76B00E-9646-407B-8106-BC9EC41A4DE3")));
        for uid in
            ["BuiltInMicrophoneDevice", "AppleUSBAudioEngine:Maker:Dito system audio:1:2", "", "BlackHole2ch_UID"]
        {
            assert!(!is_own_device(uid), "{uid}");
        }
    }

    #[test]
    #[ignore = "creates private devices in Core Audio; needs a Mac with a sound output"]
    fn an_open_tap_is_neither_offered_nor_taken_as_a_microphone() {
        let output = cpal::default_host().default_output_device().unwrap().id().unwrap();
        let source = OutputSource::new(output.id()).unwrap();
        let tap = source.device();
        assert_eq!(tap.description().unwrap().name(), NAME);
        assert!(cpal::default_host().input_devices().unwrap().any(|device| device == *tap), "cpal lists it");

        assert!(list_input_devices().iter().all(|device| device.name != NAME));
        let picking = AutoOverrides::from([(NAME.to_owned(), true)]);
        for configured in [NAME, ""] {
            assert!(resolve_input(configured, &picking).map_or(true, |device| device != *tap), "{configured:?}");
        }
    }

    #[test]
    #[ignore = "creates private devices in Core Audio; needs a Mac with a sound output"]
    fn a_headset_with_a_microphone_gives_only_its_tap_and_leaves_nothing_behind() {
        let headset = Headset::new();
        let output = headset.device();
        assert!(output.supports_input() && output.supports_output());
        assert!(!Layout::of(headset.aggregate.id).is_only(&headset.microphone.uid));

        let source = OutputSource::new(&headset.uid).unwrap();
        let only_the_tap =
            Layout { input_streams: Some(1), sub_devices: Some(vec![]), taps: Some(vec![source._tap.uid.clone()]) };
        assert_eq!(Layout::of(source._aggregate.id), only_the_tap);
        assert!(!source.device().supports_output());
        let (sound, played) = (source.device().default_input_config(), output.default_output_config());
        let (sound, played) = (sound.unwrap(), played.unwrap());
        assert_eq!((sound.channels(), sound.sample_rate()), (played.channels(), played.sample_rate()));

        let uid = source.device().id().unwrap().id().to_owned();
        assert_exist(&uid, true);
        drop(source);
        assert_exist(&uid, false);
    }
}
