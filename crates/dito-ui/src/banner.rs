use gpui_kit::prelude::*;
use gpui_kit::*;

use super::button::{BtnKind, button};
use super::callbacks::Cb;
use super::primitives::{hex_alpha, icon};
use super::typography::text;
use crate::Ic;
use crate::Palette;

/// Semantic tone for notice banners and strips (`design:foundations/color`, 10.02 Semantic Color).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BannerTone {
    Danger,
    Warning,
}

impl BannerTone {
    fn strip_colors(self, p: &Palette) -> (Hsla, Option<Hsla>, Hsla) {
        match self {
            Self::Danger => (p.button_danger_bg, Some(p.button_danger_border), p.button_danger_text),
            Self::Warning => (p.warning_soft, None, p.warning_text),
        }
    }
}

pub struct BannerAction {
    pub id: ElementId,
    pub label: SharedString,
    pub on_click: Cb,
}

/// Compact inline notice strip without an icon or action button, used by `design:settings/updater`.
pub fn notice_strip(p: &Palette, tone: BannerTone, message: impl Into<SharedString>) -> Div {
    let (bg, border, fg) = tone.strip_colors(p);
    let mut strip = div()
        .w_full()
        .px(px(14.))
        .py(px(12.))
        .rounded(px(12.))
        .bg(bg)
        .child(text(message, 13., FontWeight::NORMAL, fg).line_height(relative(1.55)));
    if let Some(border) = border {
        strip = strip.border_1().border_color(border);
    }
    strip
}

/// Numbers from `design:settings/wordbook/failure-banner`.
pub fn banner(p: &Palette, message: impl Into<SharedString>, action: Option<BannerAction>) -> Div {
    let (bg, border, icon_color, fg) = if p.dark {
        (hex_alpha(p.danger, 0.12), hex_alpha(p.danger, 0.5), p.danger, p.text)
    } else {
        (p.danger_soft, p.danger, p.danger_text, p.danger_text)
    };
    banner_layout(p, bg, Some(border), icon_color, fg, message, action)
}

/// Full-width alert banner tinted with a semantic [`BannerTone`].
pub fn banner_with_tone(
    p: &Palette,
    tone: BannerTone,
    message: impl Into<SharedString>,
    action: Option<BannerAction>,
) -> Div {
    let (bg, border, fg) = tone.strip_colors(p);
    banner_layout(p, bg, border, fg, fg, message, action)
}

fn banner_layout(
    p: &Palette,
    bg: Hsla,
    border: Option<Hsla>,
    icon_color: Hsla,
    fg: Hsla,
    message: impl Into<SharedString>,
    action: Option<BannerAction>,
) -> Div {
    let mut strip = div()
        .w_full()
        .pl(px(20.))
        .pr(px(12.))
        .py(px(10.))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(14.))
        .rounded(px(16.))
        .bg(bg)
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .items_center()
                .gap(px(12.))
                .child(icon(Ic::Alert, 18., icon_color))
                .child(text(message, 13., FontWeight::MEDIUM, fg).flex_1().min_w(px(0.))),
        );
    if let Some(border) = border {
        strip = strip.border_1().border_color(border);
    }
    if let Some(BannerAction { id, label, on_click }) = action {
        strip = strip.child(button(id, p, &label, BtnKind::Secondary, None, on_click));
    }
    strip
}

pub fn dismissible_banner(
    p: &Palette,
    id: impl Into<ElementId>,
    message: impl Into<SharedString>,
    close_label: impl Into<SharedString>,
    on_close: Cb,
) -> Div {
    banner(p, message, Some(BannerAction { id: id.into(), label: close_label.into(), on_click: on_close }))
}
