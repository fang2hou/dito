//! The app with its mock services on GPUI's test platform: nothing is shown on screen, and no other app or Keychain
//! entry is touched.

use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::{
    AnyWindowHandle, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, PlatformInput, Point,
    TestAppContext,
};

use crate::opts::Opts;
use crate::state::{AppGlobal, AppState};
use crate::ui;

pub struct TestApp {
    pub cx: TestAppContext,
    pub st: Arc<AppState>,
    // Dropped last: the services run on the one and write to the other.
    rt: tokio::runtime::Runtime,
    _dir: tempfile::TempDir,
}

impl TestApp {
    pub fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        let opts = Opts {
            mock: true,
            log_sink: true,
            data_dir: Some(dir.path().to_owned()),
            screenshots: Some(dir.path().to_owned()),
            ..Opts::default()
        };
        let st = AppState::build(opts, rt.handle()).unwrap();
        let cx = TestAppContext::single();
        cx.update(|cx| {
            ui::init(cx, ui::startup_options());
            cx.set_global(AppGlobal(st.clone()));
        });
        Self { cx, st, rt, _dir: dir }
    }

    pub fn rt(&self) -> &tokio::runtime::Runtime {
        &self.rt
    }

    /// One pointer event as macOS sends it. The window draws what it changed before the next one.
    pub fn send(&mut self, window: AnyWindowHandle, event: PlatformInput) {
        window.update(&mut self.cx, |_, window, cx| window.dispatch_event(event, cx)).unwrap();
        self.cx.run_until_parked();
    }

    pub fn point_at(&mut self, window: AnyWindowHandle, position: Point<Pixels>) {
        self.send(window, PlatformInput::MouseMove(MouseMoveEvent { position, ..Default::default() }));
    }

    pub fn mouse_down(&mut self, window: AnyWindowHandle, position: Point<Pixels>) {
        let button = MouseButton::Left;
        let event = MouseDownEvent { position, button, click_count: 1, ..Default::default() };
        self.send(window, PlatformInput::MouseDown(event));
    }

    pub fn mouse_up(&mut self, window: AnyWindowHandle, position: Point<Pixels>) {
        let button = MouseButton::Left;
        let event = MouseUpEvent { position, button, click_count: 1, ..Default::default() };
        self.send(window, PlatformInput::MouseUp(event));
    }

    pub fn click(&mut self, window: AnyWindowHandle, position: Point<Pixels>) {
        self.point_at(window, position);
        self.mouse_down(window, position);
        self.mouse_up(window, position);
    }
}

/// The services answer from threads of their own.
pub fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting until {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}
