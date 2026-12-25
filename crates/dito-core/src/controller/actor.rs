use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::runtime::{Handle, RuntimeFlavor};
use tokio::sync::{mpsc, oneshot, watch};
use tokio_util::sync::{CancellationToken, DropGuard};
use tracing::{Instrument, Span};

use self::commands::{CommandRun, CommandState, Start};
use super::command::Command;
use super::env::{AppInfo, Delivery, Deps};
use super::handle::{DictationHandle, Msg, Mute, lift};
use super::history::History;
use super::hud::{ErrorAction, HudState, RunKind};
use super::progress::{Models, ProcessingEstimate, StepTimes, TimingHistory};
use super::read_back::{ReadBack, clear_when_switched_off};
use super::stream::{PreTranscriber, StreamDeps, Streamed};
use crate::audio::AudioClip;
use crate::config::{EngineLabels, MusicMuteMode, RecordMode};
use crate::error::{ErrorKind, ProviderError};
use crate::pipeline::{self, Output, PipelineError, PipelineJob, PipelinePhase};
use crate::prompts::AppTarget;
use crate::store::{CommandOutcome, HistoryKind, NewHistory, StepMillis, Store, WordbookEntry};
use crate::surrounding::Surrounding;
use crate::trace::{self, RunId};
use crate::trace_log;
use crate::wordbook_suggestions::WordbookSuggestions;

mod commands;

pub const MAX_RECORDING_DURATION: Duration = Duration::from_secs(5 * 60);

/// Match the HUD's outcome animation; the HUD is hidden once it ends.
const SUCCESS_FLASH: Duration = Duration::from_millis(1430);
const COPIED_FLASH: Duration = Duration::from_millis(1930);
const ERROR_LINGER: Duration = Duration::from_secs(3);
/// `motion/chord-hold`: when the command shortcut is the dictation shortcut plus modifiers, a dictation's capsule
/// waits this long for the extra keys, so a command never flashes in gold first. Recording does not wait.
pub const CHORD_HOLD: Duration = Duration::from_millis(150);
/// A lone modifier that turns out to be typing ends its recording within the shortcut machine's chord window, 400 ms.
/// The engine warm-up starts once that abort would have arrived, so typing does not reach a provider.
const WARM_UP_DELAY: Duration = Duration::from_millis(450);
/// How long a finished dictation waits for its cursor context, alongside loading the wordbook. The read starts with the
/// recording, so it is normally done; a slow one is dropped rather than delay the dictation.
const CURSOR_CONTEXT_WAIT: Duration = Duration::from_millis(100);

/// The engine warm-up of one recording, which stops when this is dropped.
struct WarmUp {
    _stop: DropGuard,
    /// Starts the text part at once, before [`WARM_UP_DELAY`] is over.
    text_now: Option<oneshot::Sender<()>>,
}

impl WarmUp {
    /// For a dictation whose recording ended without an abort, so it was not typing, and whose requests are about to
    /// start. A warm-up still connecting goes on, so the requests find its connection when it is ready instead of
    /// opening their own from nothing. One whose delay is not over warms up only the text engine, which has the whole
    /// speech request to connect in, while the speech request connects by itself.
    fn for_requests(mut self) -> Self {
        if let Some(text_now) = self.text_now.take() {
            let _ = text_now.send(());
        }
        self
    }
}

struct Meta {
    app: AppInfo,
    target: AppTarget,
    ts: i64,
}

/// What an ended recording leaves to its run.
struct Recorded {
    meta: Meta,
    clip: Arc<AudioClip>,
    command: Option<CommandRun>,
    gathered: Gathered,
}

/// What a dictation collected while recording, for its run. A retry has none of it.
#[derive(Default)]
struct Gathered {
    /// The spans recognized while recording; only the rest of the clip is recognized after it.
    streamed: Option<Streamed>,
    /// The cursor context read started with the recording; by a retry the cursor has moved on.
    cursor_context: Option<CursorContextRead>,
    /// The recording's engine warm-up, kept through processing so the requests find its connections.
    warm_up: Option<WarmUp>,
}

