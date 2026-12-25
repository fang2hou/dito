//! The words the user corrected in dictated text, waiting to be added or ignored
//! (`design:settings/wordbook/suggestions`).

use std::sync::Arc;
use std::time::Duration;

use dito_core::i18n::Tr;
use dito_core::wordbook_learn::LearnedCandidate;
use gpui_kit::prelude::*;
use gpui_kit::*;

use super::{Failure, WordbookPage, off_main};
use crate::assets::Ic;
use crate::services::SuggestedWord;
use crate::settings::page_query::QueryPage;
use crate::settings::{Ctx, content_width};
use crate::state::AppState;
use crate::timefmt::now;
use crate::ui::{self, BtnKind, Edge, cbk, edge_fade, text};

const PAGE_GAP: f32 = 20.;
const PADDING_X: f32 = 24.;
const PADDING_TOP: f32 = 16.;
const TITLE_H: f32 = 22.;
const TITLE_GAP: f32 = 4.;
const MAX_LIST_H: f32 = 230.;
const FADE: f32 = 20.;
const ROW_PADDING: f32 = 8.;
const WORDS_H: f32 = 22.;
const KNOWN_H: f32 = 19.;
const DIVIDER: f32 = 1.;
const BUTTON_GAP: f32 = 10.;
const WORDS_TO_BUTTONS: f32 = 16.;
const ARROW: f32 = 16.;
const ARROW_GAP: f32 = 10.;

#[derive(Default)]
pub(super) struct Suggestions {
    rows: Vec<Row>,
    scroll: ScrollHandle,
}

struct Row {
    suggested: SuggestedWord,
    /// Whether an add is being written, so a second press adds nothing.
    adding: bool,
    leaving: Option<Leaving>,
}

/// How a row that is no longer suggested goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Leaving {
    Folding,
    /// It was among the last ones, so it stays as it is in the card that folds.
    WithCard,
}

impl Row {
    fn term(&self) -> &str {
        &self.suggested.word.term
    }

    fn height(&self) -> f32 {
        let words = if self.suggested.known { WORDS_H + KNOWN_H } else { ui::CONTROL_H };
        ROW_PADDING * 2. + words
    }
}

impl Suggestions {
    fn waiting(&mut self, term: &str) -> Option<&mut Row> {
        self.rows.iter_mut().find(|row| row.leaving.is_none() && row.term() == term)
    }

    /// Takes over what is suggested now. A row that is not any more keeps its place while it folds; the terms of the
    /// rows that begin to are returned.
    fn sync(&mut self, suggested: &[SuggestedWord]) -> Vec<String> {
        let leaving = if suggested.is_empty() { Leaving::WithCard } else { Leaving::Folding };
        let mut rows: Vec<Row> = suggested
            .iter()
            .map(|suggested| Row {
                suggested: suggested.clone(),
                adding: self.waiting(&suggested.word.term).is_some_and(|row| row.adding),
                leaving: None,
            })
            .collect();
        let mut left = Vec::new();
        for (index, mut row) in std::mem::take(&mut self.rows).into_iter().enumerate() {
            if rows.iter().any(|kept| kept.term() == row.term()) {
                continue;
            }
            if row.leaving.is_none() {
                left.push(row.term().to_owned());
                row.leaving = Some(leaving);
            }
            rows.insert(index.min(rows.len()), row);
        }
        self.rows = rows;
        left
    }

    fn is_leaving(&self) -> bool {
        self.rows.iter().all(|row| row.leaving.is_some())
    }

    #[cfg(feature = "screenshots")]
    pub(super) fn terms(&self) -> Vec<String> {
        self.rows.iter().filter(|row| row.leaving.is_none()).map(|row| row.term().to_owned()).collect()
    }
}

/// Folds over 180 ms, or fades in 80 ms with Reduce Motion.
#[derive(Clone, Copy)]
struct Fold {
    ms: u64,
    keeps_height: bool,
}

impl Fold {
    fn new() -> Self {
        let reduced = ui::Motion::system().is_reduced();
        Self { ms: if reduced { 80 } else { 180 }, keeps_height: reduced }
    }

    /// The share of the height and the opacity to draw.
    fn sample(self, id: impl Into<ElementId>, shown: bool, window: &Window) -> (f32, f32) {
        let (value, moving) = ui::fade_value(&id.into(), f32::from(shown), self.ms);
        if moving {
            window.request_animation_frame();
        }
        (if self.keeps_height { f32::from(value > 0.) } else { value }, value)
    }
}

