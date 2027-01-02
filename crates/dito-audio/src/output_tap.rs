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
        let uid = format!("{UID_PREFIX}{}", tap.uid);
        let aggregate = Aggregate::new(&composition(&uid, &tap.uid))?;
        // cpal would tap a device without an input, which this one is until Core Audio has set it up.
        let only_the_tap =
            |device: &cpal::Device| Layout::of(aggregate.id).is_only(&tap.uid) && device.supports_input();
        let device = soon(|| listed(&uid).filter(only_the_tap)).ok_or_else(|| {
            device_error(format!("the system audio tap is not the only input: {:?}", Layout::of(aggregate.id)))
        })?;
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

    fn is_only(&self, tap_uid: &str) -> bool {
        self.input_streams == Some(1)
            && self.sub_devices.as_ref().is_some_and(Vec::is_empty)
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
        let layout = |input_streams, sub_devices: &[&str], taps: &[&str]| {
            let uids = |uids: &[&str]| Some(uids.iter().map(|uid| (*uid).to_owned()).collect());
            Layout { input_streams, sub_devices: uids(sub_devices), taps: uids(taps) }.is_only("tap")
        };
        assert!(layout(Some(1), &[], &["tap"]));
        assert!(!layout(Some(2), &[], &["tap"]), "a second input stream");
        assert!(!layout(Some(0), &[], &["tap"]));
        assert!(!layout(Some(1), &["headset"], &["tap"]), "the stream may be the microphone");
        assert!(!layout(Some(1), &[], &["other"]));
        assert!(!layout(Some(1), &[], &[]));
        assert!(!Layout { input_streams: None, sub_devices: None, taps: None }.is_only("tap"));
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