enum State {
    Idle,
    Listening {
        meta: Meta,
        /// Set when the command shortcut started this recording.
        command: Option<CommandRun>,
        /// When the shortcut that started this recording went down.
        pressed: Instant,
        /// Set while the capsule waits for a handover: the mode it shows once it appears.
        held_capsule: Option<RecordMode>,
        /// Dropped with the recording, which stops the engine warm-up, unless a dictation takes it to processing.
        warm_up: Option<WarmUp>,
        /// Recognizes the finished spans of a dictation while the user speaks. Dropped with the recording, or when
        /// the run becomes a command, which stops it.
        pre: Option<PreTranscriber>,
        /// The text around the cursor, read while the user speaks. Only a dictation with polish on has one: a handover
        /// to a command drops it, and one back to a dictation reads it again.
        cursor_context: Option<CursorContextRead>,
    },
    Processing {
        meta: Meta,
        clip: Arc<AudioClip>,
        cancel: CancellationToken,
        models: Models,
        /// Labels of the engines in the settings snapshot this run uses. Every history row the run ends in records
        /// them; a retry takes a new snapshot and its own labels.
        labels: EngineLabels,
        /// The recording's warm-up, stopped when the run ends.
        _warm_up: Option<WarmUp>,
    },
    /// The text is being typed on the blocking pool and only `Msg::Delivered` leaves this state. Insertion cannot be
    /// cancelled, so commands are ignored except a key press, which waits for the outcome.
    Delivering {
        /// The run whose shortcut went down meanwhile; in hold mode, releasing it again clears this.
        pending: Option<Start>,
        content: Content,
        origin: Origin,
    },
    /// A command run past its recording: a step is running or a window waits for the user.
    Command(CommandState),
    Showing {
        clip: Option<(Arc<AudioClip>, Meta)>,
    },
}

/// Whose text is being delivered.
enum Origin {
    Dictation(Box<Output>),
    /// Its history row is written with the outcome.
    Command(Box<CommandRun>),
}

/// What a delivery types, which decides the outcome the HUD shows for it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Content {
    Text,
    /// The original text of a dictation whose polishing failed.
    Unpolished,
    /// A command's result that goes over the selection.
    Replacement,
}

impl State {
    fn trace_name(&self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Listening { command: None, .. } => "listening",
            Self::Listening { command: Some(_), .. } => "listening for a command",
            Self::Processing { .. } => "processing",
            Self::Delivering { .. } => "delivering",
            Self::Command(state) => state.trace_name(),
            Self::Showing { .. } => "showing",
        }
    }
}

/// A cursor context read in flight on the blocking pool. Dropping it discards the result; the read itself runs to its
/// end there, and it touches nothing but Accessibility.
struct CursorContextRead(tokio::task::JoinHandle<Option<Surrounding>>);

impl CursorContextRead {
    /// The context if it is read within [`CURSOR_CONTEXT_WAIT`], otherwise `None`.
    async fn collect(self) -> Option<Surrounding> {
        match tokio::time::timeout(CURSOR_CONTEXT_WAIT, self.0).await {
            Ok(Ok(context)) => {
                trace_log!(chars = context.as_ref().map(Surrounding::chars), "cursor context read");
                context
            }
            Ok(Err(_)) => {
                tracing::warn!(operation = "read cursor context", "continuing without cursor context");
                None
            }
            Err(_) => {
                trace_log!(
                    wait_ms = CURSOR_CONTEXT_WAIT.as_millis() as u64,
                    "cursor context not read in time, dropped"
                );
                None
            }
        }
    }
}

struct Actor {
    deps: Deps,
    history: History,
    /// Lifted when the microphone stops, which restores the audio.
    mute: Mute,
    hud: watch::Sender<HudState>,
    run_kind: watch::Sender<RunKind>,
    tx: mpsc::UnboundedSender<Msg>,
    state: State,
    /// Each timer and task carries the value it started under and is ignored once this has moved on. Not every
    /// transition bumps it, so a handler checks the state as well.
    epoch: u64,
    recording_started: watch::Sender<Option<Instant>>,
    processing: watch::Sender<ProcessingEstimate>,
    timings: TimingHistory,
    step_times: watch::Sender<StepTimes>,
    hide_generation: u64,
    hide_paused: bool,
    /// The latest inserted dictation, until it is read again for the words the user corrected.
    read_back: Option<ReadBack>,
    suggestions: Arc<WordbookSuggestions>,
    /// The debug-log span of the latest run; every message is handled inside it, and the tasks of the run carry it.
    span: Span,
}

pub fn spawn(deps: Deps) -> DictationHandle {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let (hud_tx, hud_rx) = watch::channel(HudState::Hidden);
    let (run_kind_tx, run_kind_rx) = watch::channel(RunKind::default());
    let (started_tx, started_rx) = watch::channel(None);
    let (processing_tx, processing_rx) = watch::channel(ProcessingEstimate::default());
    let (step_times_tx, step_times_rx) = watch::channel(StepTimes::default());
    let mute = Mute::default();
    let suggestions = Arc::new(WordbookSuggestions::new(deps.config.clone()));
    tokio::spawn(clear_when_switched_off(deps.config.subscribe(), suggestions.clone()));
    let mut actor = Actor {
        history: History::new(deps.store.clone(), deps.audio_dir.clone()),
        mute: mute.clone(),
        deps,
        hud: hud_tx,
        run_kind: run_kind_tx,
        tx: tx.clone(),
        state: State::Idle,
        epoch: 0,
        recording_started: started_tx,
        processing: processing_tx,
        timings: TimingHistory::default(),
        step_times: step_times_tx,
        hide_generation: 0,
        hide_paused: false,
        read_back: None,
        suggestions: suggestions.clone(),
        span: Span::none(),
    };
    tokio::spawn(async move {
        while let Some(m) = rx.recv().await {
            if let Msg::ShutDown(done) = m {
                off_worker(|| actor.end_run());
                actor.history.written().await;
                let _ = done.send(());
                break;
            }
            off_worker(|| actor.handle(m));
        }
    });
    DictationHandle {
        tx,
        hud: hud_rx,
        run_kind: run_kind_rx,
        recording_started: started_rx,
        processing: processing_rx,
        step_times: step_times_rx,
        mute,
        suggestions,
    }
}

