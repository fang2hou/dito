//! The text around the cursor of the focused field when a dictation starts, read through Accessibility alone, as
//! reference for polish.
//!
//! Unlike a command's selection there is no Copy fallback: the clipboard and the keyboard are never touched, and a field
//! that does not publish its text and cursor is simply not read.

use dito_core::surrounding::Surrounding;
use objc2_app_kit::NSRunningApplication;

use super::ax::AxElement;
use super::focus::focused_foreign_element;
use super::selection::{is_editable, is_secure};
use crate::with_autorelease_pool;

const VALUE: &str = "AXValue";

/// Terminals, and the agent hosts built on one, publish their whole scrollback as the value of the focused element, and
/// that can hold tokens or passwords an earlier command printed.
const TERMINALS: &[&str] = &[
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
    "dev.herdr.app",
    "com.superlogical.rex",
];

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    /// Carbon `Boolean`: nonzero while any process has secure keyboard entry on (a password prompt, a terminal's
    /// Secure Keyboard Entry), including prompts that are no secure Accessibility field.
    safe fn IsSecureEventInputEnabled() -> u8;
}

/// `None`: Accessibility is not allowed, secure keyboard entry is on, the focused element is a password field, a
/// terminal or not an editable text element, or it publishes no text or cursor.
pub(super) fn read_cursor_context() -> Option<Surrounding> {
    with_autorelease_pool(read)
}

fn read() -> Option<Surrounding> {
    if IsSecureEventInputEnabled() != 0 {
        dito_core::trace_log!(path = "accessibility", "secure keyboard entry is on, no cursor context");
        return None;
    }
    let element = focused_foreign_element()?;
    if is_secure(&element) || in_terminal(&element) || !is_editable(&element) {
        dito_core::trace_log!(path = "accessibility", "the focused element is not read for cursor context");
        return None;
    }
    let range = element.selection()?.range()?;
    let value = element.string(VALUE)?;
    let context = Surrounding::around_cursor(&value, range);
    dito_core::trace_log!(
        path = "accessibility",
        field_chars = value.chars().count(),
        context_chars = context.as_ref().map(Surrounding::chars),
        "cursor context read"
    );
    context
}

fn in_terminal(element: &AxElement) -> bool {
    NSRunningApplication::runningApplicationWithProcessIdentifier(element.pid())
        .and_then(|app| app.bundleIdentifier())
        .is_some_and(|id| is_terminal(&id.to_string()))
}

fn is_terminal(bundle_id: &str) -> bool {
    TERMINALS.iter().any(|terminal| terminal.eq_ignore_ascii_case(bundle_id))
}

#[cfg(test)]
mod tests {
    use super::is_terminal;

    #[test]
    fn terminals_are_recognized_by_bundle_id() {
        for id in [
            "com.apple.Terminal",
            "com.googlecode.iterm2",
            "com.mitchellh.ghostty",
            "dev.warp.Warp-Stable",
            "dev.herdr.app",
            "com.superlogical.rex",
            "dev.commandline.waveterm",
            "com.termius-dmg.mac",
        ] {
            assert!(is_terminal(id), "{id}");
        }
        for id in ["com.tinyspeck.slackmacgap", "com.apple.TextEdit", "com.apple.Terminalish", ""] {
            assert!(!is_terminal(id), "{id}");
        }
    }
}
