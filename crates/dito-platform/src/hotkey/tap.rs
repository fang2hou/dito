//! `CGEventTap` source feeding the shortcut [`Machine`]. An active (event-suppressing) session
//! tap needs Accessibility; Input Monitoring is only for listen-only taps, which we never use.
//! Besides key events the tap sees the other mouse buttons (middle and side), never the left
//! or right one, and passes on every click the machine does not take.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use core_foundation::runloop::{CFRunLoop, kCFRunLoopCommonModes, kCFRunLoopDefaultMode};
use core_graphics::event::{
    CGEvent, CGEventTap, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement, CGEventTapProxy, CGEventType,
    CallbackResult, EventField,
};

use super::{Action, Machine, MouseButton, RawEvent, SYNTHETIC_EVENT_MARK, Shortcut};

#[derive(Debug, thiserror::Error)]
pub enum HotkeyError {
    #[error("the event tap could not be created; Accessibility must be allowed")]
    PermissionDenied,
    #[error("hotkey thread failed to start: {0}")]
    Thread(String),
}

/// Dropping it stops the thread.
pub struct HotkeyService {
    machine: Arc<Mutex<Machine>>,
    actions: Sender<Action>,
    stop: Arc<AtomicBool>,
}

impl HotkeyService {
    pub fn start(shortcut: Shortcut) -> Result<(Self, Receiver<Action>), HotkeyError> {
        let machine = Arc::new(Mutex::new(Machine::new(shortcut)));
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel::<Action>();
        let actions = tx.clone();
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), HotkeyError>>();
        let (m2, s2) = (machine.clone(), stop.clone());
        std::thread::Builder::new()
            .name("dito-hotkey".into())
            .spawn(move || run_tap(m2, s2, tx, ready_tx))
            .map_err(|e| HotkeyError::Thread(e.to_string()))?;
        ready_rx.recv_timeout(Duration::from_secs(5)).map_err(|_| HotkeyError::Thread("timed out".into()))??;
        Ok((Self { machine, actions, stop }, rx))
    }

    pub fn set_shortcuts(
        &self,
        main: Shortcut,
        command: Option<Shortcut>,
        secondary_main: Option<Shortcut>,
        secondary_command: Option<Shortcut>,
        tools: Option<Shortcut>,
    ) {
        let mut machine = self.machine.lock().expect("hotkey machine lock");
        if let Some(action) = machine.set_shortcuts(main, command, secondary_main, secondary_command, tools) {
            let _ = self.actions.send(action);
        }
    }

    /// The next shortcut the user presses is reported as [`Action::Captured`]; Esc reports `CaptureCancelled`.
    pub fn begin_capture(&self) {
        self.machine.lock().expect("hotkey machine lock").begin_capture();
    }

    pub fn cancel_capture(&self) {
        self.machine.lock().expect("hotkey machine lock").cancel_capture();
    }

    /// Consume Esc while a dictation is on screen, so it does not also reach the frontmost app.
    pub fn set_swallow_escape(&self, on: bool) {
        self.machine.lock().expect("hotkey machine lock").swallow_escape = on;
    }

    /// While `on`, Esc is neither reported nor swallowed, so the input method of a HUD text field can cancel its
    /// composition with it.
    pub fn set_escape_to_ime(&self, on: bool) {
        self.machine.lock().expect("hotkey machine lock").escape_to_ime = on;
    }
}

