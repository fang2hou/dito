//! The memo of a meeting's live notes, kept with its transcript.

use rusqlite::{OptionalExtension, params};
use serde::de::IntoDeserializer;
use serde::de::value::Error as ValueError;
use serde::{Deserialize, Serialize};

use super::Store;
use super::model::{Result, StoreError};
use super::schema::encode;
use crate::i18n::Lang;

/// One line of a stored memo: the transcript's time mark, if the line has one, and what it says.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedMemoLine {
    pub at: Option<String>,
    pub text: String,
}

/// Stored as JSON in `meeting_notes.memo`; persisted shape, so incompatible changes require a migration (ADR-0015).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PersistedMemo {
    pub decided: Vec<PersistedMemoLine>,
    pub todo: Vec<PersistedMemoLine>,
    pub open: Vec<PersistedMemoLine>,
    pub flow: Vec<PersistedMemoLine>,
}

/// What a meeting's notes keep between sessions: the memo and how far it reaches. The topic hints describe a moment
/// and stay in memory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersistedMeetingNotes {
    pub memo: PersistedMemo,
    /// First and last moment the memo covers, on the meeting's clock.
    pub span_ms: Option<(u64, u64)>,
    /// The end of the last utterance the memo read: the next memo starts after it.
    pub covered_ms: u64,
    pub lang: Option<Lang>,
    pub updated_ts: i64,
}

