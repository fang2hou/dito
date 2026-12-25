//! What the screenshot harness reads and steers on the settings window.

use dito_core::config::Appearance;
use dito_core::secrets::Role;
use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::hud::StylePreview;
use crate::settings::asr_editor::EditorPreview;

use super::Settings;

impl Settings {
    pub fn asr_config_editor(&self, cx: &App) -> Entity<crate::settings::asr_editor::AsrEditor> {
        self.models.read(cx).editor.clone()
    }

    pub fn health_hover_probe(&self) -> (Option<Bounds<Pixels>>, bool) {
        (self.chrome.health_dot_bounds(), self.chrome.health_hovered())
    }

    pub fn set_hud_appearance(&self, appearance: Appearance, cx: &mut App) {
        self.general.update(cx, |general, cx| general.set_hud_appearance(appearance, cx));
    }

    pub fn hud_preview(&self, cx: &App) -> Option<Entity<StylePreview>> {
        self.general.read(cx).hud_preview(cx)
    }

    pub fn hud_height_bounds(&self, cx: &App) -> Bounds<Pixels> {
        self.general.read(cx).hud_height_bounds(cx)
    }

    pub fn open_general_select(&mut self, id: &'static str, cx: &mut Context<Self>) {
        self.general.update(cx, |g, cx| g.open_select(id, cx));
    }

    pub fn preview_prompts(&self, case: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.prompts.update(cx, |p, cx| p.preview(case, window, cx));
    }

    pub fn preview_polish_again(&self, id: i64, cx: &mut Context<Self>) {
        self.history.update(cx, |history, cx| history.preview_polish_again(id, cx));
    }

    pub fn probe_wordbook(&self, case: &str, arg: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.wordbook.update(cx, |d, cx| d.probe(case, arg, window, cx));
    }

    pub fn wordbook_suggested(&self, cx: &App) -> Vec<String> {
        self.wordbook.read(cx).suggested()
    }

    pub fn wordbook_failure(&self, cx: &App) -> Option<&'static str> {
        self.wordbook.read(cx).failure_name()
    }

    #[cfg(feature = "screenshots")]
    pub fn wordbook_watch_marker(&mut self, term: &str, cx: &mut Context<Self>) {
        self.wordbook.update(cx, |page, cx| page.watch_marker(term, cx));
    }

    #[cfg(feature = "screenshots")]
    pub fn wordbook_marker(&self, cx: &App) -> Option<Bounds<Pixels>> {
        self.wordbook.read(cx).marker()
    }

    #[cfg(feature = "screenshots")]
    pub fn wordbook_listed(&self, cx: &App) -> Vec<String> {
        self.wordbook.read(cx).listed()
    }

    /// How many words are selected, and the entry the Edit word dialog edits with the id of its error.
    #[cfg(feature = "screenshots")]
    pub fn wordbook_state(&self, cx: &App) -> (Option<usize>, Option<(String, Option<&'static str>)>) {
        let page = self.wordbook.read(cx);
        (page.selection(), page.editing())
    }

    pub fn probe_models(&self, case: &str, arg: &str, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.models.update(cx, |m, cx| m.probe(case, arg, text, window, cx));
    }

    pub fn models_probe(&self, window: &Window, cx: &App) -> crate::settings::ModelsProbe {
        self.models.read(cx).probe_state(window, cx)
    }

    pub fn preview_models(
        &self,
        role: Role,
        editor: Option<EditorPreview>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.models.update(cx, |m, cx| m.preview(role, editor, window, cx));
    }
}
