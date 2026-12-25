use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use dito_core::config::{Config, RecordMode, Source};
use dito_core::i18n::Tr;
use dito_platform::{Permission, Status, permissions};
use gpui_kit::*;

use crate::services;
use crate::settings::{self, Page};
use crate::state::AppState;
use crate::ui::{self, InputEvent, InputState, Motion, TestState, TextareaState};

use super::intro::Intro;
use super::step::{Step, can_continue};
use super::transition::Slide;
use super::window::WizardWindow;

mod connection;
mod prepare;
#[cfg(feature = "screenshots")]
mod probe;
mod render;
mod text_model;
#[cfg(all(test, feature = "screenshots"))]
mod text_model_tests;
mod watchers;

use connection::{connection_fields, starting_cloud_asr};
pub(super) use prepare::PreparePhase;
use text_model::TextModelStep;

pub(super) const PERMS: [Permission; 3] = [Permission::Microphone, Permission::Accessibility, Permission::SystemAudio];

struct ReplacedRoute {
    speech: Source,
    text: Source,
    polishing: bool,
    polishing_change: Option<(bool, bool)>,
    /// The polish switch Local left, to see whether it was moved by hand since.
    polishing_after: bool,
}

pub struct Onboarding {
    pub(super) st: Arc<AppState>,
    pub(super) step: Step,
    pub(super) mode: RecordMode,
    pub(super) local: bool,
    pub(super) cloud_asr_id: String,
    pub(super) editor: Option<Entity<crate::settings::asr_editor::AsrEditor>>,
    pub(super) endpoint: Entity<InputState>,
    pub(super) deployment: Entity<InputState>,
    pub(super) key: Entity<InputState>,
    /// What the key field held when it was last filled or stored. The key is written only when the field differs, so a
    /// lookup that failed or is still running never costs the stored key.
    shown_key: String,
    key_lookups: ui::Requests,
    pub(super) test: TestState,
    pub(super) text: TextModelStep,
    /// The polish switch before and after the last Continue or Skip of the text model page.
    polishing_change: Option<(bool, bool)>,
    /// What choosing Local replaced in this window, for a user who goes back to the cloud.
    replaced_route: Option<ReplacedRoute>,
    /// Generation of the connection-test request whose result may still land.
    pub(super) reqs: ui::Requests,
    pub(super) perms: [Status; 3],
    /// Held only while the permissions step is current, the one page that shows `perms`.
    permission_poll: Option<Task<()>>,
    pub(super) capturing: bool,
    pub(super) seen: [bool; 3],
    pub(super) try_input: Entity<TextareaState>,
    pub(super) try_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(super) focus_try: bool,
    pub(super) tried_ok: bool,
    /// Also covers the welcome page opening into the first step.
    pub(super) slide: Option<Slide>,
    /// Its controls' transient state is renewed on every step change.
    pub(super) motion: ui::MotionScope,
    /// The leaving step's scope, used only while a slide runs. The owner is retained for the whole wizard so the page
    /// sliding out keeps its state; it resets on a step change and when the slide ends.
    pub(super) leaving_motion: ui::MotionScope,
    /// The first-run film, while it plays.
    pub(super) intro: Option<Intro>,
    /// The film was shown in this window, so the welcome page keeps its dark look to match it.
    pub(super) intro_played: bool,
}

