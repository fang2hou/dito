//! The settings agents may change (ADR-0017).

use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Setting {
    RecordMode,
    MusicMute,
    PreferredLanguage,
    HudLanguages,
    DisplayLanguage,
    Appearance,
    HudAppearance,
    ShowDockIcon,
    HudPosition,
    HudHeightLevel,
    InsertMethod,
    ConfirmBeforeReplace,
    CursorTextToCloud,
    AutoCheckUpdates,
    Polish,
    WordbookForPolish,
    AutoTitle,
    WordbookSuggestions,
}

/// The old and the new value, as `config.toml` spells them.
#[derive(Debug, Clone, PartialEq)]
pub struct SettingChange {
    pub setting: Setting,
    pub old: Value,
    pub new: Value,
}
