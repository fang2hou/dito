use std::time::Duration;

use dito_core::agents::{Change, NotChanged, Request, Setting, SettingChange};
use dito_core::config::{Config, InsertMethod};
use dito_core::controller::{Command, HudState};
use gpui_kit::{
    AnyWindowHandle, Bounds, Entity, KeyDownEvent, KeyUpEvent, Keystroke, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Pixels, PlatformInput, Point, ScrollDelta, ScrollEvent, point,
};
use serde_json::json;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::{CARD_PAD, CLICKS_IGNORED, HudView};
use crate::dev::test_app::{TestApp, wait_until};
use crate::hud::{self, px};
use crate::services;
use crate::ui::{CONTROL_H, Root};

type Call = JoinHandle<Result<(), NotChanged>>;

fn paste_change() -> SettingChange {
    SettingChange { setting: Setting::InsertMethod, old: json!("key_input"), new: json!("paste") }
}

/// The HUD of a running Dito, whose window opens and closes by itself.
struct Rig {
    app: TestApp,
}

impl Rig {
    fn new() -> Self {
        let app = TestApp::new();
        services::save_config(&app.st, |cfg| {
            cfg.agents.enabled = true;
            cfg.agents.rights.change_settings_and_prompts = true;
        });
        app.cx.update(|cx| hud::run(app.st.clone(), cx));
        Self { app }
    }

    /// An agent asks for pasting instead of typing.
    fn ask(&mut self) -> Call {
        self.ask_for(vec![paste_change()])
    }

    fn ask_for(&mut self, changes: Vec<SettingChange>) -> Call {
        let apply = |cfg: &Config| {
            let mut next = cfg.clone();
            next.general.insert_method = InsertMethod::Paste;
            (cfg.general.insert_method == InsertMethod::KeyInput).then_some(next)
        };
        let request = Request { agent: "test-agent".into(), change: Change::Settings(changes), apply: Box::new(apply) };
        let confirmations = self.app.st.confirmations.clone();
        let call = self.app.rt().spawn(async move { confirmations.ask(request, CancellationToken::new()).await });
        self.until("the card is drawn", |rig| rig.window().is_some() && rig.card_bounds().is_some());
        call
    }

    fn until(&mut self, what: &str, mut done: impl FnMut(&mut Self) -> bool) {
        wait_until(what, || {
            self.app.cx.run_until_parked();
            done(self)
        });
    }

    fn window(&self) -> Option<AnyWindowHandle> {
        self.app.cx.update(|cx| hud::live_window(cx))
    }

    fn view(&self) -> Entity<HudView> {
        let window = self.window().unwrap().downcast::<Root>().unwrap();
        self.app.cx.update(|cx| {
            window.update(cx, |root, _, _| root.view().clone().downcast::<HudView>().ok().unwrap()).unwrap()
        })
    }

    fn card_bounds(&self) -> Option<Bounds<Pixels>> {
        let view = self.view();
        self.app.cx.update(|cx| view.read(cx).card.regions.borrow().first().copied())
    }

    /// The middle of the left or the right button in the card's lowest row.
    fn button(&self, allow: bool) -> Point<Pixels> {
        let card = self.card_bounds().unwrap();
        let quarter = if allow { 0.75 } else { 0.25 };
        point(card.origin.x + card.size.width * quarter, card.bottom() - px(CARD_PAD + CONTROL_H / 2.))
    }

    fn present_a_frame(&mut self) {
        self.window().unwrap().update(&mut self.app.cx, |_, window, cx| window.simulate_next_frame(cx)).unwrap();
        self.app.cx.run_until_parked();
    }

    fn pass(&mut self, time: Duration) {
        self.app.cx.executor().advance_clock(time);
        self.app.cx.run_until_parked();
    }

    fn send(&mut self, event: PlatformInput) {
        let window = self.window().unwrap();
        window.update(&mut self.app.cx, |_, window, cx| window.dispatch_event(event, cx)).unwrap();
        self.app.cx.run_until_parked();
    }

    fn press(&mut self, position: Point<Pixels>) {
        let button = MouseButton::Left;
        self.send(PlatformInput::MouseMove(MouseMoveEvent { position, ..Default::default() }));
        self.send(PlatformInput::MouseDown(MouseDownEvent { position, button, click_count: 1, ..Default::default() }));
    }

    fn release(&mut self, position: Point<Pixels>) {
        let button = MouseButton::Left;
        self.send(PlatformInput::MouseUp(MouseUpEvent { position, button, click_count: 1, ..Default::default() }));
    }

    fn click(&mut self, position: Point<Pixels>) {
        self.press(position);
        self.release(position);
    }

    fn type_key(&mut self, key: &'static str) {
        let keystroke = Keystroke::parse(key).unwrap();
        let down = KeyDownEvent { keystroke: keystroke.clone(), is_held: false, prefer_character_input: false };
        self.send(PlatformInput::KeyDown(down));
        self.send(PlatformInput::KeyUp(KeyUpEvent { keystroke }));
    }