impl WordbookPage {
    /// A word that arrives while the page is open is seen there and then.
    pub(super) fn watch_suggestions(st: &Arc<AppState>, cx: &mut Context<Self>) {
        ui::observe(st.dictation.suggestions().subscribe(), cx, |this: &mut Self, _, cx| {
            if this.words.is_active() {
                this.st.dictation.suggestions().mark_seen();
                this.changed(cx);
            }
        });
    }

    pub(super) fn sync_suggestions(&mut self, cx: &mut Context<Self>) {
        let left = self.suggestions.sync(&self.words.data.suggested);
        if left.is_empty() {
            return;
        }
        cx.notify();
        let fold = Duration::from_millis(Fold::new().ms);
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(fold).await;
            let _ = this.update(cx, |this, cx| {
                this.suggestions
                    .rows
                    .retain(|row| row.leaving.is_none() || !left.iter().any(|term| term == row.term()));
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn add_suggestion(&mut self, term: &str, cx: &mut Context<Self>) {
        let Some(row) = self.suggestions.waiting(term).filter(|row| !row.adding) else { return };
        row.adding = true;
        let word = row.suggested.word.clone();
        let st = self.st.clone();
        cx.spawn(async move |this, cx| {
            let (store, suggestions) = (st.store.clone(), st.dictation.suggestions().clone());
            let term = word.term.clone();
            let added = off_main(&st, move || Ok(suggestions.add(&store, &word, now())?)).await;
            let _ = this.update(cx, |this, cx| match added {
                Ok(()) => {
                    this.succeeded(cx);
                    this.changed(cx);
                }
                Err(e) => {
                    if let Some(row) = this.suggestions.waiting(&term) {
                        row.adding = false;
                    }
                    this.failed(Failure::Add, &e, cx);
                }
            });
        })
        .detach();
    }

    pub(super) fn ignore_suggestion(&mut self, term: &str) {
        if self.suggestions.waiting(term).is_some_and(|row| !row.adding) {
            self.st.dictation.suggestions().ignore(term);
        }
    }

    pub(super) fn suggestions_card(&self, c: &Ctx, window: &Window, cx: &mut Context<Self>) -> Option<Div> {
        let rows = &self.suggestions.rows;
        if rows.is_empty() {
            return None;
        }
        let p = c.p;
        let fold = Fold::new();
        let (share, opacity) = fold.sample("wordbook-suggestions-fold", !self.suggestions.is_leaving(), window);
        let mut list_h = 0.;
        let mut list = div().w_full().flex().flex_col();
        for (index, row) in rows.iter().enumerate() {
            let id = ElementId::from((ElementId::from("wordbook-suggestion"), SharedString::new(row.term())));
            let stays = row.leaving != Some(Leaving::Folding);
            let (share, opacity) = fold.sample(ElementId::from((id.clone(), "fold")), stays, window);
            let last = index + 1 == rows.len();
            let height = (row.height() + if last { 0. } else { DIVIDER }) * share;
            list_h += height;
            let content = self.suggestion_row(c, &id, row, window, cx).h(px(row.height()));
            list = list.child(
                div()
                    .w_full()
                    .h(px(height))
                    .flex_none()
                    .overflow_hidden()
                    .opacity(opacity)
                    .child(content)
                    .when(!last, |row| row.child(div().w_full().h(px(DIVIDER)).bg(p.border))),
            );
        }
        let viewport_h = list_h.min(MAX_LIST_H);
        let max_scroll = list_h - viewport_h;
        let scrolled = (-f32::from(self.suggestions.scroll.offset().y)).clamp(0., max_scroll);
        let (top, bottom) = ((scrolled / FADE).min(1.), ((max_scroll - scrolled) / FADE).min(1.));
        let on_scroll = cx.listener(|_, _: &ScrollEvent, _, cx| cx.notify());
        let viewport = div()
            .relative()
            .flex_none()
            .w_full()
            .h(px(viewport_h))
            .child(
                div()
                    .id("wordbook-suggestions")
                    .size_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.suggestions.scroll)
                    .on_scroll(on_scroll)
                    .child(list),
            )
            .when(top > 0.001, |d| d.child(edge_fade(Edge::Top, p.card, FADE, 0.).opacity(top)))
            .when(bottom > 0.001, |d| d.child(edge_fade(Edge::Bottom, p.card, FADE, 0.).opacity(bottom)));
        // A row brings its own space below; a list cut off at its full height does not.
        let padding_bottom = if max_scroll > 0. { PADDING_TOP } else { ROW_PADDING };
        let card_h = 2. + PADDING_TOP + TITLE_H + TITLE_GAP + viewport_h + padding_bottom;
        let card = ui::card(&p)
            .h(px(card_h))
            .px(px(PADDING_X))
            .pt(px(PADDING_TOP))
            .gap(px(TITLE_GAP))
            .child(text(c.t(Tr::WordbookSuggestTitle), 14., FontWeight::MEDIUM, p.text).line_height(px(TITLE_H)))
            .child(viewport);
        Some(
            div()
                .w_full()
                .h(px(card_h * share))
                .mt(px(-PAGE_GAP * (1. - share)))
                .flex_none()
                .overflow_hidden()
                .opacity(opacity)
                .child(card),
        )
    }

    fn suggestion_row(&self, c: &Ctx, id: &ElementId, row: &Row, window: &Window, cx: &mut Context<Self>) -> Div {
        let p = &c.p;
        let (ignore, add) = (c.t(Tr::WordbookSuggestIgnore), c.t(Tr::WordbookAdd));
        let button_w = |label: &str| ui::text_width(label, 13., FontWeight::MEDIUM) + 2. * 16. + 2.;
        let buttons_w = button_w(&ignore) + BUTTON_GAP + button_w(&add);
        let words_w = content_width(window) - 2. - 2. * PADDING_X - WORDS_TO_BUTTONS - buttons_w;
        let term = SharedString::new(row.term());
        let on_ignore = cbk(cx, {
            let term = term.clone();
            move |this: &mut Self, _, _| this.ignore_suggestion(&term)
        });
        let on_add = cbk(cx, move |this: &mut Self, _, cx| this.add_suggestion(&term, cx));
        let button_id = |name: &'static str| ElementId::from((id.clone(), name));
        div()
            .w_full()
            .flex()
            .items_center()
            .gap(px(WORDS_TO_BUTTONS))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .child(suggested_words(c, id, &row.suggested.word, words_w))
                    .when(row.suggested.known, |words| {
                        words.child(ui::muted12(p, c.t(Tr::WordbookSuggestKnown)).line_height(px(KNOWN_H)).truncate())
                    }),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .gap(px(BUTTON_GAP))
                    .child(ui::button(button_id("ignore"), p, &ignore, BtnKind::Secondary, None, on_ignore))
                    .child(ui::button(button_id("add"), p, &add, BtnKind::Outline, None, on_add)),
            )
    }
}

/// What was heard, an arrow and the corrected word on one line. Both words give way when they do not fit in `width`,
/// and the tooltip shows them in full.
fn suggested_words(c: &Ctx, id: &ElementId, word: &LearnedCandidate, width: f32) -> Stateful<Div> {
    let p = &c.p;
    let heard_w = word
        .spoken_form
        .as_deref()
        .map_or(0., |heard| ui::text_width(heard, 13., FontWeight::NORMAL) + 2. * ARROW_GAP + ARROW);
    let cut = heard_w + ui::text_width(&word.term, 14., FontWeight::MEDIUM) > width;
    let id = ElementId::from((id.clone(), "words"));
    let line = div()
        .id(id.clone())
        .relative()
        .w_full()
        .h(px(WORDS_H))
        .flex()
        .items_center()
        .gap(px(ARROW_GAP))
        .children(word.spoken_form.clone().map(|heard| {
            text(heard, 13., FontWeight::NORMAL, p.muted).line_height(px(WORDS_H)).min_w(px(0.)).truncate()
        }))
        .when(word.spoken_form.is_some(), |line| line.child(ui::icon(Ic::ArrowRight, ARROW, p.muted)))
        .child(
            text(word.term.clone(), 14., FontWeight::MEDIUM, p.text).line_height(px(WORDS_H)).min_w(px(0.)).truncate(),
        );
    if !cut {
        return line;
    }
    let full = match &word.spoken_form {
        Some(heard) => format!("{heard} \u{2192} {}", word.term),
        None => word.term.clone(),
    };
    ui::tip_label(id.clone(), full.into());
    line.on_hover(ui::hover_tracker(id.clone())).child(ui::tip_above(p, &id))
}

#[cfg(all(test, feature = "screenshots"))]
mod tests {
    use dito_core::i18n::Lang;
    use dito_core::store::WordbookEntry;
    use dito_core::wordbook_learn::LearnedCandidate;

