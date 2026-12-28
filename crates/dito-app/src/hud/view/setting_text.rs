use dito_core::agents::Setting;
use dito_core::i18n::{Lang, Tr};
use serde_json::Value;

pub(super) fn setting_label(lang: Lang, setting: Setting) -> &'static str {
    lang.tr(match setting {
        Setting::InsertMethod => Tr::GeneralInsertMethod,
        Setting::ConfirmBeforeReplace => Tr::GeneralConfirmBeforeReplace,
        Setting::CursorTextToCloud => Tr::GeneralCursorText,
        Setting::AutoCheckUpdates => Tr::UpdaterAutoCheck,
        Setting::AutoTitle => Tr::TranscriptionAutoTitle,
        Setting::WordbookSuggestions => Tr::WordbookSuggest,
        _ => Tr::GeneralPreferredLanguage,
    })
}

pub(super) fn setting_value(lang: Lang, _: Setting, value: &Value) -> String {
    match value {
        Value::Bool(true) => lang.tr(Tr::ChatThinkingOn).to_owned(),
        Value::Bool(false) => lang.tr(Tr::ChatThinkingOff).to_owned(),
        Value::String(value) if value == "paste" => lang.tr(Tr::GeneralPaste).to_owned(),
        Value::String(value) if value == "key_input" => lang.tr(Tr::GeneralKeyInput).to_owned(),
        value => value.to_string(),
    }
}
