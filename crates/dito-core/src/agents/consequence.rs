//! What follows from the changes an agent asks for, as the confirmation card says it (`design:hud/agent-confirm`,
//! 21.13.3).

use reqwest::Url;

use crate::config::{CloudTextTarget, Config, InsertMethod, Source};
use crate::i18n::{Lang, Tr, fmt};

/// A place the user's content goes to, or a check that is dropped. One line on the card each.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Consequence {
    SendsAudio {
        host: String,
    },
    SendsText {
        host: String,
    },
    SendsTextAndCursorText {
        host: String,
    },
    SendsCursorText {
        host: String,
    },
    SendsWords {
        host: String,
    },
    /// What is said in meetings, while they run.
    SendsMeetings {
        host: String,
    },
    /// Their opening text, for a title.
    SendsMeetingOpening {
        host: String,
    },
    PassesClipboard,
    ReadsBack,
    DropsReplaceCheck,
    DropsUpdateCheck,
    /// The user has to ask the others in a meeting first.
    RecordsOthers,
}

impl Consequence {
    /// The server that gets the user's content.
    pub fn host(&self) -> Option<&str> {
        match self {
            Self::SendsAudio { host }
            | Self::SendsText { host }
            | Self::SendsTextAndCursorText { host }
            | Self::SendsCursorText { host }
            | Self::SendsWords { host }
            | Self::SendsMeetings { host }
            | Self::SendsMeetingOpening { host } => Some(host),
            Self::PassesClipboard
            | Self::ReadsBack
            | Self::DropsReplaceCheck
            | Self::DropsUpdateCheck
            | Self::RecordsOthers => None,
        }
    }

    pub fn text(&self, lang: Lang) -> String {
        match self {
            Self::SendsAudio { host } => fmt::agent_confirm_sends_audio(lang, host),
            Self::SendsText { host } => fmt::agent_confirm_sends_text(lang, host),
            Self::SendsTextAndCursorText { host } => fmt::agent_confirm_sends_text_and_cursor_text(lang, host),
            Self::SendsCursorText { host } => fmt::agent_confirm_sends_cursor_text(lang, host),
            Self::SendsWords { host } => fmt::agent_confirm_sends_words(lang, host),
            Self::SendsMeetings { host } => fmt::agent_confirm_sends_meeting_text(lang, host),
            Self::SendsMeetingOpening { host } => fmt::agent_confirm_sends_meeting(lang, host),
            Self::PassesClipboard => lang.tr(Tr::AgentConfirmPassesClipboard).to_owned(),
            Self::ReadsBack => lang.tr(Tr::AgentConfirmReadsBack).to_owned(),
            Self::DropsReplaceCheck => lang.tr(Tr::AgentConfirmDropsReplaceCheck).to_owned(),
            Self::DropsUpdateCheck => lang.tr(Tr::AgentConfirmDropsUpdateCheck).to_owned(),
            Self::RecordsOthers => lang.tr(Tr::AgentConfirmOthersRecorded).to_owned(),
        }
    }
}

/// Compares whole configurations, so a switch that starts others names them too: polishing sends the text near the
/// cursor and the wordbook's words, each when its own switch is on, and the text of meetings.
pub(super) fn consequences(before: &Config, after: &Config) -> Vec<Consequence> {
    let turned_on = |on: fn(&Config) -> bool| on(after) && !on(before);
    let turned_off = |on: fn(&Config) -> bool| on(before) && !on(after);
    let mut found = Vec::new();

    if after.text_model.source == Source::Provider {
        let host = || text_model_host(after);
        let polish = turned_on(|cfg| cfg.polish.enabled);
        let starts = |on: fn(&Config) -> bool| turned_on(on) || (polish && on(after));
        match (polish, starts(|cfg| cfg.general.cursor_text_to_cloud)) {
            (true, true) => found.push(Consequence::SendsTextAndCursorText { host: host() }),
            (true, false) => found.push(Consequence::SendsText { host: host() }),
            (false, true) => found.push(Consequence::SendsCursorText { host: host() }),
            (false, false) => {}
        }
        if starts(|cfg| cfg.wordbook_for_polish) {
            found.push(Consequence::SendsWords { host: host() });
        }
        if polish {
            found.push(Consequence::SendsMeetings { host: host() });
        } else if turned_on(|cfg| cfg.transcription.auto_title) {
            found.push(Consequence::SendsMeetingOpening { host: host() });
        }
    }
    if turned_on(|cfg| cfg.general.insert_method == InsertMethod::Paste) {
        found.push(Consequence::PassesClipboard);
    }
    if turned_on(|cfg| cfg.wordbook_suggestions) {
        found.push(Consequence::ReadsBack);
    }
    if turned_off(|cfg| cfg.general.confirm_before_replace) {
        found.push(Consequence::DropsReplaceCheck);
    }
    if turned_off(|cfg| cfg.general.auto_check_updates) {
        found.push(Consequence::DropsUpdateCheck);
    }
    found
}

