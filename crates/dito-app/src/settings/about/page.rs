// design:settings/about

use std::sync::Arc;

use dito_core::i18n::Tr;
use gpui_kit::*;

use super::contributors::Avatars;
use crate::settings::{self, Ctx};
use crate::state::AppState;
use crate::ui;

pub struct AboutPage {
    pub(super) st: Arc<AppState>,
    motion: ui::MotionScope,
    pub(super) avatars: Avatars,
}

impl AboutPage {
    pub fn new(st: Arc<AppState>, cx: &mut Context<Self>) -> Self {
        crate::services::watch_config(&st, cx);
        ui::notify_on_change(st.updater.subscribe(), cx);
        Self { st, motion: ui::MotionScope::new(), avatars: Avatars::default() }
    }

    pub(in crate::settings) fn reset_motion(&mut self) {
        self.motion.reset();
    }

    pub(in crate::settings) fn cancel_avatars(&mut self) {
        self.avatars.cancel();
    }

    #[cfg(feature = "screenshots")]
    pub(in crate::settings) fn motion_scope(&self) -> ui::ScopeHandle {
        self.motion.handle()
    }
}

impl Render for AboutPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Own scope: after a page switch the controls mount statically instead of sliding to values remembered from an
        // earlier visit.
        ui::render_with_scope(self.motion.handle(), || self.view(cx).into_any_element())
    }
}

impl AboutPage {
    fn view(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        self.request_avatars(cx);
        let c = Ctx::new(&self.st, cx);
        settings::page(
            c.p,
            "about",
            c.t(Tr::NavAbout),
            None,
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(28.))
                .child(super::hero::hero(&c))
                .child(self.updates_group(&c, cx))
                .child(super::open_source::open_source_group(&c))
                .child(self.contributors_group(&c)),
        )
    }
}
