//! The confirmation card (`design:hud/agent-confirm`): what an agent wants to change, above the place of the capsule.
//! `Confirmations` in `dito_core` decides when it comes and goes; this draws it and sends the click back.
//!
//! Only the mouse answers it, and never in the first moments: a click meant for something the card covered must not
//! allow anything.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use dito_core::agents::{ANSWER_TIME, Card, Phase, SettingChange};
use dito_core::i18n::{Lang, Tr, fmt};
use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::assets::Ic;
use crate::hud::{px, tx};
use crate::theme::Palette;
use crate::ui::{self, BtnKind, Motion, ScrollExtent, text};

use super::HudView;
use super::layout::CARD_BOTTOM;
use super::setting_text::{setting_label, setting_value};

const CARD_W: f32 = 320.;
const CARD_MAX_H: f32 = 600.;
const CARD_PAD: f32 = 14.;
const CARD_EDGE: f32 = 0.75;
const INNER_W: f32 = CARD_W - 2. * (CARD_PAD + CARD_EDGE);
const CHANGES_PAD: f32 = 12.;
/// Keeps the scroll thumb out of the box's round corners.
const CHANGES_INSET: f32 = 4.;
const CHANGE_W: f32 = INNER_W - 2. * CHANGES_PAD;
const ARROW: f32 = 14.;
const VALUE_GAP: f32 = 8.;
const LINE_H: f32 = 20.;
const TIME_LINE_H: f32 = 2.;

const CLICKS_IGNORED: Duration = Duration::from_millis(600);
const FADE: Duration = Duration::from_millis(120);

type Regions = Rc<RefCell<Vec<Bounds<Pixels>>>>;

pub(super) struct CardUi {
    card: Option<Card>,
    /// The card with its question, while it fades into the outcome.
    asked: Option<Card>,
    outcome_since: Instant,
    drawn: bool,
    /// When the card first was on the screen.
    shown: Option<Instant>,
    /// The mouse button went down on the card after the first moments.
    pressed: bool,
    scroll: ScrollHandle,
    /// The card's bounds in the last frame, which the pointer poll reads. Empty while nothing on it can be clicked.
    regions: Regions,
    /// From the card's bottom edge to the highest place its top edge may reach.
    room: f32,
    time_tick: Option<i32>,
    /// When the last card left.
    closed: Option<Instant>,
}

impl Default for CardUi {
    fn default() -> Self {
        Self {
            card: None,
            asked: None,
            outcome_since: Instant::now(),
            drawn: false,
            shown: None,
            pressed: false,
            scroll: ScrollHandle::new(),
            regions: Regions::default(),
            room: CARD_MAX_H,
            time_tick: None,
            closed: None,
        }
    }
}

impl CardUi {
    pub(super) fn is_open(&self) -> bool {
        self.card.is_some()
    }

    /// Something that came up while a card stood is not shown late.
    pub(super) fn was_open_at(&self, at: Instant) -> bool {
        self.is_open() || self.closed.is_some_and(|closed| at < closed)
    }

    /// Called at the start of every frame the window presents.
    pub(super) fn frame_shown(&mut self, now: Instant) {
        if self.drawn {
            self.shown.get_or_insert(now);
        }
    }

    pub(super) fn over(&self, x: f32, y: f32) -> bool {
        self.regions.borrow().iter().any(|region| region.contains(&point(px(x), px(y))))
    }

    /// The outcome over the question it answers, from 0 to 1.
    fn fade(&self) -> f32 {
        (self.outcome_since.elapsed().as_secs_f32() / FADE.as_secs_f32()).min(1.)
    }

    /// Whether the card looks different than in the last frame.
    pub(super) fn advance(&mut self) -> bool {
        if self.asked.is_some() {
            return true;
        }
        let tick = self.card.as_ref().and_then(|card| match card.phase {
            Phase::Asking { until } => Some((time_left(until) * INNER_W * 2.).round() as i32),
            Phase::Changed | Phase::NotSaved => None,
        });
        std::mem::replace(&mut self.time_tick, tick) != tick
    }
}

/// The share of the time that is left; whole seconds with Reduce Motion.
fn time_left(until: Instant) -> f32 {
    let left = until.saturating_duration_since(Instant::now()).as_secs_f32();
    let left = if Motion::system().is_reduced() { left.ceil() } else { left };
    left / ANSWER_TIME.as_secs_f32()
}

