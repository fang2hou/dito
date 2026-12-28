//! The confirmation card (`design:hud/agent-confirm`): what an agent wants to change, above the place of the capsule.
//! `Confirmations` in `dito_core` decides when it comes and goes; this draws it and sends the click back.
//!
//! Only the mouse answers it, and never in the first moments: a click meant for something the card covered must not
//! allow anything.

use std::cell::RefCell;
use std::collections::HashSet;
use std::ops::Range;
use std::rc::Rc;
use std::time::{Duration, Instant};

use dito_core::agents::{
    ANSWER_TIME, Card, Change, Consequence, Difference, Line, Phase, PromptChange, Recording, SettingChange,
    SpeechModel,
};
use dito_core::i18n::{Lang, Tr, fmt};
use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::assets::Ic;
use crate::hud::{px, tx};
use crate::theme::Palette;
use crate::ui::{self, BtnKind, BtnSize, Motion, ScrollExtent, text};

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
const BOX_INSET: f32 = 4.;
const CHANGE_W: f32 = INNER_W - 2. * CHANGES_PAD;
const ARROW: f32 = 14.;
const VALUE_GAP: f32 = 8.;
const LINE_H: f32 = 20.;
const SMALL_LINE_H: f32 = 18.;
const SIGN_W: f32 = 14.;
const EXAMPLES_GAP: f32 = 6.;
const FOOTER_H: f32 = 29.;
const TIME_LINE_H: f32 = 2.;

const CLICKS_IGNORED: Duration = Duration::from_millis(600);
const FADE: Duration = Duration::from_millis(120);

/// Between two rows of a prompt.
const ROWS_GAP: f32 = 4.;
const ROWS_PAD: f32 = 10. - BOX_INSET;

type Rows = Rc<RefCell<Vec<Range<Pixels>>>>;
type Regions = Rc<RefCell<Vec<Bounds<Pixels>>>>;

