use dito_agent::Rights;
use serde::{Deserialize, Serialize};

use super::Config;
use crate::prompts::{AppRules, PromptId};

/// What AI agents on this Mac may do with Dito (ADR-0017). Everything is off until the user turns it on.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentSettings {
    /// The main switch: without it there is no socket.
    pub enabled: bool,
    pub rights: Rights,
    /// The user's text of every prompt an agent changed, until the user decides about the change.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub kept_prompts: Vec<KeptPrompt>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeptPrompt {
    pub prompt: PromptId,
    pub text: AppRules,
}

impl AgentSettings {
    /// What the user had before the first change of an agent.
    pub fn kept_prompt(&self, prompt: &PromptId) -> Option<&AppRules> {
        self.kept_prompts.iter().find(|kept| kept.prompt == *prompt).map(|kept| &kept.text)
    }

    pub fn forget_kept_prompt(&mut self, prompt: &PromptId) {
        self.kept_prompts.retain(|kept| kept.prompt != *prompt);
    }
}

impl Config {
    pub fn change_prompt_for_agent(&mut self, prompt: &PromptId, text: AppRules) {
        match self.agents.kept_prompt(prompt) {
            None => {
                let kept = KeptPrompt { prompt: prompt.clone(), text: self.prompts.text(prompt) };
                self.agents.kept_prompts.push(kept);
            }
            Some(kept) if *kept == text => self.agents.forget_kept_prompt(prompt),
            Some(_) => {}
        }
        self.prompts.set_text(prompt, text);
    }

    /// Does nothing when no change of an agent is left to undo.
    pub fn undo_agent_change(&mut self, prompt: &PromptId) {
        if let Some(text) = self.agents.kept_prompt(prompt).cloned() {
            self.prompts.set_text(prompt, text);
            self.agents.forget_kept_prompt(prompt);
        }
    }
}
