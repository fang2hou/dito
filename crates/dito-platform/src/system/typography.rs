//! Process-local text settings for the native renderer and the menu bar.

use objc2::MainThreadMarker;
use objc2::runtime::AnyObject;
use objc2_app_kit::{NSFont, NSFontWeightRegular, NSStatusItem};
use objc2_foundation::{NSArgumentDomain, NSMutableDictionary, NSNumber, NSString, NSUserDefaults, ns_string};

/// Keep the bundled fonts' declared stroke weights instead of adding macOS's
/// color-dependent smoothing dilation, which makes pale labels look heavier.
/// Call before creating GPUI, whose text system caches this preference.
pub fn configure_text_rendering() {
    let defaults = NSUserDefaults::standardUserDefaults();
    // The argument domain is volatile: nothing is written to the app's or system's
    // persistent preferences. Preserve any other launch-time overrides in it.
    let domain = NSMutableDictionary::<NSString, AnyObject>::new();
    // SAFETY: Foundation owns this immutable domain-name constant for the process lifetime.
    let argument_domain = unsafe { NSArgumentDomain };
    domain.addEntriesFromDictionary(&defaults.volatileDomainForName(argument_domain));
    domain.insert(ns_string!("AppleFontSmoothing"), NSNumber::new_i32(0).as_ref());
    // SAFETY: the domain contains string keys and property-list values, copied from
    // the existing argument domain plus the integer smoothing override.
    unsafe { defaults.setVolatileDomain_forName(&domain, argument_domain) };
}

/// Gives the text beside a menu bar icon digits of one width, so a running time does not push its neighbors around.
pub fn use_equal_width_digits(item: &NSStatusItem) {
    let Some(button) = MainThreadMarker::new().and_then(|mtm| item.button(mtm)) else { return };
    let Some(size) = button.font().map(|font| font.pointSize()) else { return };
    // SAFETY: AppKit owns this constant for the process lifetime.
    let weight = unsafe { NSFontWeightRegular };
    button.setFont(Some(&NSFont::monospacedDigitSystemFontOfSize_weight(size, weight)));
}