impl HudView {
    pub(super) fn set_card(&mut self, card: Option<Card>, cx: &mut Context<Self>) {
        let known = self.card.card.as_ref().map(|card| card.id);
        if card.as_ref().map(|card| card.id) != known {
            let closed = known.map(|_| Instant::now()).or(self.card.closed);
            self.card = CardUi { card, closed, room: self.card.room, ..CardUi::default() };
        } else {
            self.card.asked = std::mem::replace(&mut self.card.card, card);
            self.card.outcome_since = Instant::now();
        }
        cx.notify();
    }

    /// How far above the window's bottom edge the open card ends.
    pub(in crate::hud) fn card_top(&self) -> Option<f32> {
        self.card.card.as_ref()?;
        let height = self.card.regions.borrow().iter().map(|region| f32::from(region.size.height)).fold(0., f32::max);
        Some(CARD_BOTTOM + height)
    }

    pub(in crate::hud) fn set_card_room(&mut self, room: f32, cx: &mut Context<Self>) {
        let room = room.min(CARD_MAX_H);
        if self.card.room != room {
            self.card.room = room;
            if self.card.is_open() {
                cx.notify();
            }
        }
    }

    fn press_card(&mut self, now: Instant) {
        self.card.pressed = self.card.shown.is_some_and(|shown| now.duration_since(shown) >= CLICKS_IGNORED);
    }

    fn answer_card(&mut self, allow: bool) {
        if std::mem::take(&mut self.card.pressed)
            && let Some(card) = &self.card.card
        {
            self.st.confirmations.answer(card.id, allow);
        }
    }

    pub(super) fn card_layer(&mut self, p: &Palette, lang: Lang, cx: &mut Context<Self>) -> Vec<Div> {
        self.card.regions.borrow_mut().clear();
        let Some(card) = self.card.card.clone() else { return Vec::new() };
        self.card.drawn = true;
        if matches!(card.phase, Phase::Asking { .. }) {
            return vec![placed(self.question(p, lang, &card, cx))];
        }
        let fade = self.card.fade();
        if fade >= 1. {
            self.card.asked = None;
        }
        let mut layers: Vec<_> = self
            .card
            .asked
            .clone()
            .map(|asked| placed(self.question(p, lang, &asked, cx)).opacity(1. - fade))
            .into_iter()
            .collect();
        let opacity = if layers.is_empty() { 1. } else { fade };
        layers.push(placed(outcome(p, lang, card.phase)).opacity(opacity));
        // Nothing of it can be clicked any more.
        self.card.regions = Regions::default();
        layers
    }

    fn question(&self, p: &Palette, lang: Lang, card: &Card, cx: &mut Context<Self>) -> Div {
        let now = cx.background_executor().clone();
        Self::window_surface(p, CARD_W, &self.card.regions)
            .max_h(px(self.card.room))
            .occlude()
            .on_mouse_down(MouseButton::Left, cx.listener(move |view, _, _, _| view.press_card(now.now())))
            .child(head(p, lang, card))
            .child(self.changes(p, lang, card, cx))
            .children((!card.consequences.is_empty()).then(|| {
                let lines = card.consequences.iter().map(|consequence| {
                    text(consequence.text(lang), tx(13.), FontWeight::NORMAL, p.text).w_full().line_height(px(LINE_H))
                });
                div().flex_none().w_full().flex().flex_col().gap(px(4.)).children(lines)
            }))
            .child(self.answers(p, lang, card, cx))
    }