impl Drop for HotkeyService {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

fn run_tap(
    machine: Arc<Mutex<Machine>>,
    stop: Arc<AtomicBool>,
    tx: Sender<Action>,
    ready: Sender<Result<(), HotkeyError>>,
) {
    let reenable = Arc::new(AtomicBool::new(false));
    let callback = tap_callback(machine.clone(), tx.clone(), reenable.clone());
    let tap = match CGEventTap::new(
        CGEventTapLocation::Session,
        CGEventTapPlacement::HeadInsertEventTap,
        CGEventTapOptions::Default,
        vec![
            CGEventType::KeyDown,
            CGEventType::KeyUp,
            CGEventType::FlagsChanged,
            CGEventType::OtherMouseDown,
            CGEventType::OtherMouseUp,
        ],
        callback,
    ) {
        Ok(t) => t,
        Err(()) => {
            let _ = ready.send(Err(HotkeyError::PermissionDenied));
            return;
        }
    };
    let Ok(source) = tap.mach_port().create_runloop_source(0) else {
        let _ = ready.send(Err(HotkeyError::Thread("no run loop source".into())));
        return;
    };
    let rl = CFRunLoop::get_current();
    // SAFETY: the mode constant is a CoreFoundation global valid for the process lifetime, and `source` is live.
    unsafe { rl.add_source(&source, kCFRunLoopCommonModes) };
    tap.enable();
    let _ = ready.send(Ok(()));

    pump_run_loop(&tap, &stop, &reenable, &machine, &tx);
}

fn tap_callback(
    machine: Arc<Mutex<Machine>>,
    tx: Sender<Action>,
    reenable: Arc<AtomicBool>,
) -> impl Fn(CGEventTapProxy, CGEventType, &CGEvent) -> CallbackResult + 'static {
    move |_proxy, etype, event| {
        if event.get_integer_value_field(EventField::EVENT_SOURCE_USER_DATA) == SYNTHETIC_EVENT_MARK {
            return CallbackResult::Keep;
        }
        let code = || event.get_integer_value_field(EventField::KEYBOARD_EVENT_KEYCODE) as u16;
        let button = || event.get_integer_value_field(EventField::MOUSE_EVENT_BUTTON_NUMBER);
        let flags = event.get_flags().bits();
        let raw = match etype {
            CGEventType::FlagsChanged => RawEvent::FlagsChanged { keycode: code(), flags },
            CGEventType::KeyDown => RawEvent::KeyDown {
                keycode: code(),
                flags,
                repeat: event.get_integer_value_field(EventField::KEYBOARD_EVENT_AUTOREPEAT) != 0,
            },
            CGEventType::KeyUp => RawEvent::KeyUp { keycode: code(), flags },
            // Only Mouse3 to Mouse5 can be shortcuts: any other button goes on without the machine's lock.
            CGEventType::OtherMouseDown | CGEventType::OtherMouseUp if MouseButton::from_number(button()).is_none() => {
                return CallbackResult::Keep;
            }
            CGEventType::OtherMouseDown => RawEvent::MouseDown { button: button(), flags },
            CGEventType::OtherMouseUp => RawEvent::MouseUp { button: button(), flags },
            CGEventType::TapDisabledByTimeout | CGEventType::TapDisabledByUserInput => {
                reenable.store(true, Ordering::SeqCst);
                return CallbackResult::Keep;
            }
            _ => return CallbackResult::Keep,
        };
        let mut machine = machine.lock().expect("hotkey machine lock");
        let out = machine.feed(raw, Instant::now());
        for a in out.actions {
            let _ = tx.send(a);
        }
        if out.swallow { CallbackResult::Drop } else { CallbackResult::Keep }
    }
}

fn pump_run_loop(
    tap: &CGEventTap,
    stop: &AtomicBool,
    reenable: &AtomicBool,
    machine: &Mutex<Machine>,
    tx: &Sender<Action>,
) {
    while !stop.load(Ordering::SeqCst) {
        // Returns as soon as the tap's source has run, so a disabled tap comes back at once rather than after the
        // timeout.
        // SAFETY: the mode constant is a CoreFoundation global valid for the process lifetime.
        unsafe { CFRunLoop::run_in_mode(kCFRunLoopDefaultMode, Duration::from_millis(500), true) };
        // The system disables a slow tap; turn it back on.
        if reenable.swap(false, Ordering::SeqCst) {
            tap.enable();
            tracing::info!("hotkey: the event tap was disabled by the system; enabled it again");
            let flags = hid_flags();
            let actions = machine.lock().expect("hotkey machine lock").resync(flags, hid_key_down, session_button_down);
            for action in actions {
                let _ = tx.send(action);
            }
        }
    }
}

const COMBINED_SESSION_STATE: i32 = 0;
const HID_SYSTEM_STATE: i32 = 1;

// C `bool` is `_Bool`, which Rust's `bool` matches in size and ABI. `CGEventSourceStateID` is `int32_t` and
// `CGMouseButton` is `uint32_t` (CGEventTypes.h).
unsafe extern "C" {
    fn CGEventSourceKeyState(state: i32, key: u16) -> bool;
    fn CGEventSourceButtonState(state: i32, button: u32) -> bool;
    fn CGEventSourceFlagsState(state: i32) -> u64;
}

/// Whether the key is down on the hardware right now, for keys whose events the disabled tap missed.
fn hid_key_down(key: u16) -> bool {
    // SAFETY: reads the global key state for a valid state ID; any key code is accepted.
    unsafe { CGEventSourceKeyState(HID_SYSTEM_STATE, key) }
}

/// Whether the mouse button is down right now, for buttons whose up the disabled tap missed.
fn session_button_down(button: MouseButton) -> bool {
    // SAFETY: reads the global button state for a valid state ID; any button number is accepted.
    unsafe { CGEventSourceButtonState(COMBINED_SESSION_STATE, button.number()) }
}

/// The modifier flags of the hardware right now.
fn hid_flags() -> u64 {
    // SAFETY: reads the global modifier state for a valid state ID.
    unsafe { CGEventSourceFlagsState(HID_SYSTEM_STATE) }
}
