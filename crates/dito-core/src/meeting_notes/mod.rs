//! Live notes for the meeting being recorded (`design:tools/recording/live-notes`): a hint naming the topic
//! discussed now, and a memo of the whole meeting with what was decided, what is to be done, what is open and
//! how the discussion went, written by the chat model while the recording goes on, in the meeting's language.
//!
//! The first hint is immediate. While text arrives, hints use the last minute and run about every 30 seconds,
//! less often for slow models. The memo takes in new speech about every five minutes of recording time, in
//! chunks when needed. The runner awaits each request and only advances coverage on success. A successful
//! memo retires the hints it covers. Pausing allows only the first hint, and ending allows one final memo.
//! `lang` chooses the meeting language, `prompt` builds the two requests and reads their replies (ADR-0012),
//! and the runner reads the transcript through [`MeetingContext`](crate::transcription::MeetingContext).
//! The memo and its watermark are saved with the meeting's transcript; the topic hints live in memory only. The notes go
//! to the chat model in use, local or cloud (ADR-0008).
//!
//! After the meeting (`design:tools/detail/meeting-notes`) the panel shows what is saved. A local model finishes the
//! memo by itself; a cloud model does so only for a panel open at the end, or when the user asks. `desk` holds the runs.

mod desk;
mod lang;
mod prompt;
mod runner;
mod saved;
mod schedule;

pub use desk::MeetingNotes;
pub use lang::{Judge, LangChoice, MeetingLang, classify, language_sample, meeting_lang};
pub use prompt::{Budget, Hint, Item, MAX_TRAIL, Memo, Notes, ReplyError};
pub use runner::{
    Cadence, Left, ModelFuture, NotesDeps, NotesModel, NotesModelSource, NotesPhase, NotesView, Stale, Unavailable,
};
