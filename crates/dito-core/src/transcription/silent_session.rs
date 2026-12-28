//! A session on silent audio, for tests that start recordings through the gate. No device is opened.

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};

use dito_agent::Permission;

use super::{
    AudioSource, ChunkSink, EnergyDetectors, LiveAudio, LiveInput, Readiness, RecordingGate, RecordingNeeds,
    TranscriptionDeps, TranscriptionHandle, spawn,
};
use crate::config::ConfigStore;
use crate::controller::RecorderError;
use crate::factory::FixedEngines;
use crate::store::Store;

pub(crate) const READY: Readiness =
    Readiness { microphone: Permission::Granted, system_audio: Permission::Granted, voice_detector: true };

#[derive(Default)]
pub(crate) struct Silence {
    broken: AtomicBool,
    opened: AtomicUsize,
    held: Mutex<bool>,
    let_go: Condvar,
}

impl Silence {
    pub(crate) fn break_down(&self) {
        self.broken.store(true, Ordering::SeqCst);
    }

    /// While it is held, opening the audio takes as long.
    pub(crate) fn hold(&self, held: bool) {
        *self.held.lock().unwrap() = held;
        self.let_go.notify_all();
    }

    pub(crate) fn opened(&self) -> usize {
        self.opened.load(Ordering::SeqCst)
    }
}

struct Input;

impl LiveInput for Input {}

impl LiveAudio for Silence {
    fn open(&self, _: AudioSource, _: ChunkSink) -> Result<Box<dyn LiveInput>, RecorderError> {
        self.opened.fetch_add(1, Ordering::SeqCst);
        drop(self.let_go.wait_while(self.held.lock().unwrap(), |held| *held).unwrap());
        if self.broken.load(Ordering::SeqCst) { Err(RecorderError::NoInputDevice) } else { Ok(Box::new(Input)) }
    }
}

impl RecordingNeeds for Mutex<Readiness> {
    fn current(&self) -> Readiness {
        *self.lock().unwrap()
    }

    fn voice_detector(&self) -> bool {
        self.current().voice_detector
    }
}

pub(crate) struct SilentSession {
    pub(crate) gate: Arc<RecordingGate>,
    pub(crate) audio: Arc<Silence>,
    pub(crate) needs: Arc<Mutex<Readiness>>,
}

impl SilentSession {
    pub(crate) fn new(config: Arc<ConfigStore>, store: Arc<Store>) -> Self {
        let audio = Arc::new(Silence::default());
        let session = spawn(TranscriptionDeps {
            audio: audio.clone(),
            detectors: Arc::new(EnergyDetectors),
            engines: Arc::new(FixedEngines::demo()),
            config,
            store,
        });
        let needs = Arc::new(Mutex::new(READY));
        Self { gate: Arc::new(RecordingGate::new(session, needs.clone())), audio, needs }
    }

    pub(crate) fn in_dir(dir: &Path) -> (Self, Arc<Store>) {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let config = Arc::new(ConfigStore::open(dir.join("config.toml")).unwrap());
        (Self::new(config, store.clone()), store)
    }

    pub(crate) fn session(&self) -> &TranscriptionHandle {
        self.gate.session()
    }
}
