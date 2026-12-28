use dito_agent::Rights;
use serde::{Deserialize, Serialize};

/// What AI agents on this Mac may do with Dito (ADR-0017). Everything is off until the user turns it on.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentSettings {
    /// The main switch: without it there is no socket.
    pub enabled: bool,
    pub rights: Rights,
}