/// Opening a microphone or reading a selection can block for seconds, so the worker first gives its other tasks away.
/// Only a multi-threaded runtime has another worker to take them.
fn off_worker<T>(work: impl FnOnce() -> T) -> T {
    match Handle::current().runtime_flavor() {
        RuntimeFlavor::MultiThread => tokio::task::block_in_place(work),
        _ => work(),
    }
}

/// Wordbook words are a hint only: without them the dictation still runs.
pub(crate) async fn load_wordbook(store: Arc<Store>) -> Vec<WordbookEntry> {
    let loaded = tokio::task::spawn_blocking(move || store.wordbook_entries(None))
        .await
        .map_err(|e| e.to_string())
        .and_then(|words| words.map_err(|e| e.to_string()));
    loaded.unwrap_or_else(|error| {
        tracing::warn!(operation = "load wordbook", %error, "continuing without wordbook words");
        Vec::new()
    })
}

impl Actor {
    fn set_hud(&self, s: HudState) {
        self.hud.send_replace(s);
    }

    fn schedule_hide(&mut self, after: Duration) {
        self.hide_generation += 1;
        self.hide_paused = false;
        let (tx, epoch, generation) = (self.tx.clone(), self.epoch, self.hide_generation);
        tokio::spawn(async move {
            tokio::time::sleep(after).await;
            let _ = tx.send(Msg::Hide(epoch, generation));
        });
    }

    fn go_idle(&mut self) {
        trace_log!("run ended, the HUD is hidden");
        self.hide_paused = false;
        self.epoch += 1;
        self.state = State::Idle;
        self.set_hud(HudState::Hidden);
    }

    fn show_error(
        &mut self,
        kind: ErrorKind,
        detail: String,
        action: ErrorAction,
        retry: Option<(Arc<AudioClip>, Meta)>,
    ) {
        trace_log!(kind = ?kind, detail = %detail, action = ?action, "error shown");
        self.state = State::Showing { clip: retry };
        self.set_hud(HudState::Error { kind, detail, action });
        self.schedule_hide(ERROR_LINGER);
    }

    /// Like an error for the shortcuts, the linger and the hover, but nothing failed and there is nothing to retry.
    fn show_not_recognized(&mut self) {
        trace_log!("instruction not recognized, notice shown");
        self.state = State::Showing { clip: None };
        self.set_hud(HudState::NotRecognized);
        self.schedule_hide(ERROR_LINGER);
    }

    fn handle(&mut self, m: Msg) {
        let span = self.span.clone();
        let _entered = span.enter();
        match m {
            Msg::Cmd(c) => self.command(c),
            Msg::PipelinePhase(g, PipelinePhase::Polishing { input_chars, started }) if g == self.epoch => {
                if let State::Processing { models, .. } = self.state {
                    let estimate = self.timings.polishing(models.polish, input_chars);
                    self.processing.send_modify(|p| p.polishing = Some((started, estimate)));
                    self.set_hud(HudState::Polishing);
                }
            }
            Msg::Done(g, r) if g == self.epoch && matches!(self.state, State::Processing { .. }) => self.done(r),
            Msg::Step(g, r) if g == self.epoch => self.step_result(r),
            Msg::Delivered(g, delivery) if g == self.epoch && matches!(self.state, State::Delivering { .. }) => {
                self.delivered(delivery)
            }
            Msg::Hide(g, generation)
                if g == self.epoch
                    && generation == self.hide_generation
                    && !self.hide_paused
                    && matches!(self.state, State::Showing { .. }) =>
            {
                self.go_idle()
            }
            Msg::RecordingLimit(g) if g == self.epoch && matches!(self.state, State::Listening { .. }) => {
                self.finish_listening()
            }
            Msg::SelectionCaptured(g, selection) if g == self.epoch => self.selection_captured(selection),
            Msg::RevealCapsule(g) if g == self.epoch => self.reveal_capsule(),
            Msg::ReadBack(g) if g == self.epoch && matches!(self.state, State::Listening { .. }) => {
                self.read_back_now()
            }
            _ => {}
        }
    }

