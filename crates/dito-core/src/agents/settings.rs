//! The settings agents may read and change, and what each change needs (ADR-0017). Everything that is not listed here
//! is refused, and so is a new setting until someone adds it.

use serde::Deserialize;
use serde_json::{Value, json};

use crate::config::{Config, Source};

pub const MAX_CHANGES: usize = 3;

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

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    #[error("Agents cannot change this setting: {0}. read_settings lists the ones they can.")]
    NotListed(String),
    #[error("{} takes one of these values: {allowed}", .setting.name())]
    WrongValue { setting: Setting, allowed: Value },
    #[error("general.cursor_text_to_cloud has an effect only with a cloud text model, and Dito uses a local one.")]
    NeedsCloudModel,
    #[error("One request changes 1 to {MAX_CHANGES} settings, each of them once.")]
    WrongCount,
}

/// One entry of the `changes` of the tool.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Wanted {
    name: String,
    value: Value,
}

enum Values {
    Switch,
    One(&'static [&'static str]),
    Several(&'static [&'static str]),
    Level(std::ops::RangeInclusive<i64>),
}

struct Spec {
    name: &'static str,
    values: Values,
    get: fn(&Config) -> Value,
    set: fn(&mut Config, Value) -> serde_json::Result<()>,
}

macro_rules! spec {
    ($first:ident $(. $rest:ident)*, $values:expr) => {
        Spec {
            name: concat!(stringify!($first) $(, ".", stringify!($rest))*),
            values: $values,
            get: |cfg| json!(cfg.$first $(. $rest)*),
            set: |cfg, value| {
                cfg.$first $(. $rest)* = serde_json::from_value(value)?;
                Ok(())
            },
        }
    };
}

const APPEARANCES: Values = Values::One(&["system", "light", "dark"]);
const SPOKEN_LANGUAGES: &[&str] = &["auto", "ja", "en", "zh"];

impl Setting {
    pub const ALL: [Self; 18] = [
        Self::RecordMode,
        Self::MusicMute,
        Self::PreferredLanguage,
        Self::HudLanguages,
        Self::DisplayLanguage,
        Self::Appearance,
        Self::HudAppearance,
        Self::ShowDockIcon,
        Self::HudPosition,
        Self::HudHeightLevel,
        Self::InsertMethod,
        Self::ConfirmBeforeReplace,
        Self::CursorTextToCloud,
        Self::AutoCheckUpdates,
        Self::Polish,
        Self::WordbookForPolish,
        Self::AutoTitle,
        Self::WordbookSuggestions,
    ];

    fn spec(self) -> Spec {
        match self {
            Self::RecordMode => spec!(general.record_mode, Values::One(&["toggle", "hold"])),
            Self::MusicMute => spec!(general.music_mute, Values::One(&["off", "auto"])),
            Self::PreferredLanguage => spec!(general.preferred_language, Values::One(SPOKEN_LANGUAGES)),
            Self::HudLanguages => Spec {
                get: |cfg| json!(cfg.general.hud_languages().collect::<Vec<_>>()),
                ..spec!(general.hud_languages, Values::Several(SPOKEN_LANGUAGES))
            },
            Self::DisplayLanguage => {
                spec!(general.display_language, Values::One(&["system", "ja", "en", "zh", "zh_hant", "ko", "mn", "fr"]))
            }
            Self::Appearance => spec!(general.appearance, APPEARANCES),
            Self::HudAppearance => spec!(general.hud_appearance, APPEARANCES),
            Self::ShowDockIcon => spec!(general.show_dock_icon, Values::Switch),
            Self::HudPosition => spec!(general.hud_position, Values::One(&["centered", "pointer"])),
            Self::HudHeightLevel => Spec {
                get: |cfg| json!(cfg.general.hud_height_level()),
                ..spec!(general.hud_height_level, Values::Level(-2..=12))
            },
            Self::InsertMethod => spec!(general.insert_method, Values::One(&["key_input", "paste"])),
            Self::ConfirmBeforeReplace => spec!(general.confirm_before_replace, Values::Switch),
            Self::CursorTextToCloud => spec!(general.cursor_text_to_cloud, Values::Switch),
            Self::AutoCheckUpdates => spec!(general.auto_check_updates, Values::Switch),
            Self::Polish => spec!(polish.enabled, Values::Switch),
            Self::WordbookForPolish => spec!(wordbook_for_polish, Values::Switch),
            Self::AutoTitle => spec!(transcription.auto_title, Values::Switch),
            Self::WordbookSuggestions => spec!(wordbook_suggestions, Values::Switch),
        }
    }

