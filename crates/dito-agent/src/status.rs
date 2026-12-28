use serde::Serialize;

use crate::Rights;

/// The answer of [`AgentTool::Status`](crate::AgentTool::Status). It names no text, title or model the user chose.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Status {
    pub version: &'static str,
    pub dictation: Dictation,
    pub meeting: Meeting,
    pub speech_model: Model,
    pub text_model: Model,
    pub permissions: Permissions,
    pub rights: Rights,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Dictation {
    Idle,
    Listening,
    Processing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Meeting {
    None,
    Recording,
    Paused,
    Finishing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Model {
    /// Polishing is switched off, so dictation uses no text model.
    Off,
    Cloud,
    Running,
    Loading,
    Stopping,
    Stopped,
    NotInstalled,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Permission {
    Granted,
    Denied,
    NotDetermined,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Permissions {
    pub microphone: Permission,
    pub accessibility: Permission,
    pub system_audio: Permission,
}