    fn command(&mut self, c: Command) {
        let mode = self.deps.config.get().general.record_mode;
        // A shortcut that starts a run is logged as that run's first line, inside the run's own span.
        let starts_run = matches!(self.state, State::Idle | State::Showing { .. })
            && matches!(c, Command::KeyDown | Command::KeyDownMayHandOver | Command::CommandKeyDown);
        // The same press, except that a possible handover holds the capsule back.
        let (c, may_hand_over) = match c {
            Command::KeyDownMayHandOver => (Command::KeyDown, true),
            c => (c, false),
        };
        if !starts_run && !matches!(c, Command::ErrorHover(_)) {
            trace_log!(command = ?c, state = self.state.trace_name(), "command received");
        }
        match (&self.state, c) {
            (State::Idle | State::Showing { .. }, Command::KeyDown) => {
                self.start_recording(mode, Start::Dictation, may_hand_over)
            }
            (State::Idle | State::Showing { .. }, Command::CommandKeyDown) => self.start_command(mode),
            (State::Listening { .. }, Command::KeyDown | Command::CommandKeyDown) => self.finish_listening(),
            // Hold ends when the press that started or took over the recording is released.
            (State::Listening { command: None, .. }, Command::KeyUp) if mode == RecordMode::Hold => {
                self.finish_listening()
            }
            (State::Listening { command: Some(_), .. }, Command::CommandKeyUp) if mode == RecordMode::Hold => {
                self.finish_listening()
            }
            // The press that started this recording turned out to be the other shortcut's: same run, other kind.
            (State::Listening { command: None, .. }, Command::KeyToCommand) => {
                self.trace_handover();
                self.convert_to_command();
                self.reveal_capsule();
            }
            (State::Listening { command: Some(_), .. }, Command::CommandToKey) => {
                self.trace_handover();
                self.convert_to_dictation();
            }
            // Typing, right after the press that started this recording.
            (State::Listening { .. }, Command::ChordAbort) => self.cancel_listening(),
            (State::Listening { .. }, Command::Finish) => self.finish_listening(),
            (State::Listening { .. }, Command::Cancel) => self.cancel_listening(),
            (State::Listening { command: Some(_), .. }, Command::PolishSelection) => self.polish_selection(),
            (State::Listening { command: Some(_), .. }, Command::TypeInstruction) => self.type_instruction(),
            (State::Processing { .. }, Command::Cancel | Command::Stop) => self.cancel_processing(),
            (State::Command(_), Command::Cancel | Command::Stop | Command::Dismiss) => self.close_command(),
            (State::Command(_), Command::SubmitInstruction(text)) => self.submit_instruction(text),
            (State::Command(_), Command::SubmitText(text)) => self.submit_text(text),
            (State::Command(_), Command::Choose(intent)) => self.choose(intent),
            (State::Command(_), Command::Replace(text)) => self.replace_result(text),
            (State::Command(_), Command::CopyResult(text)) => self.copy_result(text),
            (State::Showing { .. }, Command::ErrorHover(over))
                if matches!(*self.hud.borrow(), HudState::Error { .. } | HudState::NotRecognized) =>
            {
                self.error_hover(over)
            }
            (State::Showing { .. }, Command::Retry) => self.retry(),
            (State::Showing { .. }, Command::Dismiss | Command::Cancel) => self.go_idle(),
            // Insertion cannot be cancelled and a partial one is never retried, so every command but a key press is
            // ignored. One press is kept and starts listening once the outcome is shown.
            (State::Delivering { .. }, Command::KeyDown) => self.hold_pending_press(Some(Start::Dictation)),
            (State::Delivering { .. }, Command::CommandKeyDown) => self.hold_pending_press(Some(Start::Command)),
            // The held press turned out to be the other shortcut's, as during a recording.
            (State::Delivering { pending: Some(Start::Dictation), .. }, Command::KeyToCommand) => {
                self.hold_pending_press(Some(Start::Command))
            }
            (State::Delivering { pending: Some(Start::Command), .. }, Command::CommandToKey) => {
                self.hold_pending_press(Some(Start::Dictation))
            }
            // Hold mode ends a recording on release, so a press that is already over must not start one.
            (State::Delivering { pending: Some(Start::Dictation), .. }, Command::KeyUp)
            | (State::Delivering { pending: Some(Start::Command), .. }, Command::CommandKeyUp)
                if mode == RecordMode::Hold =>
            {
                self.hold_pending_press(None)
            }
            // A cancel cannot stop the insertion, but it withdraws a press made during it.
            (State::Delivering { .. }, Command::Cancel | Command::ChordAbort) => self.hold_pending_press(None),
            _ => {}
        }
    }

    /// Dito quits: a recording or a run in progress is kept in the history as cancelled. That includes a command whose
    /// result is being typed, which the quit cuts off; a dictation's row was queued before its typing began.
    fn end_run(&mut self) {
        let span = self.span.clone();
        let _entered = span.enter();
        match &mut self.state {
            State::Listening { .. } => self.cancel_listening(),
            State::Processing { .. } => self.cancel_processing(),
            State::Command(_) => self.close_command(),
            State::Delivering { .. } => {
                if let State::Delivering { origin: Origin::Command(run), .. } =
                    std::mem::replace(&mut self.state, State::Idle)
                {
                    self.finish_run(*run, CommandOutcome::Cancelled, None);
                }
            }
            State::Idle | State::Showing { .. } => {}
        }
    }

