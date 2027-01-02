//! How an input device is connected. Opening some devices has side effects outside this app (a nearby iPhone is
//! woken as a Continuity microphone, a Bluetooth headset drops to its call profile), so automatic picking only opens
//! wired devices.

use std::ffi::c_void;
use std::mem::size_of;
use std::ptr::NonNull;

use objc2_core_audio::{
    AudioDeviceID, AudioObjectGetPropertyData, AudioObjectGetPropertyDataSize, AudioObjectID,
    AudioObjectPropertyAddress, kAudioAggregateDevicePropertyFullSubDeviceList, kAudioAggregateDevicePropertyTapList,
    kAudioDevicePropertyDeviceIsAlive, kAudioDevicePropertyMute, kAudioDevicePropertyNominalSampleRate,
    kAudioDevicePropertyStreams, kAudioDevicePropertyTransportType, kAudioDevicePropertyVolumeScalar,
    kAudioDeviceTransportTypeBluetooth, kAudioDeviceTransportTypeBluetoothLE, kAudioDeviceTransportTypeBuiltIn,
    kAudioDeviceTransportTypeFireWire, kAudioDeviceTransportTypePCI, kAudioDeviceTransportTypeThunderbolt,
    kAudioDeviceTransportTypeUSB, kAudioHardwareNoError, kAudioHardwarePropertyTranslateUIDToDevice,
    kAudioObjectPropertyElementMain, kAudioObjectPropertyManufacturer, kAudioObjectPropertyScopeGlobal,
    kAudioObjectPropertyScopeInput, kAudioObjectSystemObject,
};
use objc2_core_foundation::{CFArray, CFRetained, CFString};

/// Unknown (`None`) is refused: a device whose connection cannot be determined is not worth a side effect.
pub(crate) fn allows_auto_probe(transport: Option<u32>) -> bool {
    const WIRED: [u32; 5] = [
        kAudioDeviceTransportTypeBuiltIn,
        kAudioDeviceTransportTypeUSB,
        kAudioDeviceTransportTypeThunderbolt,
        kAudioDeviceTransportTypeFireWire,
        kAudioDeviceTransportTypePCI,
    ];
    transport.is_some_and(|t| WIRED.contains(&t))
}

pub(crate) fn is_bluetooth(transport: Option<u32>) -> bool {
    transport.is_some_and(|t| [kAudioDeviceTransportTypeBluetooth, kAudioDeviceTransportTypeBluetoothLE].contains(&t))
}

/// Whether exact zeros from the microphone mean that it is dead. The Mac's own microphone has no mute switch, and an
/// analog one of a headset on the audio jack leaves the noise of the converter. The press on AirPods that mutes a call
/// leaves the muting to the app, and only if it asked for it. A USB microphone or another headset may have a mute
/// switch nobody is told about, and a virtual device is silent whenever nothing plays into it.
pub(crate) fn zeros_mean_dead(transport: Option<u32>, maker: Option<&str>) -> bool {
    transport == Some(kAudioDeviceTransportTypeBuiltIn)
        || is_bluetooth(transport) && maker.is_some_and(|maker| maker.starts_with("Apple"))
}

/// Whether the user muted the input, as far as Core Audio knows: by the mute control or an input volume of 0, on the
/// whole device or on every channel. `control` gives both for one element.
fn is_muted_by(channels: u16, control: impl Fn(u32) -> (Option<u32>, Option<f32>)) -> bool {
    let muted = |element| {
        let (mute, volume) = control(element);
        mute == Some(1) || volume == Some(0.0)
    };
    muted(kAudioObjectPropertyElementMain) || (channels > 0 && (1..=u32::from(channels)).all(muted))
}

pub(crate) fn is_muted(uid: &str, channels: u16) -> bool {
    let Some(device) = device_for_uid(uid) else { return false };
    let input = |selector, element| address(selector, kAudioObjectPropertyScopeInput, element);
    is_muted_by(channels, |element| {
        // SAFETY: Core Audio writes a u32 for the mute control and an f32 for the volume.
        unsafe {
            (
                read(device, &input(kAudioDevicePropertyMute, element)),
                read(device, &input(kAudioDevicePropertyVolumeScalar, element)),
            )
        }
    })
}

pub(crate) fn address(selector: u32, scope: u32, element: u32) -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress { mSelector: selector, mScope: scope, mElement: element }
}

