use std::time::Duration;

use dito_core::agents::{Change, NotChanged, PromptChange, PromptName, Recording, Request, Setting, SettingChange};
use dito_core::config::{CloudAsrConfigurations, Config, DisplayLanguage, InsertMethod, RecordMode, Source};
use dito_core::controller::{Command, HudState};
use dito_core::i18n::Lang;
use dito_core::prompts::{AppRules, PromptId};
use dito_core::transcription::{NotStarted, SessionState};
use gpui_kit::{
    AnyWindowHandle, Bounds, Context, Entity, KeyDownEvent, KeyUpEvent, Keystroke, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, PlatformInput, Point, ScrollDelta, ScrollEvent, point,
};
use serde_json::json;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::super::layout::CAPSULE_TOP;
use super::{CARD_GAP, CARD_PAD, CLICKS_IGNORED, HudView, LEAST_IN_VIEW, LINE_H, TIME_LINE_H};
use crate::dev::test_app::{TestApp, wait_until};
use crate::hud::{self, CARD_HEADROOM, px};
use crate::services;
use crate::ui::{self, CONTROL_H, Root};

const LANGUAGES: [DisplayLanguage; 7] = [
    DisplayLanguage::Ja,
    DisplayLanguage::En,
    DisplayLanguage::Zh,
    DisplayLanguage::ZhHant,
    DisplayLanguage::Ko,
    DisplayLanguage::Mn,
    DisplayLanguage::Fr,
];

/// The least the centered position leaves above the capsule.
const LOWEST_ROOM: f32 = 328.;

