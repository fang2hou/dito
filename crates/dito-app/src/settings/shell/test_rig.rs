//! The settings window in a [`TestApp`].

use std::sync::Arc;
use std::time::Duration;

use gpui_kit::{
    AnyWindowHandle, App, Context, ElementId, Entity, KeyDownEvent, KeyUpEvent, Keystroke, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, PlatformInput, Point, Window, point, px,
};

use super::Settings;
use crate::dev::test_app::TestApp;
use crate::settings::history::HistoryPage;
use crate::settings::prompts::PromptsPage;
use crate::settings::status::StatusPage;
use crate::settings::wordbook::WordbookPage;
use crate::settings::{self, Page};
use crate::state::AppState;
use crate::ui;

pub(in crate::settings) struct SettingsRig {
    window: AnyWindowHandle,
    view: Entity<Settings>,
    app: TestApp,
}

impl SettingsRig {
    pub(in crate::settings) fn open(page: Page) -> Self {
        let app = TestApp::new();
        let (window, view) = app.cx.update(|cx| {
            settings::open(app.st.clone(), page, cx);
            settings::handle(cx).expect("the settings window opened")
        });
        Self { window: window.into(), view, app }
    }

    pub(in crate::settings) fn update<R>(
        &mut self,
        f: impl FnOnce(&mut Settings, &mut Window, &mut Context<Settings>) -> R,
    ) -> R {
        let view = self.view.clone();
        let result = self
            .window
            .update(&mut self.app.cx, |_, window, cx| view.update(cx, |view, cx| f(view, window, cx)))
            .unwrap();
        self.app.cx.run_until_parked();
        result
    }

    pub(in crate::settings) fn state(&self) -> Arc<AppState> {
        self.app.st.clone()
    }

    pub(in crate::settings) fn history<R>(
        &mut self,
        f: impl FnOnce(&mut HistoryPage, &mut Context<HistoryPage>) -> R,
    ) -> R {
        self.update(|settings, _, cx| settings.history.update(cx, |page, cx| f(page, cx)))
    }

    pub(in crate::settings) fn wordbook<R>(
        &mut self,
        f: impl FnOnce(&mut WordbookPage, &mut Window, &mut Context<WordbookPage>) -> R,
    ) -> R {
        self.update(|settings, window, cx| settings.wordbook.update(cx, |page, cx| f(page, window, cx)))
    }

    pub(in crate::settings) fn prompts<R>(
        &mut self,
        f: impl FnOnce(&mut PromptsPage, &mut Window, &mut Context<PromptsPage>) -> R,
    ) -> R {
        self.update(|settings, window, cx| settings.prompts.update(cx, |page, cx| f(page, window, cx)))
    }

    pub(in crate::settings) fn status<R>(
        &mut self,
        f: impl FnOnce(&mut StatusPage, &mut Context<StatusPage>) -> R,
    ) -> R {
        self.update(|settings, _, cx| settings.status.update(cx, |page, cx| f(page, cx)))
    }

    pub(in crate::settings) fn show(&mut self, page: Page) {
        self.update(|settings, _, cx| settings.set_page(page, cx));
    }

    /// Runs the timers that end within `time`.
    pub(in crate::settings) fn pass(&mut self, time: Duration) {
        self.app.cx.executor().advance_clock(time);
        self.app.cx.run_until_parked();
    }

    /// One pointer event as macOS sends it. The window draws what it changed before the next one.
    fn send(&mut self, event: PlatformInput) {
        self.window.update(&mut self.app.cx, |_, window, cx| window.dispatch_event(event, cx)).unwrap();
        self.app.cx.run_until_parked();
    }

    pub(in crate::settings) fn point_at(&mut self, position: Point<Pixels>) {
        self.send(PlatformInput::MouseMove(MouseMoveEvent { position, ..Default::default() }));
    }

    pub(in crate::settings) fn mouse_down(&mut self, position: Point<Pixels>) {
        let button = MouseButton::Left;
        self.send(PlatformInput::MouseDown(MouseDownEvent { position, button, click_count: 1, ..Default::default() }));
    }

    pub(in crate::settings) fn mouse_up(&mut self, position: Point<Pixels>) {
        let button = MouseButton::Left;
        self.send(PlatformInput::MouseUp(MouseUpEvent { position, button, click_count: 1, ..Default::default() }));
    }

    pub(in crate::settings) fn click(&mut self, position: Point<Pixels>) {
        self.point_at(position);
        self.mouse_down(position);
        self.mouse_up(position);
    }

    /// Presses and releases `key` in the active window, as it is drawn now.
    pub(in crate::settings) fn press(&mut self, key: &'static str) {
        let keystroke = Keystroke::parse(key).unwrap();
        let down = KeyDownEvent { keystroke: keystroke.clone(), is_held: false, prefer_character_input: false };
        self.window
            .update(&mut self.app.cx, |_, window, cx| {
                window.activate_window();
                window.refresh();
                window.draw(cx).clear(cx);
                window.dispatch_event(PlatformInput::KeyDown(down), cx);
                window.dispatch_event(PlatformInput::KeyUp(KeyUpEvent { keystroke }), cx);
                window.draw(cx).clear(cx);
            })
            .unwrap();
        self.app.cx.run_until_parked();
    }

    /// Moves the pointer over the lower right quarter of the window, where a dialog has its answers, until `id` lights
    /// up.
    pub(in crate::settings) fn lights_up(&mut self, id: ElementId) -> bool {
        let view = self.view.clone();
        let draw_at = |window: &mut Window, cx: &mut App, x: f32, y: f32| {
            let event = MouseMoveEvent { position: point(px(x), px(y)), ..Default::default() };
            window.dispatch_event(PlatformInput::MouseMove(event), cx);
            window.refresh();
            window.draw(cx).clear(cx);
        };
        self.window
            .update(&mut self.app.cx, |_, window, cx| {
                let size = window.viewport_size();
                let (center_x, center_y) = (f32::from(size.width) / 2., f32::from(size.height) / 2.);
                let columns = (1..7).map(|column| center_x + column as f32 * 64.);
                let rows = (0..).map(|row| center_y + row as f32 * 32.).take_while(|y| *y < f32::from(size.height));
                rows.flat_map(|y| columns.clone().map(move |x| (x, y))).any(|(x, y)| {
                    draw_at(window, cx, x, y);
                    ui::is_hovered_in(&view.read(cx).chrome.motion(), &id)
                })
            })
            .unwrap()
    }
}
