use dito_core::config::{CloudAsrConfiguration, CloudAsrConfigurations};
use dito_core::secrets::{Role, asr_account};
use gpui_kit::*;

use crate::services;
use crate::settings::{asr_editor, saved_key};
use crate::ui::TestState;

use super::Onboarding;

/// The configuration the step starts on: the one in use, or the first when the saved selection names none, which
/// `apply_cloud_asr` then selects.
pub(in crate::onboarding) fn starting_cloud_asr(
    configurations: &CloudAsrConfigurations,
) -> Option<&CloudAsrConfiguration> {
    configurations.active().or_else(|| configurations.items.first())
}

pub(in crate::onboarding) fn connection_fields(configuration: Option<&CloudAsrConfiguration>) -> (String, String) {
    let field = |name: &str| configuration.and_then(|c| c.config["connection"][name].as_str()).unwrap_or("").to_owned();
    (field("base_url"), field("model"))
}

/// Make `id` the configuration in use and set its endpoint and model. `false`, with `configurations` untouched, when
/// no configuration has that id: the one in use would otherwise take the edits.
fn edit_cloud_asr(configurations: &mut CloudAsrConfigurations, id: &str, base_url: String, model: String) -> bool {
    if !configurations.select(id) {
        return false;
    }
    if let Some(config) = configurations.active_mut() {
        config["connection"]["base_url"] = base_url.into();
        config["connection"]["model"] = model.into();
    }
    true
}

impl Onboarding {
    /// The tested configuration changed (endpoint, key or configuration edit): the recorded result no longer
    /// describes it, and any in-flight request must be superseded so its success cannot later overwrite the fresh idle
    /// state for the obsolete configuration.
    pub(in crate::onboarding) fn invalidate_test(&mut self) {
        self.reqs.bump();
        self.test = TestState::Idle;
        // The text model may use the address and key of speech recognition.
        self.text.invalidate_test();
    }

    /// A step change makes any in-flight connection test stale: entering, leaving or restarting a step supersedes the
    /// pending request, and a "connecting" state whose result is dropped would never clear. A result that already
    /// landed before the change stays.
    pub(in crate::onboarding) fn supersede_pending_test(&mut self) {
        self.reqs.bump();
        if matches!(self.test, TestState::Running) {
            self.test = TestState::Idle;
        }
        self.text.supersede_pending_test();
    }

    pub(in crate::onboarding) fn select_cloud_asr(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.apply_cloud_asr(cx);
        self.cloud_asr_id = id.to_owned();
        let mut p = self.st.cfg.get().asr.cloud_asr.clone().unwrap_or_default();
        p.select(id);
        self.show_cloud_asr(p.active(), window, cx);
        self.invalidate_test();
        cx.notify();
    }

    fn show_cloud_asr(
        &mut self,
        configuration: Option<&CloudAsrConfiguration>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (base_url, model) = connection_fields(configuration);
        self.endpoint.update(cx, |s, cx| s.set_value(base_url, window, cx));
        self.deployment.update(cx, |s, cx| s.set_value(model, window, cx));
        self.key.update(cx, |s, cx| s.set_value("", window, cx));
        self.look_up_key(configuration, window, cx);
    }

    /// Only whether a key is stored: the field shows the [mask](saved_key::MASK) over it. The Keychain can block, so
    /// the lookup runs on the runtime.
    pub(super) fn look_up_key(
        &mut self,
        configuration: Option<&CloudAsrConfiguration>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.shown_key.clear();
        let ticket = self.key_lookups.begin();
        let Some(account) = configuration.map(CloudAsrConfiguration::account) else { return };
        let (rt, secrets) = (self.st.rt.clone(), self.st.secrets.clone());
        cx.spawn_in(window, async move |this, cx| {
            let key = rt.spawn_blocking(move || saved_key::shown(&*secrets, &account)).await.unwrap_or_default();
            let _ = this.update_in(cx, |this, window, cx| {
                if this.key_lookups.is_current(ticket) {
                    this.shown_key = key.clone();
                    this.key.update(cx, |s, cx| s.set_value(key, window, cx));
                }
            });
        })
        .detach();
    }

    /// A key typed over the mask replaces the stored one, and supersedes a lookup still on its way.
    pub(super) fn key_edited(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.key_lookups.bump();
        let value = self.key.read(cx).value().to_string();
        let typed = saved_key::typed(&value);
        if typed != value {
            self.key.update(cx, |s, cx| s.set_value(typed.into_owned(), window, cx));
        }
        self.invalidate_test();
        cx.notify();
    }

