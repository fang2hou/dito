use dito_agent::Permission as Answer;
use dito_core::transcription::{Readiness, RecordingNeeds};
use dito_local::{ModelManager, SILERO_VAD};
use dito_platform::{Permission, Status, permissions};

pub fn permission_answer(permission: Permission) -> Answer {
    match permissions::status(permission) {
        Status::Granted => Answer::Granted,
        Status::Denied => Answer::Denied,
        Status::NotDetermined => Answer::NotDetermined,
    }
}

/// What this Mac has of a recording's needs.
pub struct MacRecordingNeeds(pub ModelManager);

impl RecordingNeeds for MacRecordingNeeds {
    fn current(&self) -> Readiness {
        Readiness {
            microphone: permission_answer(Permission::Microphone),
            system_audio: permission_answer(Permission::SystemAudio),
            // Without the local runtimes the detector is not part of the path.
            voice_detector: !cfg!(feature = "runtimes") || self.0.is_installed(SILERO_VAD),
        }
    }
}
