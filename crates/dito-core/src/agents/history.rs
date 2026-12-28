use serde::Deserialize;
use serde_json::json;

use super::{Found, moment, unreadable};
use crate::store::{HistoryFilter, HistoryKind, Store};

const SHORT_CHARS: usize = 200;
const DEFAULT_LIMIT: usize = 10;
const MAX_LIMIT: usize = 50;

/// The search of history and of meetings.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Search {
    pub(super) text: Option<String>,
    since: Option<String>,
    limit: Option<usize>,
}

impl Search {
    pub(super) fn since_ts(&self, offset_secs: i32) -> Result<Option<i64>, String> {
        self.since.as_deref().map(|since| moment::parse(since, offset_secs)).transpose()
    }

    pub(super) fn limit(&self) -> usize {
        self.limit.unwrap_or(DEFAULT_LIMIT).min(MAX_LIMIT)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Entry {
    id: i64,
}

/// The beginning of `text`, and whether that is not all of it.
pub(super) fn shortened(text: &str) -> (String, bool) {
    let mut rest = text.chars();
    let start = rest.by_ref().take(SHORT_CHARS).collect();
    (start, rest.next().is_some())
}

pub(super) fn search(store: &Store, wanted: &Search) -> Found {
    let offset = store.utc_offset_secs();
    let filter = HistoryFilter {
        query: wanted.text.clone(),
        since_ts: wanted.since_ts(offset)?,
        limit: Some(wanted.limit()),
        for_agents: true,
        ..Default::default()
    };
    let entries: Vec<_> = store
        .list_history(&filter)
        .map_err(unreadable)?
        .iter()
        .map(|entry| {
            let (text, shortened) = shortened(entry.final_text());
            json!({
                "id": entry.id,
                "at": moment::local(entry.ts, offset),
                "kind": entry.kind,
                "app": entry.app,
                "shortened": shortened,
                "content": { "text": text }
            })
        })
        .collect();
    let count = entries.len();
    Ok((json!({ "entries": entries }), count))
}

pub(super) fn read(store: &Store, Entry { id }: &Entry) -> Found {
    let Some(entry) = store.get_history(*id).map_err(unreadable)? else {
        return Err(format!("There is no history entry with the id {id}."));
    };
    let mut content = json!({ "text": entry.final_text() });
    if entry.polished.is_some() {
        content[if entry.kind == HistoryKind::Command { "instruction" } else { "as_spoken" }] = entry.raw.into();
    }
    let read = json!({
        "id": entry.id,
        "at": moment::local(entry.ts, store.utc_offset_secs()),
        "kind": entry.kind,
        "app": entry.app,
        "content": content
    });
    Ok((read, 1))
}
