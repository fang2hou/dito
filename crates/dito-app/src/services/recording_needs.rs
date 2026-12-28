use dito_core::agents::PermissionStates as _;
use dito_core::transcription::{Readiness, RecordingNeeds};
use dito_local::{ModelManager, SILERO_VAD};

use super::MacPermissions;

/// What this Mac has of a recording's needs.
pub struct MacRecordingNeeds(pub ModelManager);

impl RecordingNeeds for MacRecordingNeeds {
    fn current(&self) -> Readiness {
        let permissions = MacPermissions.current();
        Readiness {
            microphone: permissions.microphone,
            system_audio: permissions.system_audio,
            // Without the local runtimes the detector is not part of the path.
            voice_detector: !cfg!(feature = "runtimes") || self.0.is_installed(SILERO_VAD),
        }
    }
}
