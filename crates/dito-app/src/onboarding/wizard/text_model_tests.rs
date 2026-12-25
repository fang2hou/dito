//! The cloud route from the engine step to the trial, against the mock server.

use std::time::Duration;

use dito_core::config::{Config, Source};
use dito_core::factory::Engines;
use dito_core::pipeline::{PolishJob, polish_text};
use dito_core::prompts::{AppTarget, Prompts};
use dito_testkit::{MockServer, Recorded};
use gpui_kit::{Context, Entity, Window, WindowHandle};

use crate::dev::test_app::{TestApp, wait_until};
use crate::onboarding::wizard::Onboarding;
use crate::onboarding::{Step, open_with_view};
use crate::services;
use crate::settings::models::CloudTextField;
use crate::settings::saved_key;
use crate::ui::{InputEvent, Root, TestState};

const SPEECH_KEY: &str = "sk-speech";

struct Rig {
    app: TestApp,
    window: WindowHandle<Root>,
    wizard: Entity<Onboarding>,
}

impl Rig {
    /// A wizard at the engine step, over the settings of a first start as `edit` leaves them.
    fn new(edit: impl FnOnce(&mut Config)) -> Self {
        let app = TestApp::new();
        services::save_config(&app.st, |c| {
            let fresh = Config::default();
            c.asr = fresh.asr;
            c.text_model = fresh.text_model;
            c.onboarded = false;
            edit(c);
        });
        let (window, wizard) = app.cx.update(|cx| open_with_view(app.st.clone(), cx)).unwrap();
        let mut rig = Self { app, window, wizard };
        rig.update(|wizard, _, _| wizard.step = Step::Engine);
        rig
    }

    /// Closes the window and opens the wizard again over the settings it left.
    fn reopen(&mut self) {
        self.window.update(&mut self.app.cx, |_, window, _| window.remove_window()).unwrap();
        self.app.cx.run_until_parked();
        let st = self.app.st.clone();
        (self.window, self.wizard) = self.app.cx.update(|cx| open_with_view(st, cx)).unwrap();
        self.update(|wizard, _, _| wizard.step = Step::Engine);
    }

    fn update<R>(&mut self, f: impl FnOnce(&mut Onboarding, &mut Window, &mut Context<Onboarding>) -> R) -> R {
        let wizard = self.wizard.clone();
        let result = self
            .window
            .update(&mut self.app.cx, |_, window, cx| {
                wizard.update(cx, |wizard, cx| {
                    wizard.slide = None;
                    f(wizard, window, cx)
                })
            })
            .unwrap();
        self.app.cx.run_until_parked();
        result
    }

    /// The Continue button, which only acts while it is enabled.
    fn next(&mut self) {
        self.update(|wizard, window, cx| {
            assert!(wizard.can_next(cx), "Continue is disabled at {:?}", wizard.step);
            wizard.next(window, cx);
        });
    }

    fn back(&mut self) {
        self.update(|wizard, _, cx| wizard.back(cx));
    }

    fn skip(&mut self) {
        self.update(|wizard, _, cx| wizard.skip_text_model(cx));
    }

    fn choose(&mut self, local: bool) {
        self.update(|wizard, _, _| wizard.local = local);
        self.next();
    }

    /// Connects speech recognition with the configuration `id` at `base_url` and goes on to the text model page.
    fn connect_speech(&mut self, id: &str, base_url: &str) {
        self.update(|wizard, window, cx| {
            wizard.select_cloud_asr(id, window, cx);
            wizard.endpoint.update(cx, |input, cx| input.set_value(base_url.to_owned(), window, cx));
            wizard.deployment.update(cx, |input, cx| input.set_value("mock-asr", window, cx));
            wizard.key.update(cx, |input, cx| {
                input.set_value(SPEECH_KEY, window, cx);
                cx.emit(InputEvent::Change);
            });
        });
        self.update(|wizard, _, _| wizard.test = TestState::Ok(1));
        self.next();
        assert_eq!(self.step(), Step::TextModel);
    }

    fn open_page(&mut self, id: &str, base_url: &str) {
        self.choose(false);
        self.connect_speech(id, base_url);
    }

    fn enter(&mut self, field: CloudTextField, value: &str) {
        self.update(|wizard, window, cx| {
            let input = match field {
                CloudTextField::Address => &wizard.text.address,
                CloudTextField::Model => &wizard.text.model,
                _ => &wizard.text.key,
            };
            input.clone().update(cx, |input, cx| {
                input.set_value(value.to_owned(), window, cx);
                cx.emit(InputEvent::Change);
            });
        });
    }

    fn select(&mut self, id: &str) {
        self.update(|wizard, window, cx| wizard.select_text_model(id, window, cx));
    }