    pub(in crate::onboarding) fn open_connection_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.apply_cloud_asr(cx);
        let editor = cx.new(|cx| crate::settings::asr_editor::AsrEditor::new_dialog(self.st.clone(), window, cx));
        cx.subscribe_in(&editor, window, |this, _, event: &crate::settings::asr_editor::Closed, window, cx| {
            if event.0 {
                let p = this.st.cfg.get().asr.cloud_asr.clone().unwrap_or_default();
                let starting = starting_cloud_asr(&p);
                this.cloud_asr_id = starting.map(|c| c.id.clone()).unwrap_or_default();
                this.show_cloud_asr(starting, window, cx);
                this.invalidate_test();
            }
            this.editor = None;
            cx.notify();
        })
        .detach();
        self.editor = Some(editor);
        cx.notify();
    }

    /// Nothing is written, key included, when the configuration no longer exists: another one must not take the edits.
    pub(in crate::onboarding) fn apply_cloud_asr(&mut self, cx: &App) {
        let (id, base, model) = (
            self.cloud_asr_id.clone(),
            self.endpoint.read(cx).value().to_string(),
            self.deployment.read(cx).value().to_string(),
        );
        let mut exists = false;
        services::save_config(&self.st, |c| {
            let p = c.asr.cloud_asr.get_or_insert_with(CloudAsrConfigurations::default);
            exists = edit_cloud_asr(p, &id, base, model);
        });
        if !exists {
            return;
        }
        let key = self.key.read(cx).value().to_string();
        if key != self.shown_key && services::try_store_secret(&self.st, &asr_account(&id), &key).is_ok() {
            self.shown_key = key;
        }
    }

    pub(in crate::onboarding) fn run_test(&mut self, cx: &mut Context<Self>) {
        let req = self.reqs.begin();
        self.apply_cloud_asr(cx);
        let configurations = self.st.cfg.get().asr.cloud_asr.clone().unwrap_or_default();
        let edited = configurations.active().filter(|c| c.id == self.cloud_asr_id);
        let Some(edited) = edited else { return };
        if let Err(error) = dito_core::provider::configured_asr::validate(&edited.config) {
            self.test = TestState::Failed(asr_editor::validation_detail(&error, self.st.cfg.get().general.lang()));
            cx.notify();
            return;
        }
        self.test = TestState::Running;
        cx.notify();
        let st = self.st.clone();
        cx.spawn(async move |this, cx| {
            let r = services::test_connection(st, Role::Asr).await;
            let _ = this.update(cx, |t, cx| {
                // A newer request or a step change has superseded this one; its result must not overwrite
                // the current step's request or state.
                if !t.reqs.is_current(req) {
                    return;
                }
                t.test = r.into();
                cx.notify();
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    // Named imports: a glob of this module would bring in `gpui_kit`'s own `test` attribute.
    use super::{CloudAsrConfigurations, connection_fields, edit_cloud_asr, starting_cloud_asr};

    #[test]
    fn edits_go_to_the_named_configuration_and_select_it() {
        let mut configurations = CloudAsrConfigurations::default();
        assert!(edit_cloud_asr(&mut configurations, "openrouter", "https://x.example".into(), "m".into()));
        let active = configurations.active().unwrap();
        assert_eq!(active.id, "openrouter");
        assert_eq!(connection_fields(Some(active)), ("https://x.example".to_owned(), "m".to_owned()));
        let first = &configurations.items[0];
        assert_ne!(first.config["connection"]["model"], "m", "no other configuration changed");
    }

    #[test]
    fn a_configuration_that_is_gone_takes_no_edits_and_nobody_else_does() {
        let mut configurations = CloudAsrConfigurations::default();
        let before = configurations.clone();
        assert!(!edit_cloud_asr(&mut configurations, "deleted-1", "https://x.example".into(), "m".into()));
        assert_eq!(configurations, before, "neither the selection nor any configuration changed");
    }

    #[test]
    fn a_selection_that_names_nothing_starts_the_step_on_the_first_configuration() {
        let stale = CloudAsrConfigurations { selected: "gone".into(), ..Default::default() };
        assert_eq!(starting_cloud_asr(&stale).map(|c| c.id.as_str()), Some("funasr"));
        let selected = CloudAsrConfigurations { selected: "openrouter".into(), ..Default::default() };
        assert_eq!(starting_cloud_asr(&selected).map(|c| c.id.as_str()), Some("openrouter"));
    }
}

#[cfg(all(test, feature = "screenshots"))]
mod window_tests {
    use gpui_kit::{Context, Window};

    use crate::dev::test_app::{TestApp, wait_until};
    use crate::onboarding::{Onboarding, open_with_view};
    use crate::ui::TestState;

    #[test]
    fn a_test_that_cannot_start_says_why_and_a_corrected_address_is_tested() {
        let mut app = TestApp::new();
        let (window, wizard) = app.cx.update(|cx| open_with_view(app.st.clone(), cx)).unwrap();
        app.cx.run_until_parked();
        let test_with = |address: &str, app: &mut TestApp| {
            let mut update = |f: &dyn Fn(&mut Onboarding, &mut Window, &mut Context<Onboarding>)| {
                window.update(&mut app.cx, |_, window, cx| wizard.update(cx, |w, cx| f(w, window, cx))).unwrap();
                app.cx.run_until_parked();
            };
            update(&|wizard, window, cx| {
                wizard.endpoint.update(cx, |input, cx| input.set_value(address.to_owned(), window, cx));
                wizard.deployment.update(cx, |input, cx| input.set_value("mock-asr", window, cx));
            });
            update(&|wizard, _, cx| wizard.run_test(cx));
        };
        test_with("speech.example", &mut app);
        let shown = app.cx.update(|cx| wizard.read(cx).test.clone());
        assert!(matches!(&shown, TestState::Failed(message) if message.contains("base_url")), "{shown:?}");

        test_with("https://speech.example", &mut app);
        wait_until("the corrected address is tested", || {
            app.cx.run_until_parked();
            matches!(app.cx.update(|cx| wizard.read(cx).test.clone()), TestState::Ok(_))
        });
    }
}
