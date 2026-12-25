use std::sync::{Arc, Mutex};
use std::time::Instant;

use tokio::sync::{mpsc, oneshot, watch};

use super::command::Command;
use super::env::{CapturedSelection, Delivery, MuteSession};
use super::hud::{HudState, ResultWrite, RunKind};
use super::progress::{ProcessingEstimate, StepTimes};
use crate::error::ProviderResult;
use crate::intent::{Decision, Intent};
use crate::pipeline::{Output, PipelineError, PipelinePhase};
use crate::wordbook_suggestions::WordbookSuggestions;

pub(super) enum Msg {
    Cmd(Command),
    PipelinePhase(u64, PipelinePhase),
    Done(u64, Result<Output, PipelineError>),
    Delivered(u64, Delivery),
    Hide(u64, u64),
    RecordingLimit(u64),
    SelectionCaptured(u64, Option<Arc<dyn CapturedSelection>>),
    /// The wait of a recording whose capsule is held back is over.
    RevealCapsule(u64),
    Step(u64, StepResult),
    /// The recording lasted longer than a typing chord, so the dictation before it is read back.
    ReadBack(u64),
    /// Dito quits; answered once nothing of the current run is left to do.
    ShutDown(oneshot::Sender<()>),
}

/// What one asynchronous step of a command run produced.
pub(super) enum StepResult {
    /// The transcript of the spoken instruction, with its language and recognition time.
    Instruction(Result<Output, PipelineError>),
    Routed {
        result: ProviderResult<Decision>,
        ms: u64,
    },
    /// What a tool produced, with what the actor needs to finish the run.
    Tool {
        intent: Intent,
        write: ResultWrite,
        result: ProviderResult<String>,
        ms: u64,
    },
}

/// The mute of the recording in progress. The handle can lift it as well, because the actor may be waiting for a
/// microphone when Dito quits.
pub(super) type Mute = Arc<Mutex<Option<Box<dyn MuteSession>>>>;

pub(super) fn lift(mute: &Mute) {
    drop(mute.lock().expect("mute lock").take());
}

#[derive(Clone)]
pub struct DictationHandle {
    pub(super) tx: mpsc::UnboundedSender<Msg>,
    pub(super) hud: watch::Receiver<HudState>,
    pub(super) run_kind: watch::Receiver<RunKind>,
    pub(super) recording_started: watch::Receiver<Option<Instant>>,
    pub(super) processing: watch::Receiver<ProcessingEstimate>,
    pub(super) step_times: watch::Receiver<StepTimes>,
    pub(super) mute: Mute,
    pub(super) suggestions: Arc<WordbookSuggestions>,
}

impl DictationHandle {
    pub fn send(&self, c: Command) {
        let _ = self.tx.send(Msg::Cmd(c));
    }

    /// Ends the current run as a cancel does and takes no more commands. Returns once the history is written; text
    /// that is being typed is not waited for. The sound is back at once, even while a microphone is still opening.
    pub async fn shut_down(&self) {
        lift(&self.mute);
        let (done, ended) = oneshot::channel();
        let _ = self.tx.send(Msg::ShutDown(done));
        let _ = ended.await;
    }

    pub fn hud(&self) -> watch::Receiver<HudState> {
        self.hud.clone()
    }

    /// Which shortcut started the current run; set before its first HUD state, and kept after it ends.
    pub fn run_kind(&self) -> RunKind {
        *self.run_kind.borrow()
    }

    /// Changes when a recording that a shortcut started turns into the other kind of run.
    pub fn run_kinds(&self) -> watch::Receiver<RunKind> {
        self.run_kind.clone()
    }

    pub fn recording_started(&self) -> Option<Instant> {
        *self.recording_started.borrow()
    }

    pub fn processing_estimate(&self) -> ProcessingEstimate {
        *self.processing.borrow()
    }

    pub fn step_times(&self) -> StepTimes {
        *self.step_times.borrow()
    }

    /// The words the user corrected in past dictations, waiting to be added to the wordbook or removed.
    pub fn suggestions(&self) -> &Arc<WordbookSuggestions> {
        &self.suggestions
    }
}
