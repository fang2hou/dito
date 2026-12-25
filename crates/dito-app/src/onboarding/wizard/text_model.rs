//! Connecting a cloud text model (`design:onboarding/cloud/text-model`). What is typed stays in the wizard until
//! Continue or Skip, so leaving midway keeps the text model the user had.

use std::collections::HashMap;

use dito_core::config::{
    CloudTextConfiguration, CloudTextConfigurations, CloudTextTarget, CloudTextTemplate, Config, Source,
};
use dito_core::provider::TestOutcome;
use dito_core::provider::configured_asr::{same_server, text_base_url};
use dito_core::secrets::SecretError;
use gpui_kit::*;

use crate::services;
use crate::settings::models::{CloudTextField, aws_profile_names, placeholder};
use crate::settings::saved_key;
use crate::ui::{self, InputEvent, InputState, TestState};

use super::connection::starting_cloud_asr;
use super::{Onboarding, Step};

/// The service of speech recognition, where it also runs text models with the same key.
#[derive(Clone, PartialEq)]
struct SpeechService {
    base_url: String,
    /// The Keychain account of the speech key.
    account: String,
}

impl SpeechService {
    fn of(cfg: &Config) -> Option<Self> {
        let configurations = cfg.asr.cloud_asr.clone().unwrap_or_default();
        let configuration = starting_cloud_asr(&configurations)?;
        Some(Self { base_url: text_base_url(&configuration.config)?, account: configuration.account() })
    }

    /// Reading its key can take a while: it may go to the text configuration `id` only if neither moved since.
    fn still_serves(&self, cfg: &Config, id: &str) -> bool {
        let text = cfg.text_model.cloud_text.as_ref().and_then(|list| list.get(id));
        Self::of(cfg).as_ref() == Some(self)
            && text.is_some_and(|text| same_server(&self.base_url, text.target.address()))
    }
}

/// Where the key of the configuration shown comes from.
#[derive(Clone)]
enum Key {
    /// Bedrock signs in through its AWS profile.
    None,
    Typed(String),
    Stored(String),
    /// The key of speech recognition, still under its own account.
    Speech(String),
}

pub(in crate::onboarding) struct TextModelStep {
    pub(in crate::onboarding) address: Entity<InputState>,
    pub(in crate::onboarding) model: Entity<InputState>,
    pub(in crate::onboarding) key: Entity<InputState>,
    /// The saved configurations when the page was filled in.
    loaded: Option<CloudTextConfigurations>,
    /// `loaded` with what was typed since. The selected one is the one shown.
    pub(in crate::onboarding) draft: CloudTextConfigurations,
    typed_keys: HashMap<String, String>,
    speech: Option<SpeechService>,
    /// The configuration that still has the address and key of `speech`.
    reused: Option<String>,
    key_lookups: ui::Requests,
    pub(in crate::onboarding) test: TestState,
    test_requests: ui::Requests,
    /// The key the last successful test used, so that Continue does not read the Keychain again.
    tested_key: String,
    pub(in crate::onboarding) aws_profiles: Vec<String>,
    pub(in crate::onboarding) aws_open: bool,
}