    /// Ends the run at once instead of waiting for its task to report back: a task that died never does.
    fn cancel_processing(&mut self) {
        let State::Processing { cancel, .. } = &self.state else { return };
        cancel.cancel();
        self.done(Err(PipelineError::Cancelled));
    }

    fn hold_pending_press(&mut self, start: Option<Start>) {
        if let State::Delivering { pending, .. } = &mut self.state {
            *pending = start;
        }
    }

    fn error_hover(&mut self, over: bool) {
        if over && !self.hide_paused {
            self.hide_paused = true;
            self.hide_generation += 1;
        } else if !over && self.hide_paused {
            // Leaving always grants a full reading interval, even after a late hover.
            self.schedule_hide(ERROR_LINGER);
        }
    }

    fn start_listening(&mut self, mode: RecordMode, start: Start) {
        self.start_recording(mode, start, false)
    }

    /// `hold_capsule`: the capsule waits [`CHORD_HOLD`] before it shows the recording, unless a handover or the next
    /// press decides it sooner. The recording, its timers and the run's state start now either way.
    fn start_recording(&mut self, mode: RecordMode, start: Start, hold_capsule: bool) {
        self.epoch += 1;
        let kind = match start {
            Start::Dictation => RunKind::Dictation,
            Start::Command => RunKind::Command,
        };
        self.run_kind.send_replace(kind);
        let id = RunId::new(if kind == RunKind::Command { 'c' } else { 'd' });
        self.span = trace::run_span(&id);
        let span = self.span.clone();
        let _entered = span.enter();
        trace_log!(kind = ?kind, mode = ?mode, hold_capsule, "shortcut down, run started");
        if let Err(detail) = self.deps.env.recorder.start() {
            trace_log!(error = %detail, "recording did not start");
            self.show_error(ErrorKind::Mic, detail.to_string(), ErrorAction::OpenSettings, None);
            return;
        }
        trace_log!("recording started");
        let command_selection = match start {
            Start::Command => Some(self.capture_selection()),
            Start::Dictation => None,
        };
        if let Some(selection) = &command_selection {
            commands::trace_selection(selection.as_deref(), None);
        }
        self.deps.env.focus_warmer.warm();
        let cursor_context = match start {
            Start::Dictation => self.read_cursor_context(),
            Start::Command => None,
        };
        let warm_up = self.warm_up_engines();
        let pre = matches!(start, Start::Dictation).then(|| self.pre_transcribe()).flatten();
        if self.deps.config.get().general.music_mute == MusicMuteMode::Auto {
            *self.mute.lock().expect("mute lock") = Some(self.deps.env.music_mute.mute_if_active());
        }
        let app = self.deps.env.frontmost.frontmost();
        // The app's name is recorded with every entry; the history resolves the label against the current prompts
        // list at display time, so removing an app reads Other and adding it back restores its name.
        let meta = Meta {
            target: self.deps.config.get().prompts.for_application(&app.bundle_id),
            app,
            ts: crate::unix_seconds(),
        };
        let command = command_selection.map(|selection| CommandRun::new(selection, &meta));
        let started = Instant::now();
        let held_capsule = hold_capsule.then_some(mode);
        self.state = State::Listening {
            meta,
            command,
            pressed: started,
            held_capsule,
            warm_up: Some(warm_up),
            pre,
            cursor_context,
        };
        self.recording_started.send_replace(Some(started));
        if hold_capsule {
            // Whatever the HUD showed (an outcome, an error) gives way now, as it would to the capsule.
            self.set_hud(HudState::Hidden);
            self.schedule_capsule_reveal();
        } else {
            self.set_hud(HudState::Listening { mode });
        }
        self.schedule_recording_limit();
        self.schedule_read_back();
    }

    /// Reads the dictation before this recording once the press cannot turn out to be typing any more: a modifier
    /// held to type must not end the user's time to correct it.
    fn schedule_read_back(&self) {
        if self.read_back.is_none() {
            return;
        }
        let (tx, epoch) = (self.tx.clone(), self.epoch);
        tokio::spawn(async move {
            tokio::time::sleep(WARM_UP_DELAY).await;
            let _ = tx.send(Msg::ReadBack(epoch));
        });
    }

    fn read_back_now(&mut self) {
        if let Some(read_back) = self.read_back.take() {
            read_back.now();
        }
    }

    /// Starts reading the text around the cursor on the blocking pool, for polish to take as reference. Nothing is read
    /// when polish is off, or for a cloud model the user has not allowed it for.
    fn read_cursor_context(&self) -> Option<CursorContextRead> {
        let cfg = self.deps.config.get();
        if !cfg.polish.enabled || !cfg.uses_surrounding_text() {
            return None;
        }
        let (source, span) = (self.deps.env.selection.clone(), self.span.clone());
        Some(CursorContextRead(tokio::task::spawn_blocking(move || span.in_scope(|| source.cursor_context()))))
    }

