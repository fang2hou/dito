use std::rc::Rc;

use dito_core::config::{Appearance, HudPosition, PreferredLanguage};
use dito_core::controller::HudState;
use dito_core::i18n::{Lang, Tr};
use dito_platform::system;
use gpui_kit::*;

use super::bindings::{APPEARANCE, DISPLAY_LANGUAGE, HUD_POSITION, SHOW_DOCK_ICON};
use super::page::GeneralPage;
use crate::hotkeys::ShortcutTarget;
use crate::hud::{self, StylePreview};
use crate::services;
use crate::settings::Ctx;
use crate::theme::Palette;
use crate::ui;

pub(super) const LOOKS: [Appearance; 3] = [Appearance::System, Appearance::Light, Appearance::Dark];

impl GeneralPage {
    pub(super) fn system_group(&self, c: &Ctx, cx: &mut Context<Self>) -> impl IntoElement {
        let p = c.p;
        ui::group(
            &p,
            c.t(Tr::GeneralSystem),
            vec![
                ui::row_described(
                    &p,
                    c.t(Tr::GeneralLaunchAtLogin),
                    c.t(Tr::GeneralLaunchAtLoginHint),
                    self.launch_at_login_switch(&p),
                    false,
                ),
                ui::row_described(
                    &p,
                    c.t(Tr::GeneralShowDockIcon),
                    c.t(Tr::GeneralShowDockIconHint),
                    self.show_dock_icon_switch(&p),
                    false,
                ),
                ui::row_described(
                    &p,
                    c.t(Tr::GeneralDisplayLanguage),
                    c.t(Tr::GeneralDisplayLanguageHint),
                    self.display_language_select(c, cx),
                    false,
                ),
                ui::row_described(
                    &p,
                    c.t(Tr::GeneralAppearance),
                    c.t(Tr::GeneralAppearanceHint),
                    self.appearance_seg(c),
                    false,
                ),
                ui::row_described(
                    &p,
                    c.t(Tr::GeneralToolsShortcut),
                    c.t(Tr::GeneralToolsShortcutHint),
                    self.shortcut_field(c, cx, ShortcutTarget::Tools),
                    true,
                ),
            ],
        )
    }

    /// `design:settings/general`.
    pub(super) fn hud_group(&self, c: &Ctx, cx: &mut Context<Self>) -> impl IntoElement {
        let p = c.p;
        ui::group(
            &p,
            c.t(Tr::GeneralHud),
            vec![
                ui::row_described(
                    &p,
                    c.t(Tr::GeneralHudAppearance),
                    c.t(Tr::GeneralHudAppearanceHint),
                    self.hud_appearance_control(c, cx),
                    false,
                ),
                ui::row_described(
                    &p,
                    c.t(Tr::GeneralHudPosition),
                    c.t(Tr::GeneralHudPositionHint),
                    self.hud_position_seg(c),
                    false,
                ),
                self.hud_height_row(c),
                ui::row_described(
                    &p,
                    c.t(Tr::GeneralHudLanguageShortcuts),
                    c.t(Tr::GeneralHudLanguageShortcutsHint),
                    self.hud_language_select(c, cx),
                    true,
                ),
            ],
        )
    }

    fn hud_language_select(&self, c: &Ctx, cx: &mut Context<Self>) -> Div {
        let st = self.st.clone();
        let cfg = st.cfg.get();
        let selected = PreferredLanguage::ALL.map(|language| cfg.general.hud_languages.contains(&language));
        let label = match selected.iter().filter(|&&on| on).count() {
            0 => c.t(Tr::GeneralHudLanguageHidden),
            count if count == selected.len() => c.t(Tr::GeneralHudLanguageAll),
            _ => {
                cfg.general.hud_languages().map(|language| language.name(c.lang)).collect::<Vec<_>>().join(", ").into()
            }
        };
        ui::select_multi(
            "hud-languages",
            &c.p,
            &PreferredLanguage::ALL.map(|language| language.name(c.lang).into()),
            &selected,
            label,
            self.open == Some("hud-languages"),
            240.,
            self.toggle(cx, "hud-languages"),
            Rc::new(move |i, _, _| {
                services::save_config(&st, |c| c.general.toggle_hud_language(PreferredLanguage::ALL[i]));
            }),
        )
    }

    pub(in crate::settings) fn set_hud_appearance(&mut self, appearance: Appearance, cx: &mut Context<Self>) {
        if self.st.cfg.get().general.hud_appearance == appearance {
            return;
        }
        services::save_config(&self.st, |cfg| cfg.general.hud_appearance = appearance);
        if self.st.cfg.get().general.hud_appearance != appearance {
            return;
        }
        self.hud_preview = if *self.st.dictation.hud().borrow() == HudState::Hidden {
            let language = self.st.cfg.get().general.lang();
            Some(cx.new(|cx| StylePreview::new(appearance, language, cx)))
        } else {
            None
        };
        cx.notify();
    }

