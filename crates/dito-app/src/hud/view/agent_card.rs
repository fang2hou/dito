//! The confirmation card (`design:hud/agent-confirm`): what an agent wants to change, above the place of the capsule.
//! `Confirmations` in `dito_core` decides when it comes and goes; this draws it and sends the click back.
//!
//! Only the mouse answers it, and never in the first moments: a click meant for something the card covered must not
//! allow anything.

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;
use std::time::{Duration, Instant};

use dito_core::agents::{ANSWER_TIME, Card, Consequence, Phase, SettingChange};
use dito_core::i18n::{Lang, Tr, fmt};
use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::assets::Ic;
use crate::hud::{px, tx};
use crate::theme::Palette;
use crate::ui::{self, BtnKind, Motion, ScrollExtent, text};

use super::HudView;
use super::layout::CARD_BOTTOM;

const CARD_W: f32 = 320.;
const CARD_MAX_H: f32 = 600.;
/// Two lines of a change with the space above them. With less in view the user could not tell what they allow.
const LEAST_IN_VIEW: f32 = 53.;
const CARD_GAP: f32 = 12.;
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
    /// The window is where the card belongs.
    stands: bool,
    /// Enough of the change is in view. Until then, or before the card stands, nothing of it shows.
    fits: bool,
    /// Only the servers stay beside the changes, and every other consequence scrolls with them.
    compact: bool,
    /// The room the last frame laid the card out in, and whether it was compact.
    laid_out: Option<(f32, bool)>,
    /// Since when the card is on the screen as it is now.
    shown: Option<Instant>,
    /// Where the last frame had it in the window.
    place: Option<Bounds<Pixels>>,
    /// The mouse button went down on the card after the first moments.
    pressed: bool,
    scroll: ScrollHandle,
    /// The card's bounds in the last frame, which the pointer poll reads.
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
            stands: false,
            fits: false,
            compact: false,
            laid_out: None,
            shown: None,
            place: None,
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
        let place = self.regions.borrow().first().copied();
        if self.drawn && (self.shown.is_none() || self.place != place) {
            self.place = place;
            self.shown = Some(now);
        }
    }

    pub(super) fn over(&self, x: f32, y: f32) -> bool {
        self.drawn && self.regions.borrow().iter().any(|region| region.contains(&point(px(x), px(y))))
    }

    /// The outcome over the question it answers, from 0 to 1.
    fn fade(&self) -> f32 {
        (self.outcome_since.elapsed().as_secs_f32() / FADE.as_secs_f32()).min(1.)
    }

    /// Follows what the last frame measured. `false` when the screen has no room for the card.
    fn fit(&mut self) -> bool {
        if self.laid_out == Some((self.room, self.compact)) {
            let cut = self.scroll.max_offset().y > px(0.) && self.scroll.bounds().size.height < px(LEAST_IN_VIEW);
            if cut && self.compact {
                return false;
            }
            self.fits = !cut;
            self.compact |= cut;
        }
        self.laid_out = Some((self.room, self.compact));
        true
    }

    /// Whether the card looks different than in the last frame.
    pub(super) fn advance(&mut self) -> bool {
        if self.asked.is_some() || self.stands && !self.fits {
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
            self.card = CardUi { card, closed, ..CardUi::default() };
        } else {
            self.card.asked = std::mem::replace(&mut self.card.card, card);
            self.card.outcome_since = Instant::now();
        }
        cx.notify();
    }

    pub(in crate::hud) fn card_id(&self) -> Option<u64> {
        self.card.card.as_ref().map(|card| card.id)
    }

    pub(in crate::hud) fn card_is_open(&self) -> bool {
        self.card.is_open()
    }

    /// Whatever the user was about to click before, they have not seen the card here yet.
    pub(in crate::hud) fn card_moved(&mut self) {
        self.card.shown = None;
        self.card.pressed = false;
    }

    /// How far above the window's bottom edge the open card ends, once a frame has measured it.
    pub(in crate::hud) fn card_top(&self) -> Option<f32> {
        self.card.card.as_ref()?;
        let heights = self.card.regions.borrow().iter().map(|region| f32::from(region.size.height)).reduce(f32::max);
        heights.map(|height| CARD_BOTTOM + height)
    }

    /// The window is in its place, with this much room for the card if the screen is known.
    pub(in crate::hud) fn card_stands(&mut self, room: Option<f32>, cx: &mut Context<Self>) {
        if !self.card.is_open() {
            return;
        }
        let room = room.unwrap_or(self.card.room).min(CARD_MAX_H);
        if !self.card.stands || self.card.room != room {
            self.card = CardUi { stands: true, fits: false, compact: false, room, ..std::mem::take(&mut self.card) };
            cx.notify();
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
        if matches!(card.phase, Phase::Asking { .. }) {
            if self.card.stands && !self.card.fit() {
                self.st.confirmations.cannot_show(card.id);
            }
            self.card.drawn = self.card.stands && self.card.fits;
            return vec![placed(self.question(p, lang, &card, cx)).opacity(f32::from(self.card.drawn))];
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
        layers.push(placed(outcome(p, lang, card.phase, &self.card.regions)).opacity(opacity));
        layers
    }

    fn question(&self, p: &Palette, lang: Lang, card: &Card, cx: &mut Context<Self>) -> Div {
        let now = cx.background_executor().clone();
        Self::window_surface(p, CARD_W, &self.card.regions)
            .max_h(px(self.card.room))
            .occlude()
            .on_mouse_down(MouseButton::Left, cx.listener(move |view, _, _, _| view.press_card(now.now())))
            .child(head(p, lang, card))
            .child(self.content(p, lang, card, cx))
            .child(self.answers(p, lang, card, cx))
    }

    /// The changes are the part that gives way when the card would get too high. The user is asked because of the servers
    /// their content goes to, so these never scroll out of view.
    fn content(&self, p: &Palette, lang: Lang, card: &Card, cx: &mut Context<Self>) -> Div {
        let column = || div().w_full().min_h(px(0.)).flex().flex_col();
        let changes = card.changes.iter().map(|change| change_rows(p, lang, change).flex_none());
        let changes = column().gap(px(CHANGES_PAD)).py(px(CHANGES_PAD - CHANGES_INSET)).children(changes);
        let boxed =
            |changes: Div| column().px(px(CHANGES_PAD)).py(px(CHANGES_INSET)).rounded(px(10.)).bg(p.seg).child(changes);
        let lines = |consequences: Vec<&Consequence>| {
            let lines = consequences.iter().map(|consequence| {
                text(consequence.text(lang), tx(13.), FontWeight::NORMAL, p.text).w_full().line_height(px(LINE_H))
            });
            (!consequences.is_empty()).then(|| column().flex_none().gap(px(4.)).children(lines))
        };
        let mut servers = HashSet::new();
        let (stay, scroll): (Vec<_>, Vec<_>) = card
            .consequences
            .iter()
            .partition(|consequence| !self.card.compact || consequence.host().is_some_and(|host| servers.insert(host)));
        let list = if self.card.compact {
            let list = column().gap(px(CARD_GAP)).child(boxed(changes).flex_none()).children(lines(scroll));
            self.scrolling(p, list, cx)
        } else {
            boxed(self.scrolling(p, changes, cx))
        };
        column().gap(px(CARD_GAP)).child(list).children(lines(stay))
    }

    fn scrolling(&self, p: &Palette, list: Div, cx: &mut Context<Self>) -> Div {
        let scroll = &self.card.scroll;
        let extent = ScrollExtent {
            viewport: f32::from(scroll.bounds().size.height),
            max: f32::from(scroll.max_offset().y),
            scrolled: -f32::from(scroll.offset().y),
        };
        let list = list
            .id("agent-card-changes")
            .overflow_y_scroll()
            .track_scroll(scroll)
            .on_scroll(cx.listener(|_, _: &ScrollEvent, _, cx| cx.notify()));
        let thumb = ui::overlay_thumb("agent-card-thumb", p, true, extent, 0.);
        div().relative().w_full().min_h(px(0.)).flex().flex_col().child(list).child(thumb)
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
    let named = !card.agent.is_empty();
    let from = if named {
        fmt::agent_confirm_from(lang, &card.agent)
    } else {
        lang.tr(Tr::AgentConfirmFromUnnamed).to_owned()
    };
    let from = text(from, tx(13.), FontWeight::NORMAL, p.text);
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
                .children(named.then(|| note.w_full().line_height(px(18.)))),
        )
}

/// Short values share a line; otherwise the new one goes below the old one.
fn change_rows(p: &Palette, lang: Lang, change: &SettingChange) -> Div {
    let label = text(ui::setting_label(lang, change.setting), tx(12.), FontWeight::NORMAL, p.muted);
    let (old, new) =
        (ui::setting_value(lang, change.setting, &change.old), ui::setting_value(lang, change.setting, &change.new));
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

/// It keeps the clicks for itself: the second one of a double-click must not reach the app below.
fn outcome(p: &Palette, lang: Lang, phase: Phase, regions: &Regions) -> Div {
    let (glyph, message) = match phase {
        Phase::NotSaved => (Ic::Alert, Tr::ModelsSaveFailed),
        Phase::Changed | Phase::Asking { .. } => (Ic::Check, Tr::AgentConfirmChanged),
    };
    let message = text(lang.tr(message), tx(14.), FontWeight::MEDIUM, p.text).min_w(px(0.)).line_height(px(LINE_H));
    HudView::window_surface(p, CARD_W, regions).occlude().py(px(16.)).child(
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