/// `None` when the object does not have the property.
///
/// # Safety
/// `T` is the type Core Audio writes for this property.
pub(crate) unsafe fn read<T: Copy + Default>(object: AudioObjectID, address: &AudioObjectPropertyAddress) -> Option<T> {
    let mut value = T::default();
    let mut size = size_of::<T>() as u32;
    // SAFETY: `value` has the `size` passed and, by the contract of this function, the type written; the status is
    // checked before it is used.
    let status = unsafe {
        AudioObjectGetPropertyData(
            object,
            NonNull::from(address),
            0,
            std::ptr::null(),
            NonNull::from(&mut size),
            NonNull::from(&mut value).cast(),
        )
    };
    (status == kAudioHardwareNoError).then_some(value)
}

fn device_for_uid(uid: &str) -> Option<AudioDeviceID> {
    let address = AudioObjectPropertyAddress {
        mSelector: kAudioHardwarePropertyTranslateUIDToDevice,
        mScope: kAudioObjectPropertyScopeGlobal,
        mElement: kAudioObjectPropertyElementMain,
    };
    let uid = CFString::from_str(uid);
    let qualifier: *const CFString = &*uid;
    let mut device: AudioDeviceID = 0;
    let mut size = size_of::<AudioDeviceID>() as u32;
    // SAFETY: the qualifier is a live CFStringRef of the size passed, and `device` is the
    // AudioDeviceID this property writes; the status is checked before the value is used.
    let status = unsafe {
        AudioObjectGetPropertyData(
            kAudioObjectSystemObject as AudioObjectID,
            NonNull::from(&address),
            size_of::<*const CFString>() as u32,
            (&qualifier as *const *const CFString).cast::<c_void>(),
            NonNull::from(&mut size),
            NonNull::from(&mut device).cast(),
        )
    };
    (status == kAudioHardwareNoError && device != 0).then_some(device)
}

fn read_global(uid: &str, selector: u32) -> Option<u32> {
    let address = address(selector, kAudioObjectPropertyScopeGlobal, kAudioObjectPropertyElementMain);
    // SAFETY: only called for properties that are one u32.
    unsafe { read(device_for_uid(uid)?, &address) }
}

pub(crate) fn transport_of(uid: &str) -> Option<u32> {
    read_global(uid, kAudioDevicePropertyTransportType)
}

/// `false` for a device that is still listed but, in the words of Core Audio, unusable and about to go away.
pub(crate) fn is_alive(uid: &str) -> bool {
    read_global(uid, kAudioDevicePropertyDeviceIsAlive) != Some(0)
}

pub(crate) fn maker_of(uid: &str) -> Option<String> {
    // SAFETY: this property is one CFStringRef that the caller owns.
    unsafe { read_string(device_for_uid(uid)?, kAudioObjectPropertyManufacturer) }
}

#[cfg(test)]
pub(crate) fn tap_uid(tap: AudioObjectID) -> Option<String> {
    // SAFETY: this property is one CFStringRef that the caller owns.
    unsafe { read_string(tap, objc2_core_audio::kAudioTapPropertyUID) }
}

/// # Safety
/// The property is one CFStringRef that the caller owns.
unsafe fn read_string(object: AudioObjectID, selector: u32) -> Option<String> {
    let address = address(selector, kAudioObjectPropertyScopeGlobal, kAudioObjectPropertyElementMain);
    // SAFETY: by the contract of this function the property is one CFStringRef, which an `Option` of a non-null
    // pointer has the layout of.
    let string: Option<NonNull<CFString>> = unsafe { read(object, &address) }?;
    // SAFETY: by the contract of this function the caller owns the string.
    string.map(|string| unsafe { CFRetained::from_raw(string) }.to_string())
}

/// In samples per second; `None` once the device is gone.
pub(crate) fn sample_rate_of(uid: &str) -> Option<f64> {
    let address = address(
        kAudioDevicePropertyNominalSampleRate,
        kAudioObjectPropertyScopeGlobal,
        kAudioObjectPropertyElementMain,
    );
    // SAFETY: this property is one f64.
    unsafe { read(device_for_uid(uid)?, &address) }
}

pub(crate) fn input_streams(device: AudioDeviceID) -> Option<usize> {
    let address = address(kAudioDevicePropertyStreams, kAudioObjectPropertyScopeInput, kAudioObjectPropertyElementMain);
    let mut size = 0;
    // SAFETY: the property takes no qualifier, and `address` and `size` outlive the call, which writes one u32.
    let status = unsafe {
        AudioObjectGetPropertyDataSize(device, NonNull::from(&address), 0, std::ptr::null(), NonNull::from(&mut size))
    };
    (status == kAudioHardwareNoError).then_some(size as usize / size_of::<AudioObjectID>())
}

