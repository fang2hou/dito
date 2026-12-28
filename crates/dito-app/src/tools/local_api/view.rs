//! The page body: the head with the service switch, the connection card and the list of endpoints.

use std::rc::Rc;
use std::time::Duration;

use dito_core::i18n::Tr;
use dito_core::local_api::{CheckFailure, Status};
use gpui_kit::prelude::*;
use gpui_kit::*;

use super::spec::{self, Item};
use super::{Check, Dialog, LocalApiPage, SPEC_COPIED_MS};
use crate::assets::Ic;
use crate::settings::Ctx;
use crate::theme::Palette;
use crate::tools::service_page::{self, copy_to_clipboard, mono};
use crate::ui::{self, BtnKind, MethodSize, cbk, icon, text};

const PAGE_PAD_X: f32 = 56.;
const PAGE_PAD_TOP: f32 = 40.;
const PAGE_PAD_BOTTOM: f32 = 40.;
const PAGE_GAP: f32 = 16.;
const ROW_PAD_X: f32 = 20.;
const ROW_GAP: f32 = 12.;
/// The card's radius of 16 less its 1 pt border.
const CARD_INNER_RADIUS: f32 = 15.;
const LABEL_W: f32 = 132.;
const KIND_SLOT_W: f32 = 64.;
const PATH_W: f32 = 250.;

impl LocalApiPage {
    pub(super) fn view(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let c = self.ctx(cx);
        let p = c.p;
        let cfg = self.st.cfg.get();
        let enabled = cfg.local_api.enabled;
        let status = self.st.local_api.status().borrow().clone();
        let page = div()
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .px(px(PAGE_PAD_X))
            .pt(px(PAGE_PAD_TOP))
            .pb(px(PAGE_PAD_BOTTOM))
            .gap(px(PAGE_GAP))
            .child(self.head(&c, enabled, cx));
        let body = match (&status, enabled) {
            (_, false) => service_page::off(&c, Tr::LocalApiOffTitle, Tr::LocalApiOffHint),
            (Status::Failed { .. }, true) => {
                div().w_full().child(ui::banner(&p, c.t(Tr::LocalApiPortUnavailable), None))
            }
            _ => self.running(&c, cx),
        };
        page.child(body).children(self.dialog_layer(&c, window, cx))
    }

    fn head(&self, c: &Ctx, enabled: bool, cx: &mut Context<Self>) -> Div {
        let p = c.p;
        let st = self.st.clone();
        let service = ui::switch(
            "local-api-service",
            &p,
            enabled,
            Rc::new(move |on, _, _| {
                crate::services::save_config(&st, move |cfg| cfg.local_api.enabled = on);
            }),
        )
        .role(Role::Switch)
        .aria_label(c.t(Tr::LocalApiServiceSwitch));
        div()
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .child(ui::page_title(&p, c.t(Tr::NavLocalApi)))
            .child(div().flex().items_center().gap(px(16.)).child(service).child(self.gear(c, cx)))
    }

    fn gear(&self, c: &Ctx, cx: &mut Context<Self>) -> Stateful<Div> {
        let id = ElementId::from("local-api-settings");
        let label = c.t(Tr::NavSettings);
        let open = self.dialog == Some(Dialog::Settings);
        if !open {
            ui::tip_label(id.clone(), label.clone());
        }
        let button = ui::icon_button(
            id.clone(),
            &c.p,
            Ic::Settings,
            open,
            cbk(cx, |page: &mut Self, window, cx| page.open_dialog(Dialog::Settings, window, cx)),
        )
        .role(Role::Button)
        .aria_label(label);
        if open { button } else { button.child(ui::tip_above(&c.p, &id)) }
    }

