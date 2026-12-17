// design:settings/about

use dito_core::config::UpdateChannel;
use dito_core::i18n::Tr;
use dito_core::updater::current_version;
use gpui_kit::prelude::*;
use gpui_kit::*;

use super::updates::channel_badge;
use crate::settings::Ctx;
use crate::ui;

const ICON: f32 = 64.;
/// The macOS app icon's corner at 64 pt.
const ICON_RADIUS: f32 = 14.3;

pub(super) fn hero(c: &Ctx) -> Div {
    let p = &c.p;
    let theme = if p.dark { "dark" } else { "light" };
    let icon = div()
        .size(px(ICON))
        .flex_none()
        .rounded(px(ICON_RADIUS))
        .shadow(vec![BoxShadow {
            color: hsla(0., 0., 0., if p.dark { 0.22 } else { 0.094 }),
            offset: point(px(0.), px(2.)),
            blur_radius: px(6.),
            spread_radius: px(0.),
            inset: false,
        }])
        .child(img(format!("about/app-icon-{theme}.png")).size(px(ICON)));

    let wordmark = div()
        .flex()
        .items_end()
        .child(ui::tracked("DITO", 28., FontWeight::BOLD, p.text, 0.14))
        // The trailing tracking is the space before the dot, as in the sidebar brand; the dot sits 3 pt above the line
        // box bottom.
        .child(div().size(px(10.)).flex_none().rounded_full().bg(p.success).mb(px(3.)));
    let brand = div()
        .flex()
        .flex_col()
        .gap(px(4.))
        .child(wordmark)
        .child(ui::text(c.t(Tr::OnboardingTagline), 13., FontWeight::NORMAL, p.muted).line_height(px(20.)));

    let channel = UpdateChannel::of_version(&current_version());
    let version = div()
        .flex()
        .items_center()
        .gap(px(8.))
        .flex_none()
        .child(
            ui::text(format!("v{}", env!("CARGO_PKG_VERSION")), 13., FontWeight::MEDIUM, p.muted).line_height(px(18.)),
        )
        .children(channel_badge(channel).map(|(label, tone)| ui::status_chip(p, c.t(label), tone)));

    div()
        .w_full()
        .p(px(24.))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(20.))
        .rounded(px(16.))
        .bg(p.sub)
        .border_1()
        .border_color(p.border)
        .child(div().flex().items_center().gap(px(20.)).min_w(px(0.)).child(icon).child(brand))
        .child(version)
}
