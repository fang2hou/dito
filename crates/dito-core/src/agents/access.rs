use std::time::SystemTime;

use tokio::sync::watch;

use super::settings::SettingChange;

const MAX_ENTRIES: usize = 50;
const MAX_NAME: usize = 32;

/// What one agent did or tried to do, as the user sees it (`design:tools/agents`). It never holds text that was read,
/// sent to a model or written by one.
#[derive(Debug, Clone, PartialEq)]
pub struct Access {
    pub at: SystemTime,
    /// A claim of the agent: one line, at most 32 characters.
    pub agent: String,
    pub action: Action,
    pub outcome: Outcome,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    SearchHistory,
    ReadMeetings,
    GenerateText,
    AddWords(Vec<String>),
    ReadSettings,
    ReadPrompts,
    /// Empty when the request named a setting that agents cannot change.
    ChangeSettings(Vec<SettingChange>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Done {
        count: Option<usize>,
    },
    NoRight,
    /// By the user or by Dito.
    Refused,
    TimedOut,
    /// By the agent, or because a setting changed meanwhile.
    Cancelled,
    Busy,
}

/// The newest entries first. They live in memory only and end with the app.
pub(super) struct AccessList(watch::Sender<Vec<Access>>);

impl AccessList {
    pub(super) fn new() -> Self {
        Self(watch::Sender::new(Vec::new()))
    }

    pub(super) fn subscribe(&self) -> watch::Receiver<Vec<Access>> {
        self.0.subscribe()
    }

    pub(super) fn add(&self, agent: String, action: Action, outcome: Outcome) {
        self.0.send_modify(|entries| {
            entries.truncate(MAX_ENTRIES - 1);
            entries.insert(0, Access { at: SystemTime::now(), agent, action, outcome });
        });
    }
}

pub(super) fn shown_name(claimed: &str) -> String {
    claimed.chars().filter(|c| !c.is_control()).take(MAX_NAME).collect()
}
