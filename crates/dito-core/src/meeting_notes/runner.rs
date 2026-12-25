//! Runs the notes jobs serially and publishes each successful hint or memo chunk.

use std::future::Future;
use std::hash::{Hash, Hasher};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{Mutex, watch};
use tokio::time::Instant;
use tokio_util::sync::{CancellationToken, DropGuard};

use super::lang::{Judge, meeting_lang};
use super::prompt::{
    Budget, Frame, Hint, MAX_TRAIL, Memo, Notes, ReplyError, hint_request, hint_window, memo_request, read_hint,
    read_memo,
};
use super::saved;
use super::schedule::{self, Job, Outcome, Poll, Scheduler};
use crate::chat::Limits;
use crate::controller::HudState;
use crate::error::ProviderError;
use crate::health::wait_while_stopping;
use crate::i18n::Lang;
use crate::provider::{ChatCancel, ChatRequest, TextModel};
use crate::store::Store;
use crate::transcription::{
    ActiveRecording, MeetingContext, RecordingPhase, SpeakerNames, TranscriptionStatus, Utterance,
};

#[derive(Debug, Clone, Copy)]
pub struct Cadence {
    pub look_every: Duration,
    pub hint_every: Duration,
    pub final_gap: Duration,
}

impl Default for Cadence {
    fn default() -> Self {
        Self { look_every: Duration::from_secs(2), hint_every: schedule::HINT_EVERY, final_gap: schedule::FINAL_GAP }
    }
}

const MEMO_CHUNK_CHARS: usize = 6_000;

/// Why there are no notes to write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unavailable {
    /// The chat model could not be started.
    ModelFailed(String),
}

/// The chat model, ready to answer, with what the request must respect.
pub struct NotesModel {
    pub model: Arc<dyn TextModel>,
    pub limits: Limits,
    /// The cloud model this is, as [`NotesModelSource::cloud`] names it; `None` for a model on this Mac. The notes
    /// choose a local model's temperature; a cloud model keeps the one its configuration names.
    pub cloud: Option<String>,
    /// The model can switch its reasoning off, which a summary has no use for.
    pub thinking_off: bool,
    /// The output limit the model's settings name, which a model that thinks keeps when it is the larger one.
    pub max_tokens: Option<u32>,
}

/// What asking for the model returns.
pub type ModelFuture<'a> = Pin<Box<dyn Future<Output = Result<NotesModel, Unavailable>> + Send + 'a>>;

/// Where the model comes from. The app implements it over its chat settings, local or cloud.
pub trait NotesModelSource: Send + Sync {
    /// The model is not in memory yet, so asking for it takes a while.
    fn loading(&self) -> bool {
        false
    }

    /// The model is leaving memory and refuses every request until it has.
    fn stopping(&self) -> bool {
        false
    }

    /// Identifies the cloud model in use, so another configuration never passes for it. `None` for a local model.
    fn cloud(&self) -> Option<String>;

    fn model(&self) -> ModelFuture<'_>;
}

