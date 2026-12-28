use gpui_kit::prelude::*;
use gpui_kit::*;

use super::button::CONTROL_H;
use super::callbacks::{Cb, click_cb};
use super::primitives::{icon, white};
use super::typography::text;
use crate::{Ic, Palette};

pub fn card(p: &Palette) -> Div {
    card_segment(p, true, true)
}

/// One slice of a card cut into list items: only the first slice has the top edge and corners, only the last the
/// bottom ones, and the glass follows the same edges so stacked slices composite as one card.
pub fn card_segment(p: &Palette, first: bool, last: bool) -> Div {
    let top = if first { px(16.) } else { px(0.) };
    let bottom = if last { px(16.) } else { px(0.) };
    div()
        .w_full()
        .relative()
        .flex()
        .flex_col()
        .rounded_tl(top)
        .rounded_tr(top)
        .rounded_bl(bottom)
        .rounded_br(bottom)
        .bg(p.card)
        .border_x_1()
        .border_t(if first { px(1.) } else { px(0.) })
        .border_b(if last { px(1.) } else { px(0.) })
        .border_color(p.border)
        .child(super::glass::surface(first, last))
}

pub fn row(p: &Palette, title: impl Into<SharedString>, control: impl IntoElement, last: bool) -> Div {
    let mut r = div()
        .w_full()
        .px(px(24.))
        // Fixed height so every row in a card lines up regardless of its control.
        .h(px(CONTROL_H + 28.))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(24.))
        .child(div().flex_1().min_w(px(0.)).child(text(title, 14., FontWeight::MEDIUM, p.text)))
        .child(div().flex().items_center().gap(px(8.)).flex_none().child(control));
    if !last {
        r = r.border_b_1().border_color(p.border);
    }
    r
}

/// [`row`] with a muted explanation under the title, at the same fixed height.
pub fn row_described(
    p: &Palette,
    title: impl Into<SharedString>,
    description: impl Into<SharedString>,
    control: impl IntoElement,
    last: bool,
) -> Div {
    described(p, title, [description.into()], control, last).h(px(CONTROL_H + 28.))
}

/// [`row_described`] for several muted lines under the title: the row grows with them, keeping the fixed row's
/// padding for one line.
pub fn row_described_lines(
    p: &Palette,
    title: impl Into<SharedString>,
    lines: impl IntoIterator<Item = SharedString>,
    control: impl IntoElement,
    last: bool,
) -> Div {
    described(p, title, lines, control, last).py(px(14.))
}

fn described(
    p: &Palette,
    title: impl Into<SharedString>,
    lines: impl IntoIterator<Item = SharedString>,
    control: impl IntoElement,
    last: bool,
) -> Div {
    let mut r = div()
        .w_full()
        .px(px(24.))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(24.))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(text(title, 14., FontWeight::MEDIUM, p.text))
                .children(lines.into_iter().map(|line| text(line, 12., FontWeight::NORMAL, p.muted))),
        )
        .child(div().flex().items_center().gap(px(8.)).flex_none().child(control));
    if !last {
        r = r.border_b_1().border_color(p.border);
    }
    r
}

pub fn group(p: &Palette, title: impl Into<SharedString>, rows: Vec<Div>) -> Div {
    let c = card(p).children(rows);
    div().w_full().flex().flex_col().gap(px(10.)).child(text(title, 13., FontWeight::BOLD, p.muted)).child(c)
}

/// The Local Source and Cloud Source labels of `design:components`: where a model runs, placed right after its name.
pub fn source_label(p: &Palette, local: bool, label: impl Into<SharedString>) -> Div {
    div()
        .h(px(24.))
        .px(px(9.))
        .flex_none()
        .flex()
        .items_center()
        .gap(px(6.))
        .rounded_full()
        .bg(p.card)
        .border_1()
        .border_color(p.border_strong)
        .child(icon(if local { Ic::Cpu } else { Ic::Globe }, 14., p.muted))
        .child(text(label, 12., FontWeight::MEDIUM, p.muted).line_height(px(18.)))
}