    /// Its place in `config.toml`.
    pub fn name(self) -> &'static str {
        self.spec().name
    }

    fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|setting| setting.name() == name)
    }

    pub fn value(self, cfg: &Config) -> Value {
        (self.spec().get)(cfg)
    }

    /// Whether changing it to `new` sends the user's content to another place or lowers a protection.
    fn needs_click(self, cfg: &Config, new: &Value) -> bool {
        match self {
            Self::InsertMethod => *new == "paste",
            Self::ConfirmBeforeReplace | Self::AutoCheckUpdates => *new == false,
            Self::CursorTextToCloud | Self::WordbookSuggestions => *new == true,
            Self::Polish | Self::WordbookForPolish | Self::AutoTitle => *new == true && uses_cloud_text(cfg),
            Self::RecordMode
            | Self::MusicMute
            | Self::PreferredLanguage
            | Self::HudLanguages
            | Self::DisplayLanguage
            | Self::Appearance
            | Self::HudAppearance
            | Self::ShowDockIcon
            | Self::HudPosition
            | Self::HudHeightLevel => false,
        }
    }

    fn set(self, cfg: &mut Config, value: Value) -> Result<(), Refusal> {
        if self == Self::CursorTextToCloud && !uses_cloud_text(cfg) {
            return Err(Refusal::NeedsCloudModel);
        }
        let Spec { values, set, .. } = self.spec();
        let wrong = || Refusal::WrongValue { setting: self, allowed: values.listed() };
        let value = values.read(value).ok_or_else(wrong)?;
        set(cfg, value).map_err(|_| wrong())
    }
}

fn uses_cloud_text(cfg: &Config) -> bool {
    cfg.text_model.source == Source::Provider
}

impl Values {
    /// The value in its own type. A string stands for it too: the `dito` command has only strings, and some agents
    /// send them for every type.
    fn read(&self, value: Value) -> Option<Value> {
        let value = match (self, value) {
            (Self::Switch | Self::Level(_), Value::String(text)) => serde_json::from_str(&text).ok()?,
            (Self::Several(_), Value::String(text)) => {
                json!(text.split(',').map(str::trim).filter(|part| !part.is_empty()).collect::<Vec<_>>())
            }
            (_, value) => value,
        };
        let fits = match self {
            Self::Switch => value.is_boolean(),
            Self::One(allowed) => value.as_str().is_some_and(|value| allowed.contains(&value)),
            Self::Several(allowed) => value
                .as_array()
                .is_some_and(|values| values.iter().all(|v| v.as_str().is_some_and(|v| allowed.contains(&v)))),
            Self::Level(range) => value.as_i64().is_some_and(|value| range.contains(&value)),
        };
        fits.then_some(value)
    }

    fn listed(&self) -> Value {
        match self {
            Self::Switch => json!([true, false]),
            Self::One(allowed) => json!(allowed),
            Self::Several(allowed) => json!({ "any_of": allowed }),
            Self::Level(range) => json!({ "from": range.start(), "to": range.end() }),
        }
    }

    fn all(&self) -> Vec<Value> {
        match self {
            Self::Switch => vec![json!(true), json!(false)],
            Self::One(allowed) => allowed.iter().map(|value| json!(value)).collect(),
            Self::Several(_) | Self::Level(_) => Vec::new(),
        }
    }
}

/// A request checked against one configuration, and that configuration with all of its changes.
pub(super) struct Reviewed {
    pub(super) config: Config,
    pub(super) changes: Vec<SettingChange>,
    pub(super) needs_click: bool,
}