#[derive(Clone)]
pub struct NotesDeps {
    pub store: Arc<Store>,
    pub status: watch::Receiver<TranscriptionStatus>,
    /// What a dictation is doing. After a meeting the notes leave a local model to it.
    pub dictation: watch::Receiver<HudState>,
    pub source: Arc<dyn NotesModelSource>,
    /// The speakers' names in the interface language, for a meeting whose language has no name.
    pub me: String,
    pub others: String,
    /// The language the user set as the one they speak, if any: the notes' language while too little was said to
    /// tell, never the interface language.
    pub prior: Option<Lang>,
    /// The local time zone's offset, for the time marks of the transcript.
    pub offset_secs: i32,
    pub cadence: Cadence,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotesPhase {
    /// Nothing has been said yet.
    Waiting,
    /// A request is running; `loading_model` while the model is still being brought into memory.
    Working {
        loading_model: bool,
    },
    Ready,
    Unavailable(Unavailable),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Stale {
    /// Two or more consecutive hint failures.
    pub hint: bool,
    /// The last memo chunk failed.
    pub memo: bool,
}

/// What the saved memo of an ended meeting leaves out.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Left {
    /// The meeting is being recorded, read or written.
    #[default]
    Unread,
    Nothing,
    /// Speech after the memo, or all of it when there is no memo. A memo that found nothing to note leaves none.
    Speech,
    /// Nobody said anything.
    NoSpeech,
}

impl Left {
    fn of(context: &MeetingContext, memo: &Memo) -> Self {
        if context.utterances.is_empty() {
            Self::NoSpeech
        } else if context.covered_ms() > memo.covered_ms {
            Self::Speech
        } else {
            Self::Nothing
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotesView {
    pub phase: NotesPhase,
    /// The last notes that were written. They stay through a failed request.
    pub notes: Option<Notes>,
    pub stale: Stale,
    /// The recording has ended and only the final memo may still be running.
    pub ended: bool,
    pub left: Left,
    /// The cloud model that may get what the memo leaves out, `Some(None)` when only a model on this Mac may. A run
    /// that is there when the user ends the recording settles on the model in use then. One that starts later may send
    /// to no cloud model unless the user asked for it.
    pub agreed: Option<Option<String>>,
    /// Counts publications, so a view redraws only for news.
    pub seq: u64,
}

impl NotesView {
    /// Whether the rest of the transcript may go to the chat model in use, `cloud` if it is a cloud model.
    pub fn may_send_to(&self, cloud: Option<&str>) -> bool {
        match (&self.agreed, cloud) {
            (Some(agreed), Some(cloud)) => agreed.as_deref() == Some(cloud),
            _ => true,
        }
    }
}

/// What a run is there for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Purpose {
    /// The panel is open on the meeting being recorded: topics, memos, and one last memo after the end.
    Live,
    /// Shows what is saved with an ended meeting. No model is asked.
    Read,
    /// Writes what the memo of an ended meeting leaves out. The transcript goes to a model on this Mac or to `cloud`,
    /// the model the user agreed to, and to no other.
    Finish { cloud: Option<String> },
}

/// A run and what it shows. Dropping it ends the work.
pub(super) struct NotesHandle {
    view: watch::Receiver<NotesView>,
    _end: DropGuard,
}

impl NotesHandle {
    pub fn view(&self) -> NotesView {
        self.view.borrow().clone()
    }

    pub fn subscribe(&self) -> watch::Receiver<NotesView> {
        self.view.clone()
    }

    pub fn is_over(&self) -> bool {
        self.view.has_changed().is_err()
    }
}

/// Needs a Tokio runtime. `seed` is the notes an earlier run of the same meeting left, so the memo is not written
/// again and the meeting keeps its language. Without one, the memo saved with the meeting is read first and shown.
/// Every memo chunk that succeeds is saved with the meeting; the topic hints are not. Runs that share `turn` ask a
/// local model one at a time.
pub(super) fn spawn(
    deps: NotesDeps,
    meeting: i64,
    purpose: Purpose,
    seed: Option<Notes>,
    turn: Arc<Mutex<()>>,
) -> NotesHandle {
    let ended = deps.status.borrow().state.transcript_id() != Some(meeting);
    let phase = match purpose {
        Purpose::Finish { .. } => NotesPhase::Working { loading_model: deps.source.loading() },
        _ if seed.is_some() => NotesPhase::Ready,
        _ => NotesPhase::Waiting,
    };
    let agreed = match &purpose {
        Purpose::Live if records(&deps.status.borrow(), meeting) => None,
        Purpose::Live | Purpose::Read => Some(None),
        Purpose::Finish { cloud } => Some(cloud.clone()),
    };
    let initial =
        NotesView { phase, notes: seed.clone(), stale: Stale::default(), ended, left: Left::default(), agreed, seq: 0 };
    let (tx, rx) = watch::channel(initial);
    let cancel = CancellationToken::new();
    let cancelled = cancel.clone();
    tokio::spawn(async move {
        tokio::select! {
            biased;
            () = mark_ended(&deps, meeting, &tx) => unreachable!("the status watcher never completes"),
            () = actor(&deps, meeting, purpose, seed, turn, &tx, cancelled) => {}
        }
    });
    NotesHandle { view: rx, _end: cancel.drop_guard() }
}

fn publish(tx: &watch::Sender<NotesView>, update: impl FnOnce(&mut NotesView)) {
    tx.send_modify(|view| {
        update(view);
        view.seq += 1;
    });
}

async fn actor(
    deps: &NotesDeps,
    meeting: i64,
    purpose: Purpose,
    seed: Option<Notes>,
    turn: Arc<Mutex<()>>,
    view: &watch::Sender<NotesView>,
    cancel: CancellationToken,
) {
    let seed = match seed {
        Some(seed) => Some(seed),
        None => {
            let loaded = tokio::select! {
                loaded = saved::load(&deps.store, meeting) => loaded,
                () = cancel.cancelled() => return,
            };
            if let Some(notes) = &loaded {
                publish(view, |v| {
                    if v.phase == NotesPhase::Waiting {
                        v.phase = NotesPhase::Ready;
                    }
                    v.notes = Some(notes.clone());
                });
            }
            loaded
        }
    };
    let begun = Instant::now();
    let reading = purpose == Purpose::Read;
    let mut live = purpose == Purpose::Live;
    let mut run = Run::new(seed, deps.cadence, turn);
    let mut status = deps.status.clone();
    let mut dictation = deps.dictation.clone();

    loop {
        let current = status.borrow_and_update().clone();
        let active = ActiveRecording::of(&current).filter(|a| a.id == meeting);
        let ending = active.is_none();
        let ended = view.borrow().ended;
        if !records(&current, meeting) {
            settle(view, deps);
        }
        if ending && !ended {
            publish(view, |v| v.ended = true);
        }
        if ending && live {
            live = false;
            // The last memo is worth one more try with a model that could not start earlier.
            run.unavailable = false;
        }
        if ended && !ending {
            // Recorded again: only an open panel writes notes of a recording, in a run of its own.
            return;
        }
        if run.unavailable && ending {
            return;
        }

        if !run.unavailable && !active.is_some_and(|a| a.phase == RecordingPhase::Finishing) {
            let meeting_ms = current.state.elapsed_ms();
            let store = deps.store.clone();
            let read = tokio::task::spawn_blocking(move || MeetingContext::read(&store, &current, meeting));
            let context = tokio::select! {
                read = read => match read {
                    Ok(Ok(Some(context))) => Some(context),
                    Ok(Err(error)) => {
                        tracing::warn!("meeting notes could not read the meeting: {error}");
                        if ending {
                            publish(view, |v| {
                                v.phase = NotesPhase::Ready;
                                v.stale.memo = true;
                                v.left = Left::Speech;
                            });
                            return;
                        }
                        None
                    }
                    Ok(Ok(None)) | Err(_) => return,
                },
                () = cancel.cancelled() => return,
            };
            if let Some(context) = context {
                let latest = ActiveRecording::of(&status.borrow()).filter(|a| a.id == meeting);
                if latest != active {
                    continue;
                }
                if reading {
                    publish(view, |v| v.left = Left::of(&context, &run.notes.memo));
                    return;
                }
                let covered_ms = context.covered_ms();
                let window = hint_window(&context.utterances, covered_ms);
                let fingerprint = hint_fingerprint(&window);
                let poll = run.poll(begun.elapsed(), meeting_ms, covered_ms, active, !window.is_empty(), fingerprint);

                if let Some(job) = run.scheduler.next(&poll) {
                    run.start(job, &poll, &context);
                    publish(view, |v| v.phase = NotesPhase::Working { loading_model: deps.source.loading() });
                    let input = JobInput { job, context: &context, window: &window };
                    let gives_way = ending && deps.source.cloud().is_none();
                    let result = loop {
                        if gives_way {
                            tokio::select! {
                                () = dictation_over(&mut dictation) => {}
                                () = cancel.cancelled() => return,
                            }
                        }
                        let chat_cancel = ChatCancel::default();
                        tokio::select! {
                            biased;
                            () = async {
                                cancel.cancelled().await;
                                chat_cancel.cancel();
                            } => return,
                            result = run.write(&input, deps, view, &chat_cancel) => break result,
                            () = async {
                                dictation_begun(&mut dictation).await;
                                chat_cancel.cancel();
                            }, if gives_way => {}
                        }
                    };
                    if matches!(result, Err(Failure::OtherModel)) {
                        publish(view, |v| {
                            v.phase = NotesPhase::Ready;
                            v.left = Left::of(&context, &run.notes.memo);
                        });
                        return;
                    }
                    let memo_written = matches!(job, Job::Memo { .. }) && result.is_ok();
                    run.finish(job, begun.elapsed(), fingerprint, result, view);
                    if memo_written {
                        saved::save(&deps.store, meeting, &run.notes).await;
                    }
                    continue;
                }
                if ending && !run.scheduler.final_pending(&poll) {
                    publish(view, |v| {
                        if matches!(v.phase, NotesPhase::Working { .. }) {
                            v.phase = NotesPhase::Ready;
                        }
                        v.left = Left::of(&context, &run.notes.memo);
                    });
                    return;
                }
            }
        }

        tokio::select! {
            changed = status.changed() => if changed.is_err() { return },
            () = tokio::time::sleep(deps.cadence.look_every), if !run.unavailable => {}
            () = cancel.cancelled() => return,
        }
    }
}

async fn dictation_over(dictation: &mut watch::Receiver<HudState>) {
    let _ = dictation.wait_for(|hud| !hud.is_busy()).await;
}

async fn dictation_begun(dictation: &mut watch::Receiver<HudState>) {
    if dictation.wait_for(HudState::is_busy).await.is_err() {
        std::future::pending().await
    }
}

struct Run {
    turn: Arc<Mutex<()>>,
    scheduler: Scheduler,
    notes: Notes,
    seeded_coverage: Option<u64>,
    last_hint: Option<u64>,
    batch: Option<MemoBatch>,
    unavailable: bool,
}

impl Run {
    fn new(seed: Option<Notes>, cadence: Cadence, turn: Arc<Mutex<()>>) -> Self {
        let seeded_coverage = seed.as_ref().map(Notes::covered_ms);
        let notes = seed.unwrap_or_default();
        let scheduler = Scheduler::new(
            cadence.hint_every,
            cadence.final_gap,
            notes.now.is_some(),
            notes.memo.span_ms.map(|(_, until)| until),
        );
        Self { turn, scheduler, notes, seeded_coverage, last_hint: None, batch: None, unavailable: false }
    }

    fn poll(
        &self,
        now: Duration,
        meeting_ms: u64,
        covered_ms: u64,
        active: Option<ActiveRecording>,
        has_text: bool,
        fingerprint: u64,
    ) -> Poll {
        let memo = &self.notes.memo;
        Poll {
            now,
            meeting_ms: meeting_ms.max(covered_ms),
            covered_ms,
            has_text,
            hint_changed: self.last_hint.map_or_else(
                || self.seeded_coverage.is_none_or(|seeded| covered_ms > seeded),
                |last| fingerprint != last,
            ),
            memo_changed: has_text && (memo.span_ms.is_none() || covered_ms > memo.covered_ms)
                || self.batch.as_ref().is_some_and(|batch| batch.last || active.is_some()),
            paused: active.is_some_and(|a| a.phase == RecordingPhase::Paused),
            ending: active.is_none(),
        }
    }

    fn start(&mut self, job: Job, poll: &Poll, context: &MeetingContext) {
        self.scheduler.started(job, poll);
        if let Job::Memo { last } = job
            && self.batch.as_ref().is_none_or(|batch| batch.last != last)
        {
            self.batch = Some(MemoBatch::new(context, &self.notes.memo, last));
        }
    }

    fn finish(
        &mut self,
        job: Job,
        now: Duration,
        fingerprint: u64,
        result: Result<(), Failure>,
        view: &watch::Sender<NotesView>,
    ) {
        let (outcome, phase, notes) = match result {
            Ok(()) => {
                if job == Job::Hint {
                    self.last_hint = Some(fingerprint);
                }
                let more = self.batch.is_some();
                let phase = if more && job == (Job::Memo { last: true }) {
                    NotesPhase::Working { loading_model: false }
                } else {
                    NotesPhase::Ready
                };
                (Outcome::Succeeded { more }, phase, Some(self.notes.clone()))
            }
            Err(error) => {
                match job {
                    Job::Hint => tracing::warn!(reason = %error, "meeting notes hint failed"),
                    Job::Memo { .. } => {
                        let chunk = self.batch.take().map_or(1, |batch| batch.written + 1);
                        tracing::warn!(chunk, reason = %error, "meeting notes memo failed");
                    }
                }
                let phase = match error {
                    Failure::Unavailable(why) => {
                        self.unavailable = true;
                        NotesPhase::Unavailable(why)
                    }
                    _ => NotesPhase::Ready,
                };
                (Outcome::Failed, phase, None)
            }
        };
        self.scheduler.finished(job, now, outcome);
        publish(view, |v| {
            v.phase = phase;
            if notes.is_some() {
                v.notes = notes;
            }
            v.stale = Stale { hint: self.scheduler.stale_hint(), memo: self.scheduler.stale_memo() };
        });
    }
}

/// `meeting` is being recorded or paused. The user has ended it once its last speech is being recognized.
fn records(status: &TranscriptionStatus, meeting: i64) -> bool {
    ActiveRecording::of(status).is_some_and(|a| a.id == meeting && a.phase != RecordingPhase::Finishing)
}

fn settle(view: &watch::Sender<NotesView>, deps: &NotesDeps) {
    if view.borrow().agreed.is_none() {
        let cloud = deps.source.cloud();
        publish(view, |v| v.agreed = Some(cloud));
    }
}

/// Follows the end of the recording beside the run, whatever that is waiting for: a request can take minutes, and the
/// user may choose another model meanwhile.
async fn mark_ended(deps: &NotesDeps, meeting: i64, view: &watch::Sender<NotesView>) {
    let mut status = deps.status.clone();
    if view.borrow().agreed.is_none() && status.wait_for(|s| !records(s, meeting)).await.is_ok() {
        settle(view, deps);
    }
    if !view.borrow().ended && status.wait_for(|s| s.state.transcript_id() != Some(meeting)).await.is_ok() {
        publish(view, |v| v.ended = true);
    }
    std::future::pending().await
}

fn hint_fingerprint(window: &[&Utterance]) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for u in window {
        (u.speaker, u.start_ms, &u.text).hash(&mut hasher);
    }
    hasher.finish()
}

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error("model could not start: {0:?}")]
    Unavailable(Unavailable),
    #[error(transparent)]
    Provider(#[from] ProviderError),
    #[error("the chat model was replaced after the meeting")]
    OtherModel,
    #[error("reply rejected: {0:?}")]
    Reply(ReplyError),
    #[error("request timed out after {0:?}")]
    Timeout(Duration),
}

impl From<ReplyError> for Failure {
    fn from(error: ReplyError) -> Self {
        Self::Reply(error)
    }
}

struct MemoBatch {
    utterances: Vec<Utterance>,
    consumed: usize,
    last: bool,
    written: usize,
}

impl MemoBatch {
    /// What was said after the memo. While nothing was worth noting, new speech has the whole meeting judged again.
    fn new(context: &MeetingContext, memo: &Memo, last: bool) -> Self {
        let mut pending: Vec<_> =
            context.utterances.iter().filter(|u| memo.is_empty() || u.end_ms > memo.covered_ms).cloned().collect();
        pending.sort_by_key(|u| u.end_ms);
        Self { utterances: pending, consumed: 0, last, written: 0 }
    }

