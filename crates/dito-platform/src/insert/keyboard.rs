use std::time::Duration;

use core_graphics::event::{CGEvent, CGEventFlags, CGEventTapLocation, EventField};
use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
use dito_core::insert::{TYPE_CHUNK_GAP_MS, TYPE_CHUNK_UNITS, Utf16Chunks};

use super::focus::frontmost_foreign_pid;
use crate::hotkey::SYNTHETIC_EVENT_MARK;

const KEYCODE_C: u16 = 8;
const KEYCODE_V: u16 = 9;

fn post_key(keycode: u16, down: bool, flags: Option<CGEventFlags>, text: Option<&[u16]>) -> bool {
    // A private source keeps posted events isolated from the physical keyboard state: a
    // modifier the user is still holding (right Command ending hold-mode, Shift, ...) must not
    // bleed into synthesized keystrokes and turn them into shortcuts.
    let Ok(src) = CGEventSource::new(CGEventSourceStateID::Private) else { return false };
    let Ok(ev) = CGEvent::new_keyboard_event(src, keycode, down) else { return false };
    if let Some(f) = flags {
        ev.set_flags(f);
    }
    if let Some(t) = text {
        ev.set_string_from_utf16_unchecked(t);
    }
    // The shortcut tap must not take these for the user's typing: a Cmd+C right after a command shortcut went down
    // would otherwise abort its chord.
    ev.set_integer_value_field(EventField::EVENT_SOURCE_USER_DATA, SYNTHETIC_EVENT_MARK);
    ev.post(CGEventTapLocation::HID);
    true
}

/// How much of an insert reached the event stream. `Partly` means some events went out before one could not be built
/// or another app came to the front: the target may hold any prefix of the text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Posted {
    Nothing,
    Partly,
    All,
}

/// Stops at the first event that cannot be built, and as soon as another app comes to the front, since the keys go to
/// whichever app that is; whether the posted events land is verified separately. The front app is compared with itself
/// and not with the target, whose app is not in front when it is a panel such as Spotlight.
pub(super) fn post_type(units: &[u16]) -> Posted {
    let front = frontmost_foreign_pid();
    for (index, chunk) in Utf16Chunks::new(units, TYPE_CHUNK_UNITS).enumerate() {
        if index > 0 && frontmost_foreign_pid() != front {
            tracing::warn!("insert: another app came to the front; typing stopped after {index} chunks");
            return Posted::Partly;
        }
        if !post_key(0, true, None, Some(chunk)) {
            return if index == 0 { Posted::Nothing } else { Posted::Partly };
        }
        // Text rides only on the key-down, where every target inserts it; a key-up has nothing to insert.
        if !post_key(0, false, None, None) {
            return Posted::Partly;
        }
        std::thread::sleep(Duration::from_millis(TYPE_CHUNK_GAP_MS));
    }
    Posted::All
}

pub(super) fn post_paste() -> Posted {
    post_command_key(KEYCODE_V)
}

pub(super) fn post_copy() -> bool {
    post_command_key(KEYCODE_C) == Posted::All
}

fn post_command_key(keycode: u16) -> Posted {
    let command = Some(CGEventFlags::CGEventFlagCommand);
    if !post_key(keycode, true, command, None) {
        return Posted::Nothing;
    }
    if post_key(keycode, false, command, None) { Posted::All } else { Posted::Partly }
}