type Call = JoinHandle<Result<(), NotChanged>>;
type Started = tokio::sync::oneshot::Receiver<Result<Result<i64, NotStarted>, NotChanged>>;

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
            cfg.agents.rights.record_meetings = true;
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
        let call = self.request(request, CancellationToken::new());
        self.until("the card is drawn", Self::card_is_drawn);
        call
    }

    fn scrolls(&self) -> bool {
        let view = self.view();
        self.app.cx.update(|cx| view.read(cx).card.scroll.max_offset().y > px(0.))
    }

    /// Lets the card find out, frame by frame, how much of it fits.
    fn give_room(&mut self, room: f32) {
        self.update_view(|view, cx| view.card_stands(Some(room), cx));
        self.settle();
    }

    fn settle(&mut self) {
        for _ in 0..6 {
            if self.window().is_some() {
                self.update_view(|_, cx| cx.notify());
            }
        }
    }

    fn card_is_drawn(&mut self) -> bool {
        self.window().is_some() && {
            self.update_view(|_, cx| cx.notify());
            let view = self.view();
            self.app.cx.update(|cx| view.read(cx).card.drawn)
        }
    }

    fn request(&self, request: Request, cancelled: CancellationToken) -> Call {
        let confirmations = self.app.st.confirmations.clone();
        self.app.rt().spawn(async move { confirmations.ask(request, cancelled).await })
    }

    /// An agent asks for a recording.
    fn ask_to_record(&mut self, title: Option<&str>) -> JoinHandle<Result<Started, NotChanged>> {
        let confirmations = self.app.st.confirmations.clone();
        let recording = Recording::of(&self.app.st.cfg.get(), title.map(str::to_owned));
        let call = self.app.rt().spawn(async move {
            confirmations.ask_to_record("test-agent".into(), recording, CancellationToken::new()).await
        });
        self.until("the card is drawn", Self::card_is_drawn);
        self.settle();
        call
    }

    /// An agent asks for another text of the common rules.
    fn ask_for_text(&mut self, undo: bool, old: &str, new: &str) -> Call {
        let rules = |text: &str| AppRules { instruction: text.to_owned(), samples: Vec::new() };
        let prompt = PromptName { id: PromptId { language: Lang::Ja, target: None }, app: None };
        let change = PromptChange { prompt, undo, old: rules(old), new: rules(new) };
        let apply = |cfg: &Config| Some(cfg.clone());
        let request = Request { agent: "test-agent".into(), change: Change::Prompt(change), apply: Box::new(apply) };
        let call = self.request(request, CancellationToken::new());
        self.until("the card is drawn", Self::card_is_drawn);
        self.settle();
        call
    }

    /// The rows of the text that are fully in view, and how many lines the card says are below.
    fn rows_in_view(&self) -> (Vec<usize>, usize) {
        let view = self.view();
        self.app.cx.update(|cx| {
            let card = &view.read(cx).card;
            let (seen, rows) = (card.in_view(), card.rows.borrow());
            let shown = rows.iter().enumerate().filter(|(_, row)| {
                row.start >= seen.start - px(0.5) && row.end <= seen.end + px(0.5) && card.is_near(row)
            });
            (shown.map(|(ix, _)| ix).collect(), card.lines_below())
        })
    }

    fn scroll(&mut self, by: f32) {
        let card = self.card_bounds().unwrap();
        let position = point(card.center().x, card.bottom() - px(120.));
        let delta = ScrollDelta::Pixels(point(px(0.), px(-by)));
        self.send(PlatformInput::Scroll(ScrollEvent { position, delta, ..Default::default() }));
        self.settle();
    }

    fn dictate(&mut self) {
        self.app.st.dictation.send(Command::KeyDown);
        self.until("the capsule is drawn", |rig| {
            rig.window().is_some() && {
                let view = rig.view();
                rig.app.cx.update(|cx| view.read(cx).state != HudState::Hidden)
            }
        });
    }

    fn window_height(&self) -> Pixels {
        self.window().unwrap().update(&mut self.app.cx.clone(), |_, window, _| window.bounds().size.height).unwrap()
    }

    fn update_view(&mut self, change: impl FnOnce(&mut HudView, &mut Context<HudView>)) {
        let view = self.view();
        self.app.cx.update(|cx| view.update(cx, change));
        self.app.cx.run_until_parked();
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

    /// Whether the mouse button that is down now will answer the card.
    fn press_counts(&self) -> bool {
        let view = self.view();
        self.app.cx.update(|cx| view.read(cx).card.pressed)
    }

    fn type_key(&mut self, key: &'static str) {
        let keystroke = Keystroke::parse(key).unwrap();
        let down = KeyDownEvent { keystroke: keystroke.clone(), is_held: false, prefer_character_input: false };
        self.send(PlatformInput::KeyDown(down));
        self.send(PlatformInput::KeyUp(KeyUpEvent { keystroke }));
    }

    fn lights_up(&mut self, id: &'static str, position: Point<Pixels>) -> bool {
        self.send(PlatformInput::MouseMove(MouseMoveEvent { position, ..Default::default() }));
        let view = self.view();
        self.app.cx.update(|cx| ui::is_hovered_in(&view.read(cx).motion.handle(), &id.into()))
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

    fn answer<T>(&self, call: JoinHandle<Result<T, NotChanged>>) -> Result<T, NotChanged> {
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

    rig.dictate();
    assert_eq!(rig.card_bounds(), Some(card), "a dictation moves the card");
    assert!(rig.catches(card.center()));
    assert!(!rig.catches(above));
}

#[test]
fn the_buttons_stay_while_the_rest_scrolls_on_a_low_screen() {
    const ROOM: f32 = 300.;
    let mut rig = Rig::new();
    let call = rig.ask_for(vec![paste_change(); 3]);
    let full = rig.card_bounds().unwrap();
    assert!(full.size.height > px(ROOM));
    rig.give_room(ROOM);
    let low = rig.card_bounds().unwrap();
    assert!(low.size.height <= px(ROOM));
    assert_eq!(low.bottom(), full.bottom());

    let position = point(low.center().x, low.top() + px(120.));
    let delta = ScrollDelta::Pixels(point(px(0.), px(-40.)));
    rig.send(PlatformInput::Scroll(ScrollEvent { position, delta, ..Default::default() }));
    let view = rig.view();
    assert_eq!(rig.app.cx.update(|cx| view.read(cx).card.scroll.offset().y), px(-40.));

    rig.present_a_frame();
    rig.pass(CLICKS_IGNORED);
    let allow = rig.button(true);
    rig.click(allow);
    assert_eq!(rig.answer(call), Ok(()), "the buttons stay where they were");
}

#[test]
fn the_wait_starts_again_for_a_card_that_moved_or_changed_its_size_or_is_a_new_one() {
    let mut rig = Rig::new();
    let _call = rig.ask_for(vec![paste_change(); 3]);
    let full = rig.card_bounds().unwrap();
    type Event = fn(&mut Rig);
    let changes: [(&str, Event); 2] =
        [("moved", |rig| rig.update_view(|view, _| view.card_moved())), ("lower", |rig| rig.give_room(300.))];
    for (what, change) in changes {
        rig.present_a_frame();
        rig.pass(CLICKS_IGNORED);
        change(&mut rig);
        rig.present_a_frame();
        let allow = rig.button(true);
        rig.press(allow);
        assert!(!rig.press_counts(), "{what}: the user has not seen the card like this yet");
        rig.release(allow);
    }
    assert!(rig.card_bounds().unwrap().size.height < full.size.height);
    rig.pass(CLICKS_IGNORED);

    rig.update_view(|view, cx| {
        let next = view.card.card.clone().map(|card| super::Card { id: card.id + 1, ..card });
        view.set_card(next, cx);
        view.card_stands(None, cx);
    });
    (0..2).for_each(|_| rig.update_view(|_, cx| cx.notify()));
    rig.present_a_frame();
    assert_eq!(rig.card_bounds(), Some(full), "the room was that of the last card");
    let allow = rig.button(true);
    rig.press(allow);
    assert!(!rig.press_counts(), "nor the card that took its place");
}

#[test]
fn the_second_click_of_a_double_click_stays_in_the_card() {
    let mut rig = Rig::new();
    let call = rig.ask();
    rig.present_a_frame();
    rig.pass(CLICKS_IGNORED);
    let allow = rig.button(true);
    rig.click(allow);
    assert_eq!(rig.answer(call), Ok(()));
    let view = rig.view();
    let settled = |cx: &gpui_kit::App| {
        let card = &view.read(cx).card;
        card.card.as_ref().is_some_and(|card| !matches!(card.phase, super::Phase::Asking { .. })) && card.fade() >= 1.
    };
    rig.until("the outcome stands alone", |rig| {
        rig.present_a_frame();
        rig.app.cx.update(|cx| settled(cx))
    });
    assert!(rig.catches(allow));
}

/// The longest texts there are: everything polishing starts to send, with a long server name.
#[test]
fn the_change_the_server_and_the_buttons_fit_in_every_language_and_a_card_without_room_does_not_open() {
    const HOST: &str = "inference-gateway.ap-northeast-1.models.example.net";
    let mut rig = Rig::new();
    services::save_config(&rig.app.st, |cfg| {
        cfg.text_model.source = Source::Provider;
        let configurations = cfg.text_model.text_configurations_mut(Lang::Ja);
        configurations.select("compat");
        *configurations.active_mut().unwrap().target.address_mut() = format!("https://{HOST}/v1");
        cfg.polish.enabled = false;
        cfg.wordbook_for_polish = true;
        cfg.general.cursor_text_to_cloud = true;
    });
    let change = SettingChange { setting: Setting::Polish, old: json!(false), new: json!(true) };
    let apply = |cfg: &Config| {
        let mut next = cfg.clone();
        next.polish.enabled = true;
        (!cfg.polish.enabled).then_some(next)
    };
    let request = Request { agent: "W".repeat(32), change: Change::Settings(vec![change]), apply: Box::new(apply) };
    let call = rig.request(request, CancellationToken::new());
    rig.until("the card is drawn", Rig::card_is_drawn);
    for language in LANGUAGES {
        services::save_config(&rig.app.st, |cfg| cfg.general.display_language = language);
        for room in [LOWEST_ROOM, 374., 452., 600.] {
            rig.give_room(room);
            let place = format!("{language:?} in {room} pt");
            let card = rig.card_bounds().unwrap();
            assert!(card.size.height <= px(room), "{place}: the card is {:?} high", card.size.height);
            let view = rig.view();
            let list = rig.app.cx.update(|cx| view.read(cx).card.scroll.bounds());
            assert!(list.size.height >= px(LEAST_IN_VIEW), "{place}: the list has {:?}", list.size.height);
            let row = card.bottom() - px(CARD_PAD + CONTROL_H);
            let server = row - px(TIME_LINE_H + 2. * CARD_GAP) - list.bottom() - px(CARD_GAP);
            assert!(server >= px(2. * LINE_H), "{place}: the line with the server has {server:?}");
            for (y, lit) in [(row - px(4.), false), (row + px(3.), true), (row + px(CONTROL_H - 3.), true)] {
                assert_eq!(rig.lights_up("agent-card-allow", point(rig.button(true).x, y)), lit, "{place}: the button");
            }
        }
    }
    rig.give_room(240.);
    assert_eq!(rig.answer(call), Err(NotChanged::NoRoom));
}

#[test]
fn every_line_of_a_prompt_can_be_reached_and_the_card_counts_those_below() {
    const LINES: usize = 60;
    let mut rig = Rig::new();
    let text: Vec<_> = (0..LINES).map(|line| format!("line {line}")).collect();
    let _call = rig.ask_for_text(false, "", &text.join("\n"));
    let (rows, below) = rig.rows_in_view();
    assert_eq!(rows.first(), Some(&0));
    assert!(rows.len() > 10);
    assert_eq!(rows.len() + below, LINES);

    rig.scroll(200.);
    let (rows, below) = rig.rows_in_view();
    assert_eq!(rows.last().unwrap() + 1 + below, LINES);

    rig.scroll(5000.);
    let (rows, below) = rig.rows_in_view();
    assert_eq!((rows.last(), below), (Some(&(LINES - 1)), 0));
}

#[test]
fn a_hard_scroll_past_an_end_draws_the_rows_there_at_once() {
    let mut rig = Rig::new();
    let text: Vec<_> = (0..200).map(|line| format!("line {line}")).collect();
    let _call = rig.ask_for_text(false, "", &text.join("\n"));
    let view = rig.view();
    rig.app.cx.update(|cx| {
        let card = &view.read(cx).card;
        for (offset, row) in [(px(5000.), 0), (-card.scroll.max_offset().y - px(5000.), 199)] {
            card.scroll.set_offset(point(px(0.), offset));
            assert!(card.is_near(&card.rows.borrow()[row]), "row {row}");
        }
    });
}

/// A frame with thousands of rows would come too late for the time line and a smooth scroll.
#[test]
fn a_long_prompt_draws_only_the_rows_near_the_part_in_view() {
    let mut rig = Rig::new();
    let text: Vec<_> = (0..5000).map(|line| format!("line {line}")).collect();
    let _call = rig.ask_for_text(false, &text.join("\n"), "new");
    let view = rig.view();
    for far in [0., 40_000., 200_000.] {
        rig.scroll(far);
        let (rows, below) = rig.rows_in_view();
        assert!(rows.len() > 10 && rows.last().unwrap() + 1 + below == 5001, "{far}: {rows:?}, {below} below");
        let drawn = rig.app.cx.update(|cx| {
            let card = &view.read(cx).card;
            card.rows.borrow().iter().filter(|row| card.is_near(row)).count()
        });
        assert!(drawn < 150, "{far}: {drawn} rows");
    }
}

#[test]
fn a_prompt_opens_at_its_first_change() {
    let mut rig = Rig::new();
    let long = "This line stays as it is. ".repeat(80);
    let _call = rig.ask_for_text(false, &long, &format!("{long}\nadded by the agent\nand this"));
    let view = rig.view();
    let (moved, drawn) = rig.app.cx.update(|cx| {
        let card = &view.read(cx).card;
        (card.scroll.offset().y, card.drawn)
    });
    assert!(moved < px(0.) && drawn);
    assert_eq!(rig.rows_in_view(), (vec![1, 2], 0));
}

#[test]
fn two_lines_of_a_prompt_show_on_the_lowest_screen_and_with_less_no_card_opens() {
    let mut rig = Rig::new();
    let text: Vec<_> = (0..9).map(|line| format!("line {line}")).collect();
    let call = rig.ask_for_text(true, &text.join("\n"), "the user's own text");
    for language in [DisplayLanguage::Ja, DisplayLanguage::Mn, DisplayLanguage::Fr] {
        services::save_config(&rig.app.st, |cfg| cfg.general.display_language = language);
        rig.give_room(LOWEST_ROOM);
        assert!(rig.card_bounds().unwrap().size.height <= px(LOWEST_ROOM));
        let (rows, below) = rig.rows_in_view();
        assert!(rows.len() >= 2, "{language:?}: only {rows:?} of the lines show");
        assert_eq!(rows.len() + below, 10);
    }
    rig.give_room(300.);
    assert_eq!(rig.answer(call), Err(NotChanged::NoRoom));
}

#[test]
fn the_window_is_taller_only_for_a_card_and_the_controls_stay_in_place() {
    let mut rig = Rig::new();
    let _call = rig.ask();
    let tall = rig.window_height();
    rig.dictate();
    let listening = |view: &mut HudView, _: &mut Context<HudView>| {
        view.state = HudState::Listening { mode: RecordMode::Toggle };
        view.hover_zone = true;
    };
    rig.update_view(listening);
    let center = rig.card_bounds().unwrap().center().x;
    // In the gap between the card and the capsule, where the language row would be, and on the Finish button.
    let row = point(center, px(CAPSULE_TOP + CARD_HEADROOM - 8.));
    let finish = point(center + px(35.), px(CAPSULE_TOP + CARD_HEADROOM + 16.));
    assert!(!rig.catches(row), "the language row is not there under a card");
    assert!(rig.catches(finish));

    let mut rig = Rig::new();
    rig.dictate();
    assert_eq!(tall - rig.window_height(), px(CARD_HEADROOM));
    rig.update_view(listening);
    assert!(rig.catches(point(row.x, row.y - px(CARD_HEADROOM))));
    assert!(rig.catches(point(finish.x, finish.y - px(CARD_HEADROOM))));
}

#[test]
fn a_recording_starts_with_the_click_on_its_card_and_a_refusal_starts_nothing() {
    let mut rig = Rig::new();
    let call = rig.ask_to_record(Some("Weekly planning"));
    assert_eq!(rig.app.st.transcription.status().state, SessionState::Idle);
    rig.present_a_frame();
    rig.pass(CLICKS_IGNORED);
    let allow = rig.button(true);
    rig.click(allow);
    let started = rig.answer(call).unwrap();
    let id = rig.app.rt().block_on(started).unwrap().unwrap().expect("it records");
    let status = rig.app.st.transcription.status();
    assert_eq!((status.state.transcript_id(), status.by_agent), (Some(id), true));
    assert_eq!(rig.app.st.store.get_transcript(id).unwrap().unwrap().summary.title, "Weekly planning");
    rig.app.st.transcription.stop();
    rig.until("the card has left", |rig| rig.window().is_none());
    rig.until("the meeting is over", |rig| rig.app.st.transcription.status().state == SessionState::Idle);

    let call = rig.ask_to_record(None);
    rig.present_a_frame();
    rig.pass(CLICKS_IGNORED);
    let deny = rig.button(false);
    rig.click(deny);
    assert_eq!(rig.answer(call).unwrap_err(), NotChanged::Refused);
    assert_eq!(rig.app.st.transcription.status().state, SessionState::Idle);
}

/// Both sources, a line for the audio and one for the text, the consent line and a title.
#[test]
fn a_recording_shows_its_servers_and_buttons_in_every_language() {
    const LONG: &str = "inference-gateway.ap-northeast-1.models.example.net";
    let two = ("speech.example.com", "eastus2-long-resource-name.openai.azure.com");
    for ((speech_host, text_host), lines) in [((LONG, LONG), 2.), (two, 3.)] {
        let mut rig = Rig::new();
        services::save_config(&rig.app.st, |cfg| {
            cfg.text_model.source = Source::Provider;
            let configurations = cfg.text_model.text_configurations_mut(Lang::Ja);
            configurations.select("compat");
            *configurations.active_mut().unwrap().target.address_mut() = format!("https://{text_host}/v1");
            cfg.polish.enabled = true;
            let mut speech = CloudAsrConfigurations::default();
            speech.active_mut().unwrap()["connection"]["base_url"] = format!("https://{speech_host}/v1").into();
            cfg.asr.source = Source::Provider;
            cfg.asr.cloud_asr = Some(speech);
            cfg.transcription.system = true;
            cfg.transcription.microphone = true;
        });
        let _call = rig.ask_to_record(Some(&"Weekly planning ".repeat(12)));
        for language in LANGUAGES {
            services::save_config(&rig.app.st, |cfg| cfg.general.display_language = language);
            for room in [LOWEST_ROOM, 374., 452., 600.] {
                rig.give_room(room);
                let place = format!("{language:?}, {speech_host} in {room} pt");
                let card = rig.card_bounds().unwrap();
                assert!(card.size.height <= px(room), "{place}: the card is {:?} high", card.size.height);
                assert!(room < 600. || !rig.scrolls(), "{place}: not all of it is in view");
                let view = rig.view();
                let list = rig.app.cx.update(|cx| view.read(cx).card.scroll.bounds());
                assert!(list.size.height >= px(LEAST_IN_VIEW), "{place}: the list has {:?}", list.size.height);
                let row = card.bottom() - px(CARD_PAD + CONTROL_H);
                let servers = row - px(TIME_LINE_H + 2. * CARD_GAP) - list.bottom() - px(CARD_GAP);
                assert!(servers >= px(lines * LINE_H), "{place}: the lines with the servers have {servers:?}");
                let allow = rig.button(true);
                assert!(rig.lights_up("agent-card-allow", allow), "{place}: the button");
            }
        }
    }
}

#[test]
fn the_message_about_a_stop_leaves_the_clicks_to_the_app_below() {
    let mut rig = Rig::new();
    rig.app.st.rt.block_on(async { rig.app.st.confirmations.show_stopped("test-agent".into()) });
    rig.until("the message is drawn", Rig::card_is_drawn);
    let place = rig.card_bounds().unwrap();
    assert!(!rig.catches(place.center()));
    rig.until("the message has left", |rig| rig.window().is_none());
}