impl Onboarding {
    pub fn new(st: Arc<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        services::watch_config(&st, cx);
        let cfg = st.cfg.get();
        let configurations = cfg.asr.cloud_asr.clone().unwrap_or_default();
        let [endpoint, deployment, key] = Self::connection_inputs(&st, &configurations, window, cx);
        let try_input =
            cx.new(|cx| TextareaState::new(window, cx).placeholder(cfg.general.lang().tr(Tr::OnboardingTrySpeaking)));
        let focus = try_input.read(cx).focus_handle(cx).clone();
        cx.on_focus_in(&focus, window, |_, _, cx| cx.notify()).detach();
        cx.on_focus_out(&focus, window, |_, _, _, cx| cx.notify()).detach();
        cx.subscribe_in(&key, window, |this: &mut Self, _, ev: &InputEvent, window, cx| {
            if matches!(ev, InputEvent::Change) {
                this.key_edited(window, cx);
            }
        })
        .detach();
        for input in [&endpoint, &deployment] {
            cx.subscribe_in(input, window, |this: &mut Self, _, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.invalidate_test();
                    cx.notify();
                }
            })
            .detach();
        }
        Self::watch_capture(&st, window, cx);
        Self::watch_models(&st, cx);
        Self::watch_try_progress(&st, cx);

        let starting = starting_cloud_asr(&configurations);
        let mut this = Self {
            mode: cfg.general.record_mode,
            local: cfg.asr.source == Source::Local,
            cloud_asr_id: starting.map(|c| c.id.clone()).unwrap_or_default(),
            editor: None,
            endpoint,
            deployment,
            key,
            shown_key: String::new(),
            key_lookups: ui::Requests::default(),
            test: TestState::Idle,
            text: TextModelStep::new(window, cx),
            polishing_change: None,
            replaced_route: None,
            reqs: ui::Requests::default(),
            perms: PERMS.map(permissions::status),
            permission_poll: None,
            capturing: false,
            seen: [false; 3],
            try_input,
            try_bounds: Rc::default(),
            focus_try: false,
            tried_ok: false,
            slide: None,
            motion: ui::MotionScope::new(),
            leaving_motion: ui::MotionScope::new(),
            intro: None,
            intro_played: false,
            st,
            step: Step::Welcome,
        };
        this.look_up_key(starting, window, cx);
        this
    }

    fn connection_inputs(
        st: &AppState,
        configurations: &dito_core::provider::configured_asr::CloudAsrConfigurations,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> [Entity<InputState>; 3] {
        let lang = st.cfg.get().general.lang();
        let mut input = |placeholder: &str, value: &str, masked: bool| {
            let (placeholder, value) = (placeholder.to_string(), value.to_string());
            let state = cx.new(|cx| {
                let s = InputState::new(window, cx).placeholder(placeholder).default_value(value);
                if masked { s.masked(true) } else { s }
            });
            ui::notify_on_focus(&state, window, cx);
            state
        };
        let (base_url, model) = connection_fields(starting_cloud_asr(configurations));
        [
            input("https://…", &base_url, false),
            input(lang.tr(Tr::ModelsModelPlaceholder), &model, false),
            input("••••••••", "", true),
        ]
    }

    /// Forget the hover and tween state of every control in the wizard. Controls here share ids across steps (the
    /// footer's buttons), so state remembered from one page would otherwise carry over to the next, and a pointer
    /// that is over a button when the page changes would never light it again.
    pub(super) fn reset_motion(&mut self) {
        self.motion.reset();
        self.leaving_motion.reset();
    }

    pub(super) fn go(&mut self, step: Step, cx: &mut Context<Self>) {
        if self.capturing {
            self.st.hotkeys.cancel_capture();
        }
        if step != self.step {
            self.reset_motion();
            self.supersede_pending_test();
            self.slide = Some(Slide {
                from: self.step,
                forward: step > self.step,
                motion: Motion::system(),
                at: Instant::now(),
            });
        }
        self.step = step;
        self.permission_poll = (step == Step::Permissions).then(|| self.poll_permissions(cx));
        if step == Step::Try {
            self.seen = [false; 3];
            self.tried_ok = false;
            self.focus_try = true;
        }
        cx.notify();
    }

    pub(super) fn next(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.slide.is_some() {
            return;
        }
        let target = self.step.next(self.local);
        match self.step {
            Step::Welcome | Step::Permissions | Step::Shortcut => {}
            Step::Usage => {
                let mode = self.mode;
                services::save_config(&self.st, |c| c.general.record_mode = mode);
            }
            Step::Engine => {
                // The cloud route is saved by the text model page, so leaving before that changes nothing.
                let st = self.st.clone();
                if self.local {
                    services::save_config(&st, |c| self.take_local_route(c));
                } else if let Some(replaced) = self.replaced_route.take() {
                    services::save_config(&st, |c| self.put_back(replaced, c));
                }
            }
            Step::Prepare => {
                if self.local {
                    if self.prepare_phase() != PreparePhase::Ready {
                        return;
                    }
                    let (local, ids) = (self.st.local.clone(), self.local_ids());
                    self.st.rt.spawn(async move {
                        // Selection notifications can arrive before the files exist. Warm again after download,
                        // reusing any model that is already loaded.
                        for id in ids {
                            local.warm(&id).await;
                        }
                    });
                } else {
                    self.apply_cloud_asr(cx);
                    self.open_text_model(window, cx);
                }
            }
            Step::TextModel => {
                if !self.connect_text_model(window, cx) {
                    return;
                }
            }
            Step::Try => {
                services::save_config(&self.st, |c| c.onboarded = true);
                if !self.st.opts.mock
                    && let Err(e) =
                        dito_platform::system::set_launch_at_login(self.st.cfg.get().general.launch_at_login)
                {
                    tracing::warn!("login item: {e}");
                }
                let st = self.st.clone();
                cx.defer(move |cx| {
                    if let Some(h) = cx.try_global::<WizardWindow>().map(|h| h.0) {
                        let _ = h.update(cx, |_, window, _| window.remove_window());
                        cx.remove_global::<WizardWindow>();
                    }
                    settings::open(st, Page::General, cx);
                });
            }
        }
        if let Some(target) = target {
            self.go(target, cx);
        }
    }

    pub(super) fn back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.slide.is_some() {
            return;
        }
        if let Some(prev) = self.step.prev(self.local) {
            if prev == Step::TextModel {
                self.open_text_model(window, cx);
            }
            self.go(prev, cx);
        }
    }

    pub(super) fn can_next(&self, _cx: &App) -> bool {
        let cfg = self.st.cfg.get();
        let models_installed =
            [&cfg.asr.local_model, &cfg.text_model.local_model].iter().all(|id| self.st.models.is_installed(id));
        let test = if self.step == Step::TextModel { &self.text.test } else { &self.test };
        can_continue(self.step, self.local, models_installed, matches!(test, TestState::Ok(_)), self.tried_ok)
    }

    fn take_local_route(&mut self, c: &mut Config) {
        let (speech, text, polishing) = (c.asr.source, c.text_model.source, c.polish.enabled);
        let polishing_change = self.polishing_change;
        let polishing_after = self.take_polishing_before(c);
        if (speech, text) != (Source::Local, Source::Local) {
            self.replaced_route = Some(ReplacedRoute { speech, text, polishing, polishing_change, polishing_after });
        }
        c.asr.source = Source::Local;
        c.text_model.source = Source::Local;
        c.polish.enabled = polishing_after;
    }

    /// What was changed by hand since stays.
    fn put_back(&mut self, replaced: ReplacedRoute, c: &mut Config) {
        if (c.asr.source, c.text_model.source) != (Source::Local, Source::Local) {
            return;
        }
        c.asr.source = replaced.speech;
        c.text_model.source = replaced.text;
        if c.polish.enabled == replaced.polishing_after {
            c.polish.enabled = replaced.polishing;
            self.polishing_change = replaced.polishing_change;
        }
    }

    fn set_polishing(&mut self, c: &mut Config, on: bool) {
        self.polishing_change = Some((self.take_polishing_before(c), on));
        c.polish.enabled = on;
    }

    /// The switch as it was before the text model page moved it. A switch moved by hand since then stays.
    fn take_polishing_before(&mut self, c: &Config) -> bool {
        match self.polishing_change.take() {
            Some((before, after)) if c.polish.enabled == after => before,
            _ => c.polish.enabled,
        }
    }
}