    pub(in crate::settings) fn cancel_hud_preview(&mut self, cx: &mut Context<Self>) {
        if self.hud_preview.take().is_some() {
            cx.notify();
        }
    }

    fn launch_at_login_switch(&self, p: &Palette) -> Stateful<Div> {
        let st = self.st.clone();
        ui::switch(
            "login",
            p,
            self.st.cfg.get().general.launch_at_login,
            Rc::new(move |on, _, _| {
                services::save_config(&st, move |c| c.general.launch_at_login = on);
                if !st.opts.mock
                    && let Err(e) = system::set_launch_at_login(on)
                {
                    tracing::warn!("login item: {e}");
                }
            }),
        )
    }

    fn show_dock_icon_switch(&self, p: &Palette) -> Stateful<Div> {
        self.bound_switch(p, "dock-icon", &SHOW_DOCK_ICON)
    }

    fn appearance_seg(&self, c: &Ctx) -> Stateful<Div> {
        ui::appearance_seg(
            "appearance",
            &c.p,
            &[c.t(Tr::GeneralSystem), c.t(Tr::GeneralLight), c.t(Tr::GeneralDark)],
            APPEARANCE.index(&self.st.cfg.get()),
            APPEARANCE.on_pick(&self.st),
        )
    }

    fn hud_position_seg(&self, c: &Ctx) -> Stateful<Div> {
        self.bound_seg(c, "hud-position", &[c.t(Tr::GeneralHudCentered), c.t(Tr::GeneralHudPointer)], &HUD_POSITION)
    }

    fn display_language_select(&self, c: &Ctx, cx: &mut Context<Self>) -> Div {
        let mut options = Vec::with_capacity(1 + Lang::ALL.len());
        options.push(c.t(Tr::GeneralFollowSystem));
        options.extend(Lang::ALL.into_iter().map(|l| SharedString::from(l.native_name())));
        self.bound_select(c, cx, "ui-lang", &options, &DISPLAY_LANGUAGE)
    }

    fn hud_appearance_control(&self, c: &Ctx, cx: &mut Context<Self>) -> Div {
        let p = c.p;
        let weak = cx.entity().downgrade();
        let hud_switch = ui::appearance_seg(
            "hud-appearance",
            &p,
            &[c.t(Tr::GeneralSystem), c.t(Tr::GeneralLight), c.t(Tr::GeneralDark)],
            LOOKS.iter().position(|a| *a == self.st.cfg.get().general.hud_appearance).unwrap_or(0),
            Rc::new(move |i, _, app| {
                let _ = weak.update(app, |page, cx| page.set_hud_appearance(LOOKS[i], cx));
            }),
        );
        div()
            .flex()
            .items_center()
            .gap(px(24.))
            .child(
                div()
                    .w(px(hud::CAPSULE_W * hud::HUD_SCALE))
                    .h(px(hud::CAPSULE_H * hud::HUD_SCALE))
                    .flex_none()
                    .children(self.hud_preview.clone()),
            )
            .child(hud_switch)
    }

    fn hud_height_row(&self, c: &Ctx) -> Div {
        let p = c.p;
        let hud_height = self.hud_height.clone();
        let height_title = c.t(Tr::GeneralHudHeight);
        let height_hint = c.t(Tr::GeneralHudHeightHint);
        let shown = self.st.cfg.get().general.hud_position == HudPosition::Centered;
        folding_row(p, "hud-height-row", shown, 64., move || {
            ui::row_described(&p, height_title.clone(), height_hint.clone(), hud_height.clone(), false)
        })
    }
}

/// A row that folds away while `shown` is false. It moves over `height`, the height of the row on one line per text;
/// at rest the row keeps its own height, so one whose texts wrap in a narrow window is not cut.
pub(super) fn folding_row(
    p: Palette,
    id: &'static str,
    shown: bool,
    height: f32,
    build: impl Fn() -> Div + 'static,
) -> Div {
    let duration = if system::reduce_motion() { 1 } else { 180 };
    div().w_full().child(ui::tweened(ElementId::from(id), f32::from(shown), duration, move |v| {
        let row = div().relative().w_full().overflow_hidden();
        let row = if v < 1. { row.h(px(height * v)) } else { row };
        if v > 0.001 {
            // Fade the finished control against its surface, not each overlapping primitive.
            row.child(build()).child(div().absolute().inset_0().bg(p.card.opacity(1. - v)))
        } else {
            row
        }
    }))
}