/// The devices an aggregate device is made of, active or not.
pub(crate) fn sub_device_uids(aggregate: AudioDeviceID) -> Option<Vec<String>> {
    // SAFETY: this property is an array of CFStrings.
    unsafe { read_strings(aggregate, kAudioAggregateDevicePropertyFullSubDeviceList) }
}

pub(crate) fn tap_uids(aggregate: AudioDeviceID) -> Option<Vec<String>> {
    // SAFETY: this property is an array of CFStrings.
    unsafe { read_strings(aggregate, kAudioAggregateDevicePropertyTapList) }
}

/// # Safety
/// The property is a CFArrayRef of CFStrings that the caller owns.
unsafe fn read_strings(object: AudioObjectID, selector: u32) -> Option<Vec<String>> {
    let address = address(selector, kAudioObjectPropertyScopeGlobal, kAudioObjectPropertyElementMain);
    // SAFETY: by the contract of this function the property is one CFArrayRef, which an `Option` of a non-null pointer
    // has the layout of.
    let strings: Option<NonNull<CFArray<CFString>>> = unsafe { read(object, &address) }?;
    // SAFETY: by the contract of this function the caller owns the array.
    let strings = unsafe { CFRetained::from_raw(strings?) };
    Some(strings.iter().map(|string| string.to_string()).collect())
}

#[cfg(test)]
mod tests {
    use objc2_core_audio::{
        kAudioDeviceTransportTypeContinuityCaptureWireless, kAudioDeviceTransportTypeUnknown,
        kAudioDeviceTransportTypeVirtual,
    };

    use super::*;

    #[test]
    fn only_wired_transports_are_probed() {
        assert!(allows_auto_probe(Some(kAudioDeviceTransportTypeBuiltIn)));
        assert!(allows_auto_probe(Some(kAudioDeviceTransportTypeUSB)));
        for t in [
            kAudioDeviceTransportTypeBluetooth,
            kAudioDeviceTransportTypeContinuityCaptureWireless,
            kAudioDeviceTransportTypeVirtual,
            kAudioDeviceTransportTypeUnknown,
        ] {
            assert!(!allows_auto_probe(Some(t)), "{t:#x}");
        }
        assert!(!allows_auto_probe(None));
    }

    #[test]
    fn only_bluetooth_transports_count_as_bluetooth() {
        assert!(is_bluetooth(Some(kAudioDeviceTransportTypeBluetooth)));
        assert!(is_bluetooth(Some(kAudioDeviceTransportTypeBluetoothLE)));
        for t in [kAudioDeviceTransportTypeBuiltIn, kAudioDeviceTransportTypeUSB, kAudioDeviceTransportTypeUnknown] {
            assert!(!is_bluetooth(Some(t)), "{t:#x}");
        }
        assert!(!is_bluetooth(None));
    }
    #[test]
    fn zeros_are_proof_only_where_no_unreported_mute_exists() {
        let bluetooth = Some(kAudioDeviceTransportTypeBluetooth);
        assert!(zeros_mean_dead(Some(kAudioDeviceTransportTypeBuiltIn), None));
        assert!(zeros_mean_dead(bluetooth, Some("Apple Inc.")));
        for (transport, maker) in [
            (bluetooth, Some("Another maker")),
            (bluetooth, None),
            (Some(kAudioDeviceTransportTypeUSB), Some("Apple Inc.")),
            (Some(kAudioDeviceTransportTypeVirtual), Some("Apple Inc.")),
            (Some(kAudioDeviceTransportTypeContinuityCaptureWireless), Some("Apple Inc.")),
            (None, Some("Apple Inc.")),
        ] {
            assert!(!zeros_mean_dead(transport, maker), "{transport:x?} {maker:?}");
        }
    }

    #[test]
    fn a_mute_counts_on_the_device_or_on_every_channel() {
        type Control = (Option<u32>, Option<f32>);
        let muted = |controls: &[Control]| {
            is_muted_by(2, |element| controls.get(element as usize).copied().unwrap_or_default())
        };
        const NONE: Control = (None, None);
        assert!(muted(&[(Some(1), None)]));
        assert!(muted(&[(Some(0), Some(0.0))]), "the input volume is at 0");
        assert!(muted(&[NONE, (Some(1), None), (None, Some(0.0))]));
        assert!(!muted(&[NONE, (Some(1), None), (Some(0), Some(0.5))]), "one channel is still heard");
        assert!(!muted(&[(Some(0), Some(0.01))]), "a low volume is not a mute");
        assert!(!muted(&[NONE]), "it has no such control");
    }
}