    /// What the pointer poll tells the native window: whether a click at this point stays in the HUD.
    fn catches(&mut self, position: Point<Pixels>) -> bool {
        let view = self.view();
        self.app.cx.update(|cx| {
            view.update(cx, |view, cx| view.pointer_update(f32::from(position.x), f32::from(position.y), cx))
        })
    }

    fn insert_method(&self) -> InsertMethod {
        self.app.st.cfg.get().general.insert_method
    }

    fn answer(&self, call: Call) -> Result<(), NotChanged> {
        self.app
            .rt()
            .block_on(async { tokio::time::timeout(Duration::from_secs(10), call).await })
            .expect("the agent gets an answer")
            .unwrap()
    }
}

#[test]
fn a_click_counts_only_when_the_card_was_visible_for_a_moment() {
    let mut rig = Rig::new();
    let call = rig.ask();
    let allow = rig.button(true);
    rig.pass(CLICKS_IGNORED);
    rig.click(allow);
    rig.present_a_frame();
    rig.pass(CLICKS_IGNORED - Duration::from_millis(1));
    rig.click(allow);
    rig.press(allow);
    rig.pass(Duration::from_millis(1));
    rig.release(allow);
    assert!(!call.is_finished());
    assert_eq!(rig.insert_method(), InsertMethod::KeyInput);

    rig.click(allow);
    assert_eq!(rig.answer(call), Ok(()));
    assert_eq!(rig.insert_method(), InsertMethod::Paste);
}

#[test]
fn the_left_button_refuses_and_the_window_goes_with_the_card() {
    let mut rig = Rig::new();
    let call = rig.ask();
    rig.present_a_frame();
    rig.pass(CLICKS_IGNORED);
    let deny = rig.button(false);
    rig.click(deny);
    assert_eq!(rig.answer(call), Err(NotChanged::Refused));
    assert_eq!(rig.insert_method(), InsertMethod::KeyInput);
    rig.until("the window is closed", |rig| rig.window().is_none());
}

#[test]
fn no_key_answers_the_card() {
    let mut rig = Rig::new();
    let call = rig.ask();
    rig.present_a_frame();
    rig.pass(CLICKS_IGNORED);
    let allow = rig.button(true);
    rig.send(PlatformInput::MouseMove(MouseMoveEvent { position: allow, ..Default::default() }));
    for key in ["enter", "space", "escape", "tab", "enter", "space"] {
        rig.type_key(key);
    }
    assert!(!call.is_finished());
    assert!(rig.card_bounds().is_some());
    assert_eq!(rig.insert_method(), InsertMethod::KeyInput);
}

#[test]
fn only_the_card_itself_catches_clicks_also_during_a_dictation() {
    let mut rig = Rig::new();
    let _call = rig.ask();
    let card = rig.card_bounds().unwrap();
    let above = point(card.center().x, card.top() - px(4.));
    let below = point(card.center().x, card.bottom() + px(4.));
    assert!(rig.catches(card.center()));
    assert!(!rig.catches(above) && !rig.catches(below));

    rig.app.st.dictation.send(Command::KeyDown);
    rig.until("the capsule is drawn", |rig| {
        let view = rig.view();
        rig.app.cx.update(|cx| view.read(cx).state != HudState::Hidden)
    });
    assert_eq!(rig.card_bounds(), Some(card), "a dictation moves the card");
    assert!(rig.catches(card.center()));
    assert!(!rig.catches(above));
}

#[test]
fn only_the_changes_scroll_when_the_screen_is_too_low() {
    const ROOM: f32 = 280.;
    let mut rig = Rig::new();
    let call = rig.ask_for(vec![paste_change(); 3]);
    let full = rig.card_bounds().unwrap();
    assert!(full.size.height > px(ROOM));
    let view = rig.view();
    rig.app.cx.update(|cx| view.update(cx, |view, cx| view.set_card_room(ROOM, cx)));
    rig.app.cx.run_until_parked();
    let low = rig.card_bounds().unwrap();
    assert!(low.size.height <= px(ROOM));
    assert_eq!(low.bottom(), full.bottom());

    let position = point(low.center().x, low.top() + px(120.));
    let delta = ScrollDelta::Pixels(point(px(0.), px(-40.)));
    rig.send(PlatformInput::Scroll(ScrollEvent { position, delta, ..Default::default() }));
    assert_eq!(rig.app.cx.update(|cx| view.read(cx).card.scroll.offset().y), px(-40.));

    rig.present_a_frame();
    rig.pass(CLICKS_IGNORED);
    let allow = rig.button(true);
    rig.click(allow);
    assert_eq!(rig.answer(call), Ok(()), "the buttons stay where they were");
}
