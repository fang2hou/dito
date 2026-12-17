// design:settings/about

use std::rc::Rc;

use dito_core::config::UpdateChannel;
use dito_core::i18n::{Tr, fmt};
use dito_core::updater::{UpdateError, current_version};
use gpui_kit::prelude::*;
use gpui_kit::*;

use super::page::AboutPage;
use crate::services::{self, UpdateSnapshot};
use crate::settings::Ctx;
use crate::theme::Palette;
use crate::ui;

impl AboutPage {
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
        let just_updated =
            matches!(snapshot, UpdateSnapshot::Idle | UpdateSnapshot::UpToDate) && st.updater.just_updated();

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
                    if just_updated {
                        SharedString::from(fmt::updater_updated_to(c.lang, current))
                    } else {
                        c.t(Tr::UpdaterUpToDate)
                    },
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
        if just_updated {
            title_line = title_line.child(ui::status_chip(&p, c.t(Tr::UpdaterUpdatedBadge), ui::StatusTone::Success));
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
                let _ = this.st.updater.select_channel(UpdateChannel::ALL[i]);
                cx.notify();
            }),
        );
        let hint = c.t(channel_hint_key(selected));
        let installed = UpdateChannel::of_version(&current_version());
        if shows_no_downgrade(installed, selected) {
            ui::row_described_lines(
                &c.p,
                c.t(Tr::UpdaterChannel),
                [hint, c.t(Tr::UpdaterChannelNoDowngrade)],
                control,
                true,
            )
        } else {
            ui::row_described(&c.p, c.t(Tr::UpdaterChannel), hint, control, true)
        }
    }
}

fn channel_label(channel: UpdateChannel) -> Tr {
    match channel {
        UpdateChannel::Stable => Tr::UpdaterChannelStable,
        UpdateChannel::Beta => Tr::UpdaterChannelBeta,
        UpdateChannel::Alpha => Tr::UpdaterChannelAlpha,
    }
}

fn channel_hint_key(channel: UpdateChannel) -> Tr {
    match channel {
        UpdateChannel::Stable => Tr::UpdaterChannelHintStable,
        UpdateChannel::Beta => Tr::UpdaterChannelHintBeta,
        UpdateChannel::Alpha => Tr::UpdaterChannelHintAlpha,
    }
}

/// Selecting a channel more stable than the installed build never downgrades; the row says so until the installed
/// build is on the selected channel or a less stable one.
fn shows_no_downgrade(installed: UpdateChannel, selected: UpdateChannel) -> bool {
    selected < installed
}

/// The channel badge of `design:settings/updater`; Stable shows none.
pub(super) fn channel_badge(channel: UpdateChannel) -> Option<(Tr, ui::StatusTone)> {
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

#[cfg(test)]
mod tests {
    use dito_core::config::UpdateChannel::{Alpha, Beta, Stable};

    use super::shows_no_downgrade;

    #[test]
    fn no_downgrade_line_shows_only_for_a_more_stable_selection() {
        assert!(shows_no_downgrade(Alpha, Stable));
        assert!(shows_no_downgrade(Alpha, Beta));
        assert!(!shows_no_downgrade(Alpha, Alpha));
        assert!(shows_no_downgrade(Beta, Stable));
        assert!(!shows_no_downgrade(Beta, Beta));
        assert!(!shows_no_downgrade(Beta, Alpha));
        assert!(!shows_no_downgrade(Stable, Stable));
        assert!(!shows_no_downgrade(Stable, Beta));
        assert!(!shows_no_downgrade(Stable, Alpha));
    }
}
