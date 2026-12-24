use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use dito_core::config::CloudAsrConfiguration;
use dito_core::error::ProviderError;
use dito_core::provider::TestOutcome;
use gpui_kit::base::input::{Diagnostic, DiagnosticSeverity, Position};
use gpui_kit::prelude::*;
use gpui_kit::*;
use serde_json::Value;

use super::configuration_list::{self, KeyChange};
use super::drafts::Draft;
use super::validation::{check, error_row};
use crate::settings::configuration_panel::ConfigurationPanel;
use crate::settings::saved_key;
use crate::state::AppState;
use crate::ui::{self, EditorState, InputEvent, InputState};

mod configuration_tiles;
mod edit_panels;
mod modal;
#[cfg(feature = "screenshots")]
mod probe;
#[cfg(feature = "screenshots")]
pub use probe::{CloudAsrDraftState, CloudAsrFormState, EditorCommand};

const ISO_CODES: [(&str, &str); 4] = [("ja", "ja"), ("en", "en"), ("zh", "zh"), ("other", "en")];
const LOCALE_CODES: [(&str, &str); 4] = [("ja", "ja-JP"), ("en", "en-US"), ("zh", "zh-CN"), ("other", "en-US")];
const CHECK_DELAY: Duration = Duration::from_millis(200);

pub struct Changed;

/// `.0` is whether the save worked. The Models page keeps the failure banner for the whole page, so the editor only
/// reports.
pub struct SaveOutcome(pub bool);

pub struct Closed(pub bool);

#[cfg(feature = "screenshots")]
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum EditorPreview {
    Valid,
    End,
    Invalid,
    Help,
}

pub struct AsrEditor {
    st: Arc<AppState>,
    drafts: HashMap<String, Draft>,
    shown: String,
    name: Entity<InputState>,
    key: Entity<InputState>,
    tiles: ConfigurationPanel,
    help_focus: FocusHandle,
    help: bool,
    dialog: bool,
    help_scroll: ScrollHandle,
    page_scroll: ScrollHandle,
    motion: ui::MotionScope,
}

impl EventEmitter<Changed> for AsrEditor {}
impl EventEmitter<SaveOutcome> for AsrEditor {}
impl EventEmitter<Closed> for AsrEditor {}

impl AsrEditor {
    pub fn new(st: Arc<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        crate::services::watch_config(&st, cx);
        let name = cx.new(|cx| InputState::new(window, cx));
        cx.subscribe_in(&name, window, |this, _, event: &InputEvent, window, cx| match event {
            InputEvent::Change => this.name_edited(cx),
            InputEvent::Blur => this.name_left(window, cx),
            _ => {}
        })
        .detach();
        let key = cx.new(|cx| InputState::new(window, cx).masked(true));
        cx.subscribe_in(&key, window, |this, _, event: &InputEvent, window, cx| {
            if matches!(event, InputEvent::Change) {
                this.key_edited(window, cx);
            }
        })
        .detach();
        // The first draw shows a configuration: built with the Settings window, the editor touches the Keychain only
        // once its page is opened.
        Self {
            st,
            drafts: HashMap::new(),
            shown: String::new(),
            name,
            key,
            tiles: ConfigurationPanel::new(cx),
            help_focus: cx.focus_handle(),
            help: false,
            dialog: false,
            help_scroll: ScrollHandle::new(),
            page_scroll: ScrollHandle::new(),
            motion: ui::MotionScope::new(),
        }
    }

    /// For the onboarding wizard, which keeps its advanced editor inside its one existing overlay.
    pub fn new_dialog(st: Arc<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut editor = Self::new(st, window, cx);
        editor.dialog = true;
        editor.sync(window, cx);
        editor.focus_source(window, cx);
        editor
    }

    #[cfg(feature = "screenshots")]
    pub(in crate::settings) fn preview(&mut self, preview: EditorPreview, window: &mut Window, cx: &mut Context<Self>) {
        self.sync(window, cx);
        if preview == EditorPreview::Invalid {
            let source = self.draft().source.clone();
            let mut value: Value = serde_json::from_str(source.read(cx).value().as_ref()).expect("the draft was valid");
            value["language_map"].as_object_mut().expect("the draft has a language map").remove("other");
            source.update(cx, |s, cx| {
                s.replace_all(serde_json::to_string_pretty(&value).expect("a JSON value serializes"), window, cx)
            });
        }
        if preview == EditorPreview::End {
            let source = self.draft().source.clone();
            let value = source.read(cx).value().to_string();
            let row = value.lines().count().saturating_sub(1) as u32;
            let column = value.lines().last().map_or(0, |line| line.chars().count()) as u32;
            source.update(cx, |source, cx| source.set_cursor_position(Position::new(row, column), window, cx));
        }
        self.help = preview == EditorPreview::Help;
        if self.help {
            self.help_focus.focus(window, cx);
        }
        cx.emit(Changed);
        cx.notify();
    }

