// design:settings/general/updates

use std::rc::Rc;

use dito_core::i18n::{Tr, fmt};
use dito_core::updater::{UpdateError, is_prerelease_version};
use gpui_kit::prelude::*;
use gpui_kit::*;

use super::page::GeneralPage;
use crate::services::{self, UpdateSnapshot};
use crate::settings::Ctx;
use crate::theme::Palette;
use crate::ui;

impl GeneralPage {
    pub(super) fn updates_group(&self, c: &Ctx, _cx: &mut Context<Self>) -> impl IntoElement {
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
                ui::row_described(
                    &p,
                    c.t(Tr::UpdaterIncludePrereleases),
                    c.t(Tr::UpdaterIncludePrereleasesHint),
                    self.include_prereleases_switch(&p),
                    true,
                ),
            ],
        )
    }

    fn version_status_row(&self, c: &Ctx) -> Div {
        let p = c.p;
        let current = env!("CARGO_PKG_VERSION");
        let current_is_prerelease = is_prerelease_version(current);
        let snapshot = self.st.updater.snapshot();
        let st = self.st.clone();

        let (title, show_prerelease_chip, subtitle, subtitle_color, control) = match snapshot {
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
                    release.prerelease,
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
                    current_is_prerelease,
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
                    current_is_prerelease,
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
                    current_is_prerelease,
                    c.t(check_error_key(&error)),
                    p.button_danger_text,
                    control,
                )
            }
        };

        let mut title_line =
            div().flex().items_center().gap(px(8.)).child(ui::text(title, 14., FontWeight::MEDIUM, p.text));
        if show_prerelease_chip {
            title_line = title_line.child(ui::status_chip(&p, c.t(Tr::UpdaterPrerelease), ui::StatusTone::Neutral));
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

    fn include_prereleases_switch(&self, p: &Palette) -> Stateful<Div> {
        let st = self.st.clone();
        let on = self.st.cfg.get().general.effective_include_prereleases(env!("CARGO_PKG_VERSION"));
        ui::switch(
            "include-prereleases",
            p,
            on,
            Rc::new(move |on, _, _| {
                if services::try_save_config(&st, move |c| c.general.include_prereleases = Some(on)).is_ok() {
                    st.updater.on_prerelease_preference_changed();
                }
            }),
        )
    }
}

fn check_error_key(error: &UpdateError) -> Tr {
    match error {
        UpdateError::RateLimited => Tr::UpdaterErrorRateLimit,
        UpdateError::Network(_) => Tr::UpdaterErrorNetwork,
        _ => Tr::UpdaterErrorGeneric,
    }
}