    /// Uses the time the user speaks to get the cloud engines of the run ready. The task sends the actor nothing, so
    /// no epoch guards it; dropping the returned warm-up stops it.
    fn warm_up_engines(&self) -> WarmUp {
        let stop = CancellationToken::new();
        let (text_now, text_now_rx) = oneshot::channel();
        let (engines, cfg, stopped) = (self.deps.engines.clone(), self.deps.config.get(), stop.clone());
        let warm_up = async move {
            tokio::select! {
                () = tokio::time::sleep(WARM_UP_DELAY) => engines.warm_up(&cfg).await,
                Ok(()) = text_now_rx => engines.warm_up_text(&cfg).await,
            }
        };
        tokio::spawn(async move { stopped.run_until_cancelled(warm_up).await }.instrument(self.span.clone()));
        WarmUp { _stop: stop.drop_guard(), text_now: Some(text_now) }
    }

    /// Starts once a typing chord or a handover to the command shortcut would have ended the recording, like the
    /// warm-up. Like it, the task sends the actor nothing: the recording collects its result when it ends.
    fn pre_transcribe(&self) -> Option<PreTranscriber> {
        let deps = StreamDeps {
            engines: self.deps.engines.clone(),
            cfg: self.deps.config.get(),
            store: self.deps.store.clone(),
            detectors: self.deps.detectors.clone(),
            meeting: self.deps.meeting.clone(),
        };
        PreTranscriber::start(deps, self.deps.env.recorder.tap(), WARM_UP_DELAY, self.span.clone())
    }

    fn schedule_capsule_reveal(&self) {
        let (tx, epoch) = (self.tx.clone(), self.epoch);
        tokio::spawn(async move {
            tokio::time::sleep(CHORD_HOLD).await;
            let _ = tx.send(Msg::RevealCapsule(epoch));
        });
    }

    /// Shows the capsule of a recording that held it back; a recording whose capsule is already up is untouched.
    fn reveal_capsule(&mut self) {
        let State::Listening { held_capsule, .. } = &mut self.state else { return };
        if let Some(mode) = held_capsule.take() {
            self.set_hud(HudState::Listening { mode });
        }
    }

    /// How long after the first key the other shortcut's keys arrived, for tuning [`CHORD_HOLD`].
    fn trace_handover(&self) {
        if let State::Listening { pressed, held_capsule, .. } = &self.state {
            trace_log!(
                chord_gap_ms = pressed.elapsed().as_millis() as u64,
                capsule_held = held_capsule.is_some(),
                "the press was handed over to the other shortcut"
            );
        }
    }

    fn schedule_recording_limit(&self) {
        let (tx, epoch) = (self.tx.clone(), self.epoch);
        let deadline = tokio::time::Instant::now() + MAX_RECORDING_DURATION;
        tokio::spawn(async move {
            tokio::time::sleep_until(deadline).await;
            let _ = tx.send(Msg::RecordingLimit(epoch));
        });
    }

    /// Ends the recording. A dictation's spans recognized so far come with it, without waiting for one in progress.
    /// `finishing`: the recording goes on to be processed, so the recorder may wait for its last audio.
    fn take_listening(&mut self, finishing: bool) -> Option<Recorded> {
        let State::Listening { meta, command, pre, cursor_context, warm_up, .. } =
            std::mem::replace(&mut self.state, State::Idle)
        else {
            return None;
        };
        let streamed = pre.and_then(PreTranscriber::finish);
        self.recording_started.send_replace(None);
        let recorder = &self.deps.env.recorder;
        let clip = Arc::new(if finishing { recorder.stop() } else { recorder.abort() });
        lift(&self.mute); // music returns only after the microphone has actually stopped
        trace_log!(
            duration_ms = clip.duration_ms(),
            rms = %format!("{:.4}", clip.rms()),
            peak = %format!("{:.4}", clip.peak()),
            silent = clip.is_effectively_silent(),
            "recording stopped"
        );
        Some(Recorded { meta, clip, command, gathered: Gathered { streamed, cursor_context, warm_up } })
    }

    fn cancel_listening(&mut self) {
        let Some(Recorded { meta, clip, command, .. }) = self.take_listening(false) else { return };
        trace_log!("recording cancelled");
        // A command cancelled while recording leaves nothing behind: nothing was decided yet and its audio is not kept.
        if command.is_none() && !clip.is_effectively_silent() {
            // No engine has run yet, so there is nothing to label.
            self.record_history(&meta, &clip, &EngineLabels::default(), HistoryKind::Cancelled, None, None);
        }
        self.go_idle();
    }

    fn finish_listening(&mut self) {
        let Some(Recorded { meta, clip, command, mut gathered }) = self.take_listening(true) else { return };
        self.read_back_now();
        match command {
            Some(run) => self.transcribe_instruction(clip, run),
            None => {
                // A silent clip is turned away before any request, so it has nothing to warm up for.
                gathered.warm_up =
                    gathered.warm_up.take().filter(|_| !clip.is_effectively_silent()).map(WarmUp::for_requests);
                self.process(meta, clip, gathered)
            }
        }
    }