    /// Runs the connection test and waits for its result.
    fn test(&mut self) -> TestState {
        self.update(|wizard, _, cx| wizard.run_text_test(cx));
        wait_until("the connection test ends", || self.update(|w, _, _| w.text.test != TestState::Running));
        self.update(|wizard, _, _| wizard.text.test.clone())
    }

    fn step(&mut self) -> Step {
        self.update(|wizard, _, _| wizard.step)
    }

    /// The configuration shown and what its address, model and key fields hold.
    fn shown(&mut self) -> (String, String, String, String) {
        self.update(|wizard, _, cx| {
            let text = &wizard.text;
            let value = |input: &Entity<crate::ui::InputState>| input.read(cx).value().to_string();
            (text.draft.selected.clone(), value(&text.address), value(&text.model), value(&text.key))
        })
    }

    fn cfg(&self) -> Config {
        self.app.st.cfg.get().as_ref().clone()
    }

    fn stored_key(&self, account: &str) -> Option<String> {
        self.app.st.secrets.get(account).unwrap()
    }

    fn server(&self) -> &MockServer {
        self.app.st._mock_server.as_ref().unwrap()
    }

    fn base_url(&self) -> String {
        format!("{}/v1", self.server().url)
    }

    fn chats(&self) -> Vec<Recorded> {
        self.server().requests().into_iter().filter(|request| request.path == "chat/completions").collect()
    }

    /// What polishing makes of a dictation with the saved settings; `None` when it is off and the text stays as said.
    fn polish(&self) -> Option<Result<String, String>> {
        let st = self.app.st.clone();
        st.clone().rt.block_on(async move {
            let engine = match st.factory.text_model(&st.cfg.get()).await {
                Ok(engine) => engine?,
                Err(error) => return Some(Err(error.to_string())),
            };
            let job = PolishJob {
                prompts: &Prompts::default(),
                target: AppTarget::default(),
                text: "said",
                wordbook: &[],
                lang: st.cfg.get().general.lang(),
            };
            Some(polish_text(engine.as_ref(), job).await.map_err(|error| error.to_string()))
        })
    }
}

fn authorization(request: &Recorded) -> Option<&str> {
    request.headers.iter().find(|(name, _)| name == "authorization").map(|(_, value)| value.as_str())
}

/// A user whose cloud text model works.
fn working_text_model(c: &mut Config) {
    c.onboarded = true;
    c.asr.source = Source::Provider;
    c.text_model.source = Source::Provider;
    let azure = c.text_model.text_configurations_mut(c.general.lang()).active_mut().unwrap();
    *azure.target.address_mut() = "https://mine.example/".into();
    *azure.target.model_mut() = "my-model".into();
}

#[test]
fn a_service_that_runs_text_fills_in_its_address_and_key_and_nothing_is_saved_or_sent() {
    let mut rig = Rig::new(|_| {});
    rig.open_page("qwen_asr", &rig.base_url());
    wait_until("the mask shows", || rig.shown().3 == saved_key::MASK);
    let (shown, address, model, _) = rig.shown();
    assert_eq!((&*shown, &*address, &*model), ("compat", &*rig.base_url(), ""));
    assert!(rig.update(|wizard, _, _| wizard.text.reuses_speech()));
    assert!(rig.cfg().text_model.cloud_text.is_none(), "the text configurations are as they were");
    assert_eq!(rig.stored_key("polish.compat"), None);
    assert_eq!(rig.chats().len(), 0);
}

#[test]
fn continue_waits_for_a_test_and_then_dictations_are_polished_by_the_tested_model() {
    let mut rig = Rig::new(|c| c.polish.enabled = false);
    rig.server().behavior(|b| b.expected_key = Some(SPEECH_KEY.into()));
    rig.open_page("qwen_asr", &rig.base_url());
    rig.enter(CloudTextField::Model, "text-a");
    assert!(!rig.update(|wizard, _, cx| wizard.can_next(cx)));
    assert!(matches!(rig.test(), TestState::Ok(_)));
    assert!(rig.update(|wizard, _, cx| wizard.can_next(cx)));

    rig.enter(CloudTextField::Model, "text-b");
    assert!(!rig.update(|wizard, _, cx| wizard.can_next(cx)), "an edit clears the result");
    assert!(matches!(rig.test(), TestState::Ok(_)));
    assert!(!rig.cfg().polish.enabled, "nothing is saved before Continue");
    rig.next();
    assert_eq!(rig.step(), Step::Try);

    let cfg = rig.cfg();
    assert_eq!((cfg.text_model.source, cfg.text_model.label()), (Source::Provider, "compat:text-b".into()));
    assert!(cfg.polish.enabled);
    assert_eq!(rig.stored_key("polish.compat").as_deref(), Some(SPEECH_KEY));
    assert!(rig.polish().unwrap().is_ok());
    let sent = rig.chats();
    let models: Vec<_> = sent.iter().map(|request| request.model.as_deref().unwrap()).collect();
    assert_eq!(models, ["text-a", "text-b", "text-b"], "two tests and one dictation");
    assert!(sent.iter().all(|request| authorization(request) == Some("Bearer sk-speech")));
}

