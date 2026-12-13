//! The apps whose text Dito never reads, and the secure keyboard entry switch. Cursor context and wordbook learning
//! both refuse them.

use objc2_app_kit::NSRunningApplication;

use super::ax::AxElement;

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
    NSRunningApplication::runningApplicationWithProcessIdentifier(element.pid())
        .and_then(|app| app.bundleIdentifier())
        .is_some_and(|id| is_terminal_app(&id.to_string()))
}

pub(super) fn secure_input_on() -> bool {
    IsSecureEventInputEnabled() != 0
}

#[cfg(test)]
mod tests {
    use super::{TERMINAL_BUNDLE_IDS, is_terminal_app};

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