pub fn tinted_tag(label: impl Into<SharedString>, bg: Hsla, fg: Hsla) -> Div {
    div()
        .px(px(8.))
        .py(px(2.))
        .rounded(px(6.))
        .bg(bg)
        .flex_none()
        .child(text(label, 12., FontWeight::MEDIUM, fg).line_height(relative(1.4)))
}

pub fn solid_tag(label: impl Into<SharedString>, bg: Hsla, fg: Hsla, dot: bool) -> Div {
    let mut d = div().px(px(10.)).py(px(3.)).rounded_full().bg(bg).flex().items_center().gap(px(6.)).flex_none();
    if dot {
        d = d.child(div().size(px(6.)).rounded_full().bg(fg));
    }
    d.child(text(label, 12., FontWeight::MEDIUM, fg).line_height(relative(1.4)))
}

pub fn status_tag(p: &Palette, ok: bool, label: impl Into<SharedString>) -> Div {
    let (bg, fg) = if ok { (p.success, white()) } else { (p.danger, white()) };
    solid_tag(label, bg, fg, true)
}

/// Colors from `design:components/controls` and `design:settings/status`.
#[derive(Clone, Copy)]
pub enum StatusTone {
    Success,
    Warning,
    Danger,
    Neutral,
    /// The Alpha channel badge of `design:settings/updater`.
    WarningSolid,
    /// The Beta channel badge of `design:settings/updater`.
    Info,
}

pub fn status_chip(p: &Palette, label: impl Into<SharedString>, tone: StatusTone) -> Div {
    let (bg, fg) = match tone {
        StatusTone::Success => (p.success, white()),
        StatusTone::Warning => (p.warning_text, p.warning_soft),
        StatusTone::Danger => (p.danger, white()),
        StatusTone::Neutral => (p.muted, p.card),
        StatusTone::WarningSolid => (p.warning_text, p.on_primary),
        StatusTone::Info => (p.blue_text, p.on_primary),
    };
    div()
        .h(px(24.))
        .px(px(10.))
        .rounded_full()
        .bg(bg)
        .flex()
        .items_center()
        .flex_none()
        .child(text(label, 12., FontWeight::MEDIUM, fg).line_height(px(18.)))
}

pub fn page_title(p: &Palette, s: impl Into<SharedString>) -> Div {
    text(s, 28., FontWeight::BOLD, p.text)
}

/// Empty background that drags the window when pressed, for custom-titlebar zones outside AppKit's native titlebar
/// strip. Only attach it to regions without children: a bubble-phase mouse listener on a container would also fire
/// for clicks on everything inside it.
pub fn drag_area(id: impl Into<ElementId>) -> Stateful<Div> {
    div().id(id).on_mouse_down(MouseButton::Left, |_, window, _| window.start_window_move())
}

/// An underlined accent link that opens something outside the window, as in `design:settings/about`.
pub fn text_link(id: impl Into<ElementId>, p: &Palette, label: impl Into<SharedString>, on_click: Cb) -> Stateful<Div> {
    link(id, p, label.into(), [13., 20.], on_click)
}

/// The same beside a line of small text, where it acts on the page itself.
pub fn small_text_link(
    id: impl Into<ElementId>,
    p: &Palette,
    label: impl Into<SharedString>,
    on_click: Cb,
) -> Stateful<Div> {
    link(id, p, label.into(), [12., 18.], on_click)
}

fn link(
    id: impl Into<ElementId>,
    p: &Palette,
    label: SharedString,
    [size, line_height]: [f32; 2],
    on_click: Cb,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .cursor_pointer()
        .role(Role::Link)
        .aria_label(label.clone())
        .on_click(click_cb(on_click))
        .child(text(label, size, FontWeight::MEDIUM, p.accent_text).line_height(px(line_height)).underline())
}