#[test]
fn a_failed_test_says_why_and_keeps_the_fields() {
    let mut rig = Rig::new(|_| {});
    rig.server().behavior(|b| b.fail_status = Some(401));
    rig.open_page("qwen_asr", &rig.base_url());
    rig.enter(CloudTextField::Model, "text-a");
    let state = rig.test();
    assert!(matches!(&state, TestState::Failed(reason) if reason.starts_with("Auth")), "{state:?}");
    let (_, address, model, _) = rig.shown();
    assert_eq!((address, model), (rig.base_url(), "text-a".into()));
    assert!(!rig.update(|wizard, _, cx| wizard.can_next(cx)));
    assert_eq!(rig.chats().len(), 1);
}

#[test]
fn skip_turns_polishing_off_keeps_what_was_typed_and_sends_nothing() {
    let mut rig = Rig::new(|_| {});
    rig.open_page("qwen_asr", &rig.base_url());
    rig.enter(CloudTextField::Model, "text-a");
    rig.skip();
    assert_eq!(rig.step(), Step::Try);
    let cfg = rig.cfg();
    assert!(!cfg.polish.enabled);
    assert!(rig.polish().is_none(), "a dictation keeps the text as said");
    let kept = cfg.text_model.cloud_text.unwrap();
    let kept = kept.active().unwrap();
    assert_eq!((kept.id.as_str(), kept.target.address(), kept.target.model()), ("compat", &*rig.base_url(), "text-a"));
    let secrets = rig.app.st.secrets.clone();
    wait_until("the key is kept with the configuration", || secrets.has("polish.compat"));
    assert_eq!(rig.chats().len(), 0);
}

#[test]
fn a_service_that_is_not_known_to_run_text_fills_nothing_and_its_key_goes_nowhere() {
    let mut rig = Rig::new(|_| {});
    rig.open_page("openrouter", "https://relay.example/api/v1");
    assert_eq!(rig.shown(), ("azure".into(), String::new(), String::new(), String::new()));
    assert!(!rig.update(|wizard, _, _| wizard.text.reuses_speech()));

    rig.select("compat");
    rig.enter(CloudTextField::Address, &rig.base_url());
    rig.enter(CloudTextField::Model, "text-a");
    assert!(matches!(rig.test(), TestState::Ok(_)));
    rig.next();
    let sent = rig.chats();
    assert_eq!(sent.len(), 1);
    assert_eq!(authorization(&sent[0]).filter(|value| value.contains(SPEECH_KEY)), None);
    assert_eq!(rig.stored_key("polish.compat").filter(|key| !key.is_empty()), None);
}

#[test]
fn an_address_on_another_server_drops_the_speech_key() {
    let mut rig = Rig::new(|_| {});
    rig.open_page("qwen_asr", &rig.base_url());
    rig.enter(CloudTextField::Model, "text-a");
    rig.enter(CloudTextField::Address, &rig.base_url().replace("127.0.0.1", "localhost"));
    assert!(!rig.update(|wizard, _, _| wizard.text.reuses_speech()));
    assert_eq!(rig.shown().3, "", "the key field is empty");
    assert!(matches!(rig.test(), TestState::Ok(_)));
    let sent = rig.chats();
    assert_eq!(sent.len(), 1);
    assert_eq!(authorization(&sent[0]).filter(|value| value.contains(SPEECH_KEY)), None);
}

#[test]
fn a_text_model_in_use_is_shown_and_survives_leaving_the_page() {
    let mut rig = Rig::new(working_text_model);
    let before = rig.cfg();
    rig.open_page("qwen_asr", &rig.base_url());
    let (shown, address, model, _) = rig.shown();
    assert_eq!((&*shown, &*address, &*model), ("azure", "https://mine.example/", "my-model"));
    rig.enter(CloudTextField::Address, "https://typed.example/");
    rig.reopen();
    let after = rig.cfg();
    assert_eq!(after.text_model, before.text_model);
    assert!(after.polish.enabled, "its model still works");
}

#[test]
fn leaving_the_cloud_route_midway_never_leaves_polishing_on_without_a_model() {
    let mut rig = Rig::new(|_| {});
    rig.open_page("qwen_asr", &rig.base_url());
    rig.enter(CloudTextField::Model, "text-a");
    rig.reopen();
    assert!(!rig.cfg().polish.enabled);
    assert!(rig.polish().is_none());

    rig.choose(true);
    let cfg = rig.cfg();
    assert_eq!((cfg.asr.source, cfg.text_model.source), (Source::Local, Source::Local));
    assert!(cfg.polish.enabled, "the local route sets up as if the cloud was never chosen");
}