/// Judges and applies a request on the same configuration, so nothing can change in between.
pub(super) fn review(cfg: &Config, wanted: Vec<Wanted>) -> Result<Reviewed, Refusal> {
    let mut config = cfg.clone();
    let mut settings: Vec<Setting> = Vec::new();
    for Wanted { name, value } in wanted {
        let setting = Setting::named(&name).ok_or(Refusal::NotListed(name))?;
        if settings.contains(&setting) {
            return Err(Refusal::WrongCount);
        }
        setting.set(&mut config, value)?;
        settings.push(setting);
    }
    if !(1..=MAX_CHANGES).contains(&settings.len()) {
        return Err(Refusal::WrongCount);
    }
    let changes: Vec<_> = settings
        .into_iter()
        .map(|setting| SettingChange { setting, old: setting.value(cfg), new: setting.value(&config) })
        .collect();
    let needs_click =
        changes.iter().any(|SettingChange { setting, old, new }| old != new && setting.needs_click(&config, new));
    Ok(Reviewed { config, changes, needs_click })
}

pub(super) fn listing(cfg: &Config) -> Value {
    let settings: Vec<_> = Setting::ALL
        .into_iter()
        .map(|setting| {
            let Spec { name, values, get, .. } = setting.spec();
            if setting == Setting::CursorTextToCloud && !uses_cloud_text(cfg) {
                return json!({ "name": name, "value": get(cfg), "allowed": [], "why": Refusal::NeedsCloudModel.to_string() });
            }
            let asks: Vec<_> = values.all().into_iter().filter(|value| setting.needs_click(cfg, value)).collect();
            json!({ "name": name, "value": get(cfg), "allowed": values.listed(), "user_must_confirm": asks })
        })
        .collect();
    json!({ "settings": settings })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cloud_or_local(source: Source) -> Config {
        let mut cfg = Config::default();
        cfg.text_model.source = source;
        cfg
    }

    #[test]
    fn every_listed_value_is_accepted_and_ends_up_under_its_name_in_the_file() {
        for setting in Setting::ALL {
            let values = match setting.spec().values {
                Values::Several(all) => vec![json!([]), json!(all)],
                Values::Level(range) => vec![json!(range.start()), json!(range.end())],
                values => values.all(),
            };
            for value in values {
                let mut cfg = cloud_or_local(Source::Provider);
                setting.set(&mut cfg, value.clone()).unwrap();
                assert_eq!(setting.value(&cfg), value, "{}", setting.name());
                let file = serde_json::to_value(&cfg).unwrap();
                let saved = setting.name().split('.').fold(&file, |table, key| &table[key]);
                assert_eq!(*saved, value, "{}", setting.name());
            }
        }
    }

    #[test]
    fn the_user_confirms_what_sends_content_elsewhere_or_lowers_a_protection() {
        let asks = |source| -> Vec<_> {
            let cfg = cloud_or_local(source);
            Setting::ALL
                .into_iter()
                .flat_map(|setting| setting.spec().values.all().into_iter().map(move |value| (setting, value)))
                .filter(|(setting, value)| setting.needs_click(&cfg, value))
                .map(|(setting, value)| format!("{}={value}", setting.name()))
                .collect()
        };
        let always = [
            r#"general.insert_method="paste""#,
            "general.confirm_before_replace=false",
            "general.cursor_text_to_cloud=true",
            "general.auto_check_updates=false",
        ];
        let cloud = ["polish.enabled=true", "wordbook_for_polish=true", "transcription.auto_title=true"];
        let last = ["wordbook_suggestions=true"];
        assert_eq!(asks(Source::Local), [&always[..], &last].concat());
        assert_eq!(asks(Source::Provider), [&always[..], &cloud, &last].concat());
    }

    #[test]
    fn a_value_that_is_already_set_asks_nobody() {
        let mut cfg = Config::default();
        cfg.general.insert_method = crate::config::InsertMethod::Paste;
        let paste = Wanted { name: "general.insert_method".into(), value: json!("paste") };
        assert!(!review(&cfg, vec![paste]).unwrap().needs_click);
    }

    #[test]
    fn text_near_the_cursor_is_out_of_reach_with_a_local_model() {
        let wanted = || vec![Wanted { name: "general.cursor_text_to_cloud".into(), value: json!(true) }];
        let refused = review(&cloud_or_local(Source::Local), wanted()).err();
        assert_eq!(refused, Some(Refusal::NeedsCloudModel));
        assert!(review(&cloud_or_local(Source::Provider), wanted()).unwrap().needs_click);
    }
}
