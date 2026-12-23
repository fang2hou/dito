use gpui_kit::component::Theme;
use gpui_kit::{App, Hsla, px};

use crate::{Palette, hex_alpha, ui_fonts};

/// Makes gpui-component's text fields match the palette; `accent` colors the caret and the selection. The theme is
/// shared by all windows, so each window with a text field applies its own when it renders.
pub fn apply_theme(p: &Palette, accent: Hsla, cx: &mut App) {
    let t = Theme::global_mut(cx);
    t.colors.background = p.bg;
    t.colors.foreground = p.text;
    t.colors.muted_foreground = p.muted;
    t.colors.caret = accent;
    t.colors.selection = hex_alpha(accent, 0.3);
    t.colors.input = p.border_strong;
    t.colors.border = p.border;
    t.colors.ring = p.accent;
    t.colors.primary = p.primary;
    t.font_family = ui_fonts().primary.into();
    t.font_size = px(13.);
}
