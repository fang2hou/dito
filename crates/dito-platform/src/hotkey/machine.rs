use std::time::{Duration, Instant};

use super::keys::{KEYCODE_ESCAPE, Modifier, Mods, MouseButton, is_standalone_key, no_mods_down};
use super::shortcut::Shortcut;

/// In the mouse events, `button` is the raw `kCGMouseEventButtonNumber`: 0 and 1 (left and right) and anything past
/// Mouse5 never match.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawEvent {
    FlagsChanged { keycode: u16, flags: u64 },
    KeyDown { keycode: u16, flags: u64, repeat: bool },
    KeyUp { keycode: u16, flags: u64 },
    MouseDown { button: i64, flags: u64 },
    MouseUp { button: i64, flags: u64 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    ShortcutDown,
    SecondaryShortcutDown,
    ShortcutUp,
    /// The command shortcut, with the same hold semantics as the main one.
    CommandDown,
    CommandUp,
    /// The keys the command shortcut adds to the dictation shortcut went down within the chord window: the press that
    /// started a dictation was the first half of the command shortcut. It is one press, not a second one, and ends
    /// with [`Action::CommandUp`].
    ShortcutToCommand,
    /// The same, from the command shortcut to the dictation shortcut, when the dictation shortcut is the command
    /// shortcut plus modifiers. It ends with [`Action::ShortcutUp`].
    CommandToShortcut,
    /// The Tools shortcut fired once. It has no up event: it opens a window, it does not hold anything.
    ToolsPressed,
    /// Another key was pressed right after a lone modifier went down: it was a typing chord, not a press.
    ChordAbort,
    Escape,
    Captured(Shortcut),
    CaptureCancelled,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Output {
    pub actions: Vec<Action>,
    /// Do not deliver the event to other apps.
    pub swallow: bool,
}

/// A lone modifier followed by a key within this window is treated as a typing chord, not a dictation.
const CHORD_WINDOW: Duration = Duration::from_millis(400);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Slot {
    Main,
    Command,
    SecondaryMain,
    SecondaryCommand,
}

const SLOTS: [Slot; 4] = [Slot::Main, Slot::Command, Slot::SecondaryMain, Slot::SecondaryCommand];

impl Slot {
    fn down(self) -> Action {
        match self {
            Self::Main => Action::ShortcutDown,
            Self::Command | Self::SecondaryCommand => Action::CommandDown,
            Self::SecondaryMain => Action::SecondaryShortcutDown,
        }
    }

    fn up(self) -> Action {
        match self {
            Self::Main | Self::SecondaryMain => Action::ShortcutUp,
            Self::Command | Self::SecondaryCommand => Action::CommandUp,
        }
    }
}

#[derive(Debug)]
struct Trigger {
    shortcut: Shortcut,
    held: bool,
    held_since: Option<Instant>,
}

impl Trigger {
    fn new(shortcut: Shortcut) -> Self {
        Self { shortcut, held: false, held_since: None }
    }

    fn release(&mut self) {
        self.held = false;
        self.held_since = None;
    }
}

/// The Tools shortcut opens a window, so it fires once and holds nothing. A combo fires on its key down; a lone
/// modifier fires when it is released as a tap.
#[derive(Debug)]
struct ToolsTrigger {
    shortcut: Shortcut,
    /// A combo key is down: its repeats and its key up are ours too.
    held: bool,
    /// A modifier press is still a tap: nothing has been typed during it.
    armed: bool,
}

impl ToolsTrigger {
    fn new(shortcut: Shortcut) -> Self {
        Self { shortcut, held: false, armed: false }
    }

    fn release(&mut self) {
        self.held = false;
        self.armed = false;
    }
}

pub struct Machine {
    main: Trigger,
    command: Option<Trigger>,
    secondary_main: Option<Trigger>,
    secondary_command: Option<Trigger>,
    active: Option<Slot>,
    tools: Option<ToolsTrigger>,
    capturing: bool,
    capture_candidate: Option<(Modifier, Mods)>,
    capture_dirty: bool,
    /// Set only while a dictation is on screen.
    pub swallow_escape: bool,
    /// Set while a text field of the HUD holds composing text: Esc then belongs to the input method, which cancels the
    /// composition, so it is neither reported nor swallowed.
    pub escape_to_ime: bool,
}

impl Machine {
    pub fn new(shortcut: Shortcut) -> Self {
        Self {
            main: Trigger::new(shortcut),
            command: None,
            secondary_main: None,
            secondary_command: None,
            active: None,
            tools: None,
            capturing: false,
            capture_candidate: None,
            capture_dirty: false,
            swallow_escape: false,
            escape_to_ime: false,
        }
    }

    #[cfg(test)]
    fn set_shortcut(&mut self, shortcut: Shortcut) {
        let _ = self.set_shortcuts(
            shortcut,
            self.command.as_ref().map(|t| t.shortcut),
            self.secondary_main.as_ref().map(|t| t.shortcut),
            self.secondary_command.as_ref().map(|t| t.shortcut),
            self.tools.as_ref().map(|t| t.shortcut),
        );
    }

    #[cfg(test)]
    fn set_command_shortcut(&mut self, shortcut: Option<Shortcut>) {
        let _ = self.set_shortcuts(
            self.main.shortcut,
            shortcut,
            self.secondary_main.as_ref().map(|t| t.shortcut),
            self.secondary_command.as_ref().map(|t| t.shortcut),
            self.tools.as_ref().map(|t| t.shortcut),
        );
    }

    #[cfg(test)]
    fn set_tools_shortcut(&mut self, shortcut: Option<Shortcut>) {
        let _ = self.set_shortcuts(
            self.main.shortcut,
            self.command.as_ref().map(|t| t.shortcut),
            self.secondary_main.as_ref().map(|t| t.shortcut),
            self.secondary_command.as_ref().map(|t| t.shortcut),
            shortcut,
        );
    }

    #[cfg(test)]
    fn resync_keys(&mut self, flags: u64, key_down: impl Fn(u16) -> bool) -> Vec<Action> {
        self.resync(flags, key_down, |_| false)
    }

    pub fn set_shortcuts(
        &mut self,
        main: Shortcut,
        command: Option<Shortcut>,
        secondary_main: Option<Shortcut>,
        secondary_command: Option<Shortcut>,
        tools: Option<Shortcut>,
    ) -> Option<Action> {
        let command = command.filter(|&key| key != main);
        let tools = tools.filter(|&key| key != main && Some(key) != command);
        let secondary_main = secondary_main.filter(|&key| key != main && Some(key) != command && Some(key) != tools);
        let secondary_command = command
            .and(secondary_command)
            .filter(|&key| key != main && Some(key) != command && Some(key) != tools && Some(key) != secondary_main);
        let active_key = self.active.and_then(|slot| self.trigger(slot)).map(|t| t.shortcut);
        if self.main.shortcut != main {
            self.main = Trigger::new(main);
        }
        for (trigger, shortcut) in [
            (&mut self.command, command),
            (&mut self.secondary_main, secondary_main),
            (&mut self.secondary_command, secondary_command),
        ] {
            if trigger.as_ref().map(|t| t.shortcut) != shortcut {
                *trigger = shortcut.map(Trigger::new);
            }
        }
        if self.tools.as_ref().map(|t| t.shortcut) != tools {
            self.tools = tools.map(ToolsTrigger::new);
        }
        if self.active.and_then(|slot| self.trigger(slot)).map(|t| t.shortcut) != active_key {
            // Removing the key while it is down must still end a hold, since its key up is no longer registered.
            return self.active.take().map(Slot::up);
        }
        None
    }

    pub fn begin_capture(&mut self) {
        self.capturing = true;
        self.capture_candidate = None;
        self.capture_dirty = false;
    }

    pub fn cancel_capture(&mut self) {
        self.capturing = false;
        self.capture_candidate = None;
    }

    pub fn is_capturing(&self) -> bool {
        self.capturing
    }

    fn trigger_mut(&mut self, slot: Slot) -> Option<&mut Trigger> {
        match slot {
            Slot::Main => Some(&mut self.main),
            Slot::Command => self.command.as_mut(),
            Slot::SecondaryMain => self.secondary_main.as_mut(),
            Slot::SecondaryCommand => self.secondary_command.as_mut(),
        }
    }

    fn trigger(&self, slot: Slot) -> Option<&Trigger> {
        match slot {
            Slot::Main => Some(&self.main),
            Slot::Command => self.command.as_ref(),
            Slot::SecondaryMain => self.secondary_main.as_ref(),
            Slot::SecondaryCommand => self.secondary_command.as_ref(),
        }
    }

    fn release(&mut self, slot: Slot, actions: &mut Vec<Action>) {
        if let Some(trigger) = self.trigger_mut(slot) {
            trigger.release();
        }
        // A later press already ended the run this key started. Its release belongs to that earlier press.
        if self.active == Some(slot) {
            self.active = None;
            actions.push(slot.up());
        }
    }

    fn press(&mut self, slot: Slot, now: Instant, modifier: bool) {
        if let Some(trigger) = self.trigger_mut(slot) {
            trigger.held = true;
            trigger.held_since = modifier.then_some(now);
            self.active = Some(slot);
        }
    }

    /// After the tap was off, releases every held trigger that no longer lasts by the rule key events use (its key
    /// down with its co-modifiers): the key up it missed would otherwise leave a hold running until the next press.
    /// The trigger's own key is asked by key code, since `flags` lacks the device bits that tell right ⌘ from left;
    /// its co-modifiers come from the device-independent bits of `flags`. A mouse trigger asks only for its button, as
    /// a combo asks only for its key. Nothing starts here, and an armed Tools tap is dropped unfired.
    pub fn resync(
        &mut self,
        flags: u64,
        key_down: impl Fn(u16) -> bool,
        button_down: impl Fn(MouseButton) -> bool,
    ) -> Vec<Action> {
        let held = Mods::from_flags(flags);
        let down = |shortcut: Shortcut| match shortcut {
            Shortcut::Modifier { m, mods } => key_down(m.keycode()) && held.without(m).contains(mods),
            Shortcut::Combo { key, .. } => key_down(key),
            Shortcut::Mouse { button, .. } => button_down(button),
        };
        let mut actions = Vec::new();
        for slot in SLOTS {
            if let Some(t) = self.trigger_mut(slot)
                && t.held
                && !down(t.shortcut)
            {
                self.release(slot, &mut actions);
            }
        }
        if let Some(t) = self.tools.as_mut()
            && !down(t.shortcut)
        {
            t.release();
        }
        actions
    }

    pub fn feed(&mut self, ev: RawEvent, now: Instant) -> Output {
        if self.capturing {
            return self.feed_capture(ev);
        }
        let mut out = Output::default();
        match ev {
            RawEvent::FlagsChanged { keycode, flags } => self.feed_flags(keycode, flags, now, &mut out),
            RawEvent::KeyDown { keycode, flags, repeat } => {
                if keycode == KEYCODE_ESCAPE && Mods::from_flags(flags).is_empty() {
                    if !self.escape_to_ime {
                        out.actions.push(Action::Escape);
                        out.swallow = self.swallow_escape;
                    }
                } else {
                    self.feed_key_down(keycode, flags, repeat, now, &mut out);
                }
            }
            RawEvent::KeyUp { keycode, .. } => {
                for slot in SLOTS {
                    if let Some(t) = self.trigger_mut(slot)
                        && let Shortcut::Combo { key, .. } = t.shortcut
                        && keycode == key
                        && t.held
                    {
                        self.release(slot, &mut out.actions);
                        out.swallow = true;
                    }
                }
                // The Tools combo fired on its way down; its key up only stops the repeats.
                if let Some(t) = self.tools.as_mut()
                    && let Shortcut::Combo { key, .. } = t.shortcut
                    && keycode == key
                    && t.held
                {
                    t.held = false;
                    out.swallow = true;
                }
            }
            RawEvent::MouseDown { button, flags } => {
                if let Some(button) = MouseButton::from_number(button) {
                    self.feed_mouse_down(button, flags, now, &mut out);
                }
            }
            RawEvent::MouseUp { button, .. } => {
                if let Some(button) = MouseButton::from_number(button) {
                    self.feed_mouse_up(button, &mut out);
                }
            }
        }
        out
    }

    fn feed_flags(&mut self, keycode: u16, flags: u64, now: Instant, out: &mut Output) {
        let held = Mods::from_flags(flags);
        // A trigger starts when its key is down with exactly its co-modifiers, and lasts while its key and those
        // co-modifiers stay down. A modifier added meanwhile does not end it: Shift pressed late next to a held right
        // ⌘ is ignored, and releasing right ⌘ still ends the press.
        let lasts = |t: &Trigger| match t.shortcut {
            Shortcut::Modifier { m, mods } => m.is_down(flags) && held.without(m).contains(mods),
            Shortcut::Combo { .. } | Shortcut::Mouse { .. } => true,
        };
        for slot in SLOTS {
            if let Some(t) = self.trigger_mut(slot)
                && t.held
                && !lasts(t)
            {
                self.release(slot, &mut out.actions);
            }
        }
        // A Tools modifier press fires when it ends, and only if nothing was typed meanwhile: it has no down event and
        // never swallows, so the modifier keeps working as one.
        let tools_last = |t: &ToolsTrigger| match t.shortcut {
            Shortcut::Modifier { m, mods } => m.is_down(flags) && held.without(m).contains(mods),
            Shortcut::Combo { .. } | Shortcut::Mouse { .. } => true,
        };
        if let Some(t) = self.tools.as_mut()
            && t.armed
            && !tools_last(t)
        {
            t.armed = false;
            out.actions.push(Action::ToolsPressed);
        }
        // Only a key press starts a trigger. Lifting Shift from Shift+Right ⌘ while Right ⌘ stays down must not start
        // the plain Right ⌘ shortcut.
        let Some(pressed) = Modifier::from_keycode(keycode).filter(|m| m.is_down(flags)) else { return };
        let tools_starts = |t: &ToolsTrigger| match t.shortcut {
            Shortcut::Modifier { m, mods } => m.is_down(flags) && held.without(m) == mods,
            Shortcut::Combo { .. } | Shortcut::Mouse { .. } => false,
        };
        if let Some(t) = self.tools.as_mut()
            && !t.armed
            && tools_starts(t)
        {
            t.armed = true;
        }
        let matches = |slot| {
            let trigger = self.trigger(slot)?;
            let Shortcut::Modifier { m, mods } = trigger.shortcut else { return None };
            let direct = pressed == m;
            let completes = mods.without(pressed) != mods;
            (!trigger.held && m.is_down(flags) && held.without(m) == mods && (direct || completes)).then_some(direct)
        };
        // Only the primary pair can hand over a press. Check it before looking for a separate shortcut on this event.
        let handover = match self.active {
            Some(Slot::Main) => Some((Slot::Main, Slot::Command, Action::ShortcutToCommand)),
            Some(Slot::Command) => Some((Slot::Command, Slot::Main, Action::CommandToShortcut)),
            _ => None,
        };
        if let Some((from, to, action)) = handover
            && matches(to).is_some()
            && let (Some(origin), Some(next)) = (self.trigger(from), self.trigger(to))
            && origin.shortcut.may_hand_over_to(&next.shortcut)
            && origin.held_since.is_some_and(|since| now.duration_since(since) < CHORD_WINDOW)
        {
            self.trigger_mut(from).expect("the origin is still held").release();
            self.press(to, now, true);
            out.actions.push(action);
            return;
        }
        // A held trigger plus another modifier is the same physical press. Without a handover it cannot fire twice.
        // Among independent bindings, favor the trigger key over a co-modifier that completes a chord.
        let slot = SLOTS
            .into_iter()
            .filter_map(|slot| {
                let direct = matches(slot)?;
                let shortcut = self.trigger(slot)?.shortcut;
                let same_press = SLOTS
                    .into_iter()
                    .any(|other| self.trigger(other).is_some_and(|t| t.held && t.shortcut.may_hand_over_to(&shortcut)));
                (!same_press).then_some((slot, direct))
            })
            .min_by_key(|(_, direct)| !direct)
            .map(|(slot, _)| slot);
        let Some(slot) = slot else { return };
        self.press(slot, now, true);
        out.actions.push(slot.down());
    }

    fn feed_key_down(&mut self, keycode: u16, flags: u64, repeat: bool, now: Instant, out: &mut Output) {
        // A key pressed during a Tools modifier press makes it typing, not a tap.
        if let Some(t) = self.tools.as_mut() {
            t.armed = false;
        }
        for slot in SLOTS {
            if let Some(t) = self.trigger(slot)
                && let Shortcut::Combo { mods, key } = t.shortcut
                && keycode == key
                && (t.held || Mods::from_flags(flags) == mods)
            {
                out.swallow = true;
                if !repeat && !t.held {
                    self.press(slot, now, false);
                    out.actions.push(slot.down());
                }
                return;
            }
        }
        // A combo fires on its key down and stops there: repeats are swallowed without a second press, and the key
        // stays ours until it comes up.
        if let Some(t) = self.tools.as_mut()
            && let Shortcut::Combo { mods, key } = t.shortcut
            && keycode == key
            && Mods::from_flags(flags) == mods
        {
            out.swallow = true;
            if !repeat && !t.held {
                t.held = true;
                out.actions.push(Action::ToolsPressed);
            }
            return;
        }
        if let Some(t) = self.active.and_then(|slot| self.trigger_mut(slot))
            && t.held_since.is_some_and(|since| now.duration_since(since) < CHORD_WINDOW)
        {
            // Option+E and friends: the modifier was part of typing.
            t.held_since = None;
            out.actions.push(Action::ChordAbort);
        }
    }

    /// A mouse trigger works as a combo does: it starts on its button down with exactly its modifiers and lasts until
    /// its button up, and both are swallowed. A matched click used the held modifiers, so a Tools modifier tap they
    /// armed is no tap any more, as with a combo key. A click that matches nothing reaches the app untouched and leaves
    /// every other press alone: it is no typing chord and does not disarm a Tools modifier tap, just as a left click,
    /// which the tap never sees, does not.
    fn feed_mouse_down(&mut self, button: MouseButton, flags: u64, now: Instant, out: &mut Output) {
        let held = Mods::from_flags(flags);
        for slot in SLOTS {
            if let Some(t) = self.trigger(slot)
                && let Shortcut::Mouse { mods, button: own } = t.shortcut
                && button == own
                && (t.held || held == mods)
            {
                out.swallow = true;
                if !t.held {
                    self.press(slot, now, false);
                    out.actions.push(slot.down());
                }
                if let Some(tools) = self.tools.as_mut() {
                    tools.armed = false;
                }
                return;
            }
        }
        if let Some(t) = self.tools.as_mut()
            && let Shortcut::Mouse { mods, button: own } = t.shortcut
            && button == own
            && (t.held || held == mods)
        {
            out.swallow = true;
            if !t.held {
                t.held = true;
                out.actions.push(Action::ToolsPressed);
            }
        }
    }

    /// Only the up of a button whose down was ours is swallowed, so an app never sees an up without its down.
    fn feed_mouse_up(&mut self, button: MouseButton, out: &mut Output) {
        for slot in SLOTS {
            if let Some(t) = self.trigger_mut(slot)
                && let Shortcut::Mouse { button: own, .. } = t.shortcut
                && button == own
                && t.held
            {
                self.release(slot, &mut out.actions);
                out.swallow = true;
            }
        }
        if let Some(t) = self.tools.as_mut()
            && let Shortcut::Mouse { button: own, .. } = t.shortcut
            && button == own
            && t.held
        {
            t.held = false;
            out.swallow = true;
        }
    }

    fn feed_capture(&mut self, ev: RawEvent) -> Output {
        let mut out = Output { swallow: true, ..Default::default() };
        match ev {
            RawEvent::KeyDown { keycode, flags, repeat } => {
                if repeat {
                    return out;
                }
                self.capture_dirty = true;
                if keycode == KEYCODE_ESCAPE {
                    self.capturing = false;
                    out.actions.push(Action::CaptureCancelled);
                    return out;
                }
                let mods = Mods::from_flags(flags);
                if !mods.is_empty() || is_standalone_key(keycode) {
                    self.capturing = false;
                    out.actions.push(Action::Captured(Shortcut::Combo { mods, key: keycode }));
                }
            }
            RawEvent::FlagsChanged { keycode, flags } => {
                let Some(m) = Modifier::from_keycode(keycode) else { return out };
                if m.is_down(flags) {
                    // The last modifier pressed is the trigger; whatever else is held then are its co-modifiers.
                    self.capture_candidate = Some((m, Mods::from_flags(flags).without(m)));
                    self.capture_dirty = false;
                } else if let Some((candidate, mods)) = self.capture_candidate
                    && !self.capture_dirty
                    && no_mods_down(flags)
                {
                    // Capture once every modifier is released, so the press/release order of the
                    // chord does not decide which key becomes the trigger.
                    self.capturing = false;
                    self.capture_candidate = None;
                    out.actions.push(Action::Captured(Shortcut::Modifier { m: candidate, mods }));
                }
            }
            RawEvent::KeyUp { .. } => {}
            // Mouse buttons cannot be captured yet: the click passes through and the capture goes on.
            RawEvent::MouseDown { .. } | RawEvent::MouseUp { .. } => return Output::default(),
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use dito_core::i18n::Lang;

    use super::super::keys::{F_ALT, F_CMD, F_CTRL, F_SHIFT, L_ALT, L_CTRL, L_SHIFT, R_ALT, R_CMD};
    use super::*;

    fn t0() -> Instant {
        Instant::now()
    }

    fn lone(m: Modifier) -> Shortcut {
        Shortcut::Modifier { m, mods: Mods::default() }
    }

    fn flags_change(m: Modifier, down: bool) -> RawEvent {
        flags_change_with(m, down, 0)
    }

    fn flags_change_with(m: Modifier, down: bool, extra: u64) -> RawEvent {
        RawEvent::FlagsChanged { keycode: m.keycode(), flags: if down { m.event_flags() | extra } else { extra } }
    }

    #[test]
    fn lone_modifier_emits_down_then_up_and_ignores_the_other_side() {
        let mut m = Machine::new(lone(Modifier::RightOption));
        let now = t0();
        assert_eq!(m.feed(flags_change(Modifier::LeftOption, true), now).actions, []);
        assert_eq!(m.feed(flags_change(Modifier::RightOption, true), now).actions, [Action::ShortcutDown]);
        assert_eq!(m.feed(flags_change(Modifier::RightOption, true), now).actions, [], "no duplicate down");
        assert_eq!(m.feed(flags_change(Modifier::RightOption, false), now).actions, [Action::ShortcutUp]);
    }

    #[test]
    fn a_key_up_missed_while_the_tap_was_off_is_recovered_on_resync() {
        let mut m = Machine::new(lone(Modifier::RightCommand));
        let now = t0();
        assert_eq!(m.feed(flags_change(Modifier::RightCommand, true), now).actions, [Action::ShortcutDown]);
        let right_cmd = Modifier::RightCommand.keycode();
        assert_eq!(m.resync_keys(F_CMD, |key| key == right_cmd), [], "still down");
        assert_eq!(m.resync_keys(0, |_| false), [Action::ShortcutUp]);
        assert_eq!(m.resync_keys(0, |_| false), [], "released once");

        let mut m = Machine::new(Shortcut::parse("Control+Option+Space").unwrap());
        m.feed(RawEvent::KeyDown { keycode: 49, flags: F_CTRL | F_ALT, repeat: false }, now);
        assert_eq!(m.resync_keys(F_CTRL | F_ALT, |key| key == 49), []);
        assert_eq!(m.resync_keys(F_CTRL | F_ALT, |_| false), [Action::ShortcutUp]);
    }

    #[test]
    fn a_co_modifier_released_while_the_tap_was_off_ends_the_hold_on_resync() {
        let shift_right_cmd =
            Shortcut::Modifier { m: Modifier::RightCommand, mods: Mods { shift: true, ..Mods::default() } };
        let mut m = Machine::new(shift_right_cmd);
        let now = t0();
        let down = RawEvent::FlagsChanged {
            keycode: Modifier::RightCommand.keycode(),
            flags: R_CMD | F_CMD | L_SHIFT | F_SHIFT,
        };
        assert_eq!(m.feed(down, now).actions, [Action::ShortcutDown]);
        let right_cmd = Modifier::RightCommand.keycode();
        assert_eq!(m.resync_keys(F_CMD | F_SHIFT, |key| key == right_cmd), [], "both still down");
        assert_eq!(m.resync_keys(F_CMD, |key| key == right_cmd), [Action::ShortcutUp], "only Shift came up");
    }

    #[test]
    fn a_key_right_after_the_modifier_aborts_as_a_typing_chord() {
        let mut m = Machine::new(lone(Modifier::RightOption));
        let now = t0();
        m.feed(flags_change(Modifier::RightOption, true), now);
        let key = RawEvent::KeyDown { keycode: 14, flags: R_ALT | F_ALT, repeat: false };
        assert_eq!(m.feed(key, now + Duration::from_millis(100)).actions, [Action::ChordAbort]);
        assert_eq!(m.feed(key, now + Duration::from_millis(150)).actions, [], "only once per press");
    }

    #[test]
    fn combo_requires_exact_modifiers_swallows_and_ignores_repeats() {
        let mut m = Machine::new(Shortcut::parse("Control+Option+Space").unwrap());
        let now = t0();
        let down = |flags, repeat| RawEvent::KeyDown { keycode: 49, flags, repeat };
        assert_eq!(m.feed(down(F_CTRL, false), now), Output::default(), "missing Option");
        let out = m.feed(down(F_CTRL | F_ALT, false), now);
        assert_eq!((out.actions, out.swallow), (vec![Action::ShortcutDown], true));
        assert_eq!(m.feed(down(F_CTRL | F_ALT, true), now).actions, [], "auto-repeat");
        let up = m.feed(RawEvent::KeyUp { keycode: 49, flags: F_CTRL | F_ALT }, now);
        assert_eq!((up.actions, up.swallow), (vec![Action::ShortcutUp], true));
    }

    #[test]
    fn escape_is_reported_and_only_swallowed_when_asked() {
        let mut m = Machine::new(lone(Modifier::Fn));
        let esc = RawEvent::KeyDown { keycode: KEYCODE_ESCAPE, flags: 0, repeat: false };
        let o = m.feed(esc, t0());
        assert_eq!((o.actions, o.swallow), (vec![Action::Escape], false));
        m.swallow_escape = true;
        assert!(m.feed(esc, t0()).swallow);
        let with_cmd = RawEvent::KeyDown { keycode: KEYCODE_ESCAPE, flags: F_CMD, repeat: false };
        assert!(m.feed(with_cmd, t0()).actions.is_empty(), "Cmd+Esc is not ours");
    }

    #[test]
    fn escape_is_left_to_the_input_method_while_composing() {
        let mut m = Machine::new(lone(Modifier::Fn));
        m.swallow_escape = true;
        m.escape_to_ime = true;
        let o = m.feed(RawEvent::KeyDown { keycode: KEYCODE_ESCAPE, flags: 0, repeat: false }, t0());
        assert_eq!((o.actions, o.swallow), (vec![], false));
    }

    #[test]
    fn capture_takes_a_lone_modifier_on_release() {
        let mut m = Machine::new(lone(Modifier::Fn));
        m.begin_capture();
        let now = t0();
        let o = m.feed(flags_change(Modifier::RightCommand, true), now);
        assert!(o.swallow && o.actions.is_empty());
        let o = m.feed(flags_change(Modifier::RightCommand, false), now);
        assert_eq!(o.actions, [Action::Captured(lone(Modifier::RightCommand))]);
        assert!(!m.is_capturing());
    }

    #[test]
    fn capture_takes_a_combo_and_not_a_modifier_that_was_part_of_it() {
        let mut m = Machine::new(lone(Modifier::Fn));
        m.begin_capture();
        let now = t0();
        m.feed(flags_change(Modifier::RightCommand, true), now);
        let o = m.feed(RawEvent::KeyDown { keycode: 49, flags: F_CMD, repeat: false }, now);
        assert_eq!(
            o.actions,
            [Action::Captured(Shortcut::Combo { mods: Mods { command: true, ..Default::default() }, key: 49 })]
        );
        assert!(m.feed(flags_change(Modifier::RightCommand, false), now).actions.is_empty());
    }

    #[test]
    fn punctuation_and_unnamed_keys_can_be_captured_in_combos() {
        // JIS "@" is key code 33 (ANSI "["); 10 has no name at all (ISO section sign).
        let mut m = Machine::new(lone(Modifier::Fn));
        m.begin_capture();
        let o = m.feed(RawEvent::KeyDown { keycode: 33, flags: F_CTRL, repeat: false }, t0());
        let s = Shortcut::parse("Control+LeftBracket").unwrap();
        assert_eq!(o.actions, [Action::Captured(s)]);
        assert_eq!(s.label(Lang::Ja), "⌃ [");
        assert_eq!(s.label_with(Lang::Ja, |c| (c == 33).then(|| "@".to_string())), "⌃ @");

        m.begin_capture();
        let o = m.feed(RawEvent::KeyDown { keycode: 10, flags: F_CMD, repeat: false }, t0());
        let unnamed = Shortcut::Combo { mods: Mods { command: true, ..Default::default() }, key: 10 };
        assert_eq!(o.actions, [Action::Captured(unnamed)]);
        assert_eq!(unnamed.id(), "Command+Key10");
        assert_eq!(Shortcut::parse("Command+Key10"), Some(unnamed));
    }

    #[test]
    fn jis_mode_keys_work_alone_but_printing_keys_do_not() {
        assert_eq!(Shortcut::parse("Eisu").unwrap().id(), "Eisu");
        assert_eq!(Shortcut::parse("F13").unwrap().id(), "F13");
        assert!(Shortcut::parse("LeftBracket").is_none());
        assert!(Shortcut::parse("ForwardDelete").is_none(), "F-prefixed names are not function keys");
        let mut m = Machine::new(Shortcut::parse("Eisu").unwrap());
        let down = RawEvent::KeyDown { keycode: 102, flags: 0, repeat: false };
        assert_eq!(m.feed(down, t0()).actions, [Action::ShortcutDown]);
    }

    #[test]
    fn capture_rejects_bare_letters_and_esc_cancels() {
        let mut m = Machine::new(lone(Modifier::Fn));
        m.begin_capture();
        let a = RawEvent::KeyDown { keycode: 0, flags: 0, repeat: false };
        assert!(m.feed(a, t0()).actions.is_empty() && m.is_capturing());
        let f5 = RawEvent::KeyDown { keycode: 96, flags: 0, repeat: false };
        assert_eq!(m.feed(f5, t0()).actions, [Action::Captured(Shortcut::parse("F5").unwrap())]);
        m.begin_capture();
        let esc = RawEvent::KeyDown { keycode: KEYCODE_ESCAPE, flags: 0, repeat: false };
        assert_eq!(m.feed(esc, t0()).actions, [Action::CaptureCancelled]);
        assert!(!m.is_capturing());
    }

    #[test]
    fn capture_keeps_a_held_modifier_as_part_of_the_shortcut() {
        let mut m = Machine::new(lone(Modifier::Fn));
        m.begin_capture();
        let now = t0();
        m.feed(flags_change(Modifier::LeftControl, true), now);
        m.feed(flags_change_with(Modifier::RightOption, true, L_CTRL | F_CTRL), now);
        let o = m.feed(flags_change_with(Modifier::RightOption, false, L_CTRL | F_CTRL), now);
        assert_eq!(o.actions, []);
        assert!(m.is_capturing());
        let o = m.feed(flags_change(Modifier::LeftControl, false), now);
        let s = Shortcut::Modifier { m: Modifier::RightOption, mods: Mods { control: true, ..Default::default() } };
        assert_eq!(o.actions, [Action::Captured(s)]);
        assert!(!m.is_capturing());
        assert_eq!(s.id(), "Control+RightOption");
        assert_eq!(Shortcut::parse("Control+RightOption"), Some(s));
        assert_eq!(s.label(Lang::Ja), "⌃ 右 ⌥");
    }

    #[test]
    fn capture_is_independent_of_the_release_order() {
        let mut m = Machine::new(lone(Modifier::Fn));
        m.begin_capture();
        let now = t0();
        m.feed(flags_change(Modifier::LeftControl, true), now);
        m.feed(flags_change_with(Modifier::RightOption, true, L_CTRL | F_CTRL), now);
        let o = m.feed(flags_change_with(Modifier::LeftControl, false, R_ALT | F_ALT), now);
        assert_eq!(o.actions, []);
        assert!(m.is_capturing());
        let o = m.feed(flags_change(Modifier::RightOption, false), now);
        assert_eq!(
            o.actions,
            [Action::Captured(Shortcut::Modifier {
                m: Modifier::RightOption,
                mods: Mods { control: true, ..Default::default() }
            })]
        );
    }

    #[test]
    fn modifier_shortcut_with_co_modifiers_needs_all_of_them() {
        let mut m = Machine::new(Shortcut::parse("Control+RightOption").unwrap());
        let now = t0();
        assert_eq!(m.feed(flags_change(Modifier::RightOption, true), now).actions, [], "co-modifier missing");
        assert_eq!(
            m.feed(flags_change_with(Modifier::LeftControl, true, R_ALT | F_ALT), now).actions,
            [Action::ShortcutDown]
        );
        assert_eq!(
            m.feed(flags_change_with(Modifier::LeftControl, false, R_ALT | F_ALT), now).actions,
            [Action::ShortcutUp]
        );
        assert_eq!(
            m.feed(flags_change_with(Modifier::LeftControl, true, R_ALT | F_ALT | L_SHIFT | F_SHIFT), now).actions,
            []
        );
        assert_eq!(m.feed(flags_change_with(Modifier::LeftControl, false, R_ALT | F_ALT), now).actions, []);
        assert_eq!(
            m.feed(flags_change_with(Modifier::LeftControl, true, R_ALT | F_ALT), now).actions,
            [Action::ShortcutDown]
        );
        assert_eq!(m.feed(flags_change(Modifier::RightOption, false), now).actions, [Action::ShortcutUp]);
    }

    fn two(main: &str, command: &str) -> Machine {
        let mut m = Machine::new(Shortcut::parse(main).unwrap());
        m.set_command_shortcut(Some(Shortcut::parse(command).unwrap()));
        m
    }

    #[test]
    fn command_shortcut_emits_its_own_down_and_up() {
        let mut m = two("RightOption", "RightCommand");
        let now = t0();
        assert_eq!(m.feed(flags_change(Modifier::RightCommand, true), now).actions, [Action::CommandDown]);
        assert_eq!(m.feed(flags_change(Modifier::RightCommand, true), now).actions, [], "no duplicate down");
        assert_eq!(m.feed(flags_change(Modifier::RightCommand, false), now).actions, [Action::CommandUp]);
        assert_eq!(m.feed(flags_change(Modifier::RightOption, true), now).actions, [Action::ShortcutDown]);
        assert_eq!(m.feed(flags_change(Modifier::RightOption, false), now).actions, [Action::ShortcutUp]);
    }

    #[test]
    fn no_command_shortcut_means_no_command_actions() {
        let mut m = Machine::new(lone(Modifier::RightOption));
        let primary = lone(Modifier::RightOption);
        let alternate = Shortcut::parse("F9");
        let now = t0();
        let _ = m.set_shortcuts(primary, Some(lone(Modifier::RightCommand)), None, alternate, None);
        assert_eq!(
            m.feed(RawEvent::KeyDown { keycode: 101, flags: 0, repeat: false }, now).actions,
            [Action::CommandDown]
        );
        assert_eq!(m.feed(RawEvent::KeyUp { keycode: 101, flags: 0 }, now).actions, [Action::CommandUp]);
        m.set_command_shortcut(None);
        assert!(m.feed(flags_change(Modifier::RightCommand, true), now).actions.is_empty());
        assert!(m.feed(RawEvent::KeyDown { keycode: 101, flags: 0, repeat: false }, now).actions.is_empty());
    }

    #[test]
    fn the_same_shortcut_for_both_goes_to_the_main_one() {
        let mut m = two("RightOption", "RightOption");
        let now = t0();
        assert_eq!(m.feed(flags_change(Modifier::RightOption, true), now).actions, [Action::ShortcutDown]);
        assert_eq!(m.feed(flags_change(Modifier::RightOption, false), now).actions, [Action::ShortcutUp]);

        let mut m = two("Control+Option+Space", "Control+Option+Space");
        let down = RawEvent::KeyDown { keycode: 49, flags: F_CTRL | F_ALT, repeat: false };
        assert_eq!(m.feed(down, now).actions, [Action::ShortcutDown]);
        let up = RawEvent::KeyUp { keycode: 49, flags: F_CTRL | F_ALT };
        assert_eq!(m.feed(up, now).actions, [Action::ShortcutUp]);
    }

    #[test]
    fn making_the_main_shortcut_equal_to_the_command_one_releases_the_command_one() {
        let mut m = two("RightOption", "RightCommand");
        let now = t0();
        m.feed(flags_change(Modifier::RightCommand, true), now);
        m.set_shortcut(lone(Modifier::RightCommand));
        assert_eq!(m.feed(flags_change(Modifier::RightCommand, false), now).actions, []);
        assert_eq!(m.feed(flags_change(Modifier::RightCommand, true), now).actions, [Action::ShortcutDown]);
    }

    #[test]
    fn an_independent_shortcut_can_press_while_another_key_is_held() {
        let now = t0();
        let mut m = two("Control+Option+Space", "Control+Option+Return");
        let down = |key| RawEvent::KeyDown { keycode: key, flags: F_CTRL | F_ALT, repeat: false };
        let up = |key| RawEvent::KeyUp { keycode: key, flags: F_CTRL | F_ALT };
        assert_eq!(m.feed(down(36), now).actions, [Action::CommandDown]);
        assert_eq!(m.feed(down(49), now).actions, [Action::ShortcutDown]);
        let out = m.feed(up(36), now);
        assert!(out.actions.is_empty() && out.swallow, "the earlier release no longer controls recording");
        assert_eq!(m.feed(up(49), now).actions, [Action::ShortcutUp]);
    }

    #[test]
    fn both_secondary_keys_press_release_and_stop_across_rows() {
        let mut m = shift_variant();
        assert_eq!(
            m.set_shortcuts(
                Shortcut::parse("RightCommand").unwrap(),
                Shortcut::parse("Shift+RightCommand"),
                Shortcut::parse("F8"),
                Shortcut::parse("Control+F9"),
                None,
            ),
            None
        );
        let now = t0();
        let press = |keycode, flags| RawEvent::KeyDown { keycode, flags, repeat: false };
        let release = |keycode, flags| RawEvent::KeyUp { keycode, flags };
        assert_eq!(m.feed(press(100, 0), now).actions, [Action::SecondaryShortcutDown]);
        assert_eq!(m.feed(release(100, 0), now).actions, [Action::ShortcutUp]);
        assert_eq!(m.feed(press(101, F_CTRL), now).actions, [Action::CommandDown]);
        assert_eq!(m.feed(press(100, 0), now).actions, [Action::SecondaryShortcutDown]);
        assert!(m.feed(release(101, F_CTRL), now).actions.is_empty());
        assert_eq!(m.feed(release(100, 0), now).actions, [Action::ShortcutUp]);

        assert_eq!(m.feed(press(100, 0), now).actions, [Action::SecondaryShortcutDown]);
        assert_eq!(
            m.set_shortcuts(
                Shortcut::parse("RightCommand").unwrap(),
                Shortcut::parse("Shift+RightCommand"),
                None,
                Shortcut::parse("Control+F9"),
                None,
            ),
            Some(Action::ShortcutUp)
        );
        assert!(m.feed(release(100, 0), now).actions.is_empty());
    }

    #[test]
    fn a_secondary_modifier_has_its_own_typing_window_and_cannot_hand_over() {
        let mut m = shift_variant();
        assert_eq!(
            m.set_shortcuts(
                Shortcut::parse("RightCommand").unwrap(),
                Shortcut::parse("Shift+RightCommand"),
                Shortcut::parse("RightOption"),
                Shortcut::parse("Shift+RightOption"),
                None,
            ),
            None
        );
        let now = t0();
        let quick = now + Duration::from_millis(100);
        assert_eq!(m.feed(flags_change(Modifier::RightOption, true), now).actions, [Action::SecondaryShortcutDown]);
        let shifted = flags_change_with(Modifier::LeftShift, true, R_ALT | F_ALT);
        assert!(m.feed(shifted, quick).actions.is_empty());
        let typing = RawEvent::KeyDown { keycode: 14, flags: R_ALT | F_ALT | L_SHIFT | F_SHIFT, repeat: false };
        assert_eq!(m.feed(typing, quick).actions, [Action::ChordAbort]);
        assert!(m.feed(typing, quick).actions.is_empty());
        assert_eq!(m.feed(flags_change(Modifier::RightOption, false), quick).actions, [Action::ShortcutUp]);

        assert_eq!(m.feed(flags_change(Modifier::RightOption, true), now).actions, [Action::SecondaryShortcutDown]);
        assert!(m.feed(typing, now + Duration::from_millis(400)).actions.is_empty());
    }

    #[test]
    fn a_modifier_added_after_the_chord_window_is_ignored_by_a_held_shortcut() {
        let mut m = two("RightOption", "Control+RightOption");
        let now = t0();
        assert_eq!(m.feed(flags_change(Modifier::RightOption, true), now).actions, [Action::ShortcutDown]);
        let with_control = flags_change_with(Modifier::LeftControl, true, R_ALT | F_ALT);
        let late = now + Duration::from_millis(500);
        assert_eq!(m.feed(with_control, late).actions, [], "no handover, no second press");
        // Lifting the late modifier changes nothing, and the trigger key still ends the press.
        assert_eq!(m.feed(flags_change_with(Modifier::LeftControl, false, R_ALT | F_ALT), late).actions, []);
        assert_eq!(m.feed(flags_change(Modifier::RightOption, false), late).actions, [Action::ShortcutUp]);

        // Releasing the trigger key first ends the press too, and the modifier still held starts nothing.
        m.feed(flags_change(Modifier::RightOption, true), now);
        m.feed(with_control, late);
        let trigger_up = flags_change_with(Modifier::RightOption, false, L_CTRL | F_CTRL);
        assert_eq!(m.feed(trigger_up, late).actions, [Action::ShortcutUp]);
        assert_eq!(m.feed(flags_change(Modifier::LeftControl, false), late).actions, []);
    }

    #[test]
    fn a_modifier_added_right_after_the_main_one_hands_its_press_over_to_the_command_shortcut() {
        let mut m = two("RightOption", "Control+RightOption");
        let now = t0();
        m.feed(flags_change(Modifier::RightOption, true), now);
        let with_control = flags_change_with(Modifier::LeftControl, true, R_ALT | F_ALT);
        let quick = now + Duration::from_millis(100);
        assert_eq!(m.feed(with_control, quick).actions, [Action::ShortcutToCommand]);
        assert_eq!(m.feed(flags_change(Modifier::RightOption, false), quick).actions, [Action::CommandUp]);

        // A quick release alone is still a plain release.
        m.feed(flags_change(Modifier::RightOption, true), now);
        assert_eq!(m.feed(flags_change(Modifier::RightOption, false), quick).actions, [Action::ShortcutUp]);
    }

    /// Dictation on right ⌘, a command shortcut on Shift plus the same key.
    fn shift_variant() -> Machine {
        two("RightCommand", "Shift+RightCommand")
    }

    #[test]
    fn shift_plus_a_lone_modifier_starts_the_command_whichever_key_goes_down_first() {
        let shift_down = flags_change(Modifier::LeftShift, true);
        let with_shift = |m, down| flags_change_with(m, down, L_SHIFT | F_SHIFT);
        let now = t0();

        let mut m = shift_variant();
        assert_eq!(m.feed(shift_down, now).actions, []);
        assert_eq!(m.feed(with_shift(Modifier::RightCommand, true), now).actions, [Action::CommandDown]);
        assert_eq!(m.feed(with_shift(Modifier::RightCommand, false), now).actions, [Action::CommandUp]);
        assert_eq!(m.feed(flags_change(Modifier::LeftShift, false), now).actions, []);

        // Right ⌘ first, Shift a moment later: the press the dictation shortcut took is handed over, with no abort.
        let quick = now + Duration::from_millis(100);
        assert_eq!(m.feed(flags_change(Modifier::RightCommand, true), now).actions, [Action::ShortcutDown]);
        let shift_after = flags_change_with(Modifier::LeftShift, true, R_CMD | F_CMD);
        assert_eq!(m.feed(shift_after, quick).actions, [Action::ShortcutToCommand]);
        assert_eq!(m.feed(flags_change(Modifier::RightCommand, false), quick).actions, [Action::CommandUp]);
    }

    #[test]
    fn a_handed_over_press_ends_the_same_way_whichever_key_is_released_first() {
        let now = t0();
        let quick = now + Duration::from_millis(100);
        let shift_after = flags_change_with(Modifier::LeftShift, true, R_CMD | F_CMD);

        let mut m = shift_variant();
        m.feed(flags_change(Modifier::RightCommand, true), now);
        assert_eq!(m.feed(shift_after, quick).actions, [Action::ShortcutToCommand]);
        let lifted = flags_change_with(Modifier::LeftShift, false, R_CMD | F_CMD);
        assert_eq!(m.feed(lifted, quick).actions, [Action::CommandUp], "Shift first");
        assert_eq!(m.feed(flags_change(Modifier::RightCommand, false), quick).actions, []);

        m.feed(flags_change(Modifier::RightCommand, true), now);
        m.feed(shift_after, quick);
        let cmd_up = flags_change_with(Modifier::RightCommand, false, L_SHIFT | F_SHIFT);
        assert_eq!(m.feed(cmd_up, quick).actions, [Action::CommandUp], "right ⌘ first");
        assert_eq!(m.feed(flags_change(Modifier::LeftShift, false), quick).actions, []);
    }

    #[test]
    fn shift_added_after_the_chord_window_does_not_touch_the_dictation_press() {
        let now = t0();
        let late = now + Duration::from_millis(600);
        let mut m = shift_variant();
        assert_eq!(m.feed(flags_change(Modifier::RightCommand, true), now).actions, [Action::ShortcutDown]);
        let shift_after = flags_change_with(Modifier::LeftShift, true, R_CMD | F_CMD);
        assert_eq!(m.feed(shift_after, late).actions, []);
        assert_eq!(m.feed(flags_change_with(Modifier::LeftShift, false, R_CMD | F_CMD), late).actions, []);
        assert_eq!(m.feed(flags_change(Modifier::RightCommand, false), late).actions, [Action::ShortcutUp]);
    }

    #[test]
    fn the_command_shortcut_hands_over_to_a_dictation_shortcut_that_adds_modifiers() {
        let mut m = two("Control+RightOption", "RightOption");
        let now = t0();
        assert_eq!(m.feed(flags_change(Modifier::RightOption, true), now).actions, [Action::CommandDown]);
        let with_control = flags_change_with(Modifier::LeftControl, true, R_ALT | F_ALT);
        assert_eq!(m.feed(with_control, now + Duration::from_millis(100)).actions, [Action::CommandToShortcut]);
        assert_eq!(m.feed(flags_change(Modifier::RightOption, false), now).actions, [Action::ShortcutUp]);
    }

    #[test]
    fn a_key_after_a_handed_over_press_still_counts_as_typing_within_the_window() {
        let now = t0();
        let mut m = shift_variant();
        m.feed(flags_change(Modifier::RightCommand, true), now);
        let shift_after = flags_change_with(Modifier::LeftShift, true, R_CMD | F_CMD);
        m.feed(shift_after, now + Duration::from_millis(100));
        let key = RawEvent::KeyDown { keycode: 14, flags: R_CMD | F_CMD | L_SHIFT | F_SHIFT, repeat: false };
        assert_eq!(m.feed(key, now + Duration::from_millis(200)).actions, [Action::ChordAbort]);
    }

    #[test]
    fn lifting_shift_first_ends_the_command_without_starting_a_dictation() {
        let now = t0();
        let mut m = shift_variant();
        m.feed(flags_change(Modifier::LeftShift, true), now);
        let with_shift = flags_change_with(Modifier::RightCommand, true, L_SHIFT | F_SHIFT);
        assert_eq!(m.feed(with_shift, now).actions, [Action::CommandDown]);
        let lifted = flags_change_with(Modifier::LeftShift, false, R_CMD | F_CMD);
        assert_eq!(m.feed(lifted, now).actions, [Action::CommandUp], "Right ⌘ alone does not start the main shortcut");
        assert_eq!(m.feed(flags_change(Modifier::RightCommand, false), now).actions, []);
        assert_eq!(m.feed(flags_change(Modifier::RightCommand, true), now).actions, [Action::ShortcutDown]);
    }

    #[test]
    fn shift_plus_a_key_combo_is_told_apart_from_the_same_combo_without_shift() {
        let mut m = two("Control+Option+Space", "Control+Option+Shift+Space");
        let now = t0();
        let down = |flags| RawEvent::KeyDown { keycode: 49, flags, repeat: false };
        let up = |flags| RawEvent::KeyUp { keycode: 49, flags };
        let out = m.feed(down(F_CTRL | F_ALT | F_SHIFT), now);
        assert_eq!((out.actions, out.swallow), (vec![Action::CommandDown], true));
        assert_eq!(m.feed(up(F_CTRL | F_ALT | F_SHIFT), now).actions, [Action::CommandUp]);
        assert_eq!(m.feed(down(F_CTRL | F_ALT), now).actions, [Action::ShortcutDown]);
        assert_eq!(m.feed(up(F_CTRL | F_ALT), now).actions, [Action::ShortcutUp]);
    }

    #[test]
    fn capture_takes_shift_with_a_lone_modifier_or_a_key() {
        let mut m = Machine::new(lone(Modifier::Fn));
        let now = t0();
        m.begin_capture();
        m.feed(flags_change(Modifier::LeftShift, true), now);
        m.feed(flags_change_with(Modifier::RightCommand, true, L_SHIFT | F_SHIFT), now);
        m.feed(flags_change_with(Modifier::RightCommand, false, L_SHIFT | F_SHIFT), now);
        let o = m.feed(flags_change(Modifier::LeftShift, false), now);
        let captured = Shortcut::parse("Shift+RightCommand").unwrap();
        assert_eq!(o.actions, [Action::Captured(captured)]);

        m.begin_capture();
        let o = m.feed(RawEvent::KeyDown { keycode: 96, flags: F_SHIFT, repeat: false }, now);
        assert_eq!(o.actions, [Action::Captured(Shortcut::parse("Shift+F5").unwrap())]);
        m.begin_capture();
        let o = m.feed(RawEvent::KeyDown { keycode: 49, flags: F_SHIFT, repeat: false }, now);
        assert_eq!(o.actions, [Action::Captured(Shortcut::parse("Shift+Space").unwrap())]);
    }

    #[test]
    fn command_combo_requires_exact_modifiers_swallows_and_ignores_repeats() {
        let mut m = two("RightOption", "Control+Option+Space");
        let now = t0();
        let down = |flags, repeat| RawEvent::KeyDown { keycode: 49, flags, repeat };
        assert_eq!(m.feed(down(F_CTRL, false), now), Output::default(), "missing Option");
        let out = m.feed(down(F_CTRL | F_ALT, false), now);
        assert_eq!((out.actions, out.swallow), (vec![Action::CommandDown], true));
        assert_eq!(m.feed(down(F_CTRL | F_ALT, true), now).actions, [], "auto-repeat");
        let up = m.feed(RawEvent::KeyUp { keycode: 49, flags: F_CTRL | F_ALT }, now);
        assert_eq!((up.actions, up.swallow), (vec![Action::CommandUp], true));
    }

    #[test]
    fn a_key_right_after_the_command_modifier_aborts_as_a_typing_chord() {
        let mut m = two("Control+Option+Space", "RightOption");
        let now = t0();
        m.feed(flags_change(Modifier::RightOption, true), now);
        let key = RawEvent::KeyDown { keycode: 14, flags: R_ALT | F_ALT, repeat: false };
        assert_eq!(m.feed(key, now + Duration::from_millis(100)).actions, [Action::ChordAbort]);
        assert_eq!(m.feed(key, now + Duration::from_millis(150)).actions, [], "only once per press");
        assert_eq!(m.feed(flags_change(Modifier::RightOption, false), now).actions, [Action::CommandUp]);
    }

    #[test]
    fn a_late_key_after_the_command_modifier_is_not_a_chord() {
        let mut m = two("RightOption", "RightCommand");
        let now = t0();
        m.feed(flags_change(Modifier::RightCommand, true), now);
        let key = RawEvent::KeyDown { keycode: 14, flags: R_CMD | F_CMD, repeat: false };
        assert_eq!(m.feed(key, now + Duration::from_millis(500)).actions, []);
    }

    fn three(main: &str, command: &str, tools: &str) -> Machine {
        let mut m = two(main, command);
        m.set_tools_shortcut(Some(Shortcut::parse(tools).unwrap()));
        m
    }

    #[test]
    fn the_tools_combo_fires_once_on_its_key_down_and_swallows_its_key() {
        let mut m = three("RightOption", "RightCommand", "Control+Option+Space");
        let now = t0();
        let down = |flags, repeat| RawEvent::KeyDown { keycode: 49, flags, repeat };
        assert_eq!(m.feed(down(F_CTRL, false), now).actions, [], "missing Option");
        let out = m.feed(down(F_CTRL | F_ALT, false), now);
        assert_eq!((out.actions, out.swallow), (vec![Action::ToolsPressed], true));
        let repeat = m.feed(down(F_CTRL | F_ALT, true), now);
        assert_eq!((repeat.actions, repeat.swallow), (vec![], true), "auto-repeat neither fires nor leaks");
        let up = m.feed(RawEvent::KeyUp { keycode: 49, flags: F_CTRL | F_ALT }, now);
        assert_eq!((up.actions, up.swallow), (vec![], true), "the key up is ours and fires nothing");
        assert_eq!(m.feed(down(F_CTRL | F_ALT, false), now).actions, [Action::ToolsPressed], "a new press fires again");
    }

    #[test]
    fn the_default_tools_combo_does_not_start_the_default_dictation_shortcut_when_control_comes_first() {
        let mut m = three("RightOption", "Shift+RightOption", "Control+Option+T");
        let now = t0();
        assert_eq!(m.feed(flags_change(Modifier::LeftControl, true), now).actions, []);
        let option = flags_change_with(Modifier::RightOption, true, L_CTRL | F_CTRL);
        assert_eq!(m.feed(option, now).actions, [], "right Option next to a held Control is not the lone shortcut");
        let key = RawEvent::KeyDown { keycode: 17, flags: F_CTRL | F_ALT | R_ALT | L_CTRL, repeat: false };
        let out = m.feed(key, now);
        assert_eq!((out.actions, out.swallow), (vec![Action::ToolsPressed], true));
    }

    #[test]
    fn a_tools_modifier_fires_on_release_and_not_when_a_key_joined_it() {
        let mut m = three("RightOption", "RightCommand", "LeftOption");
        let now = t0();
        let down = m.feed(flags_change(Modifier::LeftOption, true), now);
        assert_eq!((down.actions, down.swallow), (vec![], false), "no down event, and nothing swallowed");
        assert_eq!(m.feed(flags_change(Modifier::LeftOption, false), now).actions, [Action::ToolsPressed]);

        // A key during the press makes it typing: the release fires nothing.
        m.feed(flags_change(Modifier::LeftOption, true), now);
        let key = RawEvent::KeyDown { keycode: 14, flags: L_ALT | F_ALT, repeat: false };
        m.feed(key, now + Duration::from_millis(100));
        let up = m.feed(flags_change(Modifier::LeftOption, false), now + Duration::from_millis(150));
        assert_eq!((up.actions, up.swallow), (vec![], false), "a typing chord is not a Tools press");
    }

    #[test]
    fn a_tools_shortcut_that_is_the_dictation_or_command_one_never_fires() {
        let now = t0();
        let mut m = three("RightOption", "RightCommand", "RightOption");
        assert_eq!(m.feed(flags_change(Modifier::RightOption, true), now).actions, [Action::ShortcutDown]);
        assert_eq!(m.feed(flags_change(Modifier::RightOption, false), now).actions, [Action::ShortcutUp]);

        let mut m = three("Fn", "RightCommand", "RightCommand");
        assert_eq!(m.feed(flags_change(Modifier::RightCommand, true), now).actions, [Action::CommandDown]);
        assert_eq!(m.feed(flags_change(Modifier::RightCommand, false), now).actions, [Action::CommandUp]);

        let mut m = three("Control+Option+Space", "RightCommand", "Control+Option+Space");
        let down = RawEvent::KeyDown { keycode: 49, flags: F_CTRL | F_ALT, repeat: false };
        assert_eq!(m.feed(down, now).actions, [Action::ShortcutDown], "the dictation combo keeps its press");

        // Given a shortcut of its own, the same machine fires again.
        m.set_tools_shortcut(Some(Shortcut::parse("LeftOption").unwrap()));
        assert_eq!(m.feed(flags_change(Modifier::LeftOption, true), now).actions, []);
        assert_eq!(m.feed(flags_change(Modifier::LeftOption, false), now).actions, [Action::ToolsPressed]);
    }

    fn mouse_down(button: i64, flags: u64) -> RawEvent {
        RawEvent::MouseDown { button, flags }
    }

    fn mouse_up(button: i64, flags: u64) -> RawEvent {
        RawEvent::MouseUp { button, flags }
    }

    const MOUSE3: i64 = 2;
    const MOUSE4: i64 = 3;
    const MOUSE5: i64 = 4;

    fn fired(out: Output) -> (Vec<Action>, bool) {
        (out.actions, out.swallow)
    }

    #[test]
    fn a_bare_mouse_button_presses_and_releases_and_swallows_both() {
        let mut m = Machine::new(Shortcut::parse("Mouse4").unwrap());
        let now = t0();
        assert_eq!(fired(m.feed(mouse_down(MOUSE4, 0), now)), (vec![Action::ShortcutDown], true));
        assert_eq!(fired(m.feed(mouse_down(MOUSE4, 0), now)), (vec![], true), "no second press while held");
        assert_eq!(fired(m.feed(mouse_up(MOUSE4, 0), now)), (vec![Action::ShortcutUp], true));
        assert_eq!(fired(m.feed(mouse_up(MOUSE4, 0), now)), (vec![], false), "an up whose down was not ours");
        assert_eq!(fired(m.feed(mouse_down(MOUSE4, 0), now)), (vec![Action::ShortcutDown], true), "a new press");
    }

    #[test]
    fn a_mouse_shortcut_with_modifiers_needs_exactly_them() {
        let mut m = Machine::new(Shortcut::parse("Shift+Mouse4").unwrap());
        let now = t0();
        assert_eq!(m.feed(mouse_down(MOUSE4, 0), now), Output::default(), "Shift missing");
        assert_eq!(m.feed(mouse_up(MOUSE4, 0), now), Output::default());
        assert_eq!(m.feed(mouse_down(MOUSE4, F_SHIFT | F_CMD), now), Output::default(), "Command extra");
        assert_eq!(m.feed(mouse_up(MOUSE4, F_SHIFT | F_CMD), now), Output::default());
        assert_eq!(fired(m.feed(mouse_down(MOUSE4, L_SHIFT | F_SHIFT), now)), (vec![Action::ShortcutDown], true));
        // Lifting Shift before the button does not end the press; the button up does, as with a combo.
        assert!(m.feed(flags_change(Modifier::LeftShift, false), now).actions.is_empty());
        assert_eq!(fired(m.feed(mouse_up(MOUSE4, 0), now)), (vec![Action::ShortcutUp], true));
    }

    #[test]
    fn the_left_right_and_unbound_buttons_never_match_and_pass_through() {
        let now = t0();
        let mut m = Machine::new(Shortcut::parse("Mouse4").unwrap());
        let _ = m.set_shortcuts(
            Shortcut::parse("Mouse4").unwrap(),
            Shortcut::parse("Shift+Mouse4"),
            Shortcut::parse("Mouse3"),
            Shortcut::parse("Mouse5"),
            None,
        );
        for button in [0, 1, 5, 6, -1] {
            assert_eq!(m.feed(mouse_down(button, 0), now), Output::default(), "{button}");
            assert_eq!(m.feed(mouse_up(button, 0), now), Output::default(), "{button}");
        }

        let mut m = Machine::new(lone(Modifier::RightOption));
        for button in [MOUSE3, MOUSE4, MOUSE5] {
            assert_eq!(m.feed(mouse_down(button, 0), now), Output::default(), "browser back and forward stay");
            assert_eq!(m.feed(mouse_up(button, 0), now), Output::default());
        }
    }

    #[test]
    fn a_click_during_a_held_lone_modifier_is_no_typing_chord() {
        let mut m = Machine::new(lone(Modifier::RightOption));
        let now = t0();
        let quick = now + Duration::from_millis(100);
        assert_eq!(m.feed(flags_change(Modifier::RightOption, true), now).actions, [Action::ShortcutDown]);
        for button in [0, 1, MOUSE3, MOUSE4, MOUSE5] {
            assert_eq!(m.feed(mouse_down(button, R_ALT | F_ALT), quick), Output::default(), "{button}");
            assert_eq!(m.feed(mouse_up(button, R_ALT | F_ALT), quick), Output::default(), "{button}");
        }
        // The typing window is untouched: a key inside it still aborts.
        let key = RawEvent::KeyDown { keycode: 14, flags: R_ALT | F_ALT, repeat: false };
        assert_eq!(m.feed(key, quick).actions, [Action::ChordAbort]);
        assert_eq!(m.feed(flags_change(Modifier::RightOption, false), quick).actions, [Action::ShortcutUp]);

        // A Tools modifier tap stays armed through a click it does not own.
        let mut m = three("RightOption", "RightCommand", "LeftOption");
        m.feed(flags_change(Modifier::LeftOption, true), now);
        assert_eq!(m.feed(mouse_down(MOUSE4, L_ALT | F_ALT), quick), Output::default());
        assert_eq!(m.feed(flags_change(Modifier::LeftOption, false), quick).actions, [Action::ToolsPressed]);
    }

    #[test]
    fn a_matched_click_turns_a_tools_modifier_press_into_no_tap() {
        let mut m = three("RightOption", "Option+Mouse4", "LeftOption");
        let now = t0();
        m.feed(flags_change(Modifier::LeftOption, true), now);
        let click = (mouse_down(MOUSE4, L_ALT | F_ALT), mouse_up(MOUSE4, L_ALT | F_ALT));
        assert_eq!(fired(m.feed(click.0, now)), (vec![Action::CommandDown], true));
        assert_eq!(fired(m.feed(click.1, now)), (vec![Action::CommandUp], true));
        let up = m.feed(flags_change(Modifier::LeftOption, false), now);
        assert_eq!(fired(up), (vec![], false), "the Option press was part of the mouse shortcut");

        // An unmatched click still leaves the tap armed.
        m.feed(flags_change(Modifier::LeftOption, true), now);
        assert_eq!(m.feed(mouse_down(MOUSE5, L_ALT | F_ALT), now), Output::default());
        assert_eq!(m.feed(mouse_up(MOUSE5, L_ALT | F_ALT), now), Output::default());
        assert_eq!(m.feed(flags_change(Modifier::LeftOption, false), now).actions, [Action::ToolsPressed]);
    }

    #[test]
    fn a_secondary_mouse_button_works_next_to_a_primary_modifier() {
        let mut m = shift_variant();
        assert_eq!(
            m.set_shortcuts(
                Shortcut::parse("RightOption").unwrap(),
                Shortcut::parse("Shift+RightOption"),
                Shortcut::parse("Mouse4"),
                Shortcut::parse("Mouse5"),
                None,
            ),
            None
        );
        let now = t0();
        assert_eq!(fired(m.feed(mouse_down(MOUSE4, 0), now)), (vec![Action::SecondaryShortcutDown], true));
        assert_eq!(fired(m.feed(mouse_up(MOUSE4, 0), now)), (vec![Action::ShortcutUp], true));
        assert_eq!(fired(m.feed(mouse_down(MOUSE5, 0), now)), (vec![Action::CommandDown], true));
        assert_eq!(fired(m.feed(mouse_up(MOUSE5, 0), now)), (vec![Action::CommandUp], true));
        assert_eq!(m.feed(flags_change(Modifier::RightOption, true), now).actions, [Action::ShortcutDown]);
        assert_eq!(m.feed(flags_change(Modifier::RightOption, false), now).actions, [Action::ShortcutUp]);

        // The held Option is part of the click's modifiers, so the bare button does not match.
        m.feed(flags_change(Modifier::RightOption, true), now);
        let late = now + Duration::from_millis(500);
        assert_eq!(fired(m.feed(mouse_down(MOUSE4, R_ALT | F_ALT), late)), (vec![], false), "Option is extra");
        assert_eq!(fired(m.feed(mouse_up(MOUSE4, R_ALT | F_ALT), late)), (vec![], false));
        assert_eq!(m.feed(flags_change(Modifier::RightOption, false), late).actions, [Action::ShortcutUp]);

        // A button that does match is a press of its own, as an independent combo is: the earlier release then no
        // longer ends the run.
        let mut m = two("RightOption", "Shift+RightOption");
        let _ = m.set_shortcuts(
            Shortcut::parse("RightOption").unwrap(),
            Shortcut::parse("Shift+RightOption"),
            Shortcut::parse("Option+Mouse4"),
            None,
            None,
        );
        m.feed(flags_change(Modifier::RightOption, true), now);
        assert_eq!(fired(m.feed(mouse_down(MOUSE4, R_ALT | F_ALT), late)), (vec![Action::SecondaryShortcutDown], true));
        assert!(m.feed(flags_change(Modifier::RightOption, false), late).actions.is_empty());
        assert_eq!(m.feed(mouse_up(MOUSE4, 0), late).actions, [Action::ShortcutUp]);
    }

    #[test]
    fn a_mouse_dictation_shortcut_and_its_shift_command_are_told_apart_without_handover() {
        let dictation = Shortcut::parse("Mouse4").unwrap();
        let mut m = Machine::new(dictation);
        m.set_command_shortcut(dictation.with_shift());
        let now = t0();
        let shift = L_SHIFT | F_SHIFT;
        assert_eq!(fired(m.feed(mouse_down(MOUSE4, shift), now)), (vec![Action::CommandDown], true));
        assert_eq!(fired(m.feed(mouse_up(MOUSE4, shift), now)), (vec![Action::CommandUp], true));
        assert_eq!(fired(m.feed(mouse_down(MOUSE4, 0), now)), (vec![Action::ShortcutDown], true));
        // Shift right after the button neither hands the press over nor starts a second one.
        let shift_down = flags_change(Modifier::LeftShift, true);
        assert!(m.feed(shift_down, now + Duration::from_millis(50)).actions.is_empty());
        assert_eq!(fired(m.feed(mouse_up(MOUSE4, shift), now)), (vec![Action::ShortcutUp], true));
    }

    #[test]
    fn a_mouse_tools_shortcut_fires_once_on_its_button_down() {
        let mut m = three("RightOption", "RightCommand", "Mouse5");
        let now = t0();
        assert_eq!(fired(m.feed(mouse_down(MOUSE5, 0), now)), (vec![Action::ToolsPressed], true));
        assert_eq!(fired(m.feed(mouse_up(MOUSE5, 0), now)), (vec![], true), "the up is ours and fires nothing");
        assert_eq!(fired(m.feed(mouse_down(MOUSE5, F_CMD), now)), (vec![], false), "other modifiers");
        assert_eq!(fired(m.feed(mouse_up(MOUSE5, F_CMD), now)), (vec![], false));
        assert_eq!(m.feed(mouse_down(MOUSE5, 0), now).actions, [Action::ToolsPressed], "a new press fires again");
    }

    #[test]
    fn a_mouse_button_up_missed_while_the_tap_was_off_is_recovered_on_resync() {
        let mut m = three("Mouse4", "Shift+Mouse4", "Mouse5");
        let now = t0();
        m.feed(mouse_down(MOUSE4, 0), now);
        m.feed(mouse_down(MOUSE5, 0), now);
        let held = |b: MouseButton| matches!(b, MouseButton::Mouse4 | MouseButton::Mouse5);
        assert_eq!(m.resync(0, |_| false, held), [], "still down");
        assert_eq!(m.resync(0, |_| false, |_| false), [Action::ShortcutUp]);
        assert_eq!(m.resync(0, |_| false, |_| false), [], "released once");
        assert_eq!(m.feed(mouse_up(MOUSE4, 0), now), Output::default(), "no longer ours");
        assert_eq!(m.feed(mouse_up(MOUSE5, 0), now), Output::default(), "the Tools button was released too");
        assert_eq!(fired(m.feed(mouse_down(MOUSE4, 0), now)), (vec![Action::ShortcutDown], true), "a new press");
    }

    #[test]
    fn capture_ignores_mouse_buttons_and_lets_them_through() {
        let mut m = Machine::new(lone(Modifier::Fn));
        m.begin_capture();
        let now = t0();
        for button in [0, 1, MOUSE3, MOUSE4, MOUSE5] {
            assert_eq!(m.feed(mouse_down(button, F_SHIFT), now), Output::default(), "{button}");
            assert_eq!(m.feed(mouse_up(button, F_SHIFT), now), Output::default(), "{button}");
            assert!(m.is_capturing());
        }
        // A click during a modifier press leaves the modifier as the captured shortcut.
        m.feed(flags_change(Modifier::RightCommand, true), now);
        assert_eq!(m.feed(mouse_down(MOUSE4, R_CMD | F_CMD), now), Output::default());
        assert_eq!(m.feed(mouse_up(MOUSE4, R_CMD | F_CMD), now), Output::default());
        let o = m.feed(flags_change(Modifier::RightCommand, false), now);
        assert_eq!(o.actions, [Action::Captured(lone(Modifier::RightCommand))]);
    }
}