impl Store {
    /// The saved memo of a transcript, `None` when it has none or is gone. A memo this build cannot read is an error,
    /// never an empty memo.
    pub fn load_meeting_notes(&self, transcript_id: i64) -> Result<Option<PersistedMeetingNotes>> {
        type Row = (String, Option<i64>, Option<i64>, i64, Option<String>, i64);
        let row: Option<Row> = self
            .conn()
            .query_row(
                "SELECT memo, span_from_ms, span_until_ms, covered_ms, lang, updated_ts FROM meeting_notes
                 WHERE transcript_id = ?1",
                [transcript_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
            )
            .optional()?;
        let Some((memo, from, until, covered_ms, lang, updated_ts)) = row else { return Ok(None) };
        let memo =
            serde_json::from_str(&memo).map_err(|error: serde_json::Error| StoreError::MalformedMeetingNotes {
                transcript_id,
                category: error.classify(),
                line: error.line(),
                column: error.column(),
            })?;
        Ok(Some(PersistedMeetingNotes {
            memo,
            span_ms: from.zip(until).map(|(from, until)| (from.max(0) as u64, until.max(0) as u64)),
            covered_ms: covered_ms.max(0) as u64,
            lang: lang.as_deref().and_then(stored_lang),
            updated_ts,
        }))
    }

    /// Replaces the saved memo of a transcript. Fails when the transcript is gone.
    pub fn save_meeting_notes(&self, transcript_id: i64, notes: &PersistedMeetingNotes) -> Result<()> {
        let memo = serde_json::to_string(&notes.memo).expect("a memo serializes");
        let (from, until) = notes.span_ms.map_or((None, None), |(from, until)| (Some(from as i64), Some(until as i64)));
        self.conn().execute(
            "INSERT INTO meeting_notes (transcript_id, memo, span_from_ms, span_until_ms, covered_ms, lang, updated_ts)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT (transcript_id) DO UPDATE SET memo = excluded.memo, span_from_ms = excluded.span_from_ms,
                span_until_ms = excluded.span_until_ms, covered_ms = excluded.covered_ms, lang = excluded.lang,
                updated_ts = excluded.updated_ts",
            params![
                transcript_id,
                memo,
                from,
                until,
                notes.covered_ms as i64,
                notes.lang.map(encode),
                notes.updated_ts
            ],
        )?;
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn execute_for_test(&self, sql: &str) {
        self.conn().execute_batch(sql).expect("test SQL runs");
    }

    /// Every other use of the store waits until `meanwhile` is over.
    #[cfg(test)]
    pub(crate) fn hold_for_test(&self, meanwhile: impl FnOnce()) {
        let _held = self.conn();
        meanwhile();
    }
}

/// A language a newer build wrote reads as unknown: the notes then settle their language again.
fn stored_lang(stored: &str) -> Option<Lang> {
    let parsed: std::result::Result<Lang, ValueError> = Lang::deserialize(stored.to_owned().into_deserializer());
    parsed
        .map_err(|_| {
            tracing::warn!(column = "lang", stored, "unknown stored meeting notes language, reading it as unset")
        })
        .ok()
}

#[cfg(test)]
mod tests {
    use rusqlite::Connection;

    use super::super::schema::{MIGRATIONS, user_version};
    use super::super::{Sources, Speaker};
    use super::*;

    fn line(at: Option<&str>, text: &str) -> PersistedMemoLine {
        PersistedMemoLine { at: at.map(str::to_owned), text: text.to_owned() }
    }

    fn notes(decided: &str, covered_ms: u64) -> PersistedMeetingNotes {
        PersistedMeetingNotes {
            memo: PersistedMemo {
                decided: vec![line(None, decided)],
                todo: vec![line(Some("00:03"), "send the patch")],
                open: Vec::new(),
                flow: vec![line(Some("00:00"), "went through the retest")],
            },
            span_ms: Some((0, covered_ms)),
            covered_ms,
            lang: Some(Lang::ZhHant),
            updated_ts: 1_000,
        }
    }

    #[test]
    fn a_saved_memo_reads_back_and_a_later_one_replaces_it() {
        let s = Store::open_in_memory().unwrap();
        let id = s.create_transcript(0, Sources::default()).unwrap();
        assert_eq!(s.load_meeting_notes(id).unwrap(), None, "a meeting starts without a memo");

        let first = notes("retest on Friday", 120_000);
        s.save_meeting_notes(id, &first).unwrap();
        assert_eq!(s.load_meeting_notes(id).unwrap(), Some(first));

        let second = PersistedMeetingNotes { span_ms: None, lang: None, ..notes("retest on Monday", 420_000) };
        s.save_meeting_notes(id, &second).unwrap();
        assert_eq!(s.load_meeting_notes(id).unwrap(), Some(second));
        let rows: i64 = s.conn().query_row("SELECT COUNT(*) FROM meeting_notes", (), |r| r.get(0)).unwrap();
        assert_eq!(rows, 1, "a transcript has one memo");
    }

    #[test]
    fn a_memo_goes_with_its_transcript_and_needs_one() {
        let s = Store::open_in_memory().unwrap();
        let kept = s.create_transcript(0, Sources::default()).unwrap();
        let deleted = s.create_transcript(10, Sources::default()).unwrap();
        s.add_paragraph(deleted, Speaker::Others, 0, 1_000, "words").unwrap();
        s.save_meeting_notes(kept, &notes("kept", 1_000)).unwrap();
        s.save_meeting_notes(deleted, &notes("deleted", 1_000)).unwrap();

        s.delete_transcript(deleted).unwrap();
        assert_eq!(s.load_meeting_notes(deleted).unwrap(), None);
        assert_eq!(s.load_meeting_notes(kept).unwrap().unwrap().memo.decided[0].text, "kept");
        let rows: i64 = s.conn().query_row("SELECT COUNT(*) FROM meeting_notes", (), |r| r.get(0)).unwrap();
        assert_eq!(rows, 1, "the deleted transcript's memo is gone from the table");

        assert!(s.save_meeting_notes(deleted, &notes("late", 2_000)).is_err(), "a memo needs its transcript");
        assert_eq!(s.load_meeting_notes(9_999).unwrap(), None);
    }

    #[test]
    fn an_unreadable_memo_is_an_error_and_an_unknown_language_reads_as_unset() {
        let s = Store::open_in_memory().unwrap();
        let id = s.create_transcript(0, Sources::default()).unwrap();
        s.save_meeting_notes(id, &notes("readable", 1_000)).unwrap();

        s.execute_for_test("UPDATE meeting_notes SET lang = 'tlh'");
        assert_eq!(s.load_meeting_notes(id).unwrap().unwrap().lang, None);

        for memo in [
            "not json",
            r#"{"decided":[]}"#,
            r#"{"decided":[{"at":null}],"todo":[],"open":[],"flow":[]}"#,
            r#"{"decided":"confidential words","todo":[],"open":[],"flow":[]}"#,
        ] {
            s.conn().execute("UPDATE meeting_notes SET memo = ?1", [memo]).unwrap();
            let err = s.load_meeting_notes(id).expect_err("an unreadable memo is an error");
            assert!(matches!(err, StoreError::MalformedMeetingNotes { transcript_id, .. } if transcript_id == id));
            assert!(!err.to_string().contains("confidential"), "the error never quotes the memo: {err}");
        }
    }

    #[test]
    fn a_version_eight_database_gains_meeting_notes_and_keeps_its_transcripts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("h.db");
        {
            let old = Connection::open(&path).unwrap();
            for migration in &MIGRATIONS[..8] {
                old.execute_batch(migration).unwrap();
            }
            old.execute("INSERT INTO transcripts (started_ts, title, with_mic) VALUES (7, 'weekly', 0)", ()).unwrap();
            old.pragma_update(None, "user_version", 8).unwrap();
        }

        let s = Store::open(&path, || 0).unwrap();
        assert_eq!(user_version(&s.conn()).unwrap(), 10);
        let search_index: i64 = s
            .conn()
            .query_row("SELECT COUNT(*) FROM sqlite_master WHERE name = 'history_fts'", (), |r| r.get(0))
            .unwrap();
        assert_eq!(search_index, 1, "the upgrade runs migration 9 on its way to the meeting notes");
        let id = s.list_transcripts().unwrap()[0].id;
        assert_eq!(s.load_meeting_notes(id).unwrap(), None, "an earlier meeting has no memo");
        s.save_meeting_notes(id, &notes("after the upgrade", 3_000)).unwrap();
        drop(s);

        let reopened = Store::open(&path, || 0).unwrap();
        assert_eq!(reopened.load_meeting_notes(id).unwrap().unwrap().covered_ms, 3_000);
        reopened.delete_transcript(id).unwrap();
        assert_eq!(reopened.load_meeting_notes(id).unwrap(), None, "a reopened database keeps the cascade on");
    }
}
