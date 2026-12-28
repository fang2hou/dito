use dito_agent::{Dictation, Meeting, Model, Permissions, Status};

use super::Deps;
use crate::controller::HudState;
use crate::health::{EngineStatus, Health};
use crate::transcription::{ActiveRecording, RecordingPhase, TranscriptionStatus};

/// What macOS lets Dito do. Only read: an agent never makes Dito ask for a permission (ADR-0006).
pub trait PermissionStates: Send + Sync {
    fn current(&self) -> Permissions;
}

pub(super) fn current(deps: &Deps) -> Status {
    let cfg = deps.cfg.get();
    let health = Health::compute(&cfg, Some(&*deps.local));
    Status {
        version: env!("CARGO_PKG_VERSION"),
        dictation: dictation(&deps.hud.borrow()),
        meeting: meeting(&deps.recordings.session().status()),
        speech_model: model(&health.asr),
        text_model: if cfg.polish.enabled { model(&health.polish) } else { Model::Off },
        permissions: deps.permissions.current(),
        rights: cfg.agents.rights,
    }
}

fn dictation(hud: &HudState) -> Dictation {
    match hud {
        HudState::Listening { .. } => Dictation::Listening,
        hud if hud.is_busy() => Dictation::Processing,
        _ => Dictation::Idle,
    }
}

fn meeting(status: &TranscriptionStatus) -> Meeting {
    match ActiveRecording::of(status).map(|active| active.phase) {
        None => Meeting::None,
        Some(RecordingPhase::Recording) => Meeting::Recording,
        Some(RecordingPhase::Paused) => Meeting::Paused,
        Some(RecordingPhase::Finishing) => Meeting::Finishing,
    }
}

fn model(status: &EngineStatus) -> Model {
    match status {
        EngineStatus::Remote => Model::Cloud,
        EngineStatus::Running => Model::Running,
        EngineStatus::Loading => Model::Loading,
        EngineStatus::Stopping => Model::Stopping,
        EngineStatus::Stopped => Model::Stopped,
        EngineStatus::NotInstalled => Model::NotInstalled,
        EngineStatus::Failed(_) => Model::Failed,
    }
}