    /// The only part that gives way when the card would get too high.
    fn changes(&self, p: &Palette, lang: Lang, card: &Card, cx: &mut Context<Self>) -> Div {
        let scroll = &self.card.scroll;
        let extent = ScrollExtent {
            viewport: f32::from(scroll.bounds().size.height),
            max: f32::from(scroll.max_offset().y),
            scrolled: -f32::from(scroll.offset().y),
        };
        let list = div().w_full().flex().flex_col().gap(px(12.)).py(px(CHANGES_PAD - CHANGES_INSET));
        div()
            .w_full()
            .min_h(px(0.))
            .px(px(CHANGES_PAD))
            .py(px(CHANGES_INSET))
            .rounded(px(10.))
            .bg(p.seg)
            .flex()
            .flex_col()
            .child(
                div()
                    .relative()
                    .w_full()
                    .min_h(px(0.))
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .id("agent-card-changes")
                            .w_full()
                            .min_h(px(0.))
                            .overflow_y_scroll()
                            .track_scroll(scroll)
                            .on_scroll(cx.listener(|_, _: &ScrollEvent, _, cx| cx.notify()))
                            .child(list.children(card.changes.iter().map(|change| change_rows(p, lang, change)))),
                    )
                    .child(ui::overlay_thumb("agent-card-thumb", p, true, extent, 0.)),
            )
    }

    fn answers(&self, p: &Palette, lang: Lang, card: &Card, cx: &mut Context<Self>) -> Div {
        let left = match card.phase {
            Phase::Asking { until } => time_left(until),
            Phase::Changed | Phase::NotSaved => 0.,
        };
        let line = div()
            .w_full()
            .h(px(TIME_LINE_H))
            .rounded(px(TIME_LINE_H / 2.))
            .bg(p.border)
            .child(div().h_full().w(px(INNER_W * left)).rounded(px(TIME_LINE_H / 2.)).bg(p.muted));
        let answer = |id: &'static str, label: Tr, allow: bool, cx: &mut Context<Self>| {
            let click = ui::cbk(cx, move |view: &mut Self, _, _| view.answer_card(allow));
            ui::button(id, p, lang.tr(label), BtnKind::Secondary, None, click).flex_1().min_w(px(0.))
        };
        // Both look the same, so neither is suggested.
        let buttons = div()
            .w_full()
            .flex()
            .gap(px(8.))
            .child(answer("agent-card-deny", Tr::AgentConfirmDeny, false, cx))
            .child(answer("agent-card-allow", Tr::GeneralAllow, true, cx));
        div().flex_none().w_full().flex().flex_col().gap(px(12.)).child(line).child(buttons)
    }
}

fn placed(card: Div) -> Div {
    div().absolute().left_0().right_0().bottom(px(CARD_BOTTOM)).flex().justify_center().child(card)
}

fn head(p: &Palette, lang: Lang, card: &Card) -> Div {
    let from = text(fmt::agent_confirm_from(lang, &card.agent), tx(13.), FontWeight::NORMAL, p.text);
    let note = text(lang.tr(Tr::AgentConfirmNameNote), tx(12.), FontWeight::NORMAL, p.muted);
    div()
        .flex_none()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(4.))
        .child(text(lang.tr(Tr::AgentConfirmTitle), tx(14.), FontWeight::BOLD, p.text).w_full().line_height(px(22.)))
        .child(
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(1.))
                .child(from.w_full().line_height(px(LINE_H)).truncate())
                .child(note.w_full().line_height(px(18.))),
        )
}

/// Short values share a line; otherwise the new one goes below the old one.
fn change_rows(p: &Palette, lang: Lang, change: &SettingChange) -> Div {
    let label = text(setting_label(lang, change.setting), tx(12.), FontWeight::NORMAL, p.muted);
    let (old, new) =
        (setting_value(lang, change.setting, &change.old), setting_value(lang, change.setting, &change.new));
    let width = ui::text_width(&old, 13., FontWeight::NORMAL) + ui::text_width(&new, 13., FontWeight::MEDIUM);
    let one_line = width + ARROW + 2. * VALUE_GAP <= CHANGE_W;
    let old = text(old, tx(13.), FontWeight::NORMAL, p.muted).line_height(px(LINE_H));
    let new = text(new, tx(13.), FontWeight::MEDIUM, p.text).flex_1().min_w(px(0.)).line_height(px(LINE_H));
    let arrow =
        div().flex_none().h(px(LINE_H)).flex().items_center().child(ui::icon(Ic::ArrowRight, tx(ARROW), p.text));
    let values = div().w_full().flex().items_start().gap(px(VALUE_GAP));
    let rows = div().w_full().flex().flex_col().gap(px(3.)).child(label.w_full().line_height(px(18.)));
    if one_line {
        rows.child(values.child(old.flex_none()).child(arrow).child(new))
    } else {
        rows.child(old.w_full()).child(values.child(arrow).child(new))
    }
}

fn outcome(p: &Palette, lang: Lang, phase: Phase) -> Div {
    let (glyph, message) = match phase {
        Phase::NotSaved => (Ic::Alert, Tr::ModelsSaveFailed),
        Phase::Changed | Phase::Asking { .. } => (Ic::Check, Tr::AgentConfirmChanged),
    };
    let message = text(lang.tr(message), tx(14.), FontWeight::MEDIUM, p.text).min_w(px(0.)).line_height(px(LINE_H));
    HudView::window_surface(p, CARD_W, &Regions::default()).py(px(16.)).child(
        div()
            .w_full()
            .flex()
            .items_center()
            .justify_center()
            .gap(px(VALUE_GAP))
            .child(ui::icon(glyph, tx(18.), p.text).flex_none())
            .child(message),
    )
}

#[cfg(all(test, feature = "screenshots"))]
mod tests;
