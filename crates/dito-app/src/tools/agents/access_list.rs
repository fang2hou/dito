//! What agents did, as the core keeps it (`dito_core::agents::Access`).

use std::cell::Cell;
use std::rc::Rc;
use std::time::UNIX_EPOCH;

use dito_core::agents::{Access, Action, Outcome, PromptName, SettingChange};
use dito_core::i18n::{Lang, Tr, fmt};
use gpui_kit::prelude::*;
use gpui_kit::*;

use super::AgentsPage;
use super::view::{ROW_PAD_X, note};
use crate::settings::Ctx;
use crate::theme::Palette;
use crate::timefmt;
use crate::ui::{self, text};

const ROW_H: f32 = 40.;
const EMPTY_H: f32 = 78.;
const COLUMN_GAP: f32 = 16.;
const TIME_W: f32 = 44.;
const AGENT_W: f32 = 150.;
const SIZE: f32 = 13.;

impl AgentsPage {
    pub(super) fn recent_access(&self, c: &Ctx) -> [Div; 2] {
        let recent = self.recent.borrow();
        let utc_offset = dito_platform::local_utc_offset_secs();
        let list = if recent.is_empty() {
            ui::card(&c.p)
                .h(px(EMPTY_H))
                .items_center()
                .justify_center()
                .child(cell(c.t(Tr::AgentsRecentEmpty), c.p.muted))
        } else {
            let last = recent.len() - 1;
            ui::card(&c.p)
                .children(recent.iter().enumerate().map(|(i, access)| access_row(c, i, access, utc_offset, i == last)))
        };
        [list, note(c, c.t(Tr::AgentsRecentNote))]
    }
}

fn access_row(c: &Ctx, index: usize, access: &Access, utc_offset: i32, last: bool) -> Div {
    let p = &c.p;
    let at = access.at.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() as i64;
    let agent = cut_text(p, "agent", index, agent_name(c.lang, access));
    let action = cut_text(p, "action", index, action_text(c.lang, access));
    div()
        .w_full()
        .h(px(ROW_H))
        .px(px(ROW_PAD_X))
        .flex()
        .items_center()
        .gap(px(COLUMN_GAP))
        .child(cell(timefmt::hhmm(at, utc_offset), p.muted).w(px(TIME_W)).flex_none())
        .child(agent.w(px(AGENT_W)).flex_none())
        .child(action.flex_1().min_w(px(0.)))
        .children(outcome_cell(c, access.outcome))
        .when(!last, |row| row.border_b_1().border_color(p.border))
}

fn cell(words: impl Into<SharedString>, color: Hsla) -> Div {
    text(words, SIZE, FontWeight::NORMAL, color).line_height(px(20.))
}

pub(super) fn cell_id(column: &'static str, row: usize) -> ElementId {
    (column, row).into()
}

/// One line that ends in an ellipsis where its column ends. Only then does the tooltip have something to add.
fn cut_text(p: &Palette, column: &'static str, row: usize, words: impl Into<SharedString>) -> Stateful<Div> {
    let (id, words) = (cell_id(column, row), words.into());
    let is_cut = Rc::new(Cell::new(false));
    let (measured, hover) = (is_cut.clone(), ui::hover_tracker(id.clone()));
    let width = ui::text_width(&words, SIZE, FontWeight::NORMAL);
    ui::tip_label(id.clone(), words.clone());
    div()
        .id(id.clone())
        .debug_selector(|| format!("agents-access-{column}-{row}"))
        .relative()
        .on_hover(move |over, window, cx| hover(&(*over && is_cut.get()), window, cx))
        .child(cell(words, p.text).truncate())
        .child(
            canvas(move |bounds, _, _| measured.set(width > f32::from(bounds.size.width)), |_, (), _, _| {})
                .absolute()
                .inset_0(),
        )
        .child(ui::tip_above(p, &id))
}

fn outcome_cell(c: &Ctx, outcome: Outcome) -> Option<Div> {
    let label = match outcome {
        Outcome::Done { count: None } => return None,
        Outcome::Done { count: Some(count) } => {
            return Some(cell(fmt::agents_count(c.lang, &count.to_string()), c.p.text).flex_none());
        }
        Outcome::NoRight => Tr::AgentsResultNoRight,
        Outcome::Refused => Tr::AgentsResultDenied,
        Outcome::TimedOut => Tr::AgentsResultTimeout,
        Outcome::Cancelled => Tr::AgentsResultCancelled,
        Outcome::Busy => Tr::AgentsResultBusy,
    };
    Some(cell(c.t(label), c.p.muted).flex_none())
}

pub(super) fn agent_name(lang: Lang, access: &Access) -> String {
    if access.agent.is_empty() { lang.tr(Tr::AgentsNoName).to_owned() } else { access.agent.clone() }
}

/// The action, with its words or settings where it has some. Only a change that was made has values worth showing.
pub(super) fn action_text(lang: Lang, access: &Access) -> String {
    let done = matches!(access.outcome, Outcome::Done { .. });
    let name = |prompt: &Option<PromptName>| prompt.iter().map(|prompt| ui::prompt_name(lang, prompt)).collect();
    let (label, details) = match &access.action {
        Action::SearchHistory => (Tr::AgentsDidSearchHistory, Vec::new()),
        Action::ReadMeetings => (Tr::AgentsDidReadMeeting, Vec::new()),
        Action::GenerateText => (Tr::AgentsDidGenerate, Vec::new()),
        Action::AddWords(words) => (Tr::AgentsDidAddWords, if done { words.clone() } else { Vec::new() }),
        Action::ReadSettings | Action::ReadPrompts => (Tr::AgentsDidReadSettings, Vec::new()),
        Action::ChangeSettings(changes) => {
            (Tr::AgentsDidChangeSetting, changes.iter().map(|change| change_text(lang, change, done)).collect())
        }
        // A prompt has no old and new value here: its text is never recorded.
        Action::ChangePrompt(prompt) => (Tr::AgentsDidChangeSetting, name(prompt)),
        Action::UndoPromptChange(prompt) => (Tr::AgentsDidRestorePrompt, name(prompt)),
        Action::StartRecording => (Tr::AgentsDidStartRecording, Vec::new()),
        Action::StopRecording => (Tr::AgentsDidStopRecording, Vec::new()),
    };
    if details.is_empty() {
        return lang.tr(label).to_owned();
    }
    fmt::label_with_detail(lang, fmt::LabelWithDetail { label: lang.tr(label), detail: &ui::joined(lang, &details) })
}

fn change_text(lang: Lang, SettingChange { setting, old, new }: &SettingChange, done: bool) -> String {
    let label = ui::setting_label(lang, *setting);
    if !done {
        return label.to_owned();
    }
    let [old, new] = [old, new].map(|value| ui::setting_value(lang, *setting, value));
    fmt::agents_changed_values(lang, fmt::AgentsChangedValues { setting: label, old: &old, new: &new })
}