/// What decides how much of the changes the last frame could show.
#[derive(Clone, Copy, PartialEq)]
struct Layout {
    room: f32,
    compact: bool,
    counts_lines: bool,
}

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
    laid_out: Option<Layout>,
    /// Since when the card is on the screen as it is now.
    shown: Option<Instant>,
    /// Where the last frame had it in the window.
    place: Option<Bounds<Pixels>>,
    /// The mouse button went down on the card after the first moments.
    pressed: bool,
    /// Of a prompt; empty for settings.
    difference: Difference,
    /// Where the rows of the difference are in the list. The first frame measures them, and later ones draw only those
    /// near the part in view, because a prompt can have thousands.
    rows: Rows,
    scroll: ScrollHandle,
    /// The card's bounds in the last frame, which the pointer poll reads.
    regions: Regions,
    /// From the card's bottom edge to the highest place its top edge may reach.
    room: f32,
    time_tick: Option<i32>,
    /// How many lines the last frame had below its lower edge.
    below: usize,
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
            difference: Difference::default(),
            rows: Rows::default(),
            scroll: ScrollHandle::new(),
            regions: Regions::default(),
            room: CARD_MAX_H,
            time_tick: None,
            below: 0,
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
        // The message about a stop leaves every click to the app below it.
        let clickable = !self.card.as_ref().is_some_and(|card| card.change == Change::RecordingStopped);
        self.drawn && clickable && self.regions.borrow().iter().any(|region| region.contains(&point(px(x), px(y))))
    }

    /// The outcome over the question it answers, from 0 to 1.
    fn fade(&self) -> f32 {
        (self.outcome_since.elapsed().as_secs_f32() / FADE.as_secs_f32()).min(1.)
    }

    /// How many lines of a prompt are not fully shown below, a folded stretch as one.
    fn lines_below(&self) -> usize {
        let end = self.in_view().end + px(0.5);
        let rows = difference_rows(&self.difference);
        let places = self.rows.borrow();
        rows.iter().zip(places.iter()).filter(|(row, place)| matches!(row, Row::Line(_)) && place.end > end).count()
    }

    /// The part of the list that is in view. A hard scroll goes past the end until the next layout limits it.
    fn in_view(&self) -> Range<Pixels> {
        let start = (-self.scroll.offset().y).clamp(px(0.), self.scroll.max_offset().y);
        start..start + self.scroll.bounds().size.height
    }

    /// Whether a row is drawn. One more card above and below leaves no gap when a scroll goes far.
    fn is_near(&self, place: &Range<Pixels>) -> bool {
        let view = self.in_view();
        place.end >= view.start - px(CARD_MAX_H) && place.start <= view.end + px(CARD_MAX_H)
    }

    /// Follows what the last frame measured. `false` when the screen has no room for the card.
    fn fit(&mut self) -> bool {
        let layout = Layout { room: self.room, compact: self.compact, counts_lines: self.lines_below() > 0 };
        if self.laid_out.replace(layout) != Some(layout) {
            return true;
        }
        let cut = self.scroll.max_offset().y > px(0.) && self.scroll.bounds().size.height < px(LEAST_IN_VIEW);
        if cut && self.compact {
            return false;
        }
        self.compact |= cut;
        if !cut && !std::mem::replace(&mut self.fits, true) {
            self.show_first_change();
        }
        self.fits = !cut;
        true
    }

    /// The lines before the first change of a prompt can be long.
    fn show_first_change(&self) {
        let changed = |row: &Row| matches!(row, Row::Line(Line::Removed(_) | Line::Added(_)));
        let Some(first) = difference_rows(&self.difference).iter().position(changed) else { return };
        let Some(place) = self.rows.borrow().get(first).cloned() else { return };
        if place.end > self.in_view().end {
            self.scroll.set_offset(point(px(0.), -place.start.min(self.scroll.max_offset().y)));
        }
    }

    /// Whether the card looks different than in the last frame.
    pub(super) fn advance(&mut self) -> bool {
        if self.asked.is_some() || self.stands && !self.fits {
            return true;
        }
        let tick = self.card.as_ref().and_then(|card| match card.phase {
            Phase::Asking { until } => Some((time_left(until) * INNER_W * 2.).round() as i32),
            _ => None,
        });
        let below = self.lines_below();
        let counted = std::mem::replace(&mut self.below, below) != below;
        std::mem::replace(&mut self.time_tick, tick) != tick || counted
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
            let difference = match card.as_ref().map(|card| &card.change) {
                Some(Change::Prompt(change)) => change.difference(),
                _ => Difference::default(),
            };
            self.card = CardUi { card, difference, closed, ..CardUi::default() };
        } else {
            let before = std::mem::replace(&mut self.card.card, card);
            if self.card.card.as_ref().is_some_and(|card| card.phase != Phase::Starting) {
                self.card.asked = before;
                self.card.outcome_since = Instant::now();
            }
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
        if matches!(card.phase, Phase::Asking { .. } | Phase::Starting) {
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
        self.card.fits = true;
        self.card.drawn = self.card.stands;
        let opacity = if layers.is_empty() { f32::from(self.card.stands) } else { fade };
        layers.push(placed(outcome(p, lang, &card, &self.card.regions)).opacity(opacity));
        layers
    }

    fn question(&self, p: &Palette, lang: Lang, card: &Card, cx: &mut Context<Self>) -> Div {
        let now = cx.background_executor().clone();
        Self::window_surface(p, CARD_W, &self.card.regions)
            .max_h(px(self.card.room))
            .occlude()
            .on_mouse_down(MouseButton::Left, cx.listener(move |view, _, _, _| view.press_card(now.now())))
            .child(head(p, lang, card))
            .child(match &card.change {
                Change::Settings(changes) => {
                    let changes = changes.iter().map(|change| change_rows(p, lang, change)).collect();
                    self.facts(p, lang, changes, &card.consequences, cx)
                }
                Change::Recording(recording) => {
                    self.facts(p, lang, self.recording_rows(p, lang, recording), &card.consequences, cx)
                }
                Change::RecordingStopped => div(),
                Change::Prompt(change) => self.prompt(p, lang, change, cx),
            })
            .child(self.answers(p, lang, card, cx))
    }

    /// The changes are the part that gives way when the card would get too high. The user is asked because of the servers
    /// their content goes to, so these never scroll out of view.
    fn facts(
        &self,
        p: &Palette,
        lang: Lang,
        rows: Vec<Div>,
        consequences: &[Consequence],
        cx: &mut Context<Self>,
    ) -> Div {
        let changes = rows.into_iter().map(|row| row.flex_none());
        let changes = column().gap(px(CHANGES_PAD)).py(px(CHANGES_PAD - BOX_INSET)).children(changes);
        let boxed = |list: Div| changes_box(p, list, [CHANGES_PAD; 2]);
        let lines = |consequences: Vec<&Consequence>| {
            let lines = consequences.iter().map(|consequence| note(p, consequence.text(lang)));
            (!consequences.is_empty()).then(|| column().flex_none().gap(px(4.)).children(lines))
        };
        let mut servers = HashSet::new();
        let (stay, scroll): (Vec<_>, Vec<_>) = consequences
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

    fn recording_rows(&self, p: &Palette, lang: Lang, recording: &Recording) -> Vec<Div> {
        let value = |value: String| text(value, tx(13.), FontWeight::MEDIUM, p.text).w_full().line_height(px(LINE_H));
        let fact = |label: Tr, values: Vec<Div>| {
            let label = text(lang.tr(label), tx(12.), FontWeight::NORMAL, p.muted);
            column().gap(px(3.)).child(label.w_full().line_height(px(SMALL_LINE_H))).children(values)
        };
        let sources = [
            (recording.sources.system, Tr::TranscriptionSourceSystemTip),
            (recording.sources.microphone, Tr::TranscriptionSourceMicTip),
        ];
        let sources = sources.into_iter().filter(|(on, _)| *on).map(|(_, name)| value(lang.tr(name).to_owned()));
        let model = match &recording.speech_model {
            SpeechModel::Cloud(name) => fmt::status_cloud_model(lang, name),
            SpeechModel::Local(id) => {
                let name = self.st.models.spec(id).map_or_else(|| id.clone(), |spec| spec.name.clone());
                fmt::status_local_model(lang, &name)
            }
        };
        let title = recording.title.clone();
        let title = title.map(|title| fact(Tr::TranscriptionTitlePlaceholder, vec![value(title).truncate()]));
        let sources = fact(Tr::AgentConfirmRecordSources, sources.collect());
        let model = fact(Tr::GeneralSpeechRecognition, vec![value(model)]);
        [sources, model].into_iter().chain(title).collect()
    }

    /// Its lines scroll below its name.
    fn prompt(&self, p: &Palette, lang: Lang, change: &PromptChange, cx: &mut Context<Self>) -> Div {
        let shown = &self.card.difference;
        let name = text(ui::prompt_name(lang, &change.prompt), tx(13.), FontWeight::MEDIUM, p.text);
        let count = text(line_count(lang, shown), tx(12.), FontWeight::NORMAL, p.muted);
        let head = column()
            .flex_none()
            .gap(px(1.))
            .child(name.w_full().line_height(px(LINE_H)))
            .child(count.w_full().line_height(px(SMALL_LINE_H)));
        let undo = change.undo.then(|| note(p, lang.tr(Tr::AgentConfirmUndoNote).to_owned()).flex_none());
        let (scrolled, below) = if self.card.compact { (undo, None) } else { (None, undo) };
        let list = column()
            .gap(px(ROWS_GAP))
            .py(px(ROWS_PAD))
            .child(self.rows(p, lang))
            .children(scrolled.map(|note| note.pt(px(EXAMPLES_GAP))));
        let more = self.card.lines_below();
        let footer = (more > 0).then(|| {
            let label =
                text(fmt::agent_confirm_lines_more(lang, &more.to_string()), tx(12.), FontWeight::NORMAL, p.muted);
            div()
                .flex_none()
                .w_full()
                .h(px(FOOTER_H))
                .border_t_1()
                .border_color(p.border_strong)
                .flex()
                .items_center()
                .justify_center()
                .child(label.line_height(px(SMALL_LINE_H)))
        });
        let lines = changes_box(p, self.scrolling(p, list, cx), [8., 14.]).children(footer);
        let lines = column().gap(px(8.)).child(head).child(lines);
        column().gap(px(CARD_GAP)).child(lines).children(below)
    }

    fn rows(&self, p: &Palette, lang: Lang) -> Div {
        let rows = difference_rows(&self.card.difference).into_iter();
        let draw = |row: Row| match row {
            Row::Line(line) => line_row(p, lang, line),
            Row::ExamplesTitle => {
                let title = text(lang.tr(Tr::AgentConfirmExamples), tx(12.), FontWeight::MEDIUM, p.text);
                title.flex_none().w_full().pt(px(EXAMPLES_GAP)).line_height(px(SMALL_LINE_H))
            }
        };
        let places = self.card.rows.borrow();
        let Some(last) = places.last() else {
            let places = self.card.rows.clone();
            return column().flex_none().gap(px(ROWS_GAP)).children(rows.map(draw)).on_children_prepainted(
                move |rows, _, _| {
                    let Some(top) = rows.first().map(|row| row.top() - px(ROWS_PAD)) else { return };
                    *places.borrow_mut() = rows.iter().map(|row| row.top() - top..row.bottom() - top).collect();
                },
            );
        };
        let near = rows.zip(places.iter()).filter(|(_, place)| self.card.is_near(place));
        let near = near.map(|(row, place)| {
            div().absolute().top(place.start - px(ROWS_PAD)).left_0().right_0().flex().flex_col().child(draw(row))
        });
        div().relative().flex_none().w_full().h(last.end - px(ROWS_PAD)).children(near)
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
        column().relative().child(list).child(thumb)
    }

    fn answers(&self, p: &Palette, lang: Lang, card: &Card, cx: &mut Context<Self>) -> Div {
        let left = match card.phase {
            Phase::Asking { until } => time_left(until),
            _ => 0.,
        };
        let line = div()
            .w_full()
            .h(px(TIME_LINE_H))
            .rounded(px(TIME_LINE_H / 2.))
            .bg(p.border)
            .child(div().h_full().w(px(INNER_W * left)).rounded(px(TIME_LINE_H / 2.)).bg(p.muted));
        let answer = |id: &'static str, label: Tr, allow: bool, cx: &mut Context<Self>| {
            let label = lang.tr(label);
            let button = if card.phase == Phase::Starting {
                ui::disabled_button(id, p, label, BtnKind::Secondary, BtnSize::Regular, None, None)
            } else {
                let click = ui::cbk(cx, move |view: &mut Self, _, _| view.answer_card(allow));
                ui::button(id, p, label, BtnKind::Secondary, None, click)
            };
            button.flex_1().min_w(px(0.))
        };
        let allow =
            if matches!(card.change, Change::Recording(_)) { Tr::AgentConfirmRecordStart } else { Tr::GeneralAllow };
        // Both look the same, so neither is suggested.
        let buttons = div()
            .w_full()
            .flex()
            .gap(px(8.))
            .child(answer("agent-card-deny", Tr::AgentConfirmDeny, false, cx))
            .child(answer("agent-card-allow", allow, true, cx));
        div().flex_none().w_full().flex().flex_col().gap(px(12.)).child(line).child(buttons)
    }
}

