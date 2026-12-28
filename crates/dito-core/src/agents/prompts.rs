use serde::Deserialize;
use serde_json::{Value, json};

use crate::i18n::Lang;
use crate::prompts::{AppTarget, Prompts};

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

/// The common rules, and the rules of every app the Prompts page can show.
pub(super) fn listing(prompts: &Prompts, language: PromptLanguage) -> Value {
    let set = prompts.set(language.into());
    let own = prompts.applications.keys().cloned().map(AppTarget::Application);
    let targets: Vec<_> = AppTarget::all()
        .into_iter()
        .chain(own)
        .filter(|target| prompts.target_enabled(target))
        .map(|target| {
            let name = match &target {
                AppTarget::Application(id) => &prompts.applications[id],
                _ => target.label(),
            };
            let rules = set.app_rules(&target);
            json!({ "id": target, "name": name, "instruction": rules.instruction, "examples": rules.samples })
        })
        .collect();
    json!({ "common": set.base, "targets": targets })
}
