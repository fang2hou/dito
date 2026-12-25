use dito_core::error::ErrorKind;
use dito_core::i18n::{Lang, Tr};
use dito_core::intent::Intent;
use dito_core::prompts::Prompts;
use dito_core::store::{CommandOutcome, HistoryEntry, HistoryKind};
use gpui_kit::prelude::*;
use gpui_kit::*;

use super::page::HistoryPage;
use super::polish_failure;
use crate::settings::Ctx;
use crate::timefmt::{hhmm, local_day, ymd};
use crate::ui::{self, text};

#[derive(Clone, PartialEq)]
pub(super) struct HistoryRow {
    pub(super) id: i64,
    pub(super) ts: i64,
    pub(super) kind: HistoryKind,
    pub(super) duration: SharedString,
    pub(super) raw: SharedString,
    pub(super) result: Option<SharedString>,
    pub(super) final_text: SharedString,
    pub(super) error: Option<SharedString>,
    /// Set for a dictation whose polishing failed, so its text is the original.
    pub(super) not_polished: Option<SharedString>,
    pub(super) audio_path: Option<SharedString>,
    pub(super) source: Option<SharedString>,
    pub(super) target: SharedString,
    pub(super) time: SharedString,
    pub(super) command_tool: Option<Intent>,
    pub(super) command_outcome: Option<CommandOutcome>,
}

/// An error that names no kind, from an earlier version, gives no reason.
fn not_polished(lang: Lang, entry: &HistoryEntry) -> Option<SharedString> {
    if entry.kind != HistoryKind::Dictation || entry.polished.is_some() {
        return None;
    }
    let reason = ErrorKind::decode(entry.error.as_deref()?)
        .and_then(|(kind, _)| polish_failure::reason(kind, entry.engines.polish.as_deref()));
    Some(polish_failure::line(lang, Tr::HistoryNotPolished, reason).into())
}

#[derive(Clone, PartialEq)]
pub(super) enum HistoryItem {
    Empty,
    Heading { day: i64, label: SharedString, first: bool },
    Row { index: usize, first: bool, last: bool },
}

#[derive(PartialEq)]
pub struct HistorySnapshot {
    pub(super) rows: Vec<HistoryRow>,
    pub(super) items: Vec<HistoryItem>,
    /// The local day the Today and Yesterday headings were named against; a snapshot from another day is stale.
    pub(super) today: i64,
}

impl HistorySnapshot {
    pub(super) fn new(entries: Vec<HistoryEntry>, lang: Lang, prompts: &Prompts, off: i32, today: i64) -> Self {
        let rows: Vec<HistoryRow> = entries
            .into_iter()
            .map(|entry| {
                let error = entry.error.as_deref().map(|error| ui::error_line(lang, error).into());
                let not_polished = not_polished(lang, &entry);
                let target = ui::history_target_label(lang, prompts, &entry.style, &entry.app);
                let duration =
                    SharedString::from(format!("{}:{:02}", entry.duration_ms / 60_000, entry.duration_ms / 1000 % 60));
                let time = SharedString::from(hhmm(entry.ts, off));
                let command_tool = entry.command.as_ref().and_then(|details| details.tool);
                let command_outcome = entry.command.as_ref().map(|details| details.outcome);
                let raw = SharedString::from(entry.raw);
                let result = entry.polished.map(SharedString::from);
                let final_text = result.clone().unwrap_or_else(|| raw.clone());
                HistoryRow {
                    id: entry.id,
                    ts: entry.ts,
                    kind: entry.kind,
                    duration,
                    raw,
                    result,
                    final_text,
                    error,
                    not_polished,
                    audio_path: entry.audio_path.map(SharedString::from),
                    source: entry.source.map(SharedString::from),
                    target,
                    time,
                    command_tool,
                    command_outcome,
                }
            })
            .collect();
        let mut items = Vec::new();
        if rows.is_empty() {
            items.push(HistoryItem::Empty);
            return Self { rows, items, today };
        }
        let mut start = 0;
        let mut first_group = true;
        while start < rows.len() {
            let day = local_day(rows[start].ts, off);
            let end = rows[start..]
                .iter()
                .position(|row| local_day(row.ts, off) != day)
                .map_or(rows.len(), |offset| start + offset);
            let label = if day == today {
                lang.tr(Tr::HistoryToday).into()
            } else if day == today - 1 {
                lang.tr(Tr::HistoryYesterday).into()
            } else {
                ymd(day).into()
            };
            items.push(HistoryItem::Heading { day, label, first: first_group });
            first_group = false;
            for index in start..end {
                items.push(HistoryItem::Row { index, first: index == start, last: index + 1 == end });
            }
            start = end;
        }
        Self { rows, items, today }
    }

    pub(super) fn item_index(&self, id: i64) -> Option<usize> {
        self.items.iter().position(|item| matches!(item, HistoryItem::Row { index, .. } if self.rows[*index].id == id))
    }

    pub(super) fn item_identity(&self, index: usize) -> (u8, i64) {
        match self.items[index] {
            HistoryItem::Empty => (0, 0),
            HistoryItem::Heading { day, .. } => (1, day),
            HistoryItem::Row { index, .. } => (2, self.rows[index].id),
        }
    }

    pub(super) fn item_eq(&self, index: usize, other: &Self, other_index: usize) -> bool {
        match (&self.items[index], &other.items[other_index]) {
            (HistoryItem::Empty, HistoryItem::Empty) => true,
            (HistoryItem::Heading { label: a, first: af, .. }, HistoryItem::Heading { label: b, first: bf, .. }) => {
                a == b && af == bf
            }
            (
                HistoryItem::Row { index: a, first: af, last: al },
                HistoryItem::Row { index: b, first: bf, last: bl },
            ) => af == bf && al == bl && self.rows[*a] == other.rows[*b],
            _ => false,
        }
    }
}