    /// The scroll area around the form tracks this handle, so the source editor can hand it the scrolling it cannot
    /// use (`design:settings/cloud-models/compact-window`).
    pub fn page_scroll(&self) -> &ScrollHandle {
        &self.page_scroll
    }

    fn draft(&self) -> &Draft {
        self.drafts.get(&self.shown).expect("the configuration the form shows has a draft")
    }

    fn focus_source(&self, window: &mut Window, cx: &mut App) {
        let focus = self.draft().source.read(cx).focus_handle(cx);
        focus.focus(window, cx);
    }

    /// Runs before every draw and after every change made here, because the selection also changes elsewhere.
    fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let config = self.st.cfg.get();
        let list = configuration_list::of(&config);
        self.drafts.retain(|id, _| list.items.iter().any(|configuration| configuration.id == *id));
        let id = match list.active() {
            Some(active) => active.id.clone(),
            // A hand-edited selection that names nothing: the form needs a configuration to show, so the first is
            // selected for real and requests then run what the form shows.
            None => {
                let Some(first) = list.items.first() else { return };
                self.saved(configuration_list::select(&self.st.cfg, &first.id), cx);
                first.id.clone()
            }
        };
        if self.shown != id {
            self.show(&id, window, cx);
        }
    }

    fn show(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let config = self.st.cfg.get();
        let list = configuration_list::of(&config);
        let Some(configuration) = list.items.iter().find(|configuration| configuration.id == id) else { return };
        self.start_draft(configuration, window, cx);
        self.name.update(cx, |input, cx| input.set_value(configuration.name.clone(), window, cx));
        let key = self.drafts[id].key.clone();
        self.key.update(cx, |input, cx| input.set_value(key, window, cx));
        self.shown = id.to_owned();
        self.tiles.reveal(id);
        cx.notify();
    }

    fn start_draft(&mut self, configuration: &CloudAsrConfiguration, window: &mut Window, cx: &mut Context<Self>) {
        if self.drafts.contains_key(&configuration.id) {
            return;
        }
        let text = serde_json::to_string_pretty(&configuration.config).expect("configurations are JSON");
        let source = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("json")
                .folding(false)
                .scroll_beyond_last_line(Some(0))
                .scroll_bounce(false)
                .default_value(text.clone())
        });
        let owner = configuration.id.clone();
        cx.subscribe_in(&source, window, move |this, _, event: &InputEvent, _, cx| {
            if matches!(event, InputEvent::Change) {
                this.edited(&owner, cx);
            }
        })
        .detach();
        let error = check(&text, self.st.cfg.get().general.lang()).err();
        self.drafts.insert(
            configuration.id.clone(),
            Draft {
                source,
                saved_key: String::new(),
                key: String::new(),
                key_loading: true,
                error,
                pending: false,
                revision: 0,
                test: ui::TestState::Idle,
                tested_language: None,
                styled_dark: None,
                check: None,
            },
        );
        self.load_key(configuration.id.clone(), configuration.account(), window, cx);
    }

    /// Only whether a key is stored: the field shows the [mask](saved_key::MASK) over it. The Keychain can block, so
    /// the lookup runs on the runtime and never during a render (ADR-0013). A key the user has started typing in the
    /// meantime stays.
    fn load_key(&mut self, id: String, account: String, window: &mut Window, cx: &mut Context<Self>) {
        let (rt, secrets) = (self.st.rt.clone(), self.st.secrets.clone());
        cx.spawn_in(window, async move |this, cx| {
            let key = rt.spawn_blocking(move || saved_key::shown(&*secrets, &account)).await.unwrap_or_default();
            let _ = this.update_in(cx, |editor, window, cx| editor.key_loaded(&id, key, window, cx));
        })
        .detach();
    }

    fn key_loaded(&mut self, id: &str, key: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = self.drafts.get_mut(id).filter(|draft| draft.key_loading) else { return };
        draft.key_loading = false;
        draft.saved_key = key.clone();
        draft.key = key.clone();
        if self.shown == id {
            self.key.update(cx, |input, cx| input.set_value(key, window, cx));
        }
        cx.notify();
    }

    /// A blank name is not saved; the field goes back to the saved one when it loses focus.
    fn name_edited(&mut self, cx: &mut Context<Self>) {
        let name = self.name.read(cx).value().to_string();
        self.saved(configuration_list::rename(&self.st.cfg, &self.shown, &name), cx);
        cx.notify();
    }

    fn name_left(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.name.read(cx).value().trim().is_empty() {
            return;
        }
        let config = self.st.cfg.get();
        let list = configuration_list::of(&config);
        let saved = list
            .items
            .iter()
            .find(|configuration| configuration.id == self.shown)
            .map(|configuration| configuration.name.clone());
        self.name.update(cx, |input, cx| input.set_value(saved.unwrap_or_default(), window, cx));
    }

    fn key_edited(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let value = self.key.read(cx).value().to_string();
        let key = saved_key::typed(&value).into_owned();
        if key != value {
            self.key.update(cx, |input, cx| input.set_value(key.clone(), window, cx));
        }
        let id = self.shown.clone();
        if let Some(draft) = self.drafts.get_mut(&id) {
            draft.key = key;
            draft.key_loading = false;
        }
        self.edited(&id, cx);
    }

    fn edited(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(draft) = self.drafts.get_mut(id) else { return };
        draft.test = ui::TestState::Idle;
        draft.pending = true;
        draft.error = None;
        draft.source.update(cx, |source, _| {
            if let Some(diagnostics) = source.diagnostics_mut() {
                diagnostics.clear();
            }
        });
        draft.revision += 1;
        let (owner, revision) = (id.to_owned(), draft.revision);
        draft.check = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(CHECK_DELAY).await;
            let _ = this.update(cx, |this, cx| this.checked(&owner, revision, cx));
        }));
        cx.notify();
    }

    fn checked(&mut self, id: &str, revision: u64, cx: &mut Context<Self>) {
        let lang = self.st.cfg.get().general.lang();
        let Some(draft) = self.drafts.get_mut(id) else { return };
        if draft.revision != revision {
            return;
        }
        let text = draft.source.read(cx).value().to_string();
        draft.error = check(&text, lang).err();
        let marker = draft.error.clone().map(|message| (error_row(&text).saturating_sub(1) as u32, message));
        draft.source.update(cx, |source, cx| {
            if let Some(diagnostics) = source.diagnostics_mut() {
                diagnostics.clear();
                if let Some((line, message)) = marker {
                    diagnostics.push(
                        Diagnostic::new(Position::new(line, 0)..Position::new(line + 1, 0), message)
                            .with_severity(DiagnosticSeverity::Error),
                    );
                }
            }
            cx.notify();
        });
        draft.pending = false;
        if draft.error.is_none() {
            self.persist(id, cx);
        }
        cx.notify();
    }

    fn persist(&mut self, id: &str, cx: &mut Context<Self>) {
        let lang = self.st.cfg.get().general.lang();
        let Some(draft) = self.drafts.get_mut(id) else { return };
        if draft.pending {
            return;
        }
        let text = draft.source.read(cx).value().to_string();
        let value = match check(&text, lang) {
            Ok(value) => value,
            Err(error) => {
                draft.error = Some(error);
                cx.notify();
                return;
            }
        };
        let key = KeyChange { typed: &draft.key, saved: &draft.saved_key };
        let key_changed = key.typed != key.saved;
        let saved = configuration_list::save_draft(&self.st.cfg, &*self.st.secrets, id, value, &key);
        if key_changed {
            self.st.factory.invalidate_engines();
        }
        let typed_key = draft.key.clone();
        if let Some(true) = self.saved(saved, cx)
            && let Some(draft) = self.drafts.get_mut(id)
        {
            draft.saved_key = typed_key;
        }
    }

    /// Skips the typing pause, for a change that has to start from what is typed.
    fn flush(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(draft) = self.drafts.get(id).filter(|draft| draft.pending) {
            let revision = draft.revision;
            self.checked(id, revision, cx);
        }
    }

    /// A failed save leaves everything as it was. Either way the Models page is told.
    fn saved<T>(&mut self, result: anyhow::Result<T>, cx: &mut Context<Self>) -> Option<T> {
        if let Err(error) = &result {
            tracing::warn!("could not save the speech configurations: {error:#}");
        }
        cx.emit(SaveOutcome(result.is_ok()));
        cx.notify();
        result.ok()
    }

    fn map_language_codes(&mut self, codes: [(&str, &str); 4], window: &mut Window, cx: &mut Context<Self>) {
        let source = self.draft().source.clone();
        if let Ok(mut value) = serde_json::from_str::<Value>(source.read(cx).value().as_ref())
            && let Some(map) = value["language_map"].as_object_mut()
        {
            for (k, v) in codes {
                map.insert(k.into(), v.into());
            }
            source.update(cx, |s, cx| {
                s.replace_all(serde_json::to_string_pretty(&value).expect("a JSON value serializes"), window, cx)
            });
        }
    }

    fn run_test(&mut self, cx: &mut Context<Self>) {
        let id = self.shown.clone();
        if !self.can_test(&id, cx) {
            return;
        }
        let lang = self.st.cfg.get().general.lang();
        let language = self.st.cfg.get().general.preferred_language;
        let Some(draft) = self.drafts.get_mut(&id) else { return };
        let Ok(config) = check(draft.source.read(cx).value().as_ref(), lang) else { return };
        let (key, revision) = (draft.key.clone(), draft.revision);
        draft.tested_language = Some(language);
        draft.test = ui::TestState::Running;
        cx.notify();
        let st = self.st.clone();
        let (rt, secrets, account) = (st.rt.clone(), st.secrets.clone(), dito_core::secrets::asr_account(&id));
        cx.spawn(async move |this, cx| {
            let key = rt.spawn_blocking(move || saved_key::resolve(&*secrets, &account, key)).await;
            let outcome = match key.unwrap_or_else(|_| Ok(String::new())).map_err(ProviderError::from) {
                Ok(key) => crate::services::test_asr_draft(st, config, key, language).await,
                Err(error) => TestOutcome::Failed { kind: error.kind, message: error.message },
            };
            let _ = this.update(cx, |this, cx| {
                let same_language = this.st.cfg.get().general.preferred_language == language;
                if let Some(draft) = this.drafts.get_mut(&id)
                    && draft.revision == revision
                    && same_language
                {
                    draft.test = outcome.into();
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn can_test(&self, id: &str, cx: &App) -> bool {
        self.drafts.get(id).is_some_and(|draft| {
            !draft.pending
                && draft.error.is_none()
                && draft.test != ui::TestState::Running
                && (!draft.source.read(cx).value().contains("{{api_key}}") || !draft.key.trim().is_empty())
        })
    }

    fn open_help(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.help = true;
        self.help_focus.focus(window, cx);
        window.on_next_frame(|window, _| window.refresh());
        cx.emit(Changed);
        cx.notify();
    }

    fn back_or_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog && !self.help {
            for id in self.drafts.keys().cloned().collect::<Vec<_>>() {
                self.flush(&id, cx);
            }
            cx.emit(Closed(true));
            return;
        }
        self.help = false;
        self.focus_source(window, cx);
        cx.emit(Changed);
        cx.notify();
    }

    pub(in crate::settings) fn reset_motion(&mut self) {
        self.motion.reset();
        self.tiles.reset();
        self.help = false;
    }

    pub(in crate::settings) fn overlay(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.tiles.deleting().is_some() {
            return ui::with_motion_scope(self.motion.handle(), || self.delete_dialog(window, cx));
        }
        if !self.help {
            return None;
        }
        Some(ui::with_motion_scope(self.motion.handle(), || self.modal(window, cx).into_any_element()))
    }
}

impl Render for AsrEditor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let scope = self.motion.handle();
        ui::render_with_scope(scope, || {
            if self.dialog {
                self.modal(window, cx).into_any_element()
            } else {
                self.inline(window, cx).into_any_element()
            }
        })
    }
}

#[cfg(all(test, feature = "screenshots"))]
mod tests {
    use gpui_kit::{AppContext as _, Entity};
    use serde_json::Value;

    use super::AsrEditor;
    use crate::dev::test_app::TestApp;
    use crate::ui::Root;

    #[test]
    fn closing_the_dialog_keeps_what_was_typed_just_before() {
        let mut app = TestApp::new();
        let st = app.st.clone();
        let shown = || st.cfg.get().asr.cloud_asr.clone().unwrap_or_default().active().unwrap().config.clone();
        let mut editor: Option<Entity<AsrEditor>> = None;
        let window = app.cx.update(|cx| {
            cx.open_window(Default::default(), |window, cx| {
                let view = cx.new(|cx| AsrEditor::new_dialog(st.clone(), window, cx));
                editor = Some(view.clone());
                cx.new(|cx| Root::new(view, window, cx))
            })
            .unwrap()
        });
        let editor = editor.unwrap();
        let mut typed: Value = shown();
        typed["connection"]["model"] = "typed-last".into();
        window
            .update(&mut app.cx, |_, window, cx| {
                editor.update(cx, |editor, cx| {
                    editor.probe_replace(serde_json::to_string_pretty(&typed).unwrap(), window, cx)
                });
            })
            .unwrap();
        assert_ne!(shown(), typed, "the pause after typing has not passed");
        window
            .update(&mut app.cx, |_, window, cx| editor.update(cx, |editor, cx| editor.back_or_close(window, cx)))
            .unwrap();
        assert_eq!(shown(), typed);
    }
}
