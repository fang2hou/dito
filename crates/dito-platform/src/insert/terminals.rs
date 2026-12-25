//! What Dito never reads: terminals, password fields and anything while secure keyboard entry is on. The text around
//! the cursor, the text around a command's selection and wordbook learning all refuse them.

use objc2_app_kit::NSRunningApplication;

use super::ax::AxElement;
use super::selection::is_secure;
use super::verify::is_xterm_input;

/// Terminals, and the agent hosts built on one, publish their whole scrollback as the value of the focused element, and
/// that can hold tokens or passwords an earlier command printed. The xterm.js input of an editor's terminal is refused
/// by its element instead (`verify::is_xterm_input`).
const TERMINAL_BUNDLE_IDS: &[&str] = &[
    "com.apple.Terminal",
    "com.googlecode.iterm2",
    "com.mitchellh.ghostty",
    "com.github.wez.wezterm",
    "net.kovidgoyal.kitty",
    "org.alacritty",
    "io.alacritty",
    "dev.warp.Warp",
    "dev.warp.Warp-Stable",
    "dev.warp.Warp-Preview",
    "co.zeit.hyper",
    "org.tabby",
    "com.raphaelamorim.rio",
    "dev.commandline.waveterm",
    "com.termius-dmg.mac",
    "com.termius.mac",
    "dev.herdr.app",
    "com.superlogical.rex",
];

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    /// Carbon `Boolean`: nonzero while any process has secure keyboard entry on (a password prompt, a terminal's
    /// Secure Keyboard Entry), including prompts that are no secure Accessibility field.
    safe fn IsSecureEventInputEnabled() -> u8;
}

/// Whether the app is a terminal emulator, whose text is never read.
pub fn is_terminal_app(bundle_id: &str) -> bool {
    TERMINAL_BUNDLE_IDS.iter().any(|id| id.eq_ignore_ascii_case(bundle_id))
}

/// Whether the element belongs to a terminal app.
pub(super) fn in_terminal(element: &AxElement) -> bool {
    bundle_id(element).is_some_and(|id| is_terminal_app(&id))
}

fn bundle_id(element: &AxElement) -> Option<String> {
    let app = NSRunningApplication::runningApplicationWithProcessIdentifier(element.pid())?;
    app.bundleIdentifier().map(|id| id.to_string())
}

/// Whether the text of the field may be read as reference for a model, on this Mac or in the cloud: the one rule for a
/// dictation and a command (ADR-0008).
pub(super) fn may_read_surrounding(element: &AxElement) -> bool {
    Field {
        secure_input: secure_input_on(),
        secure_role: is_secure(element),
        bundle_id: bundle_id(element).as_deref(),
        xterm_input: is_xterm_input(element),
    }
    .is_readable()
}

struct Field<'a> {
    secure_input: bool,
    secure_role: bool,
    bundle_id: Option<&'a str>,
    xterm_input: bool,
}

impl Field<'_> {
    fn is_readable(&self) -> bool {
        !self.secure_input && !self.secure_role && !self.xterm_input && !self.bundle_id.is_some_and(is_terminal_app)
    }
}

pub(super) fn secure_input_on() -> bool {
    IsSecureEventInputEnabled() != 0
}

#[cfg(test)]
mod tests {
    use super::{Field, TERMINAL_BUNDLE_IDS, is_terminal_app};

    #[test]
    fn terminals_password_fields_and_secure_entry_are_never_read_as_reference() {
        let mail =
            || Field { secure_input: false, secure_role: false, bundle_id: Some("com.apple.mail"), xterm_input: false };
        assert!(mail().is_readable());
        assert!(!Field { secure_input: true, ..mail() }.is_readable());
        assert!(!Field { secure_role: true, ..mail() }.is_readable());
        assert!(!Field { xterm_input: true, ..mail() }.is_readable(), "the terminal of an editor");
        for id in TERMINAL_BUNDLE_IDS {
            assert!(!Field { bundle_id: Some(id), ..mail() }.is_readable(), "{id}");
        }
    }

    #[test]
    fn terminals_are_recognized_by_bundle_id() {
        assert_eq!(TERMINAL_BUNDLE_IDS.len(), 18);
        for id in [
            "com.apple.Terminal",
            "com.googlecode.iterm2",
            "COM.GOOGLECODE.ITERM2",
            "com.mitchellh.ghostty",
            "dev.warp.Warp-Stable",
            "com.raphaelamorim.rio",
            "dev.herdr.app",
            "com.superlogical.rex",
            "dev.commandline.waveterm",
            "com.termius-dmg.mac",
            "com.termius.mac",
        ] {
            assert!(is_terminal_app(id), "{id}");
        }
        for id in ["com.tinyspeck.slackmacgap", "com.apple.TextEdit", "com.apple.Terminalish", ""] {
            assert!(!is_terminal_app(id), "{id}");
        }
    }
}