    fn running(&mut self, c: &Ctx, cx: &mut Context<Self>) -> Div {
        let p = c.p;
        let cfg = self.st.cfg.get();
        let facts = self.facts();
        let token = self.st.local_api.token();
        let connection = card(&p)
            .child(url_row(c, &p, format!("{}/v1", facts.base_url)))
            .child(auth_row(c, &p, cfg.local_api.api_any_token, &token))
            .child(model_row(c, &p, &facts));
        let body = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(PAGE_GAP))
            .child(section_head(c, Tr::AgentsConnection, self.check_button(c, cx)))
            .child(connection)
            .child(section_head(c, Tr::LocalApiEndpoints, self.copy_spec_button(c, cx)))
            .child(self.endpoints(c, cx));
        let scroll = div().id("local-api-scroll").w_full().flex_1().min_h(px(0.)).overflow_y_scroll().child(body);
        div().w_full().flex_1().min_h(px(0.)).flex().flex_col().child(scroll)
    }

    fn check_button(&self, c: &Ctx, cx: &mut Context<Self>) -> AnyElement {
        let p = c.p;
        let id = "local-api-check";
        match self.check {
            Check::Idle => ui::button(
                id,
                &p,
                &c.t(Tr::LocalApiCheck),
                BtnKind::Secondary,
                Some(Ic::Activity),
                cbk(cx, |page: &mut Self, _, cx| page.run_check(cx)),
            )
            .into_any_element(),
            Check::Running => ui::disabled_button(
                id,
                &p,
                &c.t(Tr::LocalApiChecking),
                BtnKind::Secondary,
                ui::BtnSize::Regular,
                Some(Ic::Activity),
                None,
            )
            .into_any_element(),
            Check::Done(Ok(())) => ui::button(
                id,
                &p,
                &c.t(Tr::LocalApiCheckOk),
                BtnKind::Secondary,
                Some(Ic::Check),
                cbk(cx, |page: &mut Self, _, cx| page.run_check(cx)),
            )
            .into_any_element(),
            Check::Done(Err(failure)) => {
                let label = match failure {
                    CheckFailure::Unauthorized => Tr::LocalApiCheckUnauthorized,
                    CheckFailure::Unreachable | CheckFailure::Other(_) => Tr::LocalApiCheckUnreachable,
                };
                ui::button(
                    id,
                    &p,
                    &c.t(label),
                    BtnKind::Danger,
                    Some(Ic::Alert),
                    cbk(cx, |page: &mut Self, _, cx| page.run_check(cx)),
                )
                .into_any_element()
            }
        }
    }

    fn copy_spec_button(&self, c: &Ctx, cx: &mut Context<Self>) -> Stateful<Div> {
        let copied = self.spec_copied.is_some_and(|at| at.elapsed() < Duration::from_millis(SPEC_COPIED_MS));
        ui::button(
            "local-api-copy-spec",
            &c.p,
            &c.t(Tr::LocalApiCopySpec),
            BtnKind::Secondary,
            Some(if copied { Ic::Check } else { Ic::Copy }),
            cbk(cx, |page: &mut Self, _, cx| page.copy_spec(cx)),
        )
    }

    fn endpoints(&self, c: &Ctx, cx: &mut Context<Self>) -> Div {
        let last = Item::ALL.len() - 1;
        let rows: Vec<_> =
            Item::ALL.iter().enumerate().map(|(i, item)| self.item_row(c, cx, *item, i == 0, i == last)).collect();
        card(&c.p).children(rows)
    }

    fn item_row(&self, c: &Ctx, cx: &mut Context<Self>, item: Item, first: bool, last: bool) -> Stateful<Div> {
        let p = c.p;
        let id = item_row_id(item);
        let mut row = div()
            .id(id.clone())
            .w_full()
            .h(px(46.))
            .px(px(ROW_PAD_X))
            .relative()
            .flex()
            .items_center()
            .gap(px(ROW_GAP))
            .cursor_pointer()
            .on_hover(ui::hover_tracker(id.clone()))
            .on_click(ui::click_cb(cbk(cx, move |page: &mut Self, window, cx| {
                page.open_dialog(Dialog::Reference(item), window, cx)
            })))
            .child(ui::hover_fill_edges(
                &id,
                if first { CARD_INNER_RADIUS } else { 0. },
                if last { CARD_INNER_RADIUS } else { 0. },
                p.seg,
            ))
            .child(div().w(px(KIND_SLOT_W)).flex_none().flex().child(ui::method_label(
                &p,
                item.kind(),
                item.method(),
                MethodSize::Row,
            )))
            .child(mono(item.path(), p.text).w(px(PATH_W)).flex_none())
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .child(text(c.t(item.summary()), 13., FontWeight::NORMAL, p.muted).line_height(px(20.))),
            )
            .child(icon(Ic::ArrowRight, 16., p.text));
        if !last {
            row = row.border_b_1().border_color(p.border);
        }
        row
    }
}