    fn chunk(&self, max_chars: usize) -> Vec<&Utterance> {
        let mut chunk = Vec::new();
        let mut chars = 0;
        // A watermark may advance past a timestamp only when all utterances ending there were sent.
        for group in self.utterances[self.consumed..].chunk_by(|a, b| a.end_ms == b.end_ms) {
            let len: usize = group.iter().map(|u| u.text.chars().count()).sum();
            if !chunk.is_empty() && chars + len > max_chars {
                break;
            }
            chunk.extend(group);
            chars += len;
        }
        chunk.sort_by_key(|u| u.start_ms);
        chunk
    }
}

struct JobInput<'a> {
    job: Job,
    context: &'a MeetingContext,
    window: &'a [&'a Utterance],
}

impl Run {
    async fn write(
        &mut self,
        input: &JobInput<'_>,
        deps: &NotesDeps,
        view: &watch::Sender<NotesView>,
        cancel: &ChatCancel,
    ) -> Result<(), Failure> {
        let JobInput { job, context, window } = *input;
        let ready = chat_model(&deps.source).await.map_err(Failure::Unavailable)?;
        if !view.borrow().may_send_to(ready.cloud.as_deref()) {
            return Err(Failure::OtherModel);
        }
        // Waiting for the model is not part of a request's time limit.
        let turn = self.turn.clone();
        let _turn = match &ready.cloud {
            None => Some(turn.lock().await),
            Some(_) => None,
        };
        if matches!(view.borrow().phase, NotesPhase::Working { loading_model: true }) {
            publish(view, |v| v.phase = NotesPhase::Working { loading_model: false });
        }
        let budget = Budget { thinking_off: ready.thinking_off, configured: ready.max_tokens };
        let memo_chunk;
        let (judge, utterances) = match job {
            Job::Hint => (Judge::Hint, window),
            Job::Memo { .. } => {
                let max_chars = (ready.limits.context_chars / 2).clamp(2_000, MEMO_CHUNK_CHARS);
                memo_chunk = self.batch.as_ref().expect("a memo job has a batch").chunk(max_chars);
                (Judge::Memo, memo_chunk.as_slice())
            }
        };
        let notes = &mut self.notes;
        let lang = meeting_lang(utterances, notes.lang, deps.prior, judge);
        let frame = Frame {
            context,
            lang: lang.request,
            ui_names: SpeakerNames { me: &deps.me, others: &deps.others },
            offset: deps.offset_secs,
        };
        let mut request = match job {
            Job::Hint => hint_request(&frame, utterances, notes.now.as_ref(), budget),
            Job::Memo { .. } => memo_request(&frame, utterances, &notes.memo, budget),
        };
        if ready.cloud.is_some() {
            // A cloud model keeps the temperature its configuration names, as the chat does: reasoning models
            // refuse any other.
            request.temperature = None;
        }
        let reply = ask(&ready, &request, request_timeout(job), cancel).await?;
        match job {
            Job::Hint => {
                let topic = read_hint(&reply)?;
                add_hint(notes, Hint { topic, covered_ms: context.covered_ms() });
            }
            Job::Memo { .. } => {
                let memo = read_memo(&reply)?;
                let written = utterances.len();
                let (from, until) = utterances
                    .iter()
                    .fold((u64::MAX, 0), |(from, until), u| (from.min(u.start_ms), until.max(u.end_ms)));
                apply_memo(notes, memo, from, until);

                let batch = self.batch.as_mut().expect("a memo job has a batch");
                batch.consumed += written;
                batch.written += 1;
                if batch.consumed == batch.utterances.len() {
                    self.batch = None;
                }
            }
        }
        notes.started_ts = context.started_ts;
        notes.lang = lang.settled;
        Ok(())
    }
}

