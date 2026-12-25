//! The dictation controller: key events in, HUD states out. One actor task owns the state of the current dictation, so
//! rapid key presses, cancels and finishing pipeline runs are serialized. Command mode runs through the same actor: a
//! second shortcut captures the selection, records an instruction, and a tool answers or edits the selected text.

mod actor;
mod command;
mod env;
mod handle;
mod history;
mod hud;
mod progress;
mod read_back;
mod recorder_error;
mod stream;

pub use actor::{CHORD_HOLD, MAX_RECORDING_DURATION, spawn};
pub use command::Command;
pub use env::{
    AppInfo, CapturedSelection, CorrectionSource, Delivery, Deps, Env, FocusWarmer, Frontmost, InsertedSpan, MusicMute,
    MuteSession, Recorder, SampleTap, SelectionSource, Sink,
};
pub use handle::DictationHandle;
pub use history::{HistoryRerunError, polish_again, transcribe_again};
pub use hud::{Choice, ErrorAction, HudState, ResultWrite, RunKind};
pub use progress::{ProcessingEstimate, StepTimes};
pub use recorder_error::RecorderError;