pub(super) fn item_row_id(item: Item) -> ElementId {
    ElementId::from((ElementId::from("local-api-item"), item.path()))
}

fn card(p: &Palette) -> Div {
    div().w_full().flex().flex_col().overflow_hidden().rounded(px(16.)).bg(p.card).border_1().border_color(p.border)
}

fn detail_row(
    p: &Palette,
    label: SharedString,
    value: AnyElement,
    trailing: Option<Stateful<Div>>,
    height: f32,
    last: bool,
) -> Div {
    let mut row = div()
        .w_full()
        .h(px(height))
        .px(px(ROW_PAD_X))
        .flex()
        .items_center()
        .gap(px(ROW_GAP))
        .child(
            div().w(px(LABEL_W)).flex_none().child(text(label, 13., FontWeight::NORMAL, p.muted).line_height(px(20.))),
        )
        .child(div().flex_1().min_w(px(0.)).child(value))
        .children(trailing);
    if !last {
        row = row.border_b_1().border_color(p.border);
    }
    row
}

fn section_head(c: &Ctx, title: Tr, action: impl IntoElement) -> Div {
    div()
        .w_full()
        .flex()
        .items_center()
        .justify_between()
        .child(text(c.t(title), 15., FontWeight::BOLD, c.p.text))
        .child(action)
}

fn url_row(c: &Ctx, p: &Palette, url: String) -> Div {
    detail_row(
        p,
        c.t(Tr::LocalApiBaseUrl),
        mono(url.clone(), p.text).into_any_element(),
        Some(copy_to_clipboard("local-api-copy-url", p, url)),
        44.,
        false,
    )
}

/// The token with its Copy, or the line that says no token is needed.
fn auth_row(c: &Ctx, p: &Palette, any_token: bool, token: &str) -> Div {
    let (value, copy) = if any_token {
        (text(c.t(Tr::LocalApiAnyToken), 13., FontWeight::NORMAL, p.text).line_height(px(20.)), None)
    } else {
        (mono(mask_token(token), p.text), Some(copy_to_clipboard("local-api-copy-token", p, token.to_owned())))
    };
    detail_row(p, c.t(Tr::LocalApiAccessToken), value.into_any_element(), copy, 44., false)
}

fn model_row(c: &Ctx, p: &Palette, facts: &spec::Facts) -> Div {
    let chips = div()
        .flex()
        .flex_wrap()
        .gap(px(12.))
        .child(model_chip(c, p, Tr::LocalApiRoleText, &facts.text_model, "local-api-copy-text-model"))
        .child(model_chip(c, p, Tr::LocalApiRoleSpeech, &facts.speech_model, "local-api-copy-speech-model"));
    detail_row(p, c.t(Tr::LocalApiModelIds), chips.into_any_element(), None, 48., true)
}

fn model_chip(c: &Ctx, p: &Palette, role: Tr, model: &str, copy_id: &'static str) -> Div {
    div()
        .h(px(28.))
        .pl(px(10.))
        .pr(px(2.))
        .flex()
        .flex_none()
        .items_center()
        .gap(px(8.))
        .rounded(px(8.))
        .bg(p.sub)
        .child(text(c.t(role), 12., FontWeight::NORMAL, p.muted).line_height(px(18.)))
        .child(mono(model.to_owned(), p.text))
        .child(copy_to_clipboard(copy_id, p, model.to_owned()))
}

/// Shows enough of the token to recognise it without handing it to anyone looking at the screen.
fn mask_token(token: &str) -> String {
    let chars: Vec<char> = token.chars().collect();
    if chars.len() < 16 {
        return "•".repeat(chars.len());
    }
    let head: String = chars[..9].iter().collect();
    let tail: String = chars[chars.len() - 4..].iter().collect();
    format!("{head}{}{tail}", "•".repeat(16))
}

#[cfg(test)]
mod tests {
    use super::mask_token;

    #[test]
    fn a_token_is_shown_by_its_ends_and_a_short_one_not_at_all() {
        assert_eq!(mask_token("dito_7f3a9c2e5b81d04f6a2e9b7c91e"), "dito_7f3a••••••••••••••••c91e");
        assert_eq!(mask_token("short"), "•••••");
        assert_eq!(mask_token(""), "");
    }
}
