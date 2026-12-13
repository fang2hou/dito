//! The text around the cursor of the focused field when a dictation starts, read through Accessibility alone, as
//! reference for polish.
//!
//! Unlike a command's selection there is no Copy fallback: the clipboard and the keyboard are never touched, and a field
//! that does not publish its text and cursor is simply not read.

use dito_core::surrounding::Surrounding;

use super::focus::focused_foreign_element;
use super::selection::{is_editable, is_secure};
use super::terminals::{in_terminal, secure_input_on};
use crate::with_autorelease_pool;

const VALUE: &str = "AXValue";

/// `None`: Accessibility is not allowed, secure keyboard entry is on, the focused element is a password field, a
/// terminal or not an editable text element, or it publishes no text or cursor.
pub(super) fn read_cursor_context() -> Option<Surrounding> {
    with_autorelease_pool(read)
}

fn read() -> Option<Surrounding> {
    if secure_input_on() {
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