/// The name of a configuration without a usable address stands in for its server, and the word for the cloud when the
/// selected configuration is gone.
pub(super) fn text_model_host(cfg: &Config) -> String {
    let host = cfg.text_model.active_text().and_then(|active| match &active.target {
        CloudTextTarget::Bedrock { region, .. } => {
            Some(region.trim()).filter(|region| !region.is_empty()).map(bedrock_host)
        }
        CloudTextTarget::Azure { endpoint: address, .. } | CloudTextTarget::Compat { base_url: address, .. } => {
            host_of(address)
        }
    });
    let lang = cfg.general.lang();
    host.unwrap_or_else(|| {
        stand_in(lang, cfg.text_model.text_configurations(lang).active().map(|active| active.name.as_str()))
    })
}

/// As [`text_model_host`].
pub(super) fn speech_model_host(cfg: &Config) -> String {
    let configurations = cfg.asr.speech_configurations();
    let address = configurations.active().and_then(|active| active.config["connection"]["base_url"].as_str());
    address.and_then(host_of).unwrap_or_else(|| stand_in(cfg.general.lang(), configurations.active_name()))
}

fn host_of(address: &str) -> Option<String> {
    Url::parse(address.trim()).ok()?.host_str().map(str::to_owned)
}

fn stand_in(lang: Lang, name: Option<&str>) -> String {
    let name = name.map(str::trim).filter(|name| !name.is_empty());
    name.unwrap_or_else(|| lang.tr(Tr::ModelsProvider)).to_owned()
}

fn bedrock_host(region: &str) -> String {
    format!("bedrock-runtime.{region}.amazonaws.com")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::DisplayLanguage;

    const HOST: &str = "inference-gateway.ap-northeast-1.models.example.net";

    fn cloud() -> Config {
        let mut cfg = Config::dev_azure();
        let configurations = cfg.text_model.text_configurations_mut(Lang::Ja);
        *configurations.active_mut().unwrap().target.address_mut() = format!("https://{HOST}/openai/v1");
        cfg.polish.enabled = false;
        cfg.transcription.auto_title = false;
        cfg
    }

    fn after(before: &Config, change: impl FnOnce(&mut Config)) -> Vec<Consequence> {
        let mut changed = before.clone();
        change(&mut changed);
        consequences(before, &changed)
    }

    #[test]
    fn turning_polishing_on_names_everything_it_starts_to_send_and_the_whole_host() {
        let host = || HOST.to_owned();
        let mut cfg = cloud();
        let text = [Consequence::SendsText { host: host() }, Consequence::SendsMeetings { host: host() }];
        assert_eq!(after(&cfg, |c| c.polish.enabled = true), text);

        cfg.wordbook_for_polish = true;
        cfg.transcription.auto_title = true;
        cfg.general.cursor_text_to_cloud = true;
        assert_eq!(
            after(&cfg, |c| c.polish.enabled = true),
            [
                Consequence::SendsTextAndCursorText { host: host() },
                Consequence::SendsWords { host: host() },
                Consequence::SendsMeetings { host: host() },
            ],
            "the titles send nothing that the meetings do not send"
        );
        cfg.text_model.source = Source::Local;
        assert!(after(&cfg, |c| c.polish.enabled = true).is_empty(), "a local model sends nothing");
    }

    #[test]
    fn each_switch_names_its_own_consequence() {
        let host = || HOST.to_owned();
        let cfg = cloud();
        let sends_cursor_text = [Consequence::SendsCursorText { host: host() }];
        assert_eq!(after(&cfg, |c| c.general.cursor_text_to_cloud = true), sends_cursor_text);
        assert_eq!(after(&cfg, |c| c.wordbook_for_polish = true), [Consequence::SendsWords { host: host() }]);
        assert_eq!(
            after(&cfg, |c| c.transcription.auto_title = true),
            [Consequence::SendsMeetingOpening { host: host() }]
        );
        assert_eq!(after(&cfg, |c| c.general.insert_method = InsertMethod::Paste), [Consequence::PassesClipboard]);
        assert_eq!(after(&cfg, |c| c.general.auto_check_updates = false), [Consequence::DropsUpdateCheck]);

        let mut careful = cfg.clone();
        careful.wordbook_suggestions = false;
        careful.general.confirm_before_replace = true;
        assert_eq!(after(&careful, |c| c.wordbook_suggestions = true), [Consequence::ReadsBack]);
        assert_eq!(after(&careful, |c| c.general.confirm_before_replace = false), [Consequence::DropsReplaceCheck]);
    }

    #[test]
    fn a_server_is_named_for_every_kind_of_configuration() {
        let mut cfg = cloud();
        cfg.text_model.text_configurations_mut(Lang::Ja).select("bedrock");
        assert_eq!(text_model_host(&cfg), "bedrock-runtime.ap-northeast-1.amazonaws.com");
        cfg.text_model.text_configurations_mut(Lang::Ja).select("compat");
        let name = cfg.text_model.text_configurations(Lang::Ja).active().unwrap().name.clone();
        assert_eq!(text_model_host(&cfg), name, "no address was entered yet");
        cfg.text_model.text_configurations_mut(Lang::Ja).selected = "removed".into();
        cfg.general.display_language = DisplayLanguage::Ja;
        assert_eq!(text_model_host(&cfg), Lang::Ja.tr(Tr::ModelsProvider));
    }
}
