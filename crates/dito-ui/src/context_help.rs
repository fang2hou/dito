use gpui_kit::prelude::*;
use gpui_kit::*;

use super::hover::{hover_tracker, is_hovered};
use super::tween::tweened;
use super::typography::text;
use crate::Palette;

/// The Context Help glyph (`design:components`): a 24 pt hit box with a 16 pt disc centered in it, which brightens
/// while it is hovered or `active`. The caller adds the explanation it opens.
pub fn context_help(id: impl Into<ElementId>, p: &Palette, active: bool) -> Stateful<Div> {
    let key: ElementId = id.into();
    let on = active || is_hovered(&key);
    let (disc, glyph) = (p.text, p.card);
    div()
        .id(key.clone())
        .relative()
        .size(px(24.))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .on_hover(hover_tracker(key.clone()))
        .child(tweened((key, "opacity").into(), if on { 1. } else { 0.6 }, 160, move |a| {
            div()
                .size(px(16.))
                .rounded_full()
                .bg(disc)
                .opacity(a)
                .flex()
                .items_center()
                .justify_center()
                .child(text("i", 13., FontWeight::BOLD, glyph).font_family("Outfit").line_height(px(16.)))
        }))
}
