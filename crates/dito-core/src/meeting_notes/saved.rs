//! The notes as the store keeps them with their meeting: the memo and its watermark, without the topic hints.

use std::sync::Arc;

use super::prompt::{Item, Memo, Notes};
use crate::store::{PersistedMeetingNotes, PersistedMemo, PersistedMemoLine, Store, StoreError};

pub(super) fn persisted(notes: &Notes, updated_ts: i64) -> PersistedMeetingNotes {
    let lines = |items: &[Item]| {
        items.iter().map(|item| PersistedMemoLine { at: item.at.clone(), text: item.text.clone() }).collect()
    };
    let memo = &notes.memo;
    PersistedMeetingNotes {
        memo: PersistedMemo {
            decided: lines(&memo.decided),
            todo: lines(&memo.todo),
            open: lines(&memo.open),
            flow: lines(&memo.flow),
        },
        span_ms: memo.span_ms,
        covered_ms: memo.covered_ms,
        lang: notes.lang,
        updated_ts,
    }
}

pub(super) fn restored(saved: PersistedMeetingNotes, started_ts: i64) -> Notes {
    let items =
        |lines: Vec<PersistedMemoLine>| lines.into_iter().map(|line| Item { at: line.at, text: line.text }).collect();
    let PersistedMemo { decided, todo, open, flow } = saved.memo;
    Notes {
        now: None,
        trail: Vec::new(),
        memo: Memo {
            decided: items(decided),
            todo: items(todo),
            open: items(open),
            flow: items(flow),
            span_ms: saved.span_ms,
            covered_ms: saved.covered_ms,
        },
        lang: saved.lang,
        started_ts,
    }
}

/// The notes saved with the meeting, read off the async runtime. A memo that cannot be read leaves the notes to start
/// over, and the next memo replaces it; so does one without entries.
pub(super) async fn load(store: &Arc<Store>, meeting: i64) -> Option<Notes> {
    let store = store.clone();
    let read = tokio::task::spawn_blocking(move || -> Result<Option<Notes>, StoreError> {
        let Some(saved) = store.load_meeting_notes(meeting)? else { return Ok(None) };
        let started_ts = store.get_transcript(meeting)?.map(|t| t.summary.started_ts);
        Ok(started_ts.map(|started_ts| restored(saved, started_ts)).filter(|notes| !notes.memo.is_empty()))
    });
    match read.await {
        Ok(Ok(notes)) => notes,
        Ok(Err(error)) => {
            tracing::warn!(meeting, %error, "saved meeting notes could not be read");
            None
        }
        Err(error) => {
            tracing::warn!(meeting, %error, "reading saved meeting notes stopped");
            None
        }
    }
}

/// Saves the memo off the async runtime. A failure is logged and changes nothing in the notes shown.
pub(super) async fn save(store: &Arc<Store>, meeting: i64, notes: &Notes) {
    let store = store.clone();
    let saved = persisted(notes, crate::unix_seconds());
    match tokio::task::spawn_blocking(move || store.save_meeting_notes(meeting, &saved)).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => tracing::warn!(meeting, %error, "meeting notes memo could not be saved"),
        Err(error) => tracing::warn!(meeting, %error, "saving the meeting notes memo stopped"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::Lang;
    use crate::meeting_notes::Hint;

    #[test]
    fn the_memo_round_trips_and_the_hints_stay_behind() {
        let notes = Notes {
            now: Some(Hint { topic: "retest".into(), covered_ms: 400_000 }),
            trail: vec![Hint { topic: "release".into(), covered_ms: 350_000 }],
            memo: Memo {
                decided: vec![Item { at: None, text: "ship on Friday".into() }],
                todo: vec![Item { at: Some("00:04".into()), text: "send the patch".into() }],
                open: vec![Item { at: None, text: "log level".into() }],
                flow: vec![Item { at: Some("00:00".into()), text: "went through the retest".into() }],
                span_ms: Some((0, 300_000)),
                covered_ms: 300_000,
            },
            lang: Some(Lang::En),
            started_ts: 50,
        };
        let saved = persisted(&notes, 7);
        assert_eq!(saved.updated_ts, 7);
        let back = restored(saved, notes.started_ts);
        assert_eq!(back, Notes { now: None, trail: Vec::new(), ..notes });
    }
}