fn placed(card: Div) -> Div {
    div().absolute().left_0().right_0().bottom(px(CARD_BOTTOM)).flex().justify_center().child(card)
}

fn column() -> Div {
    div().w_full().min_h(px(0.)).flex().flex_col()
}

/// What follows from a change.
fn note(p: &Palette, content: String) -> Div {
    text(content, tx(13.), FontWeight::NORMAL, p.text).w_full().line_height(px(LINE_H))
}

/// `sides` are its left and right padding.
fn changes_box(p: &Palette, list: Div, sides: [f32; 2]) -> Div {
    let [left, right] = sides;
    column().rounded(px(10.)).bg(p.seg).child(column().pl(px(left)).pr(px(right)).py(px(BOX_INSET)).child(list))
}

fn undoes(card: &Card) -> bool {
    matches!(&card.change, Change::Prompt(change) if change.undo)
}

fn requested_by(lang: Lang, agent: &str) -> String {
    if agent.is_empty() {
        lang.tr(Tr::AgentConfirmFromUnnamed).to_owned()
    } else {
        fmt::agent_confirm_from(lang, agent)
    }
}

fn head(p: &Palette, lang: Lang, card: &Card) -> Div {
    let named = !card.agent.is_empty();
    let from = text(requested_by(lang, &card.agent), tx(13.), FontWeight::NORMAL, p.text);
    let title = match card.change {
        Change::Recording(_) => Tr::AgentConfirmRecordTitle,
        _ if undoes(card) => Tr::AgentConfirmUndoTitle,
        _ => Tr::AgentConfirmTitle,
    };
    let note = text(lang.tr(Tr::AgentConfirmNameNote), tx(12.), FontWeight::NORMAL, p.muted);
    div()
        .flex_none()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(4.))
        .child(text(lang.tr(title), tx(14.), FontWeight::BOLD, p.text).w_full().line_height(px(22.)))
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

