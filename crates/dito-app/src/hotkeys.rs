//! Bridge between the global shortcut tap and the UI: capture mode for the shortcut field, and Esc handling.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dito_core::config::{ConfigStore, General};
use dito_core::controller::{Command, DictationHandle, HudState};
use dito_platform::HotkeyService;
use dito_platform::hotkey::{
    Action, Shortcut, command_shortcut, dictation_may_hand_over, dictation_shortcut, tools_shortcut,
};
use tokio::sync::watch;

const REFUSED_SHOWN: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShortcutTarget {
    Dictation,
    Command,
    Tools,
    SecondaryDictation,
    SecondaryCommand,
}

impl ShortcutTarget {
    const ALL: [Self; 5] =
        [Self::Dictation, Self::Command, Self::Tools, Self::SecondaryDictation, Self::SecondaryCommand];

    pub fn id(self) -> &'static str {
        match self {
            Self::Dictation => "shortcut-field",
            Self::Command => "command-shortcut-field",
            Self::Tools => "tools-shortcut-field",
            Self::SecondaryDictation => "secondary-shortcut-field",
            Self::SecondaryCommand => "secondary-command-shortcut-field",
        }
    }

    pub fn secondary(self) -> Option<Self> {
        match self {
            Self::Dictation => Some(Self::SecondaryDictation),
            Self::Command => Some(Self::SecondaryCommand),
            _ => None,
        }
    }

    pub fn is_secondary(self) -> bool {
        matches!(self, Self::SecondaryDictation | Self::SecondaryCommand)
    }

    /// Resolve a saved shortcut for display and conflict checks.
    pub fn current(self, general: &General) -> Option<Shortcut> {
        match self {
            Self::Dictation => Some(dictation_shortcut(&general.shortcut)),
            Self::Command => command_shortcut(&general.shortcut, &general.command_shortcut),
            Self::Tools => tools_shortcut(&general.tools_shortcut),
            Self::SecondaryDictation => general.secondary_shortcut.as_deref().and_then(Shortcut::parse),
            Self::SecondaryCommand => general.secondary_command_shortcut.as_deref().and_then(Shortcut::parse),
        }
    }

    fn conflict(self, general: &General, shortcut: Shortcut) -> Option<Self> {
        Self::ALL.into_iter().find(|&other| other != self && other.current(general) == Some(shortcut))
    }

    fn set(self, general: &mut General, id: Option<String>) {
        match self {
            Self::Dictation => general.shortcut = id.expect("dictation needs a primary shortcut"),
            Self::Command => general.command_shortcut = id.unwrap_or_default(),
            Self::Tools => general.tools_shortcut = id.unwrap_or_default(),
            Self::SecondaryDictation => general.secondary_shortcut = id,
            Self::SecondaryCommand => general.secondary_command_shortcut = id,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureState {
    Idle,
    Waiting(ShortcutTarget),
    /// The captured combination belonged to `conflicting`, so nothing was saved.
    Refused {
        target: ShortcutTarget,
        conflicting: ShortcutTarget,
    },
}

impl CaptureState {
    pub fn is_waiting_for(self, target: ShortcutTarget) -> bool {
        self == Self::Waiting(target)
    }
}

pub struct Hotkeys {
    service: Mutex<Option<Arc<HotkeyService>>>,
    capture_revision: AtomicU64,
    /// Counts presses of the Tools shortcut. The dispatcher thread has no window context, so the main thread drains
    /// this and opens the window.
    tools_pressed: watch::Sender<u64>,
    pub capture: watch::Sender<CaptureState>,
    /// Set when the tap could not start (missing permission).
    pub unavailable: watch::Sender<bool>,
    /// While set, presses that would start a dictation or a command are dropped; releases and Escape still pass.
    starts_paused: AtomicBool,
}

impl Default for Hotkeys {
    fn default() -> Self {
        Self::new()
    }
}

impl Hotkeys {
    pub fn new() -> Self {
        Self {
            service: Mutex::new(None),
            capture_revision: AtomicU64::new(0),
            tools_pressed: watch::channel(0).0,
            capture: watch::channel(CaptureState::Idle).0,
            unavailable: watch::channel(false).0,
            starts_paused: AtomicBool::new(false),
        }
    }

    pub fn set_service(&self, s: Option<Arc<HotkeyService>>) {
        self.unavailable.send_replace(s.is_none());
        *self.service.lock().unwrap() = s;
    }

    pub fn available(&self) -> bool {
        self.service.lock().unwrap().is_some()
    }

    pub fn begin_capture(&self, target: ShortcutTarget) {
        if let Some(s) = self.service.lock().unwrap().as_ref() {
            self.capture_revision.fetch_add(1, Ordering::Relaxed);
            self.capture.send_replace(CaptureState::Waiting(target));
            s.begin_capture();
        }
    }

    pub fn cancel_capture(&self) {
        if let Some(s) = self.service.lock().unwrap().as_ref() {
            s.cancel_capture();
        }
        self.capture.send_replace(CaptureState::Idle);
    }

    pub fn sync_shortcuts(&self, cfg: &ConfigStore) {
        let service = self.service.lock().unwrap();
        let Some(service) = service.as_ref() else { return };
        let config = cfg.get();
        let general = &config.general;
        service.set_shortcuts(
            dictation_shortcut(&general.shortcut),
            ShortcutTarget::Command.current(general),
            ShortcutTarget::SecondaryDictation.current(general),
            ShortcutTarget::SecondaryCommand.current(general),
            ShortcutTarget::Tools.current(general),
        );
    }

    pub fn choose_dictation_shortcut(&self, cfg: &ConfigStore, shortcut: Shortcut) {
        self.save_shortcut(cfg, ShortcutTarget::Dictation, Some(shortcut));
    }

    pub fn remove_secondary(&self, cfg: &ConfigStore, target: ShortcutTarget) {
        self.save_shortcut(cfg, target, None);
    }

    pub fn reset_command(self: &Arc<Self>, cfg: &ConfigStore) {
        if let Some(conflicting) = self.save_shortcut(cfg, ShortcutTarget::Command, None) {
            self.refuse(ShortcutTarget::Command, conflicting);
        }
    }

    /// Validate inside the store's update lock, including the derived Command key when Dictation changes.
    fn save_shortcut(
        &self,
        cfg: &ConfigStore,
        target: ShortcutTarget,
        shortcut: Option<Shortcut>,
    ) -> Option<ShortcutTarget> {
        let mut conflict = None;
        let result = cfg.update(|c| {
            let general = &mut c.general;
            conflict = shortcut.and_then(|key| target.conflict(general, key));
            if conflict.is_some() {
                return;
            }
            let mut next = general.clone();
            target.set(&mut next, shortcut.map(|key| key.id()));
            if let Some(command) = ShortcutTarget::Command.current(&next)
                && (target == ShortcutTarget::Command || ShortcutTarget::Command.current(general) != Some(command))
            {
                conflict = ShortcutTarget::Command.conflict(&next, command);
            }
            if conflict.is_none() {
                *general = next;
            }
        });
        if let Err(error) = result {
            tracing::warn!("could not save shortcut: {error}");
        } else if conflict.is_none() {
            self.sync_shortcuts(cfg);
        }
        conflict
    }

    /// Called from the dispatcher thread, which has no window to open: the main thread drains the count.
    pub fn note_tools_pressed(&self) {
        let count = *self.tools_pressed.borrow() + 1;
        // Only fails once every subscriber is gone, which is the same as nobody listening.
        let _ = self.tools_pressed.send(count);
    }

    /// Each new count is one press of the Tools shortcut, to open the window on the main thread.
    pub fn subscribe_tools_pressed(&self) -> watch::Receiver<u64> {
        self.tools_pressed.subscribe()
    }

    /// Ends a capture that gave `shortcut`: saves it for the target and applies it to the tap at once, or refuses it
    /// when it is another target's shortcut.
    fn finish_capture(self: &Arc<Self>, shortcut: Shortcut, cfg: &ConfigStore) {
        let CaptureState::Waiting(target) = *self.capture.borrow() else { return };
        if let Some(conflicting) = self.save_shortcut(cfg, target, Some(shortcut)) {
            self.refuse(target, conflicting);
            return;
        }
        self.capture.send_replace(CaptureState::Idle);
    }

    /// Shows the refusal for a few seconds, unless another capture has started by then.
    fn refuse(self: &Arc<Self>, target: ShortcutTarget, conflicting: ShortcutTarget) {
        let revision = self.capture_revision.fetch_add(1, Ordering::Relaxed) + 1;
        let refused = CaptureState::Refused { target, conflicting };
        self.capture.send_replace(refused);
        let hotkeys = self.clone();
        std::thread::spawn(move || {
            std::thread::sleep(REFUSED_SHOWN);
            hotkeys.capture.send_if_modified(|state| {
                let shown = *state == refused && hotkeys.capture_revision.load(Ordering::Relaxed) == revision;
                if shown {
                    *state = CaptureState::Idle;
                }
                shown
            });
        });
    }

    /// The model comparison records with the dictation microphone, so no dictation may start meanwhile.
    pub fn pause_starts(&self, paused: bool) {
        self.starts_paused.store(paused, Ordering::Relaxed);
    }

    fn starts_paused(&self) -> bool {
        self.starts_paused.load(Ordering::Relaxed)
    }

    pub fn set_swallow_escape(&self, on: bool) {
        if let Some(s) = self.service.lock().unwrap().as_ref() {
            s.set_swallow_escape(on);
        }
    }

    pub fn set_escape_to_ime(&self, on: bool) {
        if let Some(s) = self.service.lock().unwrap().as_ref() {
            s.set_escape_to_ime(on);
        }
    }
}

pub fn spawn_dispatcher(
    rx: std::sync::mpsc::Receiver<Action>,
    hotkeys: Arc<Hotkeys>,
    cfg: Arc<ConfigStore>,
    dictation: DictationHandle,
) {
    std::thread::Builder::new()
        .name("dito-hotkey-dispatch".into())
        .spawn(move || {
            let hud = dictation.hud();
            while let Ok(action) = rx.recv() {
                match action {
                    Action::ShortcutDown | Action::SecondaryShortcutDown | Action::CommandDown
                        if hotkeys.starts_paused() => {}
                    Action::ShortcutDown => {
                        let config = cfg.get();
                        let general = &config.general;
                        dictation.send(if dictation_may_hand_over(&general.shortcut, &general.command_shortcut) {
                            Command::KeyDownMayHandOver
                        } else {
                            Command::KeyDown
                        })
                    }
                    Action::SecondaryShortcutDown => dictation.send(Command::KeyDown),
                    Action::ShortcutUp => dictation.send(Command::KeyUp),
                    Action::CommandDown => dictation.send(Command::CommandKeyDown),
                    Action::CommandUp => dictation.send(Command::CommandKeyUp),
                    Action::ShortcutToCommand => dictation.send(Command::KeyToCommand),
                    Action::CommandToShortcut => dictation.send(Command::CommandToKey),
                    Action::ChordAbort => dictation.send(Command::ChordAbort),
                    Action::ToolsPressed => hotkeys.note_tools_pressed(),
                    Action::Escape => {
                        // A recording whose capsule is still held back counts as on screen.
                        if *hud.borrow() != HudState::Hidden || dictation.recording_started().is_some() {
                            dictation.send(Command::Cancel);
                        }
                    }
                    Action::Captured(sc) => hotkeys.finish_capture(sc, &cfg),
                    Action::CaptureCancelled => {
                        hotkeys.capture.send_replace(CaptureState::Idle);
                    }
                }
            }
        })
        .expect("spawn hotkey dispatcher");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn capture(hotkeys: &Arc<Hotkeys>, cfg: &ConfigStore, target: ShortcutTarget, id: &str) {
        hotkeys.capture.send_replace(CaptureState::Waiting(target));
        hotkeys.finish_capture(Shortcut::parse(id).unwrap(), cfg);
    }

    fn saved(cfg: &ConfigStore) -> (String, String, String) {
        let general = cfg.get().general.clone();
        (general.shortcut, general.command_shortcut, general.tools_shortcut)
    }

    #[test]
    fn a_captured_command_shortcut_is_saved_for_the_command_and_survives_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let cfg = ConfigStore::open(&path).unwrap();
        let hotkeys = Arc::new(Hotkeys::new());
        let tools = || "Control+Option+T".to_owned();
        assert_eq!(saved(&cfg), ("RightOption".into(), String::new(), tools()), "unset on a fresh config");

        capture(&hotkeys, &cfg, ShortcutTarget::Command, "Control+Option+K");
        assert_eq!(*hotkeys.capture.borrow(), CaptureState::Idle);
        assert_eq!(
            saved(&ConfigStore::open(&path).unwrap()),
            ("RightOption".into(), "Control+Option+K".into(), tools())
        );
    }

    #[test]
    fn the_other_shortcuts_combination_is_refused_in_every_row() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = ConfigStore::open(dir.path().join("config.toml")).unwrap();
        let hotkeys = Arc::new(Hotkeys::new());
        let tools = || "Control+Option+T".to_owned();

        capture(&hotkeys, &cfg, ShortcutTarget::Command, "RightOption");
        assert_eq!(
            *hotkeys.capture.borrow(),
            CaptureState::Refused { target: ShortcutTarget::Command, conflicting: ShortcutTarget::Dictation }
        );
        assert_eq!(saved(&cfg), ("RightOption".into(), String::new(), tools()), "nothing saved");

        capture(&hotkeys, &cfg, ShortcutTarget::Command, "RightCommand");
        capture(&hotkeys, &cfg, ShortcutTarget::Dictation, "RightCommand");
        assert_eq!(
            *hotkeys.capture.borrow(),
            CaptureState::Refused { target: ShortcutTarget::Dictation, conflicting: ShortcutTarget::Command }
        );
        assert_eq!(saved(&cfg), ("RightOption".into(), "RightCommand".into(), tools()));

        // The Tools row refuses both of the others, and both of them refuse it.
        capture(&hotkeys, &cfg, ShortcutTarget::Tools, "RightCommand");
        assert_eq!(
            *hotkeys.capture.borrow(),
            CaptureState::Refused { target: ShortcutTarget::Tools, conflicting: ShortcutTarget::Command }
        );
        capture(&hotkeys, &cfg, ShortcutTarget::Tools, "RightOption");
        assert_eq!(
            *hotkeys.capture.borrow(),
            CaptureState::Refused { target: ShortcutTarget::Tools, conflicting: ShortcutTarget::Dictation }
        );
        capture(&hotkeys, &cfg, ShortcutTarget::Dictation, "Control+Option+T");
        assert_eq!(
            *hotkeys.capture.borrow(),
            CaptureState::Refused { target: ShortcutTarget::Dictation, conflicting: ShortcutTarget::Tools }
        );
        assert_eq!(saved(&cfg), ("RightOption".into(), "RightCommand".into(), tools()), "nothing saved");

        capture(&hotkeys, &cfg, ShortcutTarget::Dictation, "Fn");
        assert_eq!(saved(&cfg), ("Fn".into(), "RightCommand".into(), tools()));
        assert_eq!(*hotkeys.capture.borrow(), CaptureState::Idle);
    }

    #[test]
    fn a_captured_tools_shortcut_is_saved_for_the_tools_window() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let cfg = ConfigStore::open(&path).unwrap();
        let hotkeys = Arc::new(Hotkeys::new());

        capture(&hotkeys, &cfg, ShortcutTarget::Tools, "Control+Shift+3");
        assert_eq!(*hotkeys.capture.borrow(), CaptureState::Idle);
        let config = ConfigStore::open(&path).unwrap().get();
        let general = &config.general;
        assert_eq!((general.tools_shortcut.as_str(), general.shortcut.as_str()), ("Control+Shift+3", "RightOption"));
    }

    #[test]
    fn secondary_shortcuts_keep_their_previous_value_on_conflict_and_survive_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let cfg = ConfigStore::open(&path).unwrap();
        let hotkeys = Arc::new(Hotkeys::new());
        use ShortcutTarget::{Command, Dictation, SecondaryCommand, SecondaryDictation, Tools};

        capture(&hotkeys, &cfg, SecondaryDictation, "F8");
        capture(&hotkeys, &cfg, SecondaryCommand, "F9");
        for (target, id, conflicting) in [
            (SecondaryDictation, "RightOption", Dictation),
            (SecondaryDictation, "F9", SecondaryCommand),
            (SecondaryCommand, "Shift+RightOption", Command),
            (SecondaryCommand, "Control+Option+T", Tools),
            (Dictation, "F8", SecondaryDictation),
            (Command, "F9", SecondaryCommand),
            (Tools, "F8", SecondaryDictation),
        ] {
            capture(&hotkeys, &cfg, target, id);
            assert_eq!(*hotkeys.capture.borrow(), CaptureState::Refused { target, conflicting });
        }

        let read = ConfigStore::open(&path).unwrap();
        assert_eq!(read.get().general.secondary_shortcut.as_deref(), Some("F8"));
        assert_eq!(read.get().general.secondary_command_shortcut.as_deref(), Some("F9"));
        hotkeys.capture.send_replace(CaptureState::Waiting(SecondaryDictation));
        hotkeys.cancel_capture();
        hotkeys.finish_capture(Shortcut::parse("F10").unwrap(), &cfg);
        assert_eq!(cfg.get().general.secondary_shortcut.as_deref(), Some("F8"));

        hotkeys.remove_secondary(&cfg, SecondaryDictation);
        let read = ConfigStore::open(&path).unwrap();
        assert_eq!(read.get().general.secondary_shortcut, None);
        assert_eq!(read.get().general.secondary_command_shortcut.as_deref(), Some("F9"));
        assert_eq!(read.get().general.shortcut, "RightOption");
    }

    #[test]
    fn moving_or_resetting_the_derived_command_cannot_take_another_slot() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = ConfigStore::open(dir.path().join("config.toml")).unwrap();
        let hotkeys = Arc::new(Hotkeys::new());
        use ShortcutTarget::{Command, Dictation, SecondaryCommand, SecondaryDictation};

        capture(&hotkeys, &cfg, SecondaryCommand, "Shift+F8");
        capture(&hotkeys, &cfg, Dictation, "F8");
        assert_eq!(
            *hotkeys.capture.borrow(),
            CaptureState::Refused { target: Dictation, conflicting: SecondaryCommand }
        );
        assert_eq!(cfg.get().general.shortcut, "RightOption");
        capture(&hotkeys, &cfg, Command, "F10");
        capture(&hotkeys, &cfg, SecondaryDictation, "Shift+RightOption");
        hotkeys.reset_command(&cfg);
        assert_eq!(
            *hotkeys.capture.borrow(),
            CaptureState::Refused { target: Command, conflicting: SecondaryDictation }
        );
        assert_eq!(cfg.get().general.command_shortcut, "F10");
    }

    #[test]
    fn a_capture_that_ended_in_the_meantime_saves_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = ConfigStore::open(dir.path().join("config.toml")).unwrap();
        let hotkeys = Arc::new(Hotkeys::new());
        hotkeys.finish_capture(Shortcut::parse("Fn").unwrap(), &cfg);
        assert_eq!(saved(&cfg).0, "RightOption");
    }
}