    fn retry(&mut self) {
        let State::Showing { clip } = std::mem::replace(&mut self.state, State::Idle) else { return };
        match clip {
            Some((clip, meta)) => {
                trace_log!("retrying the dictation with the same recording");
                self.process(meta, clip, Gathered::default())
            }
            None => self.go_idle(),
        }
    }

    /// `gathered` is what the dictation collected while recording; a retry has none of it.
    fn process(&mut self, meta: Meta, clip: Arc<AudioClip>, gathered: Gathered) {
        let Gathered { streamed, cursor_context, warm_up } = gathered;
        self.epoch += 1;
        let cancel = CancellationToken::new();
        let epoch = self.epoch;
        let cfg = self.deps.config.get();
        let models = Models::new(&cfg.asr, &cfg.text_model);
        let labels = cfg.engine_labels();
        let streamed = streamed.filter(|streamed| {
            let current = streamed.recognized_as(&cfg);
            if !current {
                trace_log!("the speech engine changed while recording, the dictation is recognized whole");
            }
            current
        });
        // As in the pipeline: spans that do not map onto a clip with a trimmed lead-in leave the whole clip to do.
        let recognized = streamed.as_ref().and_then(|s| clip.live_to_trimmed_offset(s.pre.cut())).unwrap_or(0);
        let pending_samples = clip.samples.len() - recognized;
        let pending_secs = pending_samples as f32 / crate::audio::SAMPLE_RATE as f32;
        self.processing.send_replace(ProcessingEstimate {
            transcription_secs: self.timings.transcription(models.asr, pending_secs),
            polishing: None,
        });
        self.set_hud(HudState::Transcribing);
        trace_log!(
            audio_ms = clip.duration_ms(),
            app = %meta.app.name,
            style = ?meta.target,
            asr = ?labels.asr,
            polish = ?labels.polish,
            "dictation processing started"
        );
        let (tx, engines, store) = (self.tx.clone(), self.deps.engines.clone(), self.deps.store.clone());
        let (job_clip, style, token) = (clip.clone(), meta.target.clone(), cancel.clone());
        let span = self.span.clone();
        tokio::spawn(
            async move {
                let streamed_or_wordbook = async {
                    match streamed {
                        Some(Streamed { pre, wordbook, .. }) => (Some(pre), wordbook),
                        None => (None, load_wordbook(store).await),
                    }
                };
                let ((pre, words), context) =
                    tokio::join!(streamed_or_wordbook, async { cursor_context?.collect().await });
                let phase_tx = tx.clone();
                let on_phase = move |p: PipelinePhase| {
                    if matches!(p, PipelinePhase::Polishing { .. }) {
                        let _ = phase_tx.send(Msg::PipelinePhase(epoch, p));
                    }
                };
                let r = pipeline::run(
                    engines.as_ref(),
                    &cfg,
                    &PipelineJob { clip: &job_clip, target: style, wordbook: &words, pre: pre.as_ref(), context },
                    &on_phase,
                    &token,
                )
                .await;
                let _ = tx.send(Msg::Done(epoch, r));
            }
            .instrument(span),
        );
        self.state = State::Processing { meta, clip, cancel, models, labels, _warm_up: warm_up };
    }

    fn done(&mut self, result: Result<Output, PipelineError>) {
        let State::Processing { meta, clip, models, labels, .. } = std::mem::replace(&mut self.state, State::Idle)
        else {
            return;
        };
        self.epoch += 1;
        match result {
            Ok(out) => {
                trace_log!(
                    asr_ms = out.asr_ms,
                    polish_ms = out.polish_ms,
                    polished = out.polished.is_some(),
                    polish_error = ?out.polish_error.as_ref().map(ToString::to_string),
                    text = ?out.text(),
                    "dictation processed"
                );
                self.timings.record(models, clip.duration_ms(), &out);
                self.step_times.send_modify(|times| times.record(models, &out));
                self.deliver(&meta, &clip, &labels, out);
            }
            Err(PipelineError::Cancelled) => {
                trace_log!("dictation cancelled while processing");
                self.record_history(&meta, &clip, &labels, HistoryKind::Cancelled, None, None);
                self.go_idle();
            }
            Err(PipelineError::Failed(e)) => {
                trace_log!(kind = ?e.kind, error = %e, "dictation failed");
                self.fail(meta, clip, &labels, e)
            }
        }
    }

    /// Typing runs on the blocking pool: the platform sink sleeps while it polls focus and restores the clipboard, and
    /// the actor must keep serving commands meanwhile. History is queued before the insertion starts, so a crash while
    /// typing does not lose the text.
    fn deliver(&mut self, meta: &Meta, clip: &Arc<AudioClip>, labels: &EngineLabels, out: Output) {
        let polish_error = out.polish_error.as_ref().map(ToString::to_string);
        self.record_history(meta, clip, labels, HistoryKind::Dictation, Some(&out), polish_error);
        let method = self.deps.config.get().general.insert_method;
        let (sink, text) = (self.deps.env.sink.clone(), out.text().to_owned());
        trace_log!(?method, chars = text.chars().count(), "delivering at the cursor");
        let content = if out.polish_error.is_some() { Content::Unpolished } else { Content::Text };
        self.start_delivery(move || sink.deliver(&text, method), content, Origin::Dictation(Box::new(out)));
    }

