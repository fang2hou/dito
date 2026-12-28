use dito_agent::Permission;
use dito_core::agents::PermissionStates as _;
use dito_core::transcription::{Readiness, RecordingNeeds};
use dito_local::{ModelManager, SILERO_VAD};

use super::MacPermissions;

/// What this Mac has of a recording's needs.
pub struct MacRecordingNeeds(pub ModelManager);

impl RecordingNeeds for MacRecordingNeeds {
    fn current(&self) -> Readiness {
        let voice_detector = self.voice_detector();
        // What macOS allows a test depends on the Mac it runs on.
        if cfg!(test) {
            return Readiness { microphone: Permission::Granted, system_audio: Permission::Granted, voice_detector };
        }
        let permissions = MacPermissions.current();
        Readiness { microphone: permissions.microphone, system_audio: permissions.system_audio, voice_detector }
    }

    /// Without the local runtimes the detector is not part of the path.
    fn voice_detector(&self) -> bool {
        !cfg!(feature = "runtimes") || self.0.is_installed(SILERO_VAD)
    }
}
