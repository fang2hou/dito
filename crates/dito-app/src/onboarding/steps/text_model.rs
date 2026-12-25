//! The text model page of the cloud route (`design:onboarding/cloud/text-model`).

use dito_core::config::{CloudTextConfiguration, CloudTextTarget};
use dito_core::i18n::Tr;
use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::assets::Ic;
use crate::onboarding::Onboarding;
use crate::settings::Ctx;
use crate::settings::models::{address_label, model_label};
use crate::ui::{self, TestState, cbk, cbk_idx, text};

use super::prepare::{provider_tile, test_control};
use super::step_page::StepPage;

/// The reason of a failed test never pushes the lines below the card into the footer.
const REASON_LINES: usize = 3;

pub(super) fn page(w: &Onboarding, c: &Ctx, cx: &mut Context<Onboarding>) -> StepPage {
    let p = &c.p;
    let desc = if w.text.reuses_speech() { Tr::OnboardingConnectTextReused } else { Tr::OnboardingConnectTextDesc };
    let mut card = ui::card(p).p(px(22.)).gap(px(16.)).child(tiles(w, c, cx));
    if let Some(shown) = w.text.draft.active() {
        card = card.child(fields(w, c, cx, shown)).child(card_footer(w, c, cx, shown));
    }
    let note = |key: Tr| text(c.t(key), 12., FontWeight::NORMAL, p.muted).w_full().whitespace_normal();
    let mut notes = div().w_full().flex().flex_col().gap(px(6.)).child(note(Tr::OnboardingCommandNeedsLocal));
    if !matches!(w.text.test, TestState::Ok(_)) {
        notes = notes.child(note(Tr::OnboardingSkipText));
    }
    StepPage {
        title: c.t(Tr::OnboardingConnectText),
        desc: c.t(desc),
        body: div().w_full().flex().flex_col().gap(px(16.)).child(card).child(notes),
    }
}

fn tiles(w: &Onboarding, c: &Ctx, cx: &mut Context<Onboarding>) -> Div {
    let tiles = w.text.draft.items.iter().map(|item| {
        let id = item.id.clone();
        provider_tile("wizard-cloud-text", &c.p, &id, &item.name, id == w.text.draft.selected)
            .on_click(cx.listener(move |this, _, window, cx| this.select_text_model(&id, window, cx)))
    });
    div().w_full().flex().gap(px(12.)).children(tiles)
}

fn fields(w: &Onboarding, c: &Ctx, cx: &mut Context<Onboarding>, shown: &CloudTextConfiguration) -> Div {
    let p = &c.p;
    let template = shown.target.template();
    let credential = match &shown.target {
        CloudTextTarget::Bedrock { profile, .. } => {
            ui::field(p, c.t(Tr::ModelsAwsProfile), aws_profile_select(w, c, cx, profile))
        }
        CloudTextTarget::Azure { .. } | CloudTextTarget::Compat { .. } => {
            ui::field(p, c.t(Tr::ModelsApiKey), ui::text_input(p, &w.text.key, Some(Ic::Lock)))
        }
    };
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(16.))
        .child(ui::field(p, c.t(address_label(template)), ui::text_input(p, &w.text.address, None)))
        .child(
            div()
                .w_full()
                .flex()
                .gap(px(16.))
                .child(div().flex_1().min_w(px(0.)).child(ui::field(
                    p,
                    c.t(model_label(template)),
                    ui::text_input(p, &w.text.model, None),
                )))
                .child(div().flex_1().min_w(px(0.)).child(credential)),
        )
}

fn aws_profile_select(w: &Onboarding, c: &Ctx, cx: &mut Context<Onboarding>, current: &str) -> Div {
    let profiles = &w.text.aws_profiles;
    if profiles.is_empty() {
        return ui::select_form_disabled(&c.p, c.t(Tr::ModelsNoProfiles)).h(px(ui::CONTROL_H));
    }
    let options: Vec<SharedString> = profiles.iter().map(|name| name.clone().into()).collect();
    let selected = profiles.iter().position(|name| name == current).unwrap_or(0);
    ui::select(
        "wizard-aws-profile",
        &c.p,
        &options,
        selected,
        w.text.aws_open,
        None,
        cbk(cx, |this: &mut Onboarding, _, cx| {
            this.text.aws_open = !this.text.aws_open;
            cx.notify();
        }),
        cbk_idx(cx, |this: &mut Onboarding, index, _, cx| this.pick_aws_profile(index, cx)),
    )
}

fn card_footer(w: &Onboarding, c: &Ctx, cx: &mut Context<Onboarding>, shown: &CloudTextConfiguration) -> Div {
    let p = &c.p;
    let filled = |value: &str| !value.trim().is_empty();
    let ready = filled(shown.target.address()) && filled(shown.target.model());
    let failure = if let TestState::Failed(message) = &w.text.test {
        ui::test_status(p, c.lang, &w.text.test).flex_1().min_w(px(0.)).child(
            text(ui::error_line(c.lang, message), 12., FontWeight::NORMAL, p.muted)
                .flex_1()
                .min_w(px(0.))
                .line_clamp(REASON_LINES)
                .text_ellipsis(),
        )
    } else {
        div()
    };
    let on_test = cbk(cx, |this: &mut Onboarding, _, cx| this.run_text_test(cx));
    div()
        .w_full()
        .min_h(px(53.))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(12.))
        .pt(px(16.))
        .border_t_1()
        .border_color(p.border)
        .child(failure)
        .child(div().flex_none().child(test_control(c, &w.text.test, ready, on_test)))
}
