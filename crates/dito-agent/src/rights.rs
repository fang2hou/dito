use serde::{Deserialize, Serialize};

/// What a tool needs the user to have turned on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Right {
    ReadHistoryAndMeetings,
    AddWords,
    UseModels,
    ChangeSettingsAndPrompts,
    RecordMeetings,
}

/// One set for every agent, because an agent's name is only a claim. All off by default.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Rights {
    pub read_history_and_meetings: bool,
    pub add_words: bool,
    pub use_models: bool,
    pub change_settings_and_prompts: bool,
    pub record_meetings: bool,
}

impl Rights {
    pub fn allow(&self, right: Right) -> bool {
        match right {
            Right::ReadHistoryAndMeetings => self.read_history_and_meetings,
            Right::AddWords => self.add_words,
            Right::UseModels => self.use_models,
            Right::ChangeSettingsAndPrompts => self.change_settings_and_prompts,
            Right::RecordMeetings => self.record_meetings,
        }
    }
}
