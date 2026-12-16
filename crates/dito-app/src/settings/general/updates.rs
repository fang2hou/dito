// design:settings/general/updates

use std::rc::Rc;

use dito_core::config::UpdateChannel;
use dito_core::i18n::{Lang, Tr, fmt};
use dito_core::updater::{UpdateError, current_version};
use gpui_kit::prelude::*;
use gpui_kit::*;

use super::page::GeneralPage;
use crate::services::{self, UpdateSnapshot};
use crate::settings::Ctx;
use crate::theme::Palette;
use crate::ui;

impl GeneralPage {
    pub(super) fn updates_group(&self, c: &Ctx, cx: &mut Context<Self>) -> impl IntoElement {
        let p = c.p;
        ui::group(
            &p,
            c.t(Tr::UpdaterGroupTitle),
            vec![
                self.version_status_row(c),
                ui::row_described(
                    &p,
                    c.t(Tr::UpdaterAutoCheck),
                    c.t(Tr::UpdaterAutoCheckHint),
                    self.auto_check_switch(&p),
                    false,
                ),
                self.channel_row(c, cx),
            ],
        )
    }

    fn version_status_row(&self, c: &Ctx) -> Div {
        let p = c.p;
        let current = env!("CARGO_PKG_VERSION");
        let current_channel = UpdateChannel::of_version(&current_version());
        let snapshot = self.st.updater.snapshot();
        let st = self.st.clone();

        let (title, channel, subtitle, subtitle_color, control) = match snapshot {
            UpdateSnapshot::Available(release) => {
                let open_st = st.clone();
                let control = ui::button(
                    "updater-open",
                    &p,
                    &c.t(Tr::UpdaterOpenButton),
                    ui::BtnKind::Primary,
                    None,
                    Rc::new(move |_, _| open_st.updater.open_updater()),
                );
                (
                    SharedString::from(fmt::updater_version_available(c.lang, &release.version)),
                    Some(release.channel),
                    SharedString::from(fmt::updater_current_version(c.lang, current)),
                    p.muted,
                    control,
                )
            }
            UpdateSnapshot::Checking => {
                let control = ui::disabled_button(
                    "updater-checking",
                    &p,
                    &c.t(Tr::UpdaterCheckingButton),
                    ui::BtnKind::Secondary,
                    ui::BtnSize::Regular,
                    None,
                    None,
                );
                (
                    SharedString::from(format!("Dito v{current}")),
                    None,
                    c.t(Tr::UpdaterCheckingSubtitle),
                    p.muted,
                    control,
                )
            }
            UpdateSnapshot::Idle | UpdateSnapshot::UpToDate => {
                let check_st = st.clone();
                let control = ui::button(
                    "updater-check",
                    &p,
                    &c.t(Tr::UpdaterCheckButton),
                    ui::BtnKind::Secondary,
                    None,
                    Rc::new(move |_, _| check_st.updater.check_now()),
                );
                (
                    SharedString::from(format!("Dito v{current}")),
                    Some(current_channel),
                    c.t(Tr::UpdaterUpToDate),
                    p.muted,
                    control,
                )
            }
            UpdateSnapshot::Error(error) => {
                let check_st = st.clone();
                let control = ui::button(
                    "updater-check",
                    &p,
                    &c.t(Tr::UpdaterCheckButton),
                    ui::BtnKind::Secondary,
                    None,
                    Rc::new(move |_, _| check_st.updater.check_now()),
                );
                (
                    SharedString::from(format!("Dito v{current}")),
                    Some(current_channel),
                    c.t(check_error_key(&error)),
                    p.button_danger_text,
                    control,
                )
            }
        };

        let mut title_line =
            div().flex().items_center().gap(px(8.)).child(ui::text(title, 14., FontWeight::MEDIUM, p.text));
        if let Some((label, tone)) = channel.and_then(channel_badge) {
            title_line = title_line.child(ui::status_chip(&p, c.t(label), tone));
        }

        div()
            .w_full()
            .px(px(24.))
            .h(px(ui::CONTROL_H + 28.))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(24.))
            .border_b_1()
            .border_color(p.border)
            .child(div().flex_1().min_w(px(0.)).flex().flex_col().gap(px(2.)).child(title_line).child(ui::text(
                subtitle,
                12.,
                FontWeight::NORMAL,
                subtitle_color,
            )))
            .child(div().flex().items_center().gap(px(8.)).flex_none().child(control))
    }

    fn auto_check_switch(&self, p: &Palette) -> Stateful<Div> {
        let st = self.st.clone();
        ui::switch(
            "auto-check-updates",
            p,
            self.st.cfg.get().general.auto_check_updates,
            Rc::new(move |on, _, _| services::save_config(&st, move |c| c.general.auto_check_updates = on)),
        )
    }

    fn channel_row(&self, c: &Ctx, cx: &mut Context<Self>) -> Div {
        let selected = self.st.cfg.get().general.effective_update_channel(&current_version());
        let labels = UpdateChannel::ALL.map(|channel| c.t(channel_label(channel)));
        let control = ui::seg(
            "update-channel",
            &c.p,
            &labels,
            UpdateChannel::ALL.iter().position(|&channel| channel == selected).unwrap_or(0),
            ui::cbk_idx(cx, |this: &mut Self, i, _, cx| {
                let channel = UpdateChannel::ALL[i];
                if services::try_save_config(&this.st, |c| c.general.update_channel = Some(channel)).is_ok() {
                    this.st.updater.on_channel_changed();
                }
                cx.notify();
            }),
        );
        let description = channel_description(
            c.lang,
            &c.t(channel_description_key(selected)),
            &c.t(Tr::UpdaterChannelNoDowngradeHint),
        );
        ui::row_described_wrapping(&c.p, c.t(Tr::UpdaterChannel), description, control, true)
    }
}

fn channel_label(channel: UpdateChannel) -> Tr {
    match channel {
        UpdateChannel::Stable => Tr::UpdaterChannelStable,
        UpdateChannel::Beta => Tr::UpdaterChannelBeta,
        UpdateChannel::Alpha => Tr::UpdaterChannelAlpha,
    }
}

fn channel_description_key(channel: UpdateChannel) -> Tr {
    match channel {
        UpdateChannel::Stable => Tr::UpdaterChannelStableDesc,
        UpdateChannel::Beta => Tr::UpdaterChannelBetaDesc,
        UpdateChannel::Alpha => Tr::UpdaterChannelAlphaDesc,
    }
}

/// Two sentences in one paragraph: Japanese and Chinese run full-width sentences together, the others use a space.
fn channel_description(lang: Lang, description: &str, hint: &str) -> String {
    let separator = if matches!(lang, Lang::Ja | Lang::Zh | Lang::ZhHant) { "" } else { " " };
    format!("{description}{separator}{hint}")
}

/// The channel badge of `design:settings/updater`; Stable shows none.
fn channel_badge(channel: UpdateChannel) -> Option<(Tr, ui::StatusTone)> {
    match channel {
        UpdateChannel::Stable => None,
        UpdateChannel::Beta => Some((Tr::UpdaterChannelBeta, ui::StatusTone::Info)),
        UpdateChannel::Alpha => Some((Tr::UpdaterChannelAlpha, ui::StatusTone::WarningSolid)),
    }
}

fn check_error_key(error: &UpdateError) -> Tr {
    match error {
        UpdateError::RateLimited => Tr::UpdaterErrorRateLimit,
        UpdateError::Network(_) => Tr::UpdaterErrorNetwork,
        _ => Tr::UpdaterErrorGeneric,
    }
}
