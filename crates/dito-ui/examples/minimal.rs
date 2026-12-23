//! The least another app needs to use the kit.

use dito_ui::{Assets, BtnKind, Ic, MotionScope, Options, Palette, Root, UiFonts, button, cbk, text};
use gpui_kit::prelude::*;
use gpui_kit::*;

struct Hello {
    motion: MotionScope,
    clicks: usize,
}

impl Render for Hello {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::light();
        dito_ui::apply_theme(&p, p.accent, cx);
        dito_ui::render_with_scope(self.motion.handle(), || {
            let count = cbk(cx, |hello: &mut Self, _, cx| {
                hello.clicks += 1;
                cx.notify();
            });
            div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(16.))
                .bg(p.bg)
                .child(text(format!("Clicks: {}", self.clicks), 14., FontWeight::MEDIUM, p.text))
                .child(button("count", &p, "Count", BtnKind::Primary, Some(Ic::Plus), count))
        })
    }
}

fn main() {
    gpui_kit::application().with_assets(Assets).run(|cx| {
        dito_ui::init(cx, Options { fonts: UiFonts::default(), font_files: Vec::new(), reduce_motion: || false });
        cx.open_window(WindowOptions::default(), |window, cx| {
            let view = cx.new(|_| Hello { motion: MotionScope::new(), clicks: 0 });
            cx.new(|cx| Root::new(view, window, cx))
        })
        .expect("window");
    });
}
