//! Connecting a cloud text model (`design:onboarding/cloud/text-model`). What is typed stays in the wizard until
//! Continue or Skip, so leaving midway keeps the text model the user had.

use std::collections::HashMap;

use dito_core::config::{
    CloudAsrConfiguration, CloudTextConfiguration, CloudTextConfigurations, CloudTextTarget, CloudTextTemplate, Config,
    Source,
};
use dito_core::provider::TestOutcome;
use dito_core::provider::configured_asr::{same_server, text_base_url};
use dito_core::secrets::SecretError;
use gpui_kit::*;

use crate::services;
use crate::settings::models::{CloudTextField, placeholder};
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
    fn of(configuration: Option<&CloudAsrConfiguration>) -> Option<Self> {
        let configuration = configuration?;
        Some(Self { base_url: text_base_url(&configuration.config)?, account: configuration.account() })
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
            _ => Key::Stored(shown.account()),
        }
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

    /// Another window may have changed or deleted the configuration shown.
    fn still_as_loaded(&self, saved: &CloudTextConfigurations) -> bool {
        let id = &self.draft.selected;
        let loaded = self.loaded.as_ref().and_then(|loaded| loaded.get(id)).map(|item| &item.target);
        loaded.is_some() && saved.get(id).map(|item| &item.target) == loaded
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
    /// Coming from speech recognition, whose service may have changed since the last time.
    pub(super) fn open_text_model(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let cfg = self.st.cfg.get();
        let speech = SpeechService::of(starting_cloud_asr(&cfg.asr.cloud_asr.clone().unwrap_or_default()));
        self.text.follow(saved_configurations(&cfg), speech);
        self.text.aws_profiles = services::aws_profiles();
        for item in &self.text.draft.items {
            if let CloudTextTarget::Bedrock { profile, .. } = &item.target
                && !profile.is_empty()
                && !self.text.aws_profiles.contains(profile)
            {
                self.text.aws_profiles.push(profile.clone());
            }
        }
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

    /// The speech key stays only while the address is on its server.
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
        if let Some(shown) = self.text.draft.active_mut() {
            field.apply(shown, &value);
        }
        if field == CloudTextField::Address
            && self.text.reuses_speech()
            && self.text.speech.as_ref().is_some_and(|speech| !same_server(&speech.base_url, &value))
        {
            self.text.reused = None;
            self.show_text_key(window, cx);
        }
    }

    pub(in crate::onboarding) fn run_text_test(&mut self, cx: &mut Context<Self>) {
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

    /// Continue: the tested model becomes the text model in use, and polishing is on. `false` when it could not be
    /// saved; the page then stays.
    pub(super) fn connect_text_model(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !matches!(self.text.test, TestState::Ok(_)) {
            return false;
        }
        if !self.text.still_as_loaded(&saved_configurations(&self.st.cfg.get())) {
            self.open_text_model(window, cx);
            return false;
        }
        let Some(shown) = self.text.draft.active().cloned() else { return false };
        if matches!(self.text.key_source(), Key::Typed(_) | Key::Speech(_))
            && let Err(error) = services::try_store_secret(&self.st, &shown.account(), &self.text.tested_key)
        {
            self.text.test = failed(error);
            cx.notify();
            return false;
        }
        let saved = services::try_save_config(&self.st, |c| {
            let list = c.text_model.text_configurations_mut(c.general.lang());
            list.select(&shown.id);
            if let Some(item) = list.active_mut() {
                item.target = shown.target;
            }
            c.text_model.source = Source::Provider;
            c.polish.enabled = true;
        });
        if let Err(error) = saved {
            self.text.test = TestState::Failed(error.to_string());
            cx.notify();
            return false;
        }
        self.text.loaded = Some(saved_configurations(&self.st.cfg.get()));
        true
    }

    /// Skip: polishing goes off. What was typed stays in its configuration, untested, so a text model that has an
    /// address stays the one in use for everything else.
    pub(in crate::onboarding) fn skip_text_model(&mut self, cx: &mut Context<Self>) {
        if self.slide.is_some() {
            return;
        }
        let as_loaded = self.text.still_as_loaded(&saved_configurations(&self.st.cfg.get()));
        let shown = self.text.draft.active().filter(|_| as_loaded).cloned();
        if let Some(shown) = &shown {
            match self.text.key_source() {
                Key::None | Key::Stored(_) => {}
                Key::Typed(key) => {
                    let _ = services::try_store_secret(&self.st, &shown.account(), &key);
                }
                Key::Speech(account) => services::copy_secret(&self.st, account, shown.account()),
            }
        }
        services::save_config(&self.st, |c| {
            c.polish.enabled = false;
            let Some(shown) = shown else { return };
            let list = c.text_model.text_configurations_mut(c.general.lang());
            if list.active().is_none_or(|active| active.target.address().trim().is_empty()) {
                list.select(&shown.id);
            }
            if let Some(item) = list.get_mut(&shown.id) {
                item.target = shown.target;
            }
        });
        self.text.loaded = Some(saved_configurations(&self.st.cfg.get()));
        self.go(Step::Try, cx);
    }
}