impl TextModelStep {
    pub(super) fn new(window: &mut Window, cx: &mut Context<Onboarding>) -> Self {
        let [address, model, key] = [false, false, true].map(|masked| ui::new_input(window, cx, masked));
        for (input, field) in
            [(&address, CloudTextField::Address), (&model, CloudTextField::Model), (&key, CloudTextField::Key)]
        {
            cx.subscribe_in(input, window, move |this: &mut Onboarding, _, ev: &InputEvent, window, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.text_model_edited(field, window, cx);
                }
            })
            .detach();
        }
        Self {
            address,
            model,
            key,
            loaded: None,
            draft: CloudTextConfigurations::default(),
            typed_keys: HashMap::new(),
            speech: None,
            reused: None,
            key_lookups: ui::Requests::default(),
            test: TestState::Idle,
            test_requests: ui::Requests::default(),
            tested_key: String::new(),
            aws_profiles: Vec::new(),
            aws_open: false,
        }
    }

    /// The address and key shown are those of speech recognition.
    pub(in crate::onboarding) fn reuses_speech(&self) -> bool {
        self.reused.as_ref() == Some(&self.draft.selected)
    }

    pub(super) fn invalidate_test(&mut self) {
        self.test_requests.bump();
        self.test = TestState::Idle;
        self.tested_key.clear();
    }

    /// As [`Onboarding::supersede_pending_test`].
    pub(super) fn supersede_pending_test(&mut self) {
        self.test_requests.bump();
        if matches!(self.test, TestState::Running) {
            self.test = TestState::Idle;
        }
    }

    /// The address shown when the page was filled in.
    fn loaded_address(&self) -> &str {
        let loaded = self.loaded.as_ref().and_then(|loaded| loaded.get(&self.draft.selected));
        loaded.map(|item| item.target.address()).unwrap_or_default()
    }

    /// A stored key belongs to the server it was stored for, so an address on another one starts without a key.
    fn key_source(&self) -> Key {
        let Some(shown) = self.draft.active() else { return Key::None };
        if shown.target.template() == CloudTextTemplate::Bedrock {
            return Key::None;
        }
        if let Some(typed) = self.typed_keys.get(&shown.id) {
            return Key::Typed(typed.clone());
        }
        match &self.speech {
            Some(speech) if self.reuses_speech() => Key::Speech(speech.account.clone()),
            _ if self.is_on_loaded_server(shown) => Key::Stored(shown.account()),
            _ => Key::Typed(String::new()),
        }
    }

    fn is_on_loaded_server(&self, shown: &CloudTextConfiguration) -> bool {
        let (loaded, address) = (self.loaded_address(), shown.target.address());
        address == loaded || same_server(loaded, address)
    }

    /// Follows the saved configurations and the speech service. What was typed stays when neither changed.
    fn follow(&mut self, saved: CloudTextConfigurations, speech: Option<SpeechService>) {
        if self.loaded.as_ref() == Some(&saved) && self.speech == speech {
            return;
        }
        self.invalidate_test();
        if self.loaded.as_ref() != Some(&saved) {
            self.typed_keys.clear();
            self.reused = None;
            self.draft = saved.clone();
            if self.draft.active().is_none()
                && let Some(first) = self.draft.items.first().map(|item| item.id.clone())
            {
                self.draft.select(&first);
            }
            self.loaded = Some(saved);
        } else if let Some(id) = self.reused.take()
            && let (Some(item), Some(before)) = (self.draft.get_mut(&id), self.loaded.as_ref().and_then(|l| l.get(&id)))
        {
            item.target = before.target.clone();
            if self.draft.selected == id {
                self.draft.selected = self.loaded.as_ref().map(|loaded| loaded.selected.clone()).unwrap_or_default();
            }
        }
        self.speech = speech;
        self.fill_from_speech();
    }

    /// Puts the speech service into a configuration without an address, and shows it unless the one in use has one.
    fn fill_from_speech(&mut self) {
        let Some(speech) = &self.speech else { return };
        let Some(empty) = self.draft.items.iter_mut().find(|item| {
            item.target.template() == CloudTextTemplate::Compat
                && item.target.address().trim().is_empty()
                && !self.typed_keys.contains_key(&item.id)
        }) else {
            return;
        };
        empty.target.address_mut().clone_from(&speech.base_url);
        let id = empty.id.clone();
        if self.draft.active().is_none_or(|shown| shown.target.address().trim().is_empty()) {
            self.draft.select(&id);
        }
        self.reused = Some(id);
    }

    /// Another window may have changed or deleted the configuration shown, or the speech service it uses.
    fn is_current(&self, cfg: &Config) -> bool {
        let id = &self.draft.selected;
        let loaded = self.loaded.as_ref().and_then(|loaded| loaded.get(id)).map(|item| &item.target);
        loaded.is_some()
            && saved_configurations(cfg).get(id).map(|item| &item.target) == loaded
            && (!self.reuses_speech() || SpeechService::of(cfg) == self.speech)
    }

    /// `shown` is saved now, so its key is a stored one from here on, wherever it came from: Settings may replace it.
    fn note_saved(&mut self, shown: &CloudTextConfiguration, saved: &CloudTextConfigurations) {
        self.typed_keys.remove(&shown.id);
        self.reused.take_if(|id| *id == shown.id);
        if let Some(loaded) = &mut self.loaded {
            loaded.selected.clone_from(&saved.selected);
            if let Some(item) = loaded.get_mut(&shown.id) {
                item.target = shown.target.clone();
            }
        }
    }
}

fn saved_configurations(cfg: &Config) -> CloudTextConfigurations {
    cfg.text_model.text_configurations(cfg.general.lang()).into_owned()
}

fn failed(error: SecretError) -> TestState {
    let error = dito_core::error::ProviderError::from(error);
    TestOutcome::Failed { kind: error.kind, message: error.message }.into()
}

impl Onboarding {
    /// The speech service and the saved configurations may have changed since the last time.
    pub(super) fn open_text_model(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let cfg = self.st.cfg.get();
        self.text.follow(saved_configurations(&cfg), SpeechService::of(&cfg));
        self.text.aws_profiles = aws_profile_names(&self.text.draft);
        self.fill_text_fields(window, cx);
    }

