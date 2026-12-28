//! SQLite-backed history and wordbook.

use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use rusqlite::Connection;
use tokio::sync::watch;

mod activity;
mod chats;
mod history;
mod meeting_notes;
mod model;
mod rows;
mod schema;
mod search;
mod stats;
mod transcripts;
mod wordbook;

pub use activity::{Period, civil, heat_quartiles, heat_step, local_day, month_span, shown_days, week_start};
pub use chats::{Attachment, Author, Chat, ChatMessageRow, ChatSummary, MessageState, NewChatMessage};
pub use meeting_notes::{PersistedMeetingNotes, PersistedMemo, PersistedMemoLine};
pub use model::*;
use schema::{SCHEMA_VERSION, migrate, user_version};
pub use transcripts::{
    ParagraphState, RESUME_WINDOW_SECS, Reopened, Sources, Speaker, Transcript, TranscriptParagraph, TranscriptSummary,
};
pub use wordbook::{WordbookEntry, parse_spoken_list, wordbook_terms};

pub struct Store {
    conn: Mutex<Connection>,
    /// Asked for every row, because the time zone can change while Dito runs.
    utc_offset_secs: Box<dyn Fn() -> i32 + Send + Sync>,
    /// Bumped by every wordbook write, so that a running session and an open page read the wordbook again.
    wordbook_revision: watch::Sender<u64>,
}

impl Store {
    pub fn open(path: impl AsRef<Path>, utc_offset_secs: impl Fn() -> i32 + Send + Sync + 'static) -> Result<Self> {
        if let Some(dir) = path.as_ref().parent() {
            std::fs::create_dir_all(dir)?;
        }
        Self::init(Connection::open(path)?, utc_offset_secs)
    }

    pub fn open_in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?, || 0)
    }

    fn init(mut conn: Connection, utc_offset_secs: impl Fn() -> i32 + Send + Sync + 'static) -> Result<Self> {
        let applied = user_version(&conn)?;
        if applied > SCHEMA_VERSION {
            // Checked before anything is written, the journal mode included, so a refused database stays as it was.
            return Err(StoreError::SchemaTooNew { found: applied, supported: SCHEMA_VERSION });
        }
        // Foreign keys are off unless each connection turns them on; the meeting notes rely on them to go with their
        // transcript.
        conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA foreign_keys = ON;")?;
        migrate(&mut conn, applied)?;
        let store = Self {
            conn: Mutex::new(conn),
            utc_offset_secs: Box::new(utc_offset_secs),
            wordbook_revision: watch::Sender::new(0),
        };
        store.recover_chats()?;
        Ok(store)
    }

    fn conn(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().expect("store connection mutex poisoned")
    }

    pub(crate) fn utc_offset_secs(&self) -> i32 {
        (self.utc_offset_secs)()
    }

    fn day_of(&self, ts: i64) -> String {
        activity::day_key(local_day(ts, (self.utc_offset_secs)()))
    }
}
