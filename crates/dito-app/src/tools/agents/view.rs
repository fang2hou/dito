//! The page body: the head with the main switch, the rights, and the sections of the connection and the recent access.

use std::rc::Rc;

use dito_agent::Rights;
use dito_core::agents::{ClaimError, ServiceStatus};
use dito_core::i18n::Tr;
use gpui_kit::prelude::*;
use gpui_kit::*;

use super::AgentsPage;
use crate::services;
use crate::settings::Ctx;
use crate::tools::service_page;
use crate::ui::{self, BannerAction, text};

const PAD_X: f32 = 56.;
const PAD_Y: f32 = 40.;
const SECTION_GAP: f32 = 28.;
const ITEM_GAP: f32 = 12.;
pub(super) const ROW_PAD_X: f32 = 20.;

struct RightRow {
    id: &'static str,
    label: Tr,
    hint: Tr,
    allowed: fn(&mut Rights) -> &mut bool,
}

const RIGHTS: [RightRow; 5] = [
    RightRow {
        id: "agents-read",
        label: Tr::AgentsRightRead,
        hint: Tr::AgentsRightReadHint,
        allowed: |rights| &mut rights.read_history_and_meetings,
    },
    RightRow {
        id: "agents-words",
        label: Tr::AgentsRightWords,
        hint: Tr::AgentsRightWordsHint,
        allowed: |rights| &mut rights.add_words,
    },
    RightRow {
        id: "agents-settings",
        label: Tr::AgentsRightSettings,
        hint: Tr::AgentsRightSettingsHint,
        allowed: |rights| &mut rights.change_settings_and_prompts,
    },
    RightRow {
        id: "agents-record",
        label: Tr::AgentsRightRecord,
        hint: Tr::AgentsRightRecordHint,
        allowed: |rights| &mut rights.record_meetings,
    },
    RightRow {
        id: "agents-models",
        label: Tr::AgentsRightModels,
        hint: Tr::AgentsRightModelsHint,
        allowed: |rights| &mut rights.use_models,
    },
];

impl AgentsPage {
    pub(super) fn view(&mut self, cx: &mut Context<Self>) -> Stateful<Div> {
        let c = self.ctx(cx);
        let enabled = self.st.cfg.get().agents.enabled;
        let page = div()
            .id("agents-scroll")
            .size_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(SECTION_GAP))
            .px(px(PAD_X))
            .py(px(PAD_Y))
            .child(self.head(&c, enabled));
        if !enabled {
            return page.child(service_page::off(&c, Tr::AgentsOffTitle, Tr::AgentsOffHint));
        }
        page.children(self.failure_banner(&c))
            .child(self.rights(&c))
            .child(section(&c, Tr::AgentsConnection).children(self.connection(&c, cx)))
            .child(section(&c, Tr::AgentsRecent).children(self.recent_access(&c)))
    }

    fn head(&self, c: &Ctx, enabled: bool) -> Div {
        let st = self.st.clone();
        let service = ui::switch(
            "agents-service",
            &c.p,
            enabled,
            Rc::new(move |on, _, _| services::save_config(&st, |cfg| cfg.agents.enabled = on)),
        )
        .debug_selector(|| "agents-service".into())
        .role(Role::Switch)
        .aria_label(c.t(Tr::NavAgents));
        div()
            .w_full()
            .flex_none()
            .flex()
            .items_center()
            .justify_between()
            .child(ui::page_title(&c.p, c.t(Tr::NavAgents)))
            .child(service)
    }

    fn failure_banner(&self, c: &Ctx) -> Option<Div> {
        let (message, action) = match &*self.status.borrow() {
            ServiceStatus::Stopped | ServiceStatus::Running => return None,
            ServiceStatus::Failed(ClaimError::AnotherInstance) => (Tr::AgentsFailedInUse, None),
            ServiceStatus::Failed(ClaimError::PathTooLong(_)) => (Tr::AgentsFailedPath, None),
            ServiceStatus::Failed(ClaimError::Io(_)) => {
                let st = self.st.clone();
                let retry = BannerAction {
                    id: "agents-retry".into(),
                    label: c.t(Tr::UpdaterRetry),
                    on_click: Rc::new(move |_, _| st.agents.retry()),
                };
                (Tr::AgentsFailedOther, Some(retry))
            }
        };
        Some(ui::banner(&c.p, c.t(message), action).flex_none().debug_selector(|| "agents-failed".into()))
    }

    fn rights(&self, c: &Ctx) -> Div {
        let mut rights = self.st.cfg.get().agents.rights;
        let last = RIGHTS.len() - 1;
        let rows = RIGHTS.into_iter().enumerate().map(|(i, RightRow { id, label, hint, allowed })| {
            let st = self.st.clone();
            let switch = ui::switch(
                id,
                &c.p,
                *allowed(&mut rights),
                Rc::new(move |on, _, _| services::save_config(&st, |cfg| *allowed(&mut cfg.agents.rights) = on)),
            )
            .debug_selector(|| id.into())
            .role(Role::Switch)
            .aria_label(c.t(label));
            setting_row(c, c.t(label), text(c.t(hint), 12., FontWeight::NORMAL, c.p.muted), i == last).child(switch)
        });
        section(c, Tr::AgentsRights).child(ui::card(&c.p).children(rows)).child(note(c, c.t(Tr::AgentsRightsNote)))
    }
}

fn section(c: &Ctx, title: Tr) -> Div {
    div()
        .w_full()
        .flex_none()
        .flex()
        .flex_col()
        .gap(px(ITEM_GAP))
        .child(text(c.t(title), 15., FontWeight::BOLD, c.p.text).line_height(px(22.)))
}

/// A row that grows with its caption. Its control is the caller's child.
pub(super) fn setting_row(c: &Ctx, label: SharedString, caption: Div, last: bool) -> Div {
    let words = div()
        .flex_1()
        .min_w(px(0.))
        .flex()
        .flex_col()
        .gap(px(2.))
        .child(text(label, 14., FontWeight::MEDIUM, c.p.text).line_height(px(21.)))
        .child(caption.line_height(px(18.)));
    div()
        .w_full()
        .px(px(ROW_PAD_X))
        .py(px(12.))
        .flex()
        .items_center()
        .gap(px(24.))
        .child(words)
        .when(!last, |row| row.border_b_1().border_color(c.p.border))
}

pub(super) fn note(c: &Ctx, words: impl Into<SharedString>) -> Div {
    ui::muted12(&c.p, words).line_height(px(18.))
}
