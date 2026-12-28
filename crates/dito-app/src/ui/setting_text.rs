//! The settings that AI agents can change, in the words of the Settings pages.

use dito_core::agents::Setting;
use dito_core::config::{
    Appearance, DisplayLanguage, HudPosition, InsertMethod, MusicMuteMode, PreferredLanguage, RecordMode,
};
use dito_core::i18n::{Lang, Tr};
use serde_json::{Value, from_value};

use super::joined;

pub fn setting_label(lang: Lang, setting: Setting) -> &'static str {
    lang.tr(match setting {
        Setting::RecordMode => Tr::GeneralKeyPress,
        Setting::MusicMute => Tr::GeneralMuteMusic,
        Setting::PreferredLanguage => Tr::GeneralPreferredLanguage,
        Setting::HudLanguages => Tr::GeneralHudLanguageShortcuts,
        Setting::DisplayLanguage => Tr::GeneralDisplayLanguage,
        Setting::Appearance => Tr::GeneralAppearance,
        Setting::HudAppearance => Tr::GeneralHudAppearance,
        Setting::ShowDockIcon => Tr::GeneralShowDockIcon,
        Setting::HudPosition => Tr::GeneralHudPosition,
        Setting::HudHeightLevel => Tr::GeneralHudHeight,
        Setting::InsertMethod => Tr::GeneralInsertMethod,
        Setting::ConfirmBeforeReplace => Tr::GeneralConfirmBeforeReplace,
        Setting::CursorTextToCloud => Tr::GeneralCursorText,
        Setting::AutoCheckUpdates => Tr::UpdaterAutoCheck,
        Setting::Polish => Tr::ModelsPolish,
        Setting::WordbookForPolish => Tr::WordbookSameSpelling,
        Setting::AutoTitle => Tr::TranscriptionAutoTitle,
        Setting::WordbookSuggestions => Tr::WordbookSuggest,
    })
}

/// `value`, which is spelled as in `config.toml`, in the words of the page that shows the setting.
pub fn setting_value(lang: Lang, setting: Setting, value: &Value) -> String {
    let saved = value.clone();
    let name = match setting {
        Setting::RecordMode => from_value(saved).map(|mode| match mode {
            RecordMode::Toggle => Tr::GeneralToggle,
            RecordMode::Hold => Tr::GeneralHold,
        }),
        Setting::MusicMute => from_value(saved).map(|mode| match mode {
            MusicMuteMode::Off => Tr::GeneralOff,
            MusicMuteMode::Auto => Tr::GeneralAuto,
        }),
        Setting::Appearance | Setting::HudAppearance => from_value(saved).map(|appearance| match appearance {
            Appearance::System => Tr::GeneralSystem,
            Appearance::Light => Tr::GeneralLight,
            Appearance::Dark => Tr::GeneralDark,
        }),
        Setting::HudPosition => from_value(saved).map(|position| match position {
            HudPosition::Centered => Tr::GeneralHudCentered,
            HudPosition::Pointer => Tr::GeneralHudPointer,
        }),
        Setting::InsertMethod => from_value(saved).map(|method| match method {
            InsertMethod::KeyInput => Tr::GeneralKeyInput,
            InsertMethod::Paste => Tr::GeneralPaste,
        }),
        Setting::ShowDockIcon
        | Setting::ConfirmBeforeReplace
        | Setting::CursorTextToCloud
        | Setting::AutoCheckUpdates
        | Setting::Polish
        | Setting::WordbookForPolish
        | Setting::AutoTitle
        | Setting::WordbookSuggestions => {
            from_value(saved).map(|on| if on { Tr::ChatThinkingOn } else { Tr::ChatThinkingOff })
        }
        Setting::PreferredLanguage => {
            return from_value(saved)
                .map_or_else(|_| value.to_string(), |language: PreferredLanguage| language.name(lang).to_owned());
        }
        Setting::HudLanguages => {
            return from_value(saved)
                .map_or_else(|_| value.to_string(), |languages: Vec<_>| spoken_languages(lang, &languages));
        }
        Setting::DisplayLanguage => {
            return from_value(saved).map_or_else(
                |_| value.to_string(),
                |language| match language {
                    DisplayLanguage::System => lang.tr(Tr::GeneralFollowSystem).to_owned(),
                    language => language.resolve().native_name().to_owned(),
                },
            );
        }
        Setting::HudHeightLevel => return value.to_string(),
    };
    name.map_or_else(|_| value.to_string(), |name| lang.tr(name).to_owned())
}

/// As the Settings page names a choice of the languages.
fn spoken_languages(lang: Lang, languages: &[PreferredLanguage]) -> String {
    match languages.len() {
        0 => lang.tr(Tr::GeneralHudLanguageHidden).to_owned(),
        count if count == PreferredLanguage::ALL.len() => lang.tr(Tr::GeneralHudLanguageAll).to_owned(),
        _ => joined(lang, &languages.iter().map(|language| language.name(lang).to_owned()).collect::<Vec<_>>()),
    }
}

#[cfg(test)]
mod tests {
    use dito_core::config::Config;

    use super::*;

    #[test]
    fn every_saved_value_has_words_and_only_the_height_is_a_number() {
        for setting in Setting::ALL {
            let value = setting.value(&Config::default());
            let (words, saved) = (setting_value(Lang::En, setting, &value), value.to_string());
            assert_eq!(words == saved, setting == Setting::HudHeightLevel, "{}", setting.name());
        }
    }
}