impl HistoryPage {
    pub(super) fn day_item(
        &self,
        c: &Ctx,
        cx: &mut Context<Self>,
        snapshot: &HistorySnapshot,
        index: usize,
        window: &Window,
    ) -> AnyElement {
        match &snapshot.items[index] {
            HistoryItem::Empty => div()
                .w_full()
                .py(px(40.))
                .flex()
                .justify_center()
                .child(ui::muted12(&c.p, c.t(Tr::HistoryNoHistoryYet)).text_size(px(14.)))
                .into_any_element(),
            HistoryItem::Heading { label, first, .. } => div()
                .w_full()
                .pt(px(if *first { 0. } else { 20. }))
                .pb(px(12.))
                .child(text(label.clone(), 16., FontWeight::BOLD, c.p.text))
                .into_any_element(),
            HistoryItem::Row { index, first, last } => {
                let row = self.row(c, cx, &snapshot.rows[*index], *last, window);
                ui::card_segment(&c.p, *first, *last).child(row).into_any_element()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use dito_core::config::EngineLabels;
    use dito_core::i18n::{Lang, Tr};
    use dito_core::prompts::{AppTarget, Prompts};
    use dito_core::store::{HistoryEntry, HistoryKind};

    use super::{HistoryItem, HistorySnapshot};
    use crate::timefmt::ymd;

    const JST: i32 = 9 * 3600;

    fn entry(id: i64, ts: i64) -> HistoryEntry {
        HistoryEntry {
            id,
            ts,
            kind: HistoryKind::Dictation,
            style: AppTarget::General,
            app: "Notes".into(),
            lang: "en".into(),
            duration_ms: 1_000,
            raw: "hello".into(),
            polished: None,
            error: None,
            audio_path: None,
            engines: EngineLabels::default(),
            timings: Default::default(),
            source: None,
            command: None,
        }
    }

    fn headings(snapshot: &HistorySnapshot) -> Vec<String> {
        snapshot
            .items
            .iter()
            .filter_map(|item| match item {
                HistoryItem::Heading { label, .. } => Some(label.to_string()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn day_groups_are_named_against_the_day_the_snapshot_was_built_on() {
        let day = 20_000;
        let noon = |d: i64| crate::timefmt::day_start(d, JST) + 12 * 3600;
        let entries =
            vec![entry(4, noon(day) + 60), entry(3, noon(day)), entry(2, noon(day - 1)), entry(1, noon(day - 5))];
        let prompts = Prompts::default();

        let snapshot = HistorySnapshot::new(entries.clone(), Lang::En, &prompts, JST, day);
        assert_eq!(
            headings(&snapshot),
            [Lang::En.tr(Tr::HistoryToday), Lang::En.tr(Tr::HistoryYesterday), &ymd(day - 5)]
        );
        let rows: Vec<(bool, bool)> = snapshot
            .items
            .iter()
            .filter_map(|item| match item {
                HistoryItem::Row { first, last, .. } => Some((*first, *last)),
                _ => None,
            })
            .collect();
        assert_eq!(rows, [(true, false), (false, true), (true, true), (true, true)], "each day is one card");

        let after_midnight = HistorySnapshot::new(entries, Lang::En, &prompts, JST, day + 1);
        assert_eq!(headings(&after_midnight), [Lang::En.tr(Tr::HistoryYesterday), &ymd(day - 1), &ymd(day - 5)]);
    }

    #[test]
    fn a_dictation_whose_polishing_failed_says_why_in_known_words_only() {
        let line = |change: fn(&mut HistoryEntry)| {
            let mut entry = entry(1, 0);
            entry.engines.polish = Some("local:some-model".into());
            change(&mut entry);
            HistorySnapshot::new(vec![entry], Lang::En, &Prompts::default(), JST, 0).rows.remove(0).not_polished
        };
        let plain = Lang::En.tr(Tr::HistoryNotPolished);
        let because = |reason: Tr| Some(format!("{plain} ({})", Lang::En.tr(reason)).into());

        assert_eq!(line(|e| e.error = Some("Network: refused".into())), because(Tr::ErrorsConnectFailed));
        assert_eq!(line(|e| e.error = Some("Auth: HTTP 401: key sk-1".into())), because(Tr::ErrorsAuthFailed));
        assert_eq!(line(|e| e.error = Some("Timeout: waited".into())), because(Tr::ErrorsNoResponse));
        assert_eq!(line(|e| e.error = Some("RateLimit: HTTP 429".into())), because(Tr::ErrorsTooManyRequests));
        assert_eq!(line(|e| e.error = Some("ModelNotFound: HTTP 404".into())), because(Tr::ErrorsModelNotFound));
        assert_eq!(line(|e| e.error = Some("BadResponse: empty".into())), because(Tr::ErrorsBadResponse));
        assert_eq!(line(|e| e.error = Some("Unavailable: x".into())), because(Tr::HistoryReasonModelNotReady));

        assert_eq!(line(|e| e.error = Some("Other: HTTP 500: you said hello".into())), Some(plain.into()));
        assert_eq!(line(|e| e.error = Some("an error without a kind".into())), Some(plain.into()));

        assert_eq!(line(|_| ()), None, "polishing was off");
        let polished_since = |e: &mut HistoryEntry| {
            (e.error, e.polished) = (Some("Network: refused".into()), Some("Hello.".into()));
        };
        assert_eq!(line(polished_since), None, "earlier versions kept the error of a row that was polished again");
        let failed = |e: &mut HistoryEntry| (e.error, e.kind) = (Some("Auth: x".into()), HistoryKind::Failed);
        assert_eq!(line(failed), None, "recognition failed, not polishing");
    }
}
