use serde::Deserialize;
use serde_json::{Value, json};

use super::access::{PromptName, readable};
use super::difference::PromptChange;
use crate::config::Config;
use crate::i18n::Lang;
use crate::prompts::{AppRules, AppTarget, PromptId, Prompts};

const COMMON: &str = "common";
/// The user reads all of it on the card.
const MAX_CHARS: usize = 10_000;
const MAX_LINES: usize = 500;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(super) enum Refusal {
    #[error("Dito has no such prompt: {0}. read_prompts lists the ids of the apps, and common is the common rules.")]
    Unknown(String),
    #[error("The common rules have no examples. Nothing was changed.")]
    CommonExamples,
    #[error(
        "A prompt from an agent has at most {MAX_CHARS} characters and {MAX_LINES} lines, with its examples. Nothing \
         was changed."
    )]
    TooLong,
    #[error(
        "There is nothing to undo: no agent changed this prompt, or the user has edited or kept it since. Nothing was \
         changed."
    )]
    NothingToUndo,
}

/// The languages that have prompts of their own.
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum PromptLanguage {
    Ja,
    En,
    Zh,
}

impl From<PromptLanguage> for Lang {
    fn from(language: PromptLanguage) -> Self {
        match language {
            PromptLanguage::Ja => Self::Ja,
            PromptLanguage::En => Self::En,
            PromptLanguage::Zh => Self::Zh,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WantedPrompt {
    pub(super) language: PromptLanguage,
    pub(super) target: String,
    instruction: String,
    /// Left out: they stay as they are.
    examples: Option<Vec<String>>,
}

/// The common rules, and the rules of every app the Prompts page can show.
pub(super) fn listing(prompts: &Prompts, language: PromptLanguage) -> Value {
    let set = prompts.set(language.into());
    let own = prompts.applications.keys().cloned().map(AppTarget::Application);
    let targets: Vec<_> = AppTarget::all()
        .into_iter()
        .chain(own)
        .filter(|target| prompts.target_enabled(target))
        .map(|target| {
            let rules = set.app_rules(&target);
            json!({
                "id": target,
                "name": app_name(prompts, &target),
                "instruction": rules.instruction,
                "examples": rules.samples
            })
        })
        .collect();
    json!({ "common": set.base, "targets": targets })
}

fn app_name<'a>(prompts: &'a Prompts, target: &'a AppTarget) -> &'a str {
    match target {
        AppTarget::Application(id) => &prompts.applications[id],
        _ => target.label(),
    }
}

pub(super) fn named(prompts: &Prompts, language: PromptLanguage, target: &str) -> Result<PromptName, Refusal> {
    let language = language.into();
    if target == COMMON {
        return Ok(PromptName { id: PromptId { language, target: None }, app: None });
    }
    let target = serde_json::from_value::<AppTarget>(target.into())
        .ok()
        .filter(|target| prompts.target_enabled(target))
        .ok_or_else(|| Refusal::Unknown(target.to_owned()))?;
    let app = (target != AppTarget::General).then(|| app_name(prompts, &target).to_owned());
    Ok(PromptName { id: PromptId { language, target: Some(target) }, app })
}

pub(super) fn change(prompts: &Prompts, prompt: PromptName, wanted: WantedPrompt) -> Result<PromptChange, Refusal> {
    let old = prompts.text(&prompt.id);
    if prompt.id.target.is_none() && wanted.examples.is_some() {
        return Err(Refusal::CommonExamples);
    }
    let samples = match wanted.examples {
        Some(examples) => examples.iter().map(|example| readable_lines(example)).collect(),
        None => old.samples.clone(),
    };
    let new = AppRules { instruction: readable_lines(&wanted.instruction), samples };
    let texts = || std::iter::once(&new.instruction).chain(&new.samples);
    let chars: usize = texts().map(|text| text.chars().count()).sum();
    let lines: usize = texts().map(|text| text.split('\n').count()).sum();
    if chars > MAX_CHARS || lines > MAX_LINES {
        return Err(Refusal::TooLong);
    }
    Ok(PromptChange { prompt, undo: false, old, new })
}

pub(super) fn undo(cfg: &Config, prompt: PromptName) -> Result<PromptChange, Refusal> {
    let new = cfg.agents.kept_prompt(&prompt.id).cloned().ok_or(Refusal::NothingToUndo)?;
    Ok(PromptChange { old: cfg.prompts.text(&prompt.id), prompt, undo: true, new })
}

/// The configuration with `change`, or `None` once it would do something else than the card shows.
pub(super) fn apply(cfg: &Config, change: &PromptChange) -> Option<Config> {
    let PromptChange { prompt: PromptName { id, .. }, undo, old, new } = change;
    let exists = id.target.as_ref().is_none_or(|target| cfg.prompts.target_enabled(target));
    let undoes = !undo || cfg.agents.kept_prompt(id) == Some(new);
    (exists && undoes && cfg.prompts.text(id) == *old).then(|| {
        let mut next = cfg.clone();
        if *undo {
            next.undo_agent_change(id)
        } else {
            next.change_prompt_for_agent(id, new.clone())
        }
        next
    })
}

/// What the card shows is what gets saved, so nothing in it may hide or reorder text.
fn readable_lines(text: &str) -> String {
    let text = text.replace("\r\n", "\n");
    text.trim_end().split('\n').map(readable).collect::<Vec<_>>().join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wanted(instruction: String, examples: Option<Vec<String>>) -> WantedPrompt {
        WantedPrompt { language: PromptLanguage::Ja, target: String::new(), instruction, examples }
    }

    #[test]
    fn a_text_from_an_agent_keeps_its_lines_and_nothing_that_hides_or_reorders_text() {
        let prompts = Prompts::default();
        let slack = named(&prompts, PromptLanguage::Ja, "slack").unwrap();
        let text = "a\r\n- b\u{202e}c\u{200b}d\te\u{e0041}\u{fe0f}\n\n";
        let change = change(&prompts, slack, wanted(text.into(), Some(vec!["x\u{2066}\ny".into()]))).unwrap();
        assert_eq!(change.new.instruction, "a\n- b c d e \u{fe0f}");
        assert_eq!(change.new.samples, ["x \ny"]);
    }

    #[test]
    fn a_text_from_an_agent_keeps_what_shapes_its_characters_but_no_text_hidden_in_that_way() {
        let prompts = Prompts::default();
        let stored = |text: &str| {
            let common = named(&prompts, PromptLanguage::Ja, COMMON).unwrap();
            change(&prompts, common, wanted(text.into(), None)).unwrap().new.instruction
        };
        let text = "\u{845b}\u{e0100}\u{57ce}\n\u{2764}\u{fe0f}\u{200d}\u{1f525}\n\u{645}\u{6cc}\u{200c}\u{62e}\n\u{1820}\u{180b}\u{1821}";
        assert_eq!(stored(text), text);
        assert_eq!(stored("a\u{e0101}\u{e0102}\u{e0103}b\u{200c}\u{200c}\u{200d}c"), "a\u{e0101}  b\u{200c} \u{200d}c");
    }

    #[test]
    fn a_text_the_user_could_not_read_through_is_refused() {
        let prompts = Prompts::default();
        let slack = || named(&prompts, PromptLanguage::Ja, "slack").unwrap();
        let refused = |text: String, examples| change(&prompts, slack(), wanted(text, examples)).is_err();
        assert!(!refused("文".repeat(MAX_CHARS), Some(Vec::new())));
        assert!(refused("文".repeat(MAX_CHARS), Some(vec!["例".into()])));
        assert!(refused("a\n".repeat(MAX_LINES) + "a", Some(Vec::new())));
    }
}