    /// Runs `work` on the blocking pool and enters `Delivering`; its result comes back as `Msg::Delivered`.
    fn start_delivery(&mut self, work: impl FnOnce() -> Delivery + Send + 'static, content: Content, origin: Origin) {
        let span = self.span.clone();
        let inserting = tokio::task::spawn_blocking({
            let span = span.clone();
            move || span.in_scope(work)
        });
        let (tx, epoch) = (self.tx.clone(), self.epoch);
        tokio::spawn(
            async move {
                // A panicking sink must not leave the actor waiting for a result that never comes. The error quotes the
                // panic, which can hold the text, so it is not logged (ADR-0008).
                let delivery = inserting.await.unwrap_or_else(|error| {
                    tracing::warn!(operation = "deliver text", "insertion task failed");
                    Delivery::Failed(error.to_string())
                });
                let _ = tx.send(Msg::Delivered(epoch, delivery));
            }
            .instrument(span),
        );
        self.state = State::Delivering { pending: None, content, origin };
    }

    /// Starts the recording whose key press was held back during the insertion.
    fn delivered(&mut self, delivery: Delivery) {
        let State::Delivering { pending, content, origin } = std::mem::replace(&mut self.state, State::Idle) else {
            return;
        };
        trace_log!(delivery = ?delivery, "delivery finished");
        match origin {
            Origin::Command(run) => self.finish_delivered_command(*run, &delivery, content == Content::Replacement),
            Origin::Dictation(out) if delivery == Delivery::Inserted => {
                self.read_back = ReadBack::schedule(&self.deps, self.suggestions.clone(), &out, self.span.clone());
            }
            Origin::Dictation(_) => {}
        }
        match delivery {
            Delivery::Inserted => {
                let hud = match content {
                    Content::Text => HudState::Inserted,
                    Content::Unpolished => HudState::NotPolished,
                    Content::Replacement => HudState::Replaced,
                };
                self.show_outcome(hud, SUCCESS_FLASH);
            }
            Delivery::Copied if content == Content::Unpolished => {
                self.show_outcome(HudState::NotPolishedCopied, COPIED_FLASH)
            }
            Delivery::Copied => self.show_outcome(HudState::Copied, COPIED_FLASH),
            Delivery::Failed(detail) => self.show_error(ErrorKind::Other, detail, ErrorAction::CloseOnly, None),
        }
        if let Some(start) = pending {
            let mode = self.deps.config.get().general.record_mode;
            self.start_listening(mode, start);
        }
    }

    fn show_outcome(&mut self, hud: HudState, linger: Duration) {
        trace_log!(outcome = ?hud, "outcome shown");
        self.state = State::Showing { clip: None };
        self.set_hud(hud);
        self.schedule_hide(linger);
    }

    fn fail(&mut self, meta: Meta, clip: Arc<AudioClip>, labels: &EngineLabels, e: ProviderError) {
        // Only a silent or very short clip leaves nothing behind (ADR-0003).
        if e.kind != ErrorKind::NoSpeech || !clip.is_effectively_silent() {
            self.record_history(&meta, &clip, labels, HistoryKind::Failed, None, Some(e.to_string()));
        }
        let action = match e.kind {
            ErrorKind::Mic | ErrorKind::Auth => ErrorAction::OpenSettings,
            _ => ErrorAction::Retry,
        };
        self.show_error(e.kind, e.message, action, Some((clip, meta)));
    }

    fn record_history(
        &self,
        meta: &Meta,
        clip: &Arc<AudioClip>,
        labels: &EngineLabels,
        kind: HistoryKind,
        out: Option<&Output>,
        error: Option<String>,
    ) {
        let entry = NewHistory {
            ts: meta.ts,
            kind,
            style: meta.target.clone(),
            app: meta.app.name.clone(),
            lang: out.map(|o| o.lang.code().to_string()).unwrap_or_default(),
            duration_ms: clip.duration_ms(),
            raw: out.map(|o| o.raw.clone()).unwrap_or_default(),
            polished: out.and_then(|o| o.polished.clone()),
            error,
            audio_path: None,
            engines: labels.clone(),
            timings: StepMillis {
                asr: out.map(|o| o.asr_ms),
                polish: out.filter(|o| o.polished.is_some()).map(|o| o.polish_ms),
            },
            source: None,
            command: None,
        };
        trace_log!(kind = ?kind, "history row queued");
        self.history.save(clip.clone(), format!("{}-{}.wav", meta.ts, self.epoch), entry);
    }
}

#[cfg(test)]
mod tests;
