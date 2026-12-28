use core_foundation::base::{CFType, TCFType};
use core_foundation::boolean::CFBoolean;
use core_foundation::dictionary::{CFDictionary, CFDictionaryRef};
use core_foundation::string::CFString;

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    /// Null when the process has no window server session.
    fn CGSessionCopyCurrentDictionary() -> CFDictionaryRef;
}

/// Whether the screen is locked or another user has the console, so nobody can answer Dito.
pub fn screen_locked() -> bool {
    // SAFETY: a copy function: a dictionary that is not null is ours to release.
    let session = unsafe { CGSessionCopyCurrentDictionary() };
    if session.is_null() {
        return true;
    }
    // SAFETY: as above, and the keys of a session dictionary are strings.
    let session: CFDictionary<CFString, CFType> = unsafe { TCFType::wrap_under_create_rule(session) };
    let flag =
        |key: &str| session.find(CFString::new(key)).and_then(|value| value.downcast::<CFBoolean>()).map(bool::from);
    // The first key is only there while the screen is locked.
    flag("CGSSessionScreenIsLocked") == Some(true) || flag("kCGSSessionOnConsoleKey") == Some(false)
}