    fn fill_text_fields(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.text.aws_open = false;
        let Some(shown) = self.text.draft.active().cloned() else { return };
        let lang = self.st.cfg.get().general.lang();
        for (input, field) in [
            (&self.text.address, CloudTextField::Address),
            (&self.text.model, CloudTextField::Model),
            (&self.text.key, CloudTextField::Key),
        ] {
            let placeholder = placeholder(field, shown.target.template(), lang);
            input.update(cx, |input, cx| {
                input.set_placeholder(placeholder, window, cx);
                if field != CloudTextField::Key {
                    input.set_value(field.show(&shown), window, cx);
                }
            });
        }
        self.show_text_key(window, cx);
        cx.notify();
    }

    /// As [`Onboarding::look_up_key`]: a stored key is only looked for, not read, and the field shows the mask.
    fn show_text_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ticket = self.text.key_lookups.begin();
        let source = self.text.key_source();
        let typed = if let Key::Typed(key) = &source { key.clone() } else { String::new() };
        self.text.key.update(cx, |input, cx| input.set_value(typed, window, cx));
        let (Key::Stored(account) | Key::Speech(account)) = source else { return };
        let (rt, secrets) = (self.st.rt.clone(), self.st.secrets.clone());
        cx.spawn_in(window, async move |this, cx| {
            let key = rt.spawn_blocking(move || saved_key::shown(&*secrets, &account)).await.unwrap_or_default();
            let _ = this.update_in(cx, |this, window, cx| {
                if this.text.key_lookups.is_current(ticket) {
                    this.text.key.update(cx, |input, cx| input.set_value(key, window, cx));
                }
            });
        })
        .detach();
    }

    pub(crate) fn select_text_model(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.text.draft.selected == id {
            return;
        }
        self.text.draft.select(id);
        self.text.invalidate_test();
        self.fill_text_fields(window, cx);
    }

    pub(in crate::onboarding) fn pick_aws_profile(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(name) = self.text.aws_profiles.get(index).cloned() else { return };
        if let Some(CloudTextConfiguration { target: CloudTextTarget::Bedrock { profile, .. }, .. }) =
            self.text.draft.active_mut()
        {
            *profile = name;
        }
        self.text.invalidate_test();
        cx.notify();
    }

    fn text_model_edited(&mut self, field: CloudTextField, window: &mut Window, cx: &mut Context<Self>) {
        let input = match field {
            CloudTextField::Address => &self.text.address,
            CloudTextField::Model => &self.text.model,
            _ => &self.text.key,
        };
        let value = input.read(cx).value().to_string();
        self.text.invalidate_test();
        cx.notify();
        if field == CloudTextField::Key {
            let typed = saved_key::typed(&value).into_owned();
            if typed != value {
                self.text.key.update(cx, |input, cx| input.set_value(typed.clone(), window, cx));
            }
            self.text.key_lookups.bump();
            if self.text.reuses_speech() {
                self.text.reused = None;
            }
            self.text.typed_keys.insert(self.text.draft.selected.clone(), typed);
            return;
        }
        let had_saved_key = !matches!(self.text.key_source(), Key::Typed(_));
        if let Some(shown) = self.text.draft.active_mut() {
            field.apply(shown, &value);
        }
        if field != CloudTextField::Address {
            return;
        }
        if self.text.reuses_speech()
            && self.text.speech.as_ref().is_some_and(|speech| !same_server(&speech.base_url, &value))
        {
            self.text.reused = None;
        }
        if had_saved_key == matches!(self.text.key_source(), Key::Typed(_)) {
            self.show_text_key(window, cx);
        }
    }

    pub(in crate::onboarding) fn run_text_test(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.text.is_current(&self.st.cfg.get()) {
            self.open_text_model(window, cx);
            return;
        }
        let Some(draft) = self.text.draft.active().cloned() else { return };
        self.text.invalidate_test();
        let request = self.text.test_requests.begin();
        self.text.test = TestState::Running;
        cx.notify();
        let source = self.text.key_source();
        let st = self.st.clone();
        cx.spawn(async move |this, cx| {
            let secrets = st.secrets.clone();
            let read = st.rt.spawn_blocking(move || match source {
                Key::None => Ok(String::new()),
                Key::Typed(key) => Ok(key),
                Key::Stored(account) | Key::Speech(account) => Ok(secrets.get(&account)?.unwrap_or_default()),
            });
            let key = read.await.unwrap_or_else(|error| Err(SecretError::Backend(error.to_string())));
            let (state, key) = match key {
                Ok(key) => (services::test_text_draft(st, draft, key.clone()).await.into(), key),
                Err(error) => (failed(error), String::new()),
            };
            let _ = this.update(cx, |this, cx| {
                if this.text.test_requests.is_current(request) {
                    this.text.test = state;
                    this.text.tested_key = key;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Continue: the cloud route is saved, with the tested model as the text model in use and polishing on. `false`
    /// when it could not be saved; the page then stays.
    pub(super) fn connect_text_model(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !matches!(self.text.test, TestState::Ok(_)) {
            return false;
        }
        if !self.text.is_current(&self.st.cfg.get()) {
            self.open_text_model(window, cx);
            return false;
        }
        let Some(shown) = self.text.draft.active().cloned() else { return false };
        let stores_key = matches!(self.text.key_source(), Key::Typed(_) | Key::Speech(_));
        if stores_key && let Err(error) = services::try_store_secret(&self.st, &shown.account(), &self.text.tested_key)
        {
            self.text.test = failed(error);
            cx.notify();
            return false;
        }
        let st = self.st.clone();
        let saved = services::try_save_config(&st, |c| {
            let list = c.text_model.text_configurations_mut(c.general.lang());
            list.select(&shown.id);
            if let Some(item) = list.active_mut() {
                item.target = shown.target.clone();
            }
            c.asr.source = Source::Provider;
            c.text_model.source = Source::Provider;
            self.set_polishing(c, true);
        });
        if let Err(error) = saved {
            // The address before is still the saved one, and the key is not for its server.
            if stores_key && !self.text.is_on_loaded_server(&shown) {
                let _ = services::try_store_secret(&self.st, &shown.account(), "");
            }
            self.text.test = TestState::Failed(error.to_string());
            cx.notify();
            return false;
        }
        self.text.note_saved(&shown, &saved_configurations(&self.st.cfg.get()));
        true
    }

    /// Skip: the cloud route is saved with polishing off. What was typed is untested, so it only goes into a
    /// configuration that had no address, and a text model that has one stays the one in use for everything else.
    pub(in crate::onboarding) fn skip_text_model(&mut self, cx: &mut Context<Self>) {
        if self.slide.is_some() {
            return;
        }
        let fills_empty = self.text.is_current(&self.st.cfg.get()) && self.text.loaded_address().trim().is_empty();
        let mut speech_account = None;
        let kept = self.text.draft.active().filter(|_| fills_empty).cloned().filter(|shown| {
            let key = match self.text.key_source() {
                Key::None | Key::Stored(_) => return true,
                Key::Typed(key) => key,
                Key::Speech(account) => {
                    speech_account = Some(account);
                    String::new()
                }
            };
            services::try_store_secret(&self.st, &shown.account(), &key).is_ok()
        });
        let st = self.st.clone();
        let saved = services::try_save_config(&st, |c| {
            c.asr.source = Source::Provider;
            self.set_polishing(c, false);
            let Some(kept) = &kept else { return };
            let list = c.text_model.text_configurations_mut(c.general.lang());
            if list.active().is_none_or(|active| active.target.address().trim().is_empty()) {
                list.select(&kept.id);
            }
            if let Some(item) = list.get_mut(&kept.id) {
                item.target = kept.target.clone();
            }
        });
        if let (Ok(()), Some(kept)) = (saved, kept) {
            self.text.note_saved(&kept, &saved_configurations(&self.st.cfg.get()));
            if let (Some(from), Some(speech)) = (speech_account, self.text.speech.clone()) {
                let (to, id) = (kept.account(), kept.id);
                services::copy_secret(&self.st, from, to, move |cfg| speech.still_serves(cfg, &id));
            }
        }
        self.go(Step::Try, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::{Config, SpeechService};

    #[test]
    fn a_speech_key_read_late_goes_only_to_a_text_address_still_on_its_server() {
        let mut cfg = Config::default();
        let speech = cfg.asr.cloud_asr.get_or_insert_default();
        speech.select("openrouter");
        speech.active_mut().unwrap()["connection"]["base_url"] = "https://openrouter.ai/api/v1".into();
        let lang = cfg.general.lang();
        let text = cfg.text_model.text_configurations_mut(lang).get_mut("compat").unwrap();
        *text.target.address_mut() = "https://openrouter.ai/api/v1".into();
        let service = SpeechService::of(&cfg).unwrap();
        assert!(service.still_serves(&cfg, "compat"));

        let mut text_moved = cfg.clone();
        let text = text_moved.text_model.text_configurations_mut(lang).get_mut("compat").unwrap();
        *text.target.address_mut() = "https://other.example/v1".into();
        assert!(!service.still_serves(&text_moved, "compat"));

        let speech = cfg.asr.cloud_asr.as_mut().unwrap().active_mut().unwrap();
        speech["connection"]["base_url"] = "https://eu.openrouter.ai/api/v1".into();
        assert!(!service.still_serves(&cfg, "compat"), "the speech key may be another one now");
    }
}
