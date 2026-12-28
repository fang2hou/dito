//! What the pages of the two services share (`design:tools/local-api`, `design:tools/agents`).

use std::rc::Rc;

use dito_core::i18n::Tr;
use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::settings::Ctx;
use crate::theme::Palette;
use crate::ui::{self, CircleSize, text};

/// The page while the service is off: one title and one line on how to turn it on.
pub(super) fn off(c: &Ctx, title: Tr, hint: Tr) -> Div {
    let p = c.p;
    div()
        .w_full()
        .flex_1()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(6.))
        .child(text(c.t(title), 17., FontWeight::BOLD, p.text))
        .child(text(c.t(hint), 13., FontWeight::NORMAL, p.muted).line_height(px(20.)))
}

pub(super) fn mono(value: impl Into<SharedString>, color: Hsla) -> Div {
    div()
        .font_family("Menlo")
        .text_size(px(12.))
        .line_height(px(18.))
        .text_color(color)
        .whitespace_nowrap()
        .overflow_hidden()
        .text_ellipsis()
        .child(value.into())
}

pub(super) fn copy_to_clipboard(id: &'static str, p: &Palette, value: impl Into<String>) -> Stateful<Div> {
    let value = value.into();
    ui::ghost_copy_button(
        id,
        p,
        CircleSize::Compact,
        Rc::new(move |_, cx: &mut App| {
            cx.write_to_clipboard(ClipboardItem::new_string(value.clone()));
            true
        }),
    )
}
