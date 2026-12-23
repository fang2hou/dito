use std::time::Duration;

use core_graphics::event::{CGEvent, CGEventFlags, CGEventTapLocation, EventField};
use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
use dito_core::insert::{Outcome, TYPE_CHUNK_GAP_MS, TYPE_CHUNK_UNITS, Utf16Chunks};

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

/// How much of an insert reached the event stream. `Partly` means some events went out before one could not be built:
/// the target may hold any prefix of the text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Posted {
    Nothing,
    Partly,
    All,
    /// Another app came to the front before the first event or between two: the target may hold any prefix, and the
    /// other method would reach the wrong app too.
    FrontChanged,
}

impl Posted {
    /// How the attempt ended, or `None` when everything went out and the target has to be looked at.
    pub(super) fn outcome(self) -> Option<Outcome> {
        match self {
            Self::Nothing => Some(Outcome::NotDispatched),
            Self::Partly | Self::FrontChanged => Some(Outcome::NotConfirmed),
            Self::All => None,
        }
    }
}

/// `front` is the app that was in front before the target was looked for; the keys go to whichever app is in front when
/// they are posted. It is compared with the front app and not with the target, whose app is not in front when it is a
/// panel such as Spotlight.
pub(super) fn post_type(units: &[u16], front: Option<i32>) -> Posted {
    type_chunks(units, || frontmost_foreign_pid() == front, |text| post_key(0, text.is_some(), None, text))
}

/// `post` sends a key-down with its text, or the key-up for `None`. Stops at the first event that cannot be built;
/// whether the posted events land is verified separately.
fn type_chunks(units: &[u16], same_front: impl Fn() -> bool, mut post: impl FnMut(Option<&[u16]>) -> bool) -> Posted {
    for (index, chunk) in Utf16Chunks::new(units, TYPE_CHUNK_UNITS).enumerate() {
        if !same_front() {
            tracing::warn!("insert: another app came to the front; typing stopped after {index} chunks");
            return Posted::FrontChanged;
        }
        if !post(Some(chunk)) {
            return if index == 0 { Posted::Nothing } else { Posted::Partly };
        }
        // Text rides only on the key-down, where every target inserts it; a key-up has nothing to insert.
        if !post(None) {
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

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use dito_core::insert::{Flow, Next, Step};

    use super::*;

    #[test]
    fn typing_stops_when_the_front_app_changes_and_only_the_clipboard_follows() {
        let units = [0x41; TYPE_CHUNK_UNITS * 3];
        for chunks_before_the_change in 0..3 {
            let typed = Cell::new(0);
            let posted = type_chunks(
                &units,
                || typed.get() < chunks_before_the_change,
                |text| {
                    typed.set(typed.get() + usize::from(text.is_some()));
                    true
                },
            );
            assert_eq!(typed.get(), chunks_before_the_change);
            let outcome = posted.outcome().expect("a stopped insert is not verified");
            assert_eq!(Flow::new().advance(Step::Type, outcome), Next::CopyToClipboard);
        }
        assert_eq!(type_chunks(&units, || true, |_| true), Posted::All);
    }
}
