use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::HudPosition;
use super::hud::DEFAULT_HUD_OFFSET;
use crate::i18n::{self, Lang, Tr};

pub const DEFAULT_SHORTCUT: &str = "RightOption";
pub const DEFAULT_TOOLS_SHORTCUT: &str = "Control+Option+T";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RecordMode {
    #[default]
    Toggle,
    Hold,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum MusicMuteMode {
    Off,
    #[default]
    Auto,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum InsertMethod {
    #[default]
    KeyInput,
    Paste,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Appearance {
    #[default]
    System,
    Light,
    Dark,
}

/// `Auto` lets the engine detect the language.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PreferredLanguage {
    #[default]
    Auto,
    Ja,
    En,
    Zh,
}

impl PreferredLanguage {
    pub const ALL: [Self; 4] = [Self::Auto, Self::Ja, Self::En, Self::Zh];

    pub fn name(self, ui: Lang) -> &'static str {
        match self {
            Self::Auto => ui.tr(Tr::GeneralAuto),
            Self::Ja => Lang::Ja.name(ui),
            Self::En => Lang::En.name(ui),
            Self::Zh => Lang::Zh.name(ui),
        }
    }

    pub fn code(self) -> Option<&'static str> {
        match self {
            Self::Auto => None,
            Self::Ja => Some("ja"),
            Self::En => Some("en"),
            Self::Zh => Some("zh"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DisplayLanguage {
    #[default]
    System,
    Ja,
    En,
    Zh,
    ZhHant,
    Ko,
    Mn,
    Fr,
}

impl DisplayLanguage {
    pub const ALL: [DisplayLanguage; 8] =
        [Self::System, Self::Ja, Self::En, Self::Zh, Self::ZhHant, Self::Ko, Self::Mn, Self::Fr];

    pub fn resolve(self) -> Lang {
        match self {
            Self::System => i18n::system_language(),
            Self::Ja => Lang::Ja,
            Self::En => Lang::En,
            Self::Zh => Lang::Zh,
            Self::ZhHant => Lang::ZhHant,
            Self::Ko => Lang::Ko,
            Self::Mn => Lang::Mn,
            Self::Fr => Lang::Fr,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct General {
    pub shortcut: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub secondary_shortcut: Option<String>,
    /// Starts command mode; the same id format as `shortcut`. Empty means unset: the platform layer then derives it
    /// from `shortcut` (Shift plus the dictation shortcut), so it follows when `shortcut` changes.
    pub command_shortcut: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub secondary_command_shortcut: Option<String>,
    /// Opens the Tools window; the same id format as `shortcut`. Empty means no Tools shortcut.
    pub tools_shortcut: String,
    /// On: a command's result waits in a window for a click instead of replacing the selection at once.
    pub confirm_before_replace: bool,
    pub record_mode: RecordMode,
    pub insert_method: InsertMethod,
    pub music_mute: MusicMuteMode,
    pub microphone: String,
    /// Devices not listed follow the default for their connection type.
    pub microphone_auto: BTreeMap<String, bool>,
    pub preferred_language: PreferredLanguage,
    pub hud_languages: Vec<PreferredLanguage>,
    pub launch_at_login: bool,
    /// Off by default: no Dock icon while the app runs in the background, only the menu bar icon. It still appears
    /// while a window is open.
    pub show_dock_icon: bool,
    pub appearance: Appearance,
    /// Follows the OS independently of the settings window.
    pub hud_appearance: Appearance,
    pub hud_position: HudPosition,
    /// Points. Only read to migrate settings written before height levels existed.
    pub hud_offset: u32,
    /// Range -2 through 12; absent in older files.
    pub hud_height_level: Option<i8>,
    pub display_language: DisplayLanguage,
    /// Off by default: a cloud text model never gets the text around the cursor or the selection. A local one always
    /// may (ADR-0008); see [`Config::uses_surrounding_text`](super::Config::uses_surrounding_text).
    pub cursor_text_to_cloud: bool,
    /// Looks for a newer release on launch and periodically; off means Dito only checks when asked (ADR-0008).
    #[serde(default = "default_auto_check_updates")]
    pub auto_check_updates: bool,
    /// Absent follows the running build (see [`UpdateChannel::of_version`]) until the user picks one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_channel: Option<UpdateChannel>,
}

/// Which releases the update check offers. Channels are cumulative: each one also accepts every more stable one, so
/// the declaration order (most stable first) is the acceptance order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateChannel {
    Stable,
    Beta,
    Alpha,
}

impl UpdateChannel {
    pub const ALL: [Self; 3] = [Self::Stable, Self::Beta, Self::Alpha];

    /// The channel a version belongs to by its prerelease label: `alpha` is Alpha, no label is Stable, and any other
    /// label (`beta`, `rc`) is Beta.
    pub fn of_version(version: &semver::Version) -> Self {
        match version.pre.split('.').next() {
            Some("") | None => Self::Stable,
            Some("alpha") => Self::Alpha,
            Some(_) => Self::Beta,
        }
    }

    pub fn accepts(self, release: Self) -> bool {
        release <= self
    }
}

fn default_auto_check_updates() -> bool {
    true
}

impl General {
    /// Canonical order, even when a hand-edited config contains duplicates or a different order.
    pub fn hud_languages(&self) -> impl Iterator<Item = PreferredLanguage> + '_ {
        PreferredLanguage::ALL.into_iter().filter(|language| self.hud_languages.contains(language))
    }

    pub fn toggle_hud_language(&mut self, language: PreferredLanguage) {
        if self.hud_languages.contains(&language) {
            self.hud_languages.retain(|&item| item != language);
        } else {
            self.hud_languages.push(language);
        }
    }

    pub fn lang(&self) -> Lang {
        self.display_language.resolve()
    }

    pub fn effective_update_channel(&self, current_version: &semver::Version) -> UpdateChannel {
        self.update_channel.unwrap_or_else(|| UpdateChannel::of_version(current_version))
    }
}

impl Default for General {
    fn default() -> Self {
        Self {
            shortcut: DEFAULT_SHORTCUT.into(),
            secondary_shortcut: None,
            command_shortcut: String::new(),
            secondary_command_shortcut: None,
            tools_shortcut: DEFAULT_TOOLS_SHORTCUT.into(),
            confirm_before_replace: false,
            record_mode: RecordMode::Toggle,
            insert_method: InsertMethod::KeyInput,
            music_mute: MusicMuteMode::Auto,
            microphone: String::new(),
            microphone_auto: BTreeMap::new(),
            preferred_language: PreferredLanguage::Auto,
            hud_languages: PreferredLanguage::ALL.to_vec(),
            launch_at_login: true,
            show_dock_icon: false,
            appearance: Appearance::System,
            hud_appearance: Appearance::Dark,
            hud_position: HudPosition::Centered,
            hud_offset: DEFAULT_HUD_OFFSET,
            hud_height_level: None,
            display_language: DisplayLanguage::System,
            cursor_text_to_cloud: false,
            auto_check_updates: default_auto_check_updates(),
            update_channel: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{General, PreferredLanguage, UpdateChannel};

    #[test]
    fn legacy_configs_keep_all_shortcuts_and_an_empty_selection_stays_empty() {
        let legacy: General = toml::from_str("preferred_language = 'en'").unwrap();
        assert!(legacy.hud_languages().eq(PreferredLanguage::ALL));
        let hidden: General = toml::from_str("hud_languages = []").unwrap();
        assert_eq!(hidden.hud_languages().count(), 0);
    }

    #[test]
    fn the_command_shortcut_is_unset_until_chosen() {
        assert_eq!(General::default().command_shortcut, "");
        let fresh: General = toml::from_str("shortcut = 'Fn'").unwrap();
        assert_eq!(fresh.command_shortcut, "");
        let saved: General = toml::from_str(&toml::to_string(&General::default()).unwrap()).unwrap();
        assert_eq!(saved, General::default(), "an unset shortcut survives a save");
    }

    #[test]
    fn the_tools_shortcut_starts_at_its_default_and_an_empty_id_turns_it_off() {
        assert_eq!(General::default().tools_shortcut, "Control+Option+T");
        let fresh: General = toml::from_str("shortcut = 'Fn'").unwrap();
        assert_eq!(fresh.tools_shortcut, "Control+Option+T", "a config without the field gets the default");
        let off: General = toml::from_str("tools_shortcut = ''").unwrap();
        assert_eq!(off.tools_shortcut, "", "an empty id is a deliberate off");
        let saved: General = toml::from_str(&toml::to_string(&off).unwrap()).unwrap();
        assert_eq!(saved.tools_shortcut, "", "an empty id survives a save");
    }

    #[test]
    fn update_settings_default_to_checking_and_following_the_build() {
        let v = |text| semver::Version::parse(text).unwrap();
        let fresh: General = toml::from_str("shortcut = 'Fn'").unwrap();
        assert!(fresh.auto_check_updates);
        assert_eq!(fresh.update_channel, None);
        for (build, channel) in [
            ("1.0.0-alpha.1", UpdateChannel::Alpha),
            ("1.0.1-beta.3", UpdateChannel::Beta),
            ("2.0.0-rc.1", UpdateChannel::Beta),
            ("1.0.0", UpdateChannel::Stable),
        ] {
            assert_eq!(fresh.effective_update_channel(&v(build)), channel, "{build}");
        }
        let chosen: General = toml::from_str("update_channel = 'stable'\nauto_check_updates = false").unwrap();
        assert_eq!(chosen.effective_update_channel(&v("1.0.0-alpha.1")), UpdateChannel::Stable);
        assert!(!chosen.auto_check_updates);
        let saved: General = toml::from_str(&toml::to_string(&chosen).unwrap()).unwrap();
        assert_eq!(saved, chosen);
        assert!(toml::from_str::<General>("update_channel = 'nightly'").is_err());
    }

    #[test]
    fn channels_accept_themselves_and_every_more_stable_channel() {
        use UpdateChannel::{Alpha, Beta, Stable};
        let accepted = |channel: UpdateChannel| UpdateChannel::ALL.into_iter().filter(move |&r| channel.accepts(r));
        assert!(accepted(Stable).eq([Stable]));
        assert!(accepted(Beta).eq([Stable, Beta]));
        assert!(accepted(Alpha).eq([Stable, Beta, Alpha]));
    }

    #[test]
    fn shortcut_changes_are_independent_of_the_preferred_language() {
        let mut general: General = toml::from_str(
            "preferred_language = 'en'
hud_languages = ['zh', 'auto', 'auto']",
        )
        .unwrap();
        assert!(general.hud_languages().eq([PreferredLanguage::Auto, PreferredLanguage::Zh]));
        general.toggle_hud_language(PreferredLanguage::Auto);
        assert!(general.hud_languages().eq([PreferredLanguage::Zh]));
        assert_eq!(general.preferred_language, PreferredLanguage::En);
    }
}
