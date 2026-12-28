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
    /// Asks macOS, which takes several milliseconds.
    fn current(&self) -> Readiness;

    /// [`Readiness::voice_detector`] alone, which costs nothing.
    fn voice_detector(&self) -> bool;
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

    pub fn voice_detector(&self) -> bool {
        self.needs.voice_detector()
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

        fn voice_detector(&self) -> bool {
            self.voice_detector
        }
    }

    #[tokio::test]
    async fn a_recording_starts_or_goes_on_only_when_nothing_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open_in_memory().unwrap());
        let sources = Sources { system: true, microphone: false };
        let earlier = store.create_transcript(1_000, sources).unwrap();
        store.end_transcript(earlier, 500, 2_000).unwrap();
        let session = spawn(TranscriptionDeps {
            audio: Arc::new(Quiet),
            detectors: Arc::new(EnergyDetectors),
            engines: Arc::new(FixedEngines::demo()),
            config: Arc::new(ConfigStore::open(dir.path().join("config.toml")).unwrap()),
            store,
        });
        let mut status = session.subscribe();
        let start = |readiness: Readiness, resume| {
            RecordingGate::new(session.clone(), Arc::new(readiness)).start(resume, sources)
        };

        let answers = [Permission::Granted, Permission::Denied, Permission::NotDetermined];
        let every = answers.into_iter().flat_map(|microphone| {
            answers.into_iter().flat_map(move |system_audio| {
                [true, false].map(|voice_detector| Readiness { microphone, system_audio, voice_detector })
            })
        });
        let ready = Readiness { microphone: answers[0], system_audio: answers[0], voice_detector: true };
        for missing in every.filter(|readiness| *readiness != ready) {
            assert_eq!(start(missing, None), Err(missing));
            assert_eq!(start(missing, Some(earlier)), Err(missing));
        }
        let nothing = tokio::time::timeout(Duration::from_millis(200), status.changed()).await;
        assert!(nothing.is_err(), "a start went past the gate: {:?}", session.status());

        for resume in [Some(earlier), None] {
            assert_eq!(start(ready, resume), Ok(()));
            let recording = status.wait_for(|status| matches!(status.state, SessionState::Recording { .. }));
            let state = tokio::time::timeout(Duration::from_secs(5), recording).await.unwrap().unwrap().state.clone();
            let SessionState::Recording { id, sources: recorded, .. } = state else { unreachable!() };
            assert_eq!((id == earlier, recorded), (resume.is_some(), sources));
            session.stop();
            status.wait_for(|status| status.state == SessionState::Idle).await.unwrap();
        }
    }
}
