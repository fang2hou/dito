//! Prompts that change outside the page while it is open: an agent may change one, and the user decides here whether to
//! keep it (`design:settings/prompts/agent-change`).

use dito_core::config::Config;

use super::*;
use crate::ui::{cbk, text};

impl PromptsPage {
    /// Only what the user edited here is written, so a change by an agent to another text stays. An edit also decides
    /// about an earlier change by an agent, so the text kept for undoing it goes.
    pub(super) fn write_edits(&mut self) {
        let (drafts, edited) = (&self.drafts, &self.edited);
        let saved = self.st.cfg.update(|config| {
            let mut next = drafts.clone();
            let known = next.ids();
            for prompt in config.prompts.ids() {
                if known.contains(&prompt) && !edited.contains_key(&prompt) {
                    next.set_text(&prompt, config.prompts.text(&prompt));
                }
            }
            let stays = |prompt: &PromptId| {
                edited.get(prompt) != Some(&Edit::Own)
                    && prompt.target.as_ref().is_none_or(|target| next.target_enabled(target))
            };
            config.agents.kept_prompts.retain(|kept| stays(&kept.prompt));
            config.prompts = next;
        });
        self.save_error = saved.err().map(|error| {
            tracing::warn!("could not save prompt drafts: {error}");
            error.to_string()
        });
        if self.save_error.is_none() {
            self.edited.clear();
            // The page may be out of sight, and then it draws no frame that would say it.
            self.name_edited(HashSet::new());
        }
    }

    /// Tells agents which prompts the user is editing: those not saved yet, and `composing`.
    pub(super) fn name_edited(&self, composing: HashSet<PromptId>) {
        self.st.confirmations.set_edited_prompts(self.edited.keys().cloned().chain(composing).collect());
    }

    /// The undo and redo buttons. The line of an agent's change stays until the user's own text is back.
    pub(super) fn step(&mut self, prompt: &PromptId, to: Snapshot, window: &mut Window, cx: &mut Context<Self>) {
        let text = match &to {
            Snapshot::Common(text) => AppRules { instruction: text.clone(), samples: Vec::new() },
            Snapshot::Application(rules) => rules.clone(),
        };
        let decided = self.edited.get(prompt) == Some(&Edit::Own)
            || self.st.cfg.get().agents.kept_prompt(prompt).is_none_or(|own| *own == text);
        self.apply_snapshot(to, if decided { Edit::Own } else { Edit::Step }, window, cx);
    }

    /// Takes over texts that were changed elsewhere, and tells agents which ones the user is editing.
    pub(super) fn follow_configuration(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut composing = HashSet::new();
        for editor in [Editor::Common, Editor::Application] {
            if self.composing(editor, window, cx) {
                composing.insert(self.prompt(editor));
            }
        }
        let saved = self.st.cfg.get();
        for prompt in self.drafts.ids() {
            let busy = |prompt| self.edited.contains_key(prompt) || composing.contains(prompt);
            let exists = prompt.target.as_ref().is_none_or(|target| saved.prompts.target_enabled(target));
            let text = saved.prompts.text(&prompt);
            if exists && !busy(&prompt) && self.drafts.text(&prompt) != text {
                self.take_over(&prompt, text, window, cx);
            }
        }
        self.name_edited(composing);
    }

    /// One step in the history of its editor, so the undo button brings back what was there.
    fn take_over(&mut self, prompt: &PromptId, text: AppRules, window: &mut Window, cx: &mut Context<Self>) {
        self.drafts.set_text(prompt, text.clone());
        let snapshot = match prompt.target {
            None => Snapshot::Common(text.instruction),
            Some(_) => Snapshot::Application(text),
        };
        if let Some(history) = self.histories.get_mut(prompt) {
            history.replace(snapshot.clone());
        }
        if [Editor::Common, Editor::Application].into_iter().any(|editor| self.prompt(editor) == *prompt) {
            self.show(snapshot, window, cx);
        }
    }

    fn put_back(&mut self, prompt: &PromptId, cx: &mut Context<Self>) {
        self.decide(prompt, cx, Config::undo_agent_change);
        if self.undo_failed.is_none() {
            // A step that is not saved yet would overwrite it.
            self.edited.remove(prompt);
        }
    }

    fn decide(&mut self, prompt: &PromptId, cx: &mut Context<Self>, decision: fn(&mut Config, &PromptId)) {
        let saved = self.st.cfg.update(|config| decision(config, prompt));
        self.undo_failed = saved.err().map(|error| {
            tracing::warn!("could not save the decision about a prompt an agent changed: {error}");
            prompt.clone()
        });
        cx.notify();
    }

    fn changed_by_agent(&self, prompt: &PromptId) -> bool {
        self.edited.get(prompt) != Some(&Edit::Own) && self.st.cfg.get().agents.kept_prompt(prompt).is_some()
    }

    pub(super) fn decision_failed(&self, prompt: &PromptId) -> bool {
        self.undo_failed.as_ref() == Some(prompt) && self.changed_by_agent(prompt)
    }

    pub(super) fn agent_change(&self, c: &Ctx, editor: Editor, cx: &mut Context<Self>) -> Option<Div> {
        let prompt = self.prompt(editor);
        if !self.changed_by_agent(&prompt) {
            return None;
        }
        let p = c.p;
        let (undone, kept) = (prompt.clone(), prompt);
        let undo = cbk(cx, move |this: &mut Self, _, cx| this.put_back(&undone, cx));
        let keep = cbk(cx, move |this: &mut Self, _, cx| {
            this.decide(&kept, cx, |config, prompt| config.agents.forget_kept_prompt(prompt));
        });
        let id = |name: &str| ElementId::from(SharedString::from(format!("prompt-{editor:?}-agent-{name}")));
        ui::tip_label(id("keep"), c.t(Tr::PromptsKeepAgentChange));
        let message = text(c.t(Tr::PromptsChangedByAgent), 12., FontWeight::NORMAL, p.muted).line_height(px(18.));
        let answers = div()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(12.))
            .child(ui::small_text_link(id("undo"), &p, c.t(Tr::AsrEditorUndo), undo))
            .child(
                ui::close_button_with(id("keep"), &p, ui::CircleSize::Compact, keep)
                    .role(Role::Button)
                    .aria_label(c.t(Tr::PromptsKeepAgentChange))
                    .child(ui::tip_above(&p, &id("keep"))),
            );
        let row = div().w_full().h(px(24.)).flex_none().flex().items_center().justify_between().gap(px(12.));
        Some(row.child(message.min_w(px(0.)).truncate()).child(answers))
    }
}

#[cfg(all(test, feature = "screenshots"))]
mod tests;
