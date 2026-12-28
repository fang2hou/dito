use std::sync::Arc;

use dito_agent::Permission;

use super::{Sources, TranscriptionHandle};

/// What a meeting recording needs. The user can take each away outside Dito, so it is asked anew every time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Readiness {
    pub microphone: Permission,
    pub system_audio: Permission,
    /// The local model that finds speech is there, or the build needs none.
    pub voice_detector: bool,
}

impl Readiness {
    /// Both permissions count, also when only one source is recorded: the user can turn the other on at any time.
    pub fn ready(self) -> bool {
        self.microphone == Permission::Granted && self.system_audio == Permission::Granted && self.voice_detector
    }
}

pub trait RecordingNeeds: Send + Sync {
    fn current(&self) -> Readiness;
}

/// The way to a new recording, whoever asks for it: nothing starts while something it needs is missing.
pub struct RecordingGate {
    session: TranscriptionHandle,
    needs: Arc<dyn RecordingNeeds>,
}

impl RecordingGate {
    pub fn new(session: TranscriptionHandle, needs: Arc<dyn RecordingNeeds>) -> Self {
        Self { session, needs }
    }

    pub fn readiness(&self) -> Readiness {
        self.needs.current()
    }

    /// Starts a new meeting, or another session of the meeting `resume`. The error says what is missing.
    pub fn start(&self, resume: Option<i64>, sources: Sources) -> Result<(), Readiness> {
        let readiness = self.readiness();
        if !readiness.ready() {
            return Err(readiness);
        }
        match resume {
            Some(id) => self.session.resume(id, sources),
            None => self.session.start(sources),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::config::ConfigStore;
    use crate::controller::RecorderError;
    use crate::factory::FixedEngines;
    use crate::store::Store;
    use crate::transcription::{
        AudioSource, ChunkSink, EnergyDetectors, LiveAudio, LiveInput, SessionState, TranscriptionDeps, spawn,
    };

    struct Quiet;

    impl LiveInput for Quiet {}

    impl LiveAudio for Quiet {
        fn open(&self, _: AudioSource, _: ChunkSink) -> Result<Box<dyn LiveInput>, RecorderError> {
            Ok(Box::new(Self))
        }
    }

    impl RecordingNeeds for Readiness {
        fn current(&self) -> Readiness {
            *self
        }
    }

    const READY: Readiness =
        Readiness { microphone: Permission::Granted, system_audio: Permission::Granted, voice_detector: true };

    #[tokio::test]
    async fn a_recording_starts_only_when_nothing_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        let session = spawn(TranscriptionDeps {
            audio: Arc::new(Quiet),
            detectors: Arc::new(EnergyDetectors),
            engines: Arc::new(FixedEngines::demo()),
            config: Arc::new(ConfigStore::open(dir.path().join("config.toml")).unwrap()),
            store: Arc::new(Store::open_in_memory().unwrap()),
        });
        let mut status = session.subscribe();
        let mut started = async |readiness: Readiness| {
            let gate = RecordingGate::new(session.clone(), Arc::new(readiness));
            let answer = gate.start(None, Sources { system: true, microphone: false });
            let recording = status.wait_for(|status| matches!(status.state, SessionState::Recording { .. }));
            (answer, tokio::time::timeout(Duration::from_millis(200), recording).await.is_ok())
        };
        for missing in [
            Readiness { microphone: Permission::NotDetermined, ..READY },
            Readiness { system_audio: Permission::Denied, ..READY },
            Readiness { voice_detector: false, ..READY },
        ] {
            assert_eq!(started(missing).await, (Err(missing), false));
        }
        assert_eq!(started(READY).await, (Ok(()), true));
        session.stop();
    }
}