#[test]
fn changing_the_route_puts_back_what_the_other_one_had() {
    let mut rig = Rig::new(working_text_model);
    let before = rig.cfg();
    rig.choose(true);
    assert_eq!((rig.cfg().text_model.source, rig.cfg().polish.enabled), (Source::Local, true));
    rig.back();
    rig.choose(false);
    assert_eq!(rig.cfg().text_model, before.text_model);
    assert!(rig.cfg().polish.enabled);

    let mut rig = Rig::new(|_| {});
    rig.open_page("qwen_asr", &rig.base_url());
    rig.skip();
    for _ in 0..3 {
        rig.back();
    }
    assert_eq!(rig.step(), Step::Engine);
    rig.choose(true);
    assert!(rig.cfg().polish.enabled, "Skip belongs to the cloud route");
}

#[test]
fn the_local_route_keeps_the_polish_switch_as_the_user_left_it() {
    let mut rig = Rig::new(|c| c.polish.enabled = false);
    rig.choose(true);
    assert!(!rig.cfg().polish.enabled);
    assert_eq!(rig.step(), Step::Prepare);
}

#[test]
fn a_test_that_ends_after_the_page_was_left_changes_nothing() {
    let mut rig = Rig::new(|_| {});
    rig.server().behavior(|b| b.latency = Duration::from_millis(200));
    rig.open_page("qwen_asr", &rig.base_url());
    rig.enter(CloudTextField::Model, "text-a");
    rig.update(|wizard, _, cx| wizard.run_text_test(cx));
    wait_until("the request arrived", || {
        rig.app.cx.run_until_parked();
        rig.chats().len() == 1
    });
    rig.back();
    std::thread::sleep(Duration::from_millis(400));
    rig.app.cx.run_until_parked();
    assert_eq!(rig.step(), Step::Prepare);
    assert_eq!(rig.update(|wizard, _, _| wizard.text.test.clone()), TestState::Idle);
    assert!(rig.cfg().text_model.cloud_text.is_none());

    rig.next();
    assert_eq!(rig.shown().2, "text-a", "what was typed is still there");
    assert!(!rig.update(|wizard, _, cx| wizard.can_next(cx)));
}

#[test]
fn another_speech_service_replaces_what_the_first_one_filled_in() {
    let mut rig = Rig::new(|_| {});
    rig.open_page("qwen_asr", &rig.base_url());
    rig.enter(CloudTextField::Model, "text-a");
    assert!(matches!(rig.test(), TestState::Ok(_)));
    rig.back();
    rig.connect_speech("openrouter", "https://openrouter.ai/api/v1");
    let (shown, address, model, _) = rig.shown();
    assert_eq!((&*shown, &*address, &*model), ("compat", "https://openrouter.ai/api/v1", ""));
    assert!(!rig.update(|wizard, _, cx| wizard.can_next(cx)), "the result belonged to the other service");

    rig.back();
    rig.connect_speech("openrouter", "https://relay.example/api/v1");
    assert_eq!(rig.shown(), ("azure".into(), String::new(), String::new(), String::new()));
}

#[test]
fn skip_after_a_connected_model_turns_polishing_off() {
    let mut rig = Rig::new(|_| {});
    rig.open_page("qwen_asr", &rig.base_url());
    rig.enter(CloudTextField::Model, "text-a");
    assert!(matches!(rig.test(), TestState::Ok(_)));
    rig.next();
    rig.back();
    assert!(rig.update(|wizard, _, cx| wizard.can_next(cx)), "the result still stands");
    rig.enter(CloudTextField::Model, "text-b");
    rig.skip();
    assert!(rig.polish().is_none());
    assert_eq!(rig.cfg().text_model.label(), "compat:text-b");
}

#[test]
fn a_configuration_changed_in_settings_meanwhile_is_shown_instead_of_overwritten() {
    let mut rig = Rig::new(|_| {});
    rig.open_page("qwen_asr", &rig.base_url());
    rig.enter(CloudTextField::Model, "text-a");
    assert!(matches!(rig.test(), TestState::Ok(_)));
    services::save_config(&rig.app.st, |c| {
        let list = c.text_model.text_configurations_mut(c.general.lang());
        list.select("compat");
        *list.active_mut().unwrap().target.address_mut() = "https://mine.example/v1".into();
    });
    rig.next();
    assert_eq!(rig.step(), Step::TextModel);
    assert_eq!(rig.shown().1, "https://mine.example/v1");
    rig.skip();
    let cfg = rig.cfg();
    assert_eq!(cfg.text_model.active_text().unwrap().target.address(), "https://mine.example/v1");
    assert!(!cfg.polish.enabled);
}
