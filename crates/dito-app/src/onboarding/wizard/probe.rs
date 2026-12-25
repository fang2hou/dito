//! What the screenshot harness steers on the wizard.

use dito_core::config::RecordMode;
use gpui_kit::*;

use crate::ui::TestState;

use super::{Onboarding, Step};

impl Onboarding {
    pub fn show_step(&mut self, n: usize, cx: &mut Context<Self>) {
        const ALL: [Step; 7] =
            [Step::Welcome, Step::Permissions, Step::Usage, Step::Shortcut, Step::Engine, Step::Prepare, Step::Try];
        self.step = ALL[n];
        self.local = n != 6 || self.local;
        self.supersede_pending_test();
        cx.notify();
    }

    pub fn set_mode(&mut self, mode: RecordMode, cx: &mut Context<Self>) {
        self.mode = mode;
        cx.notify();
    }

    pub fn show_provider_form(&mut self, cx: &mut Context<Self>) {
        self.step = Step::Prepare;
        self.local = false;
        self.supersede_pending_test();
        cx.notify();
    }

    /// The page as it opens after speech recognition was connected.
    pub fn show_text_model(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.step = Step::TextModel;
        self.local = false;
        self.open_text_model(window, cx);
    }

    pub fn show_text_model_test(&mut self, model: &str, test: TestState, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(shown) = self.text.draft.active_mut() {
            *shown.target.model_mut() = model.to_owned();
        }
        self.text.model.update(cx, |input, cx| input.set_value(model.to_owned(), window, cx));
        self.text.test = test;
        cx.notify();
    }
}