    use super::{Leaving, Suggestions};
    use crate::app_shell::NavHost;
    use crate::dev::test_app::wait_until;
    use crate::services::SuggestedWord;
    use crate::settings::shell::test_rig::SettingsRig;
    use crate::settings::{Ctx, Page};

    fn heard(term: &str, form: &str) -> LearnedCandidate {
        LearnedCandidate { term: term.into(), spoken_form: Some(form.into()), lang: Some(Lang::En), seen_count: 1 }
    }

    fn suggest(rig: &SettingsRig, words: Vec<LearnedCandidate>) {
        rig.state().dictation.suggestions().record(words);
    }

    fn wait_for_rows(rig: &mut SettingsRig, expected: &[&str]) {
        wait_until(&format!("{expected:?} are listed"), || rig.wordbook(|page, _, _| page.suggested() == expected));
    }

    fn has_dot(rig: &mut SettingsRig) -> bool {
        rig.update(|settings, _, cx| {
            settings.nav_badge(Page::Wordbook, &Ctx::new(settings.chrome().st(), cx).p).is_some()
        })
    }

    #[test]
    fn a_suggestion_shows_a_dot_until_the_page_is_opened_and_none_while_it_is_open() {
        let mut rig = SettingsRig::open(Page::General);
        assert!(!has_dot(&mut rig));
        suggest(&rig, vec![heard("Northwind", "north wind")]);
        assert!(has_dot(&mut rig));
        rig.show(Page::Wordbook);
        wait_for_rows(&mut rig, &["Northwind"]);
        rig.show(Page::General);
        assert!(!has_dot(&mut rig), "opening the page cleared it");

        rig.show(Page::Wordbook);
        suggest(&rig, vec![heard("1on1", "one on one")]);
        wait_for_rows(&mut rig, &["1on1", "Northwind"]);
        rig.show(Page::General);
        assert!(!has_dot(&mut rig), "a word that arrived on the open page was seen there");
    }