/// The chat model in use, loaded if it is not in memory. The request is a task of its own, so neither a dictation nor
/// the end of the run cancels a load: that would only make the model refuse everyone until the load is over.
async fn chat_model(source: &Arc<dyn NotesModelSource>) -> Result<NotesModel, Unavailable> {
    wait_while_stopping(|| source.stopping()).await;
    let source = source.clone();
    tokio::spawn(async move { source.model().await })
        .await
        .unwrap_or_else(|error| Err(Unavailable::ModelFailed(error.to_string())))
}

/// A reply without entries found nothing to note in what it read, and the entries there are stay.
fn apply_memo(notes: &mut Notes, memo: Memo, from: u64, until: u64) {
    let from = notes.memo.span_ms.map_or(from, |(start, _)| start.min(from));
    let memo = if memo.is_empty() { std::mem::take(&mut notes.memo) } else { memo };
    notes.memo = Memo { span_ms: Some((from, until)), covered_ms: until, ..memo };
    notes.trail.retain(|hint| hint.covered_ms > until);
    if notes.now.as_ref().is_some_and(|hint| hint.covered_ms <= until) {
        notes.now = None;
    }
}

fn add_hint(notes: &mut Notes, hint: Hint) {
    let previous = notes.now.replace(hint);
    let Some(previous) = previous else { return };
    if notes.memo.span_ms.is_some() && previous.covered_ms <= notes.memo.covered_ms
        || notes.now.as_ref().is_some_and(|current| current.topic == previous.topic)
    {
        return;
    }
    if notes.trail.last().is_some_and(|last| last.topic == previous.topic) {
        notes.trail.pop();
    }
    notes.trail.push(previous);
    if notes.trail.len() > MAX_TRAIL {
        notes.trail.remove(0);
    }
}

/// The same for a local and a cloud model: a cloud model keeps its reasoning, which can take as long as local
/// inference.
fn request_timeout(job: Job) -> Duration {
    Duration::from_secs(match job {
        Job::Hint => 45,
        Job::Memo { .. } => 180,
    })
}

async fn ask(
    ready: &NotesModel,
    request: &ChatRequest,
    timeout: Duration,
    cancel: &ChatCancel,
) -> Result<String, Failure> {
    let mut ignore = |_: &str| {};
    tokio::select! {
        biased;
        reply = ready.model.chat(request, &mut ignore, cancel) => Ok(reply?),
        () = async {
            tokio::time::sleep(timeout).await;
            cancel.cancel();
        } => Err(Failure::Timeout(timeout)),
    }
}

#[cfg(test)]
pub(super) mod tests;