enum Row<'a> {
    Line(&'a Line),
    ExamplesTitle,
}

fn difference_rows(shown: &Difference) -> Vec<Row<'_>> {
    let title = (!shown.examples.is_empty()).then_some(Row::ExamplesTitle);
    shown.instruction.iter().map(Row::Line).chain(title).chain(shown.examples.iter().map(Row::Line)).collect()
}

fn line_count(lang: Lang, shown: &Difference) -> String {
    match (shown.added, shown.removed) {
        (added, 0) => fmt::agent_confirm_lines_added(lang, &added.to_string()),
        (0, removed) => fmt::agent_confirm_lines_removed(lang, &removed.to_string()),
        (added, removed) => fmt::agent_confirm_lines_changed(
            lang,
            fmt::AgentConfirmLinesChanged { added: &added.to_string(), removed: &removed.to_string() },
        ),
    }
}

/// The sign and the strike through say what happens to a line, so it does not depend on color.
fn line_row(p: &Palette, lang: Lang, line: &Line) -> Div {
    let (sign, content, color) = match line {
        Line::Removed(content) => ("−", content, p.muted),
        Line::Added(content) => ("＋", content, p.text),
        Line::Unchanged(content) => ("", content, p.muted),
        Line::Folded(count) => {
            let rule = || div().flex_1().h(px(1.)).bg(p.border_strong);
            let label = text(
                fmt::agent_confirm_lines_unchanged(lang, &count.to_string()),
                tx(12.),
                FontWeight::NORMAL,
                p.muted,
            );
            let label = label.flex_none().line_height(px(SMALL_LINE_H));
            let row = div().flex_none().w_full().flex().items_center().gap(px(8.));
            return row.child(rule()).child(label).child(rule());
        }
    };
    let sign = text(sign, tx(12.), FontWeight::MEDIUM, color).flex_none().w(px(SIGN_W)).line_height(px(SMALL_LINE_H));
    let content = text(content.clone(), tx(12.), FontWeight::NORMAL, color)
        .flex_1()
        .min_w(px(0.))
        .min_h(px(SMALL_LINE_H))
        .line_height(px(SMALL_LINE_H))
        .when(matches!(line, Line::Removed(_)), |content| content.line_through());
    div().flex_none().w_full().flex().items_start().gap(px(4.)).child(sign).child(content)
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

/// It keeps the clicks for itself: the second one of a double-click must not reach the app below. Only the message about
/// a stop, which nobody clicked for, lets them through.
fn outcome(p: &Palette, lang: Lang, card: &Card, regions: &Regions) -> Div {
    let stopped = card.change == Change::RecordingStopped;
    let done = match card.change {
        Change::Recording(_) => Tr::AgentConfirmRecordingStarted,
        Change::RecordingStopped => Tr::AgentConfirmRecordingStopped,
        _ if undoes(card) => Tr::AgentConfirmUndone,
        _ => Tr::AgentConfirmChanged,
    };
    let (glyph, message) = match &card.phase {
        Phase::NotSaved => (Ic::Alert, lang.tr(Tr::ModelsSaveFailed).to_owned()),
        Phase::NotRecorded(reason) => (Ic::Alert, ui::error_line(lang, reason)),
        Phase::Changed | Phase::Starting | Phase::Asking { .. } => (Ic::Check, lang.tr(done).to_owned()),
    };
    let message = text(message, tx(14.), FontWeight::MEDIUM, p.text).min_w(px(0.)).line_height(px(LINE_H));
    let from = stopped.then(|| {
        let from = text(requested_by(lang, &card.agent), tx(12.), FontWeight::NORMAL, p.muted);
        from.w_full().text_center().line_height(px(SMALL_LINE_H)).truncate()
    });
    HudView::window_surface(p, CARD_W, regions)
        .when(!stopped, |surface| surface.occlude())
        .py(px(16.))
        .gap(px(4.))
        .child(
            div()
                .w_full()
                .flex()
                .items_center()
                .justify_center()
                .gap(px(VALUE_GAP))
                .child(ui::icon(glyph, tx(18.), p.text).flex_none())
                .child(message),
        )
        .children(from)
}

#[cfg(all(test, feature = "screenshots"))]
mod tests;