    #[test]
    fn adding_writes_the_word_with_what_was_heard_and_ignoring_writes_nothing() {
        let mut rig = SettingsRig::open(Page::Wordbook);
        suggest(&rig, vec![heard("Northwind", "north wind"), heard("1on1", "one on one")]);
        wait_for_rows(&mut rig, &["1on1", "Northwind"]);
        rig.wordbook(|page, _, cx| {
            page.add_suggestion("1on1", cx);
            page.add_suggestion("1on1", cx);
        });
        wait_for_rows(&mut rig, &["Northwind"]);
        wait_until("the word joins the list", || rig.wordbook(|page, _, _| page.listed().contains(&"1on1".to_owned())));
        rig.wordbook(|page, _, _| page.ignore_suggestion("Northwind"));
        wait_for_rows(&mut rig, &[]);
        let wordbook = rig.state().store.wordbook_entries(None).unwrap();
        let added = WordbookEntry { term: "1on1".into(), spoken: vec!["one on one".into()], lang: Some(Lang::En) };
        assert!(wordbook.contains(&added));
        assert!(!wordbook.iter().any(|entry| entry.term == "Northwind"));
    }

    #[test]
    fn switching_off_empties_the_list_and_takes_the_dot() {
        let mut rig = SettingsRig::open(Page::Wordbook);
        suggest(&rig, vec![heard("Northwind", "north wind")]);
        wait_for_rows(&mut rig, &["Northwind"]);
        rig.show(Page::General);
        suggest(&rig, vec![heard("1on1", "one on one")]);
        assert!(has_dot(&mut rig));
        rig.state().cfg.update(|c| c.wordbook_suggestions = false).unwrap();
        wait_until("the dot is gone", || !has_dot(&mut rig));
        rig.show(Page::Wordbook);
        wait_until("the page is loaded", || rig.wordbook(|page, _, _| !page.listed().is_empty()));
        assert!(rig.wordbook(|page, _, _| page.suggested().is_empty()));
    }

    #[test]
    fn a_row_that_leaves_keeps_its_place_and_the_last_ones_leave_with_the_card() {
        let word = |term: &str| SuggestedWord { word: heard(term, "form"), known: false };
        let mut list = Suggestions::default();
        assert!(list.sync(&["A1", "B2", "C3"].map(word)).is_empty());
        assert_eq!(list.sync(&["A1", "C3"].map(word)), ["B2"]);
        let rows: Vec<_> = list.rows.iter().map(|row| (row.term(), row.leaving)).collect();
        assert_eq!(rows, [("A1", None), ("B2", Some(Leaving::Folding)), ("C3", None)]);
        assert!(!list.is_leaving());
        assert_eq!(list.sync(&[]), ["A1", "C3"], "a row already folding is not started again");
        assert!(list.is_leaving());
        assert!(list.rows[0].leaving == Some(Leaving::WithCard));
    }
}
