//! The actor that owns the running transcription session.
//!
//! Data flows one way. Source threads cut each stream into utterances ([`super::source`]); one recognizer task turns
//! their audio into text ([`super::recognizer`]); this loop owns everything shown while recording (the open
//! paragraph and the words still being heard) and every paragraph it closes, and publishes both together: a closed
//! paragraph is stored before the status update that drops it from [`TranscriptionStatus::live`], and that update
//! also bumps the revision and counts it in [`TranscriptionStatus::closed`]. The store can run ahead of the status
//! a view last received, so a view shows only the first `closed` closed paragraphs of the transcript: each word is then
//! in exactly one place.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc as std_mpsc;
use std::time::{Duration, Instant};

use tokio::sync::{mpsc, oneshot, watch};
use tokio_util::sync::CancellationToken;

use super::engines::CurrentEngines;
use super::live::{Hearing, LiveText};
use super::paragraphs::{self, Paragraph, Paragrapher};
use super::prompt::{CONTEXT_PARAGRAPHS, ContextParagraph, build_prompt, repeats_context_tag, worth_polishing};
use super::recognizer::{Job, Recognized, Recognizer, Utterance};
use super::source::{SourceEvent, detect};
use super::wordbook::SessionWordbook;
use super::{AudioSource, LiveAudio, LiveInput, Readiness, Sources, Speaker, VoiceDetectors};
use crate::config::ConfigStore;
use crate::controller::RecorderError;
use crate::error::{ErrorKind, ProviderError, ProviderResult};
use crate::factory::Engines;
use crate::i18n::{Lang, Tr};
use crate::pipeline::{ResolvedModel, polish_prompt};
use crate::prompts::fence;
use crate::provider::{TextModel, TextRequest};
use crate::store::Store;
use crate::surrounding::Surrounding;

const IDLE_TICK: Duration = Duration::from_millis(250);

/// Each audio source of a session and the speaker it records.
const SOURCES: [(AudioSource, Speaker); 2] =
    [(AudioSource::System, Speaker::Others), (AudioSource::Microphone, Speaker::Me)];

pub struct TranscriptionDeps {
    pub audio: Arc<dyn LiveAudio>,
    pub detectors: Arc<dyn VoiceDetectors>,
    pub engines: Arc<dyn Engines>,
    pub config: Arc<ConfigStore>,
    pub store: Arc<Store>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub enum SessionState {
    #[default]
    Idle,
    /// Loading engines and opening the audio.
    Starting,
    /// Recording, or paused mid-recording. `started_ts` stays when the session began, for storage. The time
    /// recorded so far is `recorded_ms` plus the stretch that began at the unix second `segment_start`, which is
    /// `None` while paused: the elapsed time ticks while recording and freezes while paused ([`Self::elapsed_ms`]).
    Recording { id: i64, started_ts: i64, sources: Sources, recorded_ms: u64, segment_start: Option<i64> },
    /// The audio is closed; the last utterances are being recognized and polished.
    Finishing { id: i64 },
}

impl SessionState {
    /// The milliseconds recorded so far, computed from the status alone: the closed stretches plus the one open
    /// now. Ticks while recording, freezes while paused, and is zero in every other state.
    pub fn elapsed_ms(&self) -> u64 {
        match self {
            Self::Recording { recorded_ms, segment_start, .. } => {
                recorded_ms + segment_start.map_or(0, |start| crate::unix_seconds().saturating_sub(start) as u64 * 1000)
            }
            Self::Idle | Self::Starting | Self::Finishing { .. } => 0,
        }
    }

    pub fn transcript_id(&self) -> Option<i64> {
        match self {
            Self::Recording { id, .. } | Self::Finishing { id } => Some(*id),
            Self::Idle | Self::Starting => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct TranscriptionStatus {
    pub state: SessionState,
    /// The last failure, kept until the next start.
    pub error: Option<String>,
    /// Bumped whenever a stored transcript changes, so views reload.
    pub revision: u64,
    /// The paragraph still being heard, per speaker. Never read from the store: stored paragraphs that are still
    /// listening exist only so a crash keeps their words.
    pub live: Vec<LiveText>,
    /// How many paragraphs of the running session's transcript have closed, as of `live`, counting those a resumed
    /// transcript already held. Paragraphs close in the order they started.
    pub closed: usize,
    /// An agent asked for the running session. Set at every start and cleared at its end, so a meeting the user goes on
    /// with is theirs.
    pub by_agent: bool,
}

/// Why an agent's recording did not start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotStarted {
    /// Something it needs was taken away.
    NotReady(Readiness),
    /// Another recording runs or is being finished.
    Running,
    /// The user stopped it before it recorded, or the [`StillAllowed`] of the start said no.
    Stopped,
    /// In the words the user gets.
    Failed(String),
}

/// Why an agent's stop changed nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotStopped {
    NothingRuns,
    ByUser,
    Starting,
    Finishing,
}

/// Whether what the user allowed still holds. Asked right before the audio opens and before the meeting is made,
/// because loading a model can take long.
pub type StillAllowed = Box<dyn Fn() -> bool + Send + Sync>;

/// A recording an agent asked for and the user allowed.
struct ForAgent {
    title: Option<String>,
    still_allowed: StillAllowed,
    /// Answered once the audio is open, with the id of the meeting.
    started: oneshot::Sender<Result<i64, NotStarted>>,
}

enum Cmd {
    /// `resume` names a finished transcript the session appends to instead of starting a new one.
    Start {
        sources: Sources,
        resume: Option<i64>,
        agent: Option<ForAgent>,
    },
    SetSources {
        sources: Sources,
    },
    TogglePause,
    Stop,
    StopForAgent {
        answer: oneshot::Sender<Result<i64, NotStopped>>,
    },
}

#[derive(Clone)]
pub struct TranscriptionHandle {
    tx: mpsc::UnboundedSender<Cmd>,
    status: watch::Receiver<TranscriptionStatus>,
    quit: CancellationToken,
}

impl TranscriptionHandle {
    /// Ignored unless idle.
    pub fn start(&self, sources: Sources) {
        let _ = self.tx.send(Cmd::Start { sources, resume: None, agent: None });
    }

    /// Records another session into the finished transcript `id`: its paragraphs follow the earlier ones on the
    /// meeting's own clock. Ignored unless idle; a transcript that is gone or still recording fails the start.
    pub fn resume(&self, id: i64, sources: Sources) {
        let _ = self.tx.send(Cmd::Start { sources, resume: Some(id), agent: None });
    }

    /// Starts a new meeting, and answers once its audio is open. Agents get here through
    /// [`RecordingGate`](super::RecordingGate).
    pub(super) async fn start_for_agent(
        &self,
        sources: Sources,
        title: Option<String>,
        still_allowed: StillAllowed,
    ) -> Result<i64, NotStarted> {
        let (started, answer) = oneshot::channel();
        let agent = Some(ForAgent { title, still_allowed, started });
        let _ = self.tx.send(Cmd::Start { sources, resume: None, agent });
        answer.await.unwrap_or(Err(NotStarted::Stopped))
    }

    /// Stops the running session if an agent asked for it, also a paused one, and answers which meeting it was.
    pub async fn stop_for_agent(&self) -> Result<i64, NotStopped> {
        let (answer, answered) = oneshot::channel();
        let _ = self.tx.send(Cmd::StopForAgent { answer });
        answered.await.unwrap_or(Err(NotStopped::NothingRuns))
    }

    /// The session finishes the utterances it already heard before it ends.
    pub fn stop(&self) {
        let _ = self.tx.send(Cmd::Stop);
    }

    /// For a quit: ends the session and returns once its last words are stored. It waits neither for their polish nor
    /// for a title.
    pub async fn shut_down(&self) {
        self.quit.cancel();
        self.stop();
        let _ = self.subscribe().wait_for(|s| s.state.transcript_id().is_none()).await;
    }

    /// Turns sources on or off in the running session. Ignored unless recording, and when neither source is set.
    pub fn set_sources(&self, sources: Sources) {
        let _ = self.tx.send(Cmd::SetSources { sources });
    }

    /// Pauses the running session, or resumes it when paused. Ignored unless recording.
    pub fn toggle_pause(&self) {
        let _ = self.tx.send(Cmd::TogglePause);
    }

    pub fn status(&self) -> TranscriptionStatus {
        self.status.borrow().clone()
    }

    pub fn subscribe(&self) -> watch::Receiver<TranscriptionStatus> {
        self.status.clone()
    }

    /// Shows whatever a test puts into `status`, and starts nothing.
    #[cfg(test)]
    pub(crate) fn showing(status: watch::Receiver<TranscriptionStatus>) -> Self {
        Self { tx: mpsc::unbounded_channel().0, status, quit: CancellationToken::new() }
    }
}

/// Needs a Tokio runtime. Sessions cut short by an earlier quit are closed first.
pub fn spawn(deps: TranscriptionDeps) -> TranscriptionHandle {
    if let Err(e) = deps.store.recover_transcripts(crate::unix_seconds()) {
        tracing::warn!("could not close unfinished transcripts: {e}");
    }
    let (tx, rx) = mpsc::unbounded_channel();
    let (status_tx, status_rx) = watch::channel(TranscriptionStatus::default());
    let quit = CancellationToken::new();
    tokio::spawn(actor(Arc::new(deps), rx, Arc::new(status_tx), quit.clone()));
    TranscriptionHandle { tx, status: status_rx, quit }
}

type Status = Arc<watch::Sender<TranscriptionStatus>>;

/// The running session: how to end it, how to tell it the sources changed, and the flag its open audio streams
/// read on every chunk so a paused session hears nothing.
struct Running {
    stop: CancellationToken,
    sources: watch::Sender<Sources>,
    paused: Arc<AtomicBool>,
}

/// What ends a session. After `quit` it ends as soon as its words are stored.
struct End {
    stop: CancellationToken,
    quit: CancellationToken,
}

async fn actor(
    deps: Arc<TranscriptionDeps>,
    mut rx: mpsc::UnboundedReceiver<Cmd>,
    status: Status,
    quit: CancellationToken,
) {
    let mut running: Option<Running> = None;
    while let Some(cmd) = rx.recv().await {
        match cmd {
            Cmd::Start { sources, resume, agent } => {
                if status.borrow().state != SessionState::Idle {
                    if let Some(agent) = agent {
                        let _ = agent.started.send(Err(NotStarted::Running));
                    }
                    continue;
                }
                let stop = CancellationToken::new();
                let (source_tx, source_rx) = watch::channel(sources);
                let paused = Arc::new(AtomicBool::new(false));
                running = Some(Running { stop: stop.clone(), sources: source_tx, paused: paused.clone() });
                status.send_modify(|s| {
                    s.state = SessionState::Starting;
                    s.error = None;
                    s.by_agent = agent.is_some();
                });
                let end = End { stop, quit: quit.clone() };
                let wanted = Wanted { sources, resume, agent };
                tokio::spawn(run(deps.clone(), wanted, end, status.clone(), source_rx, paused));
            }
            Cmd::SetSources { sources } => {
                if let Some(running) = running.as_ref()
                    && (sources.system || sources.microphone)
                {
                    let _ = running.sources.send(sources);
                }
            }
            Cmd::TogglePause => {
                let Some(running) = running.as_ref() else { continue };
                let recording = matches!(status.borrow().state, SessionState::Recording { segment_start: Some(_), .. });
                set_paused(&status, &running.paused, recording);
            }
            Cmd::Stop => {
                if let Some(running) = running.take() {
                    running.stop.cancel();
                }
            }
            Cmd::StopForAgent { answer } => {
                let stoppable = stoppable_by_agents(&status.borrow());
                let stopped = stoppable.and_then(|id| {
                    running.take().ok_or(NotStopped::Finishing)?.stop.cancel();
                    Ok(id)
                });
                let _ = answer.send(stopped);
            }
        }
    }
}

fn stoppable_by_agents(status: &TranscriptionStatus) -> Result<i64, NotStopped> {
    match status.state {
        SessionState::Idle => Err(NotStopped::NothingRuns),
        SessionState::Finishing { .. } => Err(NotStopped::Finishing),
        _ if !status.by_agent => Err(NotStopped::ByUser),
        SessionState::Starting => Err(NotStopped::Starting),
        SessionState::Recording { id, .. } => Ok(id),
    }
}

/// The pause closes the open stretch of recording into `recorded_ms`; the resume opens a new one. Nothing happens
/// when the session is not recording or is already in that state.
fn set_paused(status: &Status, paused: &AtomicBool, pause: bool) {
    let now = crate::unix_seconds();
    let fold_ms = {
        let s = status.borrow();
        let SessionState::Recording { segment_start, .. } = &s.state else { return };
        match (*segment_start, pause) {
            (Some(start), true) => now.saturating_sub(start) as u64 * 1000,
            (None, false) => 0,
            _ => return,
        }
    };
    // Set before the status tells the world: once a view sees the pause, no stream delivers audio.
    paused.store(pause, Ordering::Relaxed);
    status.send_modify(|s| {
        let SessionState::Recording { recorded_ms, segment_start, .. } = &mut s.state else { return };
        if pause {
            *recorded_ms += fold_ms;
            *segment_start = None;
        } else {
            *segment_start = Some(now);
        }
    });
}

const NO_SOURCES: Sources = Sources { system: false, microphone: false };

/// What opening the streams, and reconciling the open ones with the wanted sources, needs from the session.
struct Streams<'a> {
    deps: &'a TranscriptionDeps,
    session_start: Instant,
    paused: &'a Arc<AtomicBool>,
    status: &'a Status,
    lang: Lang,
}

impl Streams<'_> {
    /// The one path that brings the open streams in line with `wanted`, after a toggle and on every tick. It closes
    /// what is no longer wanted, drops a stream that stopped on its own (`design:tools/recording`, 23.02.5) and opens
    /// every wanted source that has no stream, each once; a paused session hears nothing from it until the resume. A
    /// source that was lost or would not open is turned off while another stream records. With nothing left open,
    /// the session pauses, keeps `wanted` as the toggles show it, and holds those sources back until the resume
    /// instead of retrying them on every tick. Returns the open sources.
    async fn reconcile(
        &self,
        open: &mut Vec<(AudioSource, Box<dyn LiveInput>)>,
        wanted: &mut Sources,
        held_back: &mut Sources,
        heard: &mpsc::UnboundedSender<SourceEvent>,
        taps: &mut Vec<Source>,
        generations: &mut Generations,
    ) -> Sources {
        let paused = self.paused.load(Ordering::Relaxed);
        if !paused {
            *held_back = NO_SOURCES;
        }
        open.retain(|(source, _)| on(*wanted, *source));
        let mut dropped = Vec::new();
        open.retain(|(source, input)| {
            let Some(why) = input.lost() else { return true };
            tracing::warn!("transcription: the {source:?} stream stopped: {why}");
            let message = match source {
                AudioSource::Microphone => Tr::TranscriptionMicrophoneLost,
                AudioSource::System => Tr::TranscriptionSystemAudioLost,
            };
            self.status.send_modify(|s| s.error = Some(self.lang.tr(message).to_owned()));
            dropped.push(*source);
            false
        });
        for (source, speaker) in SOURCES {
            let skip = !on(*wanted, source)
                || (paused && on(*held_back, source))
                || dropped.contains(&source)
                || open.iter().any(|(s, _)| *s == source);
            if skip {
                continue;
            }
            let generation = generations.next(source);
            match self.open_source(source, speaker, heard, generation).await {
                Ok((input, tap)) => {
                    open.push((source, input));
                    taps.push(tap);
                }
                Err(e) => {
                    self.status.send_modify(|s| s.error = Some(e));
                    dropped.push(source);
                }
            }
        }
        let nothing_open = open.is_empty();
        for source in dropped {
            let (set, value) = if nothing_open { (&mut *held_back, true) } else { (&mut *wanted, false) };
            match source {
                AudioSource::System => set.system = value,
                AudioSource::Microphone => set.microphone = value,
            }
        }
        if nothing_open && *held_back != NO_SOURCES {
            set_paused(self.status, self.paused, true);
        }
        let shown = *wanted;
        self.status.send_if_modified(|s| match &mut s.state {
            SessionState::Recording { sources, .. } if *sources != shown => {
                *sources = shown;
                true
            }
            _ => false,
        });
        open_sources(open)
    }

    /// Opens one source's stream and starts the thread that cuts it into utterances. Creating the detector and opening
    /// the stream can take seconds, so both run off the async threads.
    async fn open_source(
        &self,
        source: AudioSource,
        speaker: Speaker,
        heard: &mpsc::UnboundedSender<SourceEvent>,
        generation: u64,
    ) -> Result<(Box<dyn LiveInput>, Source), String> {
        let (audio, detectors) = (self.deps.audio.clone(), self.deps.detectors.clone());
        let (gate, tx) = (self.paused.clone(), heard.clone());
        let (session_start, lang) = (self.session_start, self.lang);
        let open = move || {
            let detector = detectors.create()?;
            // Stamped on the audio thread: the detector thread may fall behind, and its clock would then see gaps
            // that are only a backlog.
            let (chunk_tx, chunk_rx) = std_mpsc::channel::<(Instant, Vec<f32>)>();
            let on_chunk = Box::new(move |chunk: &[f32]| {
                // A paused session hears nothing: the frame is dropped before it reaches the detector.
                if gate.load(Ordering::Relaxed) {
                    return;
                }
                let _ = chunk_tx.send((Instant::now(), chunk.to_vec()));
            });
            let input = audio.open(source, on_chunk).map_err(|e| {
                tracing::warn!("transcription: the {source:?} stream could not be opened: {e}");
                let reason = match (source, e) {
                    (AudioSource::Microphone, _) => Tr::TranscriptionAudioOpenFailed,
                    (AudioSource::System, RecorderError::OutputHasMicrophone) => Tr::TranscriptionOutputHasMicrophone,
                    (AudioSource::System, _) => Tr::TranscriptionSystemAudioOpenFailed,
                };
                lang.tr(reason).to_owned()
            })?;
            let speaking = Arc::new(AtomicBool::new(false));
            let flag = speaking.clone();
            let thread = std::thread::Builder::new()
                .name("dito-transcription-vad".into())
                .spawn(move || detect(detector, chunk_rx, speaker, session_start, generation << 32, &flag, &tx))
                .map_err(|e| e.to_string())?;
            Ok((input, Source { speaker, speaking, thread }))
        };
        tokio::task::spawn_blocking(open).await.map_err(|e| e.to_string())?
    }
}

fn open_sources(open: &[(AudioSource, Box<dyn LiveInput>)]) -> Sources {
    Sources {
        system: open.iter().any(|(s, _)| *s == AudioSource::System),
        microphone: open.iter().any(|(s, _)| *s == AudioSource::Microphone),
    }
}

struct Wanted {
    sources: Sources,
    resume: Option<i64>,
    /// Taken once the session records.
    agent: Option<ForAgent>,
}

async fn run(
    deps: Arc<TranscriptionDeps>,
    mut wanted: Wanted,
    end: End,
    status: Status,
    source_rx: watch::Receiver<Sources>,
    paused: Arc<AtomicBool>,
) {
    let result = record(&deps, &mut wanted, &end, &status, source_rx, &paused).await;
    if let Err(e) = &result {
        tracing::warn!("transcription failed: {e}");
    }
    let unstarted = wanted.agent.map(|agent| {
        (agent.started, result.as_ref().map_or_else(|e| NotStarted::Failed(e.clone()), |()| NotStarted::Stopped))
    });
    status.send_modify(|s| {
        s.state = SessionState::Idle;
        s.by_agent = false;
        s.revision += 1;
        s.live.clear();
        if let Err(e) = result {
            s.error = Some(e);
        }
    });
    if let Some((started, why)) = unstarted {
        let _ = started.send(Err(why));
    }
}

/// A paragraph that waits for its polish. `lang` is the language the engine reported for it, which its spoken forms
/// are matched in again.
struct Closed {
    id: i64,
    speaker: Speaker,
    text: String,
    lang: Option<Lang>,
}

struct Source {
    speaker: Speaker,
    speaking: Arc<AtomicBool>,
    thread: std::thread::JoinHandle<()>,
}

/// How often each source has been opened in the session, in [`SOURCES`] order. It numbers the utterances of the
/// source, so a reopened source never reuses or goes below a number it already used.
#[derive(Default)]
struct Generations([u64; 2]);

impl Generations {
    fn next(&mut self, source: AudioSource) -> u64 {
        let i = match source {
            AudioSource::System => 0,
            AudioSource::Microphone => 1,
        };
        let generation = self.0[i];
        self.0[i] += 1;
        generation
    }
}

fn on(sources: Sources, source: AudioSource) -> bool {
    match source {
        AudioSource::System => sources.system,
        AudioSource::Microphone => sources.microphone,
    }
}

async fn record(
    deps: &TranscriptionDeps,
    Wanted { sources, resume, agent }: &mut Wanted,
    end: &End,
    status: &Status,
    mut source_rx: watch::Receiver<Sources>,
    paused: &Arc<AtomicBool>,
) -> Result<(), String> {
    let (sources, resume) = (*sources, *resume);
    let cfg = deps.config.get();
    let engines = Arc::new(CurrentEngines::new(deps.engines.clone(), deps.config.clone()));
    // Speech that nothing can recognize is not recorded. The engine itself is asked for again by every utterance.
    engines.transcriber().await.1.map_err(|e| e.to_string())?;
    let wordbook = Arc::new(SessionWordbook::load(deps.store.clone(), cfg.wordbook_for_polish));
    let mut wanted = Vec::new();
    for (source, speaker) in SOURCES {
        if on(sources, source) {
            wanted.push((source, speaker));
        }
    }
    if wanted.is_empty() {
        return Err("no audio source selected".into());
    }
    let called_off = || end.stop.is_cancelled() || agent.as_ref().is_some_and(|agent| !(agent.still_allowed)());

    let session_start = Instant::now();
    let streams = Streams { deps, session_start, paused, status, lang: cfg.general.lang() };
    let (heard_tx, mut heard_rx) = mpsc::unbounded_channel::<SourceEvent>();
    let mut generations = Generations::default();
    let mut opened = Vec::new();
    let mut taps = Vec::new();
    for (source, speaker) in wanted {
        if called_off() {
            return Ok(());
        }
        let generation = generations.next(source);
        let (input, tap) = streams.open_source(source, speaker, &heard_tx, generation).await?;
        opened.push((source, input));
        taps.push(tap);
    }
    if called_off() {
        return Ok(());
    }
    // Kept open until the session stops: the threads alone would close `heard_rx` before the user is done.
    let mut heard = Some(heard_tx);

    let session_ts = crate::unix_seconds();
    // A resumed transcript keeps its start, so the new paragraphs are timed from it and land after the old ones.
    let (id, started_ts, held, earlier) = match resume {
        Some(id) => {
            let reopened = deps
                .store
                .reopen_transcript(id, sources)
                .map_err(|e| e.to_string())?
                .ok_or_else(|| format!("transcript {id} cannot be resumed"))?;
            (id, reopened.started_ts, reopened.sources, reopened.paragraphs)
        }
        None => (deps.store.create_transcript(session_ts, sources).map_err(|e| e.to_string())?, session_ts, sources, 0),
    };
    if let Some(title) = agent.as_ref().and_then(|agent| agent.title.as_deref())
        && let Err(e) = deps.store.set_transcript_title(id, title)
    {
        tracing::warn!("could not store the title of transcript {id}: {e}");
    }
    let offset_ms = (session_ts - started_ts).max(0) as u64 * 1000;
    status.send_modify(|s| {
        s.state = SessionState::Recording { id, started_ts, sources, recorded_ms: 0, segment_start: Some(session_ts) };
        s.revision += 1;
        s.live.clear();
        s.closed = earlier;
    });
    if let Some(agent) = agent.take() {
        let _ = agent.started.send(Ok(id));
    }

    let (job_tx, job_rx) = mpsc::unbounded_channel::<Job>();
    let (text_tx, mut text_rx) = mpsc::unbounded_channel::<Recognized>();
    let recognizer = Recognizer { engines: engines.clone(), wordbook: wordbook.clone() };
    let recognizer = tokio::spawn(recognizer.run(job_rx, text_tx));
    let (polish_tx, polish_rx) = mpsc::unbounded_channel::<Closed>();
    // Read per paragraph: the user may turn the second source on or off while the session runs.
    let labelled = Arc::new(AtomicBool::new(held.both()));
    let polish_task = tokio::spawn(polish_loop(
        deps.store.clone(),
        engines.clone(),
        wordbook,
        labelled.clone(),
        polish_rx,
        status.clone(),
    ));
    let mut session = Session {
        store: &deps.store,
        id,
        offset_ms,
        status,
        polish_tx,
        paragraphs: Paragrapher::default(),
        open_id: None,
        hearing: Hearing::default(),
        published: Vec::new(),
        closed: earlier,
    };
    let mut inputs = Some(opened);
    // The sources the user wants, which the toggles show; `reconcile` brings the open streams in line with it.
    let mut wanted = sources;
    // Lost with nothing else open: opened again by the resume, not retried while paused.
    let mut held_back = NO_SOURCES;
    // Every source the transcript holds, kept in the store so it shows what it holds.
    let mut union = held;
    // `None` once every source has ended: the recognizer then finishes what it has and closes `text_rx`.
    let mut jobs = Some(job_tx);
    let mut sources_open = true;
    let mut tick = tokio::time::interval(IDLE_TICK);
    let mut stopped = None;
    let note_sources = |union: &mut Sources, now: Sources| {
        let ever = Sources { system: union.system || now.system, microphone: union.microphone || now.microphone };
        if ever != *union {
            *union = ever;
            labelled.store(union.both(), Ordering::Relaxed);
            if let Err(e) = deps.store.set_transcript_sources(id, *union) {
                tracing::warn!("could not store the sources of the transcript: {e}");
            }
        }
    };
    loop {
        tokio::select! {
            _ = end.stop.cancelled(), if inputs.is_some() => {
                // Dropping the inputs ends the streams; the source threads then flush what they hold. Dropping the
                // sender here is what lets `heard_rx` close once every one of them has ended.
                inputs = None;
                heard = None;
                // Taken before Finishing zeroes it: the recognition, polishing and naming that follow are not recording.
                stopped = Some((status.borrow().state.elapsed_ms(), crate::unix_seconds()));
                status.send_modify(|s| s.state = SessionState::Finishing { id });
            }
            changed = source_rx.changed(), if inputs.is_some() => {
                // Only the actor's own sender could close it, and it lives while this session does.
                if changed.is_err() {
                    continue;
                }
                wanted = *source_rx.borrow_and_update();
                let (Some(open), Some(heard)) = (inputs.as_mut(), heard.as_ref()) else { continue };
                let now = streams
                    .reconcile(open, &mut wanted, &mut held_back, heard, &mut taps, &mut generations)
                    .await;
                note_sources(&mut union, now);
            }
            event = heard_rx.recv(), if sources_open => {
                let Some(event) = event else {
                    sources_open = false;
                    jobs = None;
                    continue;
                };
                let mut batch = vec![event];
                while let Ok(event) = heard_rx.try_recv() {
                    batch.push(event);
                }
                let mut changed = false;
                for event in batch {
                    changed |= session.heard(event, jobs.as_ref(), inputs.is_some());
                }
                if changed {
                    session.publish(false);
                }
            }
            text = text_rx.recv() => {
                let Some(text) = text else { break };
                let mut batch = vec![text];
                while let Ok(text) = text_rx.try_recv() {
                    batch.push(text);
                }
                let mut stored = false;
                for text in batch {
                    stored |= session.recognized(text);
                }
                session.publish(stored);
            }
            _ = tick.tick() => {
                if let (Some(open), Some(heard)) = (inputs.as_mut(), heard.as_ref()) {
                    let now = streams
                        .reconcile(open, &mut wanted, &mut held_back, heard, &mut taps, &mut generations)
                        .await;
                    note_sources(&mut union, now);
                }
                let now_ms = session_start.elapsed().as_millis() as u64;
                let quiet = |speaker: Speaker| {
                    !session.hearing.busy(speaker)
                        && taps.iter().filter(|t| t.speaker == speaker).all(|t| !t.speaking.load(Ordering::Relaxed))
                };
                let idle = session.paragraphs.open().is_some_and(|p| quiet(p.speaker));
                if idle && let Some(p) = session.paragraphs.close_if_idle(now_ms) {
                    session.close(p);
                    session.publish(true);
                }
            }
        }
    }
    let _ = recognizer.await;
    if let Some(p) = session.paragraphs.take() {
        session.close(p);
    }
    session.publish(true);
    drop(session);
    let refine = async {
        let _ = polish_task.await;
        if deps.config.get().transcription.auto_title {
            name_untitled(&deps.store, &engines, id, status).await;
        }
    };
    tokio::select! {
        biased;
        () = end.quit.cancelled() => {}
        () = refine => {}
    }
    for source in taps {
        let _ = tokio::task::spawn_blocking(move || source.thread.join()).await;
    }
    let (recorded_ms, ended_ts) =
        stopped.unwrap_or_else(|| (status.borrow().state.elapsed_ms(), crate::unix_seconds()));
    deps.store.end_transcript(id, recorded_ms, ended_ts).map_err(|e| e.to_string())?;
    Ok(())
}

struct Session<'a> {
    store: &'a Store,
    id: i64,
    /// Where this session's clock starts on the transcript's: zero for a new transcript, the time since the meeting
    /// began for a resumed one. Stored and published times carry it; the session's own bookkeeping does not.
    offset_ms: u64,
    status: &'a Status,
    polish_tx: mpsc::UnboundedSender<Closed>,
    paragraphs: Paragrapher,
    /// The stored row of the open paragraph.
    open_id: Option<i64>,
    hearing: Hearing,
    /// The live text last published, so an update that changes nothing is not sent.
    published: Vec<LiveText>,
    closed: usize,
}

impl Session<'_> {
    /// Returns whether the words still being heard changed. Partial audio is passed on only while recording.
    fn heard(&mut self, event: SourceEvent, jobs: Option<&mpsc::UnboundedSender<Job>>, recording: bool) -> bool {
        match event {
            SourceEvent::Partial { speaker, seq, start_ms, samples } => {
                if recording && let Some(jobs) = jobs {
                    let _ = jobs.send(Job::Partial { speaker, seq, start_ms, samples });
                }
                false
            }
            SourceEvent::Ended { speaker, seq, start_ms, end_ms, samples } => {
                self.hearing.ended(speaker, seq, start_ms);
                if let Some(jobs) = jobs {
                    let _ = jobs.send(Job::Final(Utterance { speaker, seq, start_ms, end_ms, samples }));
                }
                false
            }
            SourceEvent::Dropped { speaker, seq } => self.hearing.dropped(speaker, seq),
        }
    }

    /// Returns whether a stored paragraph changed.
    fn recognized(&mut self, text: Recognized) -> bool {
        match text {
            Recognized::Partial { speaker, seq, start_ms, text } => {
                self.hearing.partial(speaker, seq, start_ms, text);
                false
            }
            Recognized::Final { speaker, seq, start_ms, end_ms, text, lang } => {
                let start_ms = self.hearing.start_of(speaker, seq).map_or(start_ms, |s| s.min(start_ms));
                self.hearing.finished_utterance(speaker, seq);
                let Some(text) = text else { return false };
                for p in self.paragraphs.push(paragraphs::Utterance { speaker, start_ms, end_ms, text, lang }) {
                    self.close(p);
                }
                if let Some(p) = self.paragraphs.open().cloned() {
                    self.store_open(&p);
                }
                true
            }
            Recognized::Failed(e) => {
                self.status.send_modify(|s| s.error = Some(e));
                false
            }
        }
    }

    /// One status update carries the live text and, when `stored`, the revision that makes views re-read the store.
    fn publish(&mut self, stored: bool) {
        let mut live = self.hearing.view(self.paragraphs.open());
        for text in &mut live {
            text.start_ms += self.offset_ms;
        }
        if !stored && live == self.published {
            return;
        }
        self.published = live.clone();
        let closed = self.closed;
        self.status.send_modify(|s| {
            s.live = live;
            s.closed = closed;
            if stored {
                s.revision += 1;
            }
        });
    }

    /// Writes the paragraph to the open row, or to a new row when none is open.
    fn store_open(&mut self, p: &Paragraph) {
        let (start_ms, end_ms) = (p.start_ms + self.offset_ms, p.end_ms + self.offset_ms);
        let stored = match self.open_id {
            Some(id) => self.store.extend_paragraph(id, start_ms, end_ms, &p.text).map(|()| id),
            None => self.store.add_paragraph(self.id, p.speaker, start_ms, end_ms, &p.text),
        };
        self.open_id = stored.inspect_err(|e| report_store_error(self.status, e)).ok();
    }

    /// The first paragraph a push closes is the one already stored as open; later ones get rows of their own. A closed
    /// paragraph reads as polishing at once, even while it waits its turn.
    fn close(&mut self, p: Paragraph) {
        self.store_open(&p);
        if let Some(id) = self.open_id.take() {
            if let Err(e) = self.store.set_paragraph_polishing(id) {
                report_store_error(self.status, &e);
            }
            let _ = self.polish_tx.send(Closed { id, speaker: p.speaker, text: p.text, lang: p.lang });
            self.closed += 1;
        }
    }
}

/// The store is the only place a paragraph goes to, so the user is told when it refuses one.
fn report_store_error(status: &Status, error: &impl std::fmt::Display) {
    tracing::warn!("could not store a paragraph: {error}");
    let line = ProviderError::new(ErrorKind::Other, error.to_string()).to_string();
    status.send_modify(|s| s.error = Some(line));
}

/// A generated title reads only the beginning of a long meeting, where its subject is usually named.
const TITLE_INPUT_CHARS: usize = 3_000;
const TITLE_MAX_CHARS: usize = 40;
/// Naming never holds the end of a session for long.
const TITLE_TIMEOUT: Duration = Duration::from_secs(15);

fn title_system_prompt(instruction: &str, ui_lang: Lang) -> String {
    let name = ui_lang.name(Lang::En);
    let code = ui_lang.code();
    format!(
        "Write a title for the meeting transcript enclosed between the === lines. \
         Infer the main language spoken in the meeting from the transcript and use that language for the title. \
         The app interface language is {name} ({code}) and is provided as context only. \
         Use the title instructions for style and format while keeping the meeting's language. \
         Reply with the title only, on one line, without quotes or a final period.\n\n\
         Title instructions\n{instruction}"
    )
}

/// Names a meeting the user left untitled. The text model is asked for only when there is something to name. Any failure
/// leaves it untitled, and a title the user typed while the model was writing is never replaced.
async fn name_untitled(store: &Store, engines: &CurrentEngines, id: i64, status: &Status) {
    let untitled = || matches!(store.get_transcript(id), Ok(Some(t)) if t.summary.title.trim().is_empty());
    let Ok(Some(transcript)) = store.get_transcript(id) else { return };
    if !transcript.summary.title.trim().is_empty() {
        return;
    }
    let input = title_input(&transcript.paragraphs);
    if input.is_empty() {
        return;
    }
    let user = fence(&input);
    let write = async {
        let (cfg, model) = engines.text_model().await;
        let Some(model) = model? else { return Ok(None) };
        let system = title_system_prompt(cfg.transcription.title_instruction(), cfg.general.lang());
        model.polish(&TextRequest { system: &system, examples: &[], text: &user }).await.map(Some)
    };
    let written: Result<ProviderResult<Option<String>>, _> = tokio::time::timeout(TITLE_TIMEOUT, write).await;
    let reply = match written {
        Ok(Ok(Some(reply))) => reply,
        Ok(Ok(None)) => return,
        Ok(Err(e)) => return tracing::warn!("could not name transcript {id}: {e}"),
        Err(_) => return tracing::warn!("naming transcript {id} timed out"),
    };
    let Some(title) = clean_title(&reply) else { return };
    if !untitled() {
        return;
    }
    match store.set_transcript_title(id, &title) {
        Ok(()) => status.send_modify(|s| s.revision += 1),
        Err(e) => tracing::warn!("could not store the title of transcript {id}: {e}"),
    }
}

/// The meeting's words in order, polished where they are, cut at the input limit.
fn title_input(paragraphs: &[crate::store::TranscriptParagraph]) -> String {
    let mut input = String::new();
    for p in paragraphs {
        let words = if p.text.trim().is_empty() { p.raw.trim() } else { p.text.trim() };
        if words.is_empty() {
            continue;
        }
        if !input.is_empty() {
            input.push('\n');
        }
        input.push_str(words);
        if input.chars().count() >= TITLE_INPUT_CHARS {
            break;
        }
    }
    input.chars().take(TITLE_INPUT_CHARS).collect()
}

/// The first line of the reply without the quotes or brackets a model likes to add, capped; `None` when empty.
fn clean_title(reply: &str) -> Option<String> {
    let line = reply.lines().map(str::trim).find(|line| !line.is_empty())?;
    let quotes: &[char] = &['"', '\x27', '`', '\u{300C}', '\u{300D}', '\u{300E}', '\u{300F}', '\u{201C}', '\u{201D}'];
    let bare = line.trim_end_matches(['.', '\u{3002}']).trim_matches(quotes).trim_end_matches(['.', '\u{3002}']);
    let title: String = bare.trim().chars().take(TITLE_MAX_CHARS).collect();
    (!title.trim().is_empty()).then(|| title.trim().to_owned())
}

/// Polishes each paragraph as it closes and stores the result. The model may spell a spoken form out again, so the
/// polished text is restored with the wordbook's spoken forms in the language the engine reported for the paragraph.
async fn polish_loop(
    store: Arc<Store>,
    engines: Arc<CurrentEngines>,
    wordbook: Arc<SessionWordbook>,
    labelled: Arc<AtomicBool>,
    mut rx: mpsc::UnboundedReceiver<Closed>,
    status: Status,
) {
    let mut context: VecDeque<ContextParagraph> = VecDeque::new();
    while let Some(p) = rx.recv().await {
        let started = Instant::now();
        let wordbook = wordbook.current();
        let polished = if worth_polishing(&p.text) {
            let labelled = labelled.load(Ordering::Relaxed);
            polish_paragraph(&engines, &p.text, context.make_contiguous(), labelled, &wordbook.polish_terms).await
        } else {
            Ok(None)
        };
        let (text, error) = match polished {
            Ok(Some(text)) => (wordbook.forms.apply_for_lang(&text, p.lang).into_owned(), None),
            Ok(None) => (p.text.clone(), None),
            Err(e) => (p.text.clone(), Some(e.to_string())),
        };
        tracing::debug!("polished paragraph {} in {:?}", p.id, started.elapsed());
        if let Err(e) = store.finish_paragraph(p.id, &text, error.as_deref()) {
            report_store_error(&status, &e);
        }
        status.send_modify(|s| s.revision += 1);
        context.push_back(ContextParagraph { speaker: p.speaker, text });
        if context.len() > CONTEXT_PARAGRAPHS {
            context.pop_front();
        }
    }
}

/// Rejects an output with a tag of the meeting prompt. The check shared with dictation and commands does not know these
/// tags, because there they can only be the user's own text.
struct ParagraphModel(Arc<dyn TextModel>);

#[async_trait::async_trait]
impl TextModel for ParagraphModel {
    async fn polish(&self, request: &TextRequest<'_>) -> ProviderResult<String> {
        let output = self.0.polish(request).await?;
        if repeats_context_tag(&output) {
            return Err(ProviderError::retryable(ErrorKind::BadResponse, "polish output leaked its scaffold"));
        }
        Ok(output)
    }

    async fn preconnect(&self) {
        self.0.preconnect().await;
    }
}

/// `None` while polishing is off. The paragraph is polished by one model: a second attempt uses the same one, also when
/// the user stopped or replaced it meanwhile.
async fn polish_paragraph(
    engines: &CurrentEngines,
    text: &str,
    context: &[ContextParagraph],
    labelled: bool,
    terms: &[String],
) -> ProviderResult<Option<String>> {
    let (cfg, model) = engines.text_model().await;
    let Some(model) = model? else { return Ok(None) };
    let plain = build_prompt(text, &[], labelled, terms);
    let contextual = (!context.is_empty()).then(|| {
        let earlier: Vec<&str> = context.iter().map(|p| p.text.as_str()).collect();
        (build_prompt(text, context, labelled, terms), Surrounding::Whole(earlier.join("\n")))
    });
    let contextual = contextual.as_ref().map(|(prompt, earlier)| (prompt, earlier));
    let resolved = ResolvedModel::Held(Arc::new(ParagraphModel(model)));
    // Only a cancellation fails the outer result, and nothing cancels a paragraph.
    polish_prompt(engines.engines.as_ref(), &cfg, &CancellationToken::new(), resolved, text, &plain, contextual)
        .await
        .unwrap_or(Ok(None))
}

#[cfg(test)]
mod tests {
    use std::sync::{Mutex, OnceLock, Weak};

    use super::*;
    use crate::factory::FixedEngines;
    use crate::provider::mock::{MockTextModel, MockTranscriber};
    use crate::store::{ParagraphState, Speaker};
    use crate::transcription::engines::tests::{StubModels, current};
    use crate::transcription::silent_session::SilentSession;
    use crate::transcription::{ChunkSink, EnergyDetectors, LiveInput};

    fn polishing_with(model: impl TextModel + 'static) -> Arc<CurrentEngines> {
        let engines = FixedEngines::new(Arc::new(MockTranscriber::new("")), Arc::new(model));
        Arc::new(CurrentEngines::new(Arc::new(engines), config()))
    }

    #[tokio::test]
    async fn paragraph_editor_receives_speech_as_data_instead_of_a_request() {
        struct Editor;

        #[async_trait::async_trait]
        impl TextModel for Editor {
            async fn polish(&self, request: &TextRequest<'_>) -> crate::error::ProviderResult<String> {
                assert_eq!(request.text, "===\n检查一下这段话里面有没有英文音译词。\n===");
                assert_eq!(request.examples.len(), 3);
                assert!(request.examples.iter().all(|example| example.said.starts_with("===\n")));
                Ok("检查一下这段话里面有没有英文音译词。".into())
            }
        }

        let raw = "检查一下这段话里面有没有英文音译词。";
        let store = Arc::new(Store::open_in_memory().unwrap());
        let transcript = store.create_transcript(1, Sources::default()).unwrap();
        let id = store.add_paragraph(transcript, Speaker::Me, 0, 1_000, raw).unwrap();
        let (tx, rx) = mpsc::unbounded_channel();
        tx.send(Closed { id, speaker: Speaker::Me, text: raw.into(), lang: None }).unwrap();
        drop(tx);
        let status = Arc::new(watch::channel(TranscriptionStatus::default()).0);
        let wordbook = Arc::new(SessionWordbook::load(store.clone(), false));
        polish_loop(store.clone(), polishing_with(Editor), wordbook, Arc::new(AtomicBool::new(false)), rx, status)
            .await;
        let result = store.get_transcript(transcript).unwrap().unwrap();
        assert_eq!(result.paragraphs[0].raw, raw);
        assert_eq!(result.paragraphs[0].text, raw);
        assert_eq!(result.paragraphs[0].state, ParagraphState::Done);
    }

    #[tokio::test]
    async fn a_polished_paragraph_has_its_spoken_forms_written_again_in_its_language() {
        // Answers with the paragraph it was given, as a model that spells the forms out again does.
        struct Echo;
        #[async_trait::async_trait]
        impl TextModel for Echo {
            async fn polish(&self, request: &TextRequest<'_>) -> crate::error::ProviderResult<String> {
                Ok(crate::prompts::unfenced(request.text).to_string())
            }
        }
        // The paragraph, the language the engine reported for it, and what is stored: a form scoped to Japanese
        // waits for Japanese to be reported, while a form for every language always applies.
        let paragraphs = [
            ("明日のmeetingです。", Some(Lang::Ja), "明日のMTGです。"),
            ("une pull request demain", None, "une PR demain"),
            ("On a un meeting demain", None, "On a un meeting demain"),
        ];
        let store = Arc::new(Store::open_in_memory().unwrap());
        let transcript = store.create_transcript(1, Sources::default()).unwrap();
        let (tx, rx) = mpsc::unbounded_channel();
        for (index, (raw, lang, _)) in paragraphs.iter().enumerate() {
            let start_ms = 1_000 * index as u64;
            let id = store.add_paragraph(transcript, Speaker::Me, start_ms, start_ms + 1_000, raw).unwrap();
            tx.send(Closed { id, speaker: Speaker::Me, text: (*raw).into(), lang: *lang }).unwrap();
        }
        drop(tx);
        let status = Arc::new(watch::channel(TranscriptionStatus::default()).0);
        store.add_word_entry("MTG", &["meeting".to_string()], Some(Lang::Ja), 1).unwrap();
        store.add_word_entry("PR", &["pull request".to_string()], None, 1).unwrap();
        let wordbook = Arc::new(SessionWordbook::load(store.clone(), false));
        let labelled = Arc::new(AtomicBool::new(false));
        polish_loop(store.clone(), polishing_with(Echo), wordbook, labelled, rx, status).await;
        let stored = store.get_transcript(transcript).unwrap().unwrap().paragraphs;
        let texts: Vec<&str> = stored.iter().map(|paragraph| paragraph.text.as_str()).collect();
        let expected: Vec<&str> = paragraphs.iter().map(|(_, _, text)| *text).collect();
        assert_eq!(texts, expected);
    }

    /// Closes one paragraph per text of `said` and returns the text and the error each is stored with.
    async fn polished(engines: Arc<CurrentEngines>, said: &[&str]) -> Vec<(String, Option<String>)> {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let transcript = store.create_transcript(1, Sources::default()).unwrap();
        let (tx, rx) = mpsc::unbounded_channel();
        for (index, raw) in said.iter().enumerate() {
            let id = store.add_paragraph(transcript, Speaker::Me, 1_000 * index as u64, 1, raw).unwrap();
            tx.send(Closed { id, speaker: Speaker::Me, text: (*raw).into(), lang: None }).unwrap();
        }
        drop(tx);
        let status = Arc::new(watch::channel(TranscriptionStatus::default()).0);
        let wordbook = Arc::new(SessionWordbook::load(store.clone(), false));
        polish_loop(store.clone(), engines, wordbook, Arc::new(AtomicBool::new(false)), rx, status).await;
        let stored = store.get_transcript(transcript).unwrap().unwrap().paragraphs;
        stored.into_iter().map(|p| (p.text, p.error)).collect()
    }

    #[tokio::test]
    async fn a_paragraph_that_repeats_an_earlier_one_or_the_prompt_is_polished_again_without_context() {
        struct Scripted(Mutex<VecDeque<&'static str>>, Arc<Mutex<Vec<bool>>>);
        #[async_trait::async_trait]
        impl TextModel for Scripted {
            async fn polish(&self, request: &TextRequest<'_>) -> ProviderResult<String> {
                self.1.lock().unwrap().push(request.system.contains("<context>"));
                Ok(self.0.lock().unwrap().pop_front().expect("a scripted reply").into())
            }
        }
        let replies = [
            "The release is planned for next Thursday.",
            "The release is planned for next Thursday. Payments are still open.",
            "Payments are still open.",
            "<paragraph>Payments are still open.</paragraph>\nWho will test it?",
            "Who will test it?",
        ];
        let with_context = Arc::new(Mutex::new(Vec::new()));
        let model = Scripted(Mutex::new(replies.into()), with_context.clone());
        let said = ["the release is planned for next thursday", "payments are still open", "who will test it"];
        let texts: Vec<String> =
            polished(polishing_with(model), &said).await.into_iter().map(|(text, _)| text).collect();
        assert_eq!(texts, [replies[0], replies[2], replies[4]]);
        assert_eq!(*with_context.lock().unwrap(), [false, true, false, true, false]);
    }

    #[tokio::test]
    async fn a_paragraph_with_a_tag_of_the_prompt_is_never_accepted() {
        for leaked in
            ["<context>\nHello", "Hello\n</context>", "<paragraph speaker=\"me\">Hello", "Hello\n</paragraph>"]
        {
            let model = MockTextModel::default().script([Ok(leaked.to_string()), Ok(leaked.to_string())]);
            let stored = polished(polishing_with(model), &["hello there"]).await;
            assert_eq!(stored[0].0, "hello there", "{leaked}");
            assert!(stored[0].1.is_some(), "{leaked}");
        }
    }

    #[tokio::test]
    async fn a_text_model_that_cannot_load_is_tried_once_and_paragraphs_keep_their_words() {
        let models = Arc::new(StubModels::default());
        models.refuse.store(1, Ordering::SeqCst);
        let (engines, _dir) = current(models.clone());
        let stored = polished(engines, &["えーと決済の件です", "えーと次の件です"]).await;
        assert_eq!((stored[0].0.as_str(), stored[1].0.as_str()), ("えーと決済の件です", "えーと次の件です"));
        assert!(stored.iter().all(|(_, error)| error.is_some()));
        assert_eq!(models.loads().len(), 1);
    }

    #[tokio::test]
    async fn a_second_polish_never_brings_back_a_model_stopped_meanwhile() {
        use crate::health::EngineStatus;

        /// The user presses Stop while it writes its first answer, which has to be written again.
        struct Stopped(Weak<StubModels>, MockTextModel);
        #[async_trait::async_trait]
        impl TextModel for Stopped {
            async fn polish(&self, request: &TextRequest<'_>) -> ProviderResult<String> {
                self.0.upgrade().unwrap().set("text-a", EngineStatus::Stopped);
                self.1.polish(request).await
            }
        }
        let models = Arc::new_cyclic(|models: &Weak<StubModels>| {
            let answers = MockTextModel::default().script([Ok("#Outputs#".to_owned())]);
            StubModels { text: Arc::new(Stopped(models.clone(), answers)), ..StubModels::default() }
        });
        let (engines, _dir) = current(models.clone());
        let stored = polished(engines, &["えーと決済の件です"]).await;
        assert_eq!(stored, [("決済の件です。".to_owned(), None)]);
        assert_eq!(models.loads().len(), 1);
    }

    #[test]
    fn a_title_reply_keeps_its_first_line_without_quotes() {
        assert_eq!(clean_title("「📋 リリース計画の確認」\n説明です"), Some("📋 リリース計画の確認".into()));
        assert_eq!(clean_title("\n  \"週次定例\".\n"), Some("週次定例".into()));
        assert_eq!(clean_title("   \n"), None);
    }

    #[test]
    fn title_prompt_uses_the_interface_language_as_context_and_keeps_the_custom_instruction() {
        let prompt = title_system_prompt("Start with an emoji.", Lang::Ja);
        assert!(prompt.contains("Infer the main language spoken in the meeting"));
        assert!(prompt.contains("Japanese (ja) and is provided as context only"));
        assert!(prompt.ends_with("Start with an emoji."));
    }

    #[tokio::test]
    async fn a_typed_title_is_never_replaced_and_an_empty_one_is_named() {
        let store = Store::open_in_memory().unwrap();
        let status = Arc::new(watch::channel(TranscriptionStatus::default()).0);
        let named = store.create_transcript(1, Sources::default()).unwrap();
        store.add_paragraph(named, Speaker::Others, 0, 1_000, "来週のリリース計画を確認します").unwrap();
        let typed = store.create_transcript(2, Sources::default()).unwrap();
        store.add_paragraph(typed, Speaker::Others, 0, 1_000, "来週のリリース計画を確認します").unwrap();
        store.set_transcript_title(typed, "自分でつけた題").unwrap();
        let empty = store.create_transcript(3, Sources::default()).unwrap();
        let model = MockTextModel::default().script([Ok("📋 リリース計画の確認".to_string())]);
        let models = Arc::new(StubModels { text: Arc::new(model), ..StubModels::default() });
        let (engines, _dir) = current(models.clone());
        name_untitled(&store, &engines, typed, &status).await;
        name_untitled(&store, &engines, empty, &status).await;
        assert!(models.loads().is_empty(), "a meeting with a title or without words never asks for the model");
        assert_eq!(store.get_transcript(typed).unwrap().unwrap().summary.title, "自分でつけた題");
        name_untitled(&store, &engines, named, &status).await;
        assert_eq!(store.get_transcript(named).unwrap().unwrap().summary.title, "📋 リリース計画の確認");
    }

    #[tokio::test(start_paused = true)]
    async fn naming_has_one_time_limit_and_leaves_a_slow_load_running() {
        let store = Store::open_in_memory().unwrap();
        let status = Arc::new(watch::channel(TranscriptionStatus::default()).0);
        let id = store.create_transcript(1, Sources::default()).unwrap();
        store.add_paragraph(id, Speaker::Others, 0, 1_000, "来週のリリース計画を確認します").unwrap();
        let slow = MockTextModel::default().with_delay(TITLE_TIMEOUT * 2 / 3);
        let load_time = TITLE_TIMEOUT * 2 / 3;
        let models = Arc::new(StubModels { text: Arc::new(slow), load_time, ..StubModels::default() });
        let (engines, _dir) = current(models.clone());
        let started = tokio::time::Instant::now();
        name_untitled(&store, &engines, id, &status).await;
        assert_eq!(started.elapsed().as_secs(), TITLE_TIMEOUT.as_secs());
        assert_eq!(store.get_transcript(id).unwrap().unwrap().summary.title, "");

        let models = Arc::new(StubModels { load_time: TITLE_TIMEOUT * 2, ..StubModels::default() });
        let (engines, _dir) = current(models.clone());
        name_untitled(&store, &engines, id, &status).await;
        tokio::time::sleep(TITLE_TIMEOUT * 2).await;
        assert_eq!((models.loads().len(), models.abandoned.load(Ordering::SeqCst)), (1, 0));
    }

    /// Plays a script per source as soon as it opens, then stays open until dropped. A test can also push more
    /// audio into an open source later, as its device would.
    struct ScriptedAudio {
        scripts: Mutex<Vec<(AudioSource, Vec<f32>)>>,
        /// Every source opened, in order.
        opened: Mutex<Vec<AudioSource>>,
        /// The streams still open, so a test can push audio into them.
        streams: Mutex<Vec<(AudioSource, ChunkSink)>>,
        /// This instance behind its `Arc`, so an open stream can leave `streams` when it is dropped.
        weak: OnceLock<Weak<ScriptedAudio>>,
        /// Sources whose open stream reports itself lost, as an unplugged device would.
        lost: Mutex<Vec<AudioSource>>,
    }

    impl ScriptedAudio {
        fn new(scripts: Vec<(AudioSource, Vec<f32>)>) -> Arc<Self> {
            let audio = Arc::new(Self {
                scripts: Mutex::new(scripts),
                opened: Mutex::new(Vec::new()),
                streams: Mutex::new(Vec::new()),
                weak: OnceLock::new(),
                lost: Mutex::new(Vec::new()),
            });
            audio.weak.set(Arc::downgrade(&audio)).ok();
            audio
        }

        /// Unplugs the device of `source`: its open stream reports itself lost. Plugged in again, it opens fine.
        fn unplug(&self, source: AudioSource, unplugged: bool) {
            let mut lost = self.lost.lock().unwrap();
            lost.retain(|s| *s != source);
            if unplugged {
                lost.push(source);
            }
        }

        /// Feeds audio into an open source's stream, as its device would.
        fn push(&self, source: AudioSource, samples: &[f32]) {
            let mut streams = self.streams.lock().unwrap();
            let i = streams.iter().rposition(|(s, _)| *s == source).expect("source open");
            for chunk in samples.chunks(1_600) {
                streams[i].1(chunk);
            }
        }
    }

    /// One open stream. Like a closed device, it stops carrying audio once the session drops it.
    struct Open {
        audio: Weak<ScriptedAudio>,
        source: AudioSource,
    }

    impl LiveInput for Open {
        fn lost(&self) -> Option<String> {
            let audio = self.audio.upgrade()?;
            audio.lost.lock().unwrap().contains(&self.source).then(|| "device unplugged".to_owned())
        }
    }

    impl Drop for Open {
        fn drop(&mut self) {
            if let Some(audio) = self.audio.upgrade() {
                let mut streams = audio.streams.lock().unwrap();
                if let Some(i) = streams.iter().rposition(|(s, _)| *s == self.source) {
                    // Dropping the sink closes the stream's hold on the audio channel, as a device would.
                    drop(streams.swap_remove(i));
                }
            }
        }
    }

    impl LiveAudio for ScriptedAudio {
        fn open(&self, source: AudioSource, mut on_chunk: ChunkSink) -> Result<Box<dyn LiveInput>, RecorderError> {
            {
                let scripts = self.scripts.lock().unwrap();
                let (_, samples) = scripts.iter().find(|(s, _)| *s == source).ok_or(RecorderError::NoInputDevice)?;
                for chunk in samples.chunks(1_600) {
                    on_chunk(chunk);
                }
            }
            self.opened.lock().unwrap().push(source);
            self.streams.lock().unwrap().push((source, on_chunk));
            Ok(Box::new(Open { audio: self.weak.get().expect("behind an Arc").clone(), source }))
        }
    }

    fn speech(secs: f32) -> Vec<f32> {
        let mut v = vec![0.0; 8_000];
        v.extend((0..(16_000. * secs) as usize).map(|i| (i as f32 * 0.05).sin() * 0.3));
        v.extend(vec![0.0; 16_000]);
        v
    }

    /// A missing file reads as the defaults and nothing is written.
    fn config() -> Arc<ConfigStore> {
        Arc::new(ConfigStore::open(std::env::temp_dir().join("dito-transcription-test/never-written.toml")).unwrap())
    }

    async fn wait_until(
        handle: &TranscriptionHandle,
        done: impl Fn(&TranscriptionStatus) -> bool,
    ) -> TranscriptionStatus {
        let mut rx = handle.subscribe();
        let status = tokio::time::timeout(Duration::from_secs(5), rx.wait_for(|s| done(s))).await;
        status.expect("timed out").expect("actor alive").clone()
    }

    #[tokio::test]
    async fn a_session_with_the_microphone_keeps_each_speaker_in_its_own_polished_paragraph() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let config = config();
        let handle = spawn(TranscriptionDeps {
            audio: ScriptedAudio::new(vec![(AudioSource::System, speech(1.0)), (AudioSource::Microphone, speech(0.8))]),
            detectors: Arc::new(EnergyDetectors),
            engines: Arc::new(FixedEngines::new(
                Arc::new(MockTranscriber::new("えーと決済の件です")),
                Arc::new(MockTextModel::default()),
            )),
            config,
            store: store.clone(),
        });

        handle.start(Sources { system: true, microphone: true });
        let t = record_once(&handle, &store).await;
        assert!(t.summary.ended_ts.is_some());
        let mut speakers: Vec<_> = t.paragraphs.iter().map(|p| p.speaker).collect();
        speakers.sort_by_key(|s| *s == Speaker::Me);
        assert_eq!(speakers, vec![Speaker::Others, Speaker::Me]);
        for p in &t.paragraphs {
            assert_eq!(p.state, ParagraphState::Done);
            assert_eq!(p.raw, "えーと決済の件です");
            assert!(!p.text.contains("えーと"), "polished: {}", p.text);
        }
    }

    #[tokio::test]
    async fn a_failed_recognition_and_a_failed_polish_each_run_once_more() {
        use crate::provider::{AsrRequest, Transcriber, Transcript};

        /// Fails the first time it hears a clip, so words still being spoken never show and finished ones need a retry.
        #[derive(Default)]
        struct Flaky(Mutex<Vec<usize>>);
        #[async_trait::async_trait]
        impl Transcriber for Flaky {
            async fn transcribe(&self, request: &AsrRequest<'_>) -> ProviderResult<Transcript> {
                let (length, mut heard) = (request.clip.samples.len(), self.0.lock().unwrap());
                if heard.contains(&length) {
                    return Ok(Transcript { text: "えーと決済の件です".into(), language: None });
                }
                heard.push(length);
                Err(ProviderError::new(ErrorKind::Timeout, "no answer"))
            }
        }

        let store = Arc::new(Store::open_in_memory().unwrap());
        let polisher = MockTextModel::default()
            .script_provider([Err(ProviderError::retryable(ErrorKind::Network, "before response"))]);
        let handle = spawn(TranscriptionDeps {
            audio: ScriptedAudio::new(vec![(AudioSource::System, speech(1.0))]),
            detectors: Arc::new(EnergyDetectors),
            engines: Arc::new(FixedEngines::new(Arc::new(Flaky::default()), Arc::new(polisher))),
            config: config(),
            store: store.clone(),
        });
        handle.start(Sources { system: true, microphone: false });
        let t = record_once(&handle, &store).await;
        assert_eq!(t.paragraphs.len(), 1);
        let p = &t.paragraphs[0];
        assert_eq!((p.raw.as_str(), p.text.as_str()), ("えーと決済の件です", "決済の件です。"));
        assert_eq!((p.state, p.error.as_deref()), (ParagraphState::Done, None));
    }

    #[tokio::test]
    async fn a_paragraph_the_store_refuses_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("dito.db");
        let store = Arc::new(Store::open(&path, || 0).unwrap());
        let full = "CREATE TRIGGER full BEFORE INSERT ON transcript_paragraphs
             BEGIN SELECT RAISE(FAIL, 'disk is full'); END;";
        rusqlite::Connection::open(&path).unwrap().execute_batch(full).unwrap();
        let handle = spawn(demo_deps(ScriptedAudio::new(vec![(AudioSource::System, speech(1.0))]), store));
        handle.start(Sources { system: true, microphone: false });
        let refused = wait_until(&handle, |s| s.error.is_some()).await;
        assert_eq!(ErrorKind::decode(refused.error.as_deref().unwrap()), Some((ErrorKind::Other, "disk is full")));
        handle.stop();
        wait_until(&handle, |s| s.state == SessionState::Idle).await;
    }

    #[tokio::test]
    async fn a_meeting_is_polished_by_a_cloud_text_model_when_it_is_the_one_set() {
        use crate::config::{Config, Source};
        use crate::error::ProviderResult;
        use crate::provider::{Router, Transcriber};

        struct CloudOnly(FixedEngines);
        #[async_trait::async_trait]
        impl Engines for CloudOnly {
            async fn transcriber(&self, cfg: &Config) -> ProviderResult<Arc<dyn Transcriber>> {
                self.0.transcriber(cfg).await
            }
            async fn text_model(&self, cfg: &Config) -> ProviderResult<Option<Arc<dyn TextModel>>> {
                assert_eq!(cfg.text_model.source, Source::Provider);
                self.0.text_model(cfg).await
            }
            async fn router(&self, cfg: &Config) -> ProviderResult<Arc<dyn Router>> {
                self.0.router(cfg).await
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let config = Arc::new(ConfigStore::open(dir.path().join("config.toml")).unwrap());
        config.update(|c| c.text_model.source = Source::Provider).unwrap();
        let store = Arc::new(Store::open_in_memory().unwrap());
        let handle = spawn(TranscriptionDeps {
            audio: ScriptedAudio::new(vec![(AudioSource::System, speech(1.0))]),
            detectors: Arc::new(EnergyDetectors),
            engines: Arc::new(CloudOnly(FixedEngines::new(
                Arc::new(MockTranscriber::new("えーと決済の件です")),
                Arc::new(MockTextModel::default()),
            ))),
            config,
            store: store.clone(),
        });

        handle.start(Sources { system: true, microphone: false });
        let t = record_once(&handle, &store).await;
        assert!(!t.paragraphs.is_empty());
        for p in &t.paragraphs {
            assert_eq!(p.state, ParagraphState::Done);
            assert!(!p.text.contains("えーと"), "polished: {}", p.text);
        }
    }

    #[tokio::test]
    async fn a_resumed_session_appends_to_the_same_transcript_on_its_clock() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let started = crate::unix_seconds() - 600;
        let id = store.create_transcript(started, Sources::default()).unwrap();
        let first = store.add_paragraph(id, Speaker::Others, 0, 1_000, "最初の会議です").unwrap();
        store.finish_paragraph(first, "最初の会議です。", None).unwrap();
        store.end_transcript(id, 300_000, started + 300).unwrap();
        let handle = spawn(TranscriptionDeps {
            audio: ScriptedAudio::new(vec![(AudioSource::Microphone, speech(0.8))]),
            detectors: Arc::new(EnergyDetectors),
            engines: Arc::new(FixedEngines::new(
                Arc::new(MockTranscriber::new("続きの話です")),
                Arc::new(MockTextModel::default()),
            )),
            config: config(),
            store: store.clone(),
        });

        handle.resume(id, Sources { system: false, microphone: true });
        let recording = wait_until(&handle, |s| matches!(s.state, SessionState::Recording { .. })).await;
        assert_eq!(recording.state.transcript_id(), Some(id), "no new transcript is created");
        assert_eq!(recording.closed, 1, "the earlier paragraph counts as closed, so a view keeps showing it");
        let t = record_once(&handle, &store).await;
        assert_eq!(store.list_transcripts().unwrap().len(), 1);
        assert_eq!(t.paragraphs[0].id, first);
        let appended = &t.paragraphs[1..];
        assert!(!appended.is_empty());
        assert!(appended.iter().all(|p| p.start_ms >= 590_000), "timed from the meeting's start: {appended:?}");
        assert_eq!(t.summary.sources, Sources { system: true, microphone: true });
        assert!(t.summary.ended_ts.is_some());
        assert!(t.summary.length_ms.is_some_and(|ms| ms < 400_000), "the gap is not counted: {:?}", t.summary);
    }

    /// Starts nothing itself: waits for the session the caller started, stops it and returns what it stored.
    async fn record_once(handle: &TranscriptionHandle, store: &Store) -> crate::store::Transcript {
        let recording = wait_until(handle, |s| matches!(s.state, SessionState::Recording { .. })).await;
        let id = recording.state.transcript_id().unwrap();
        handle.stop();
        let done = wait_until(handle, |s| s.state == SessionState::Idle).await;
        assert_eq!(done.error, None);
        store.get_transcript(id).unwrap().unwrap()
    }

    /// Whatever the timing, a word once settled stays in exactly one place: the closed rows the status counts, then
    /// the live text. Checked on every status update a view could receive.
    #[tokio::test]
    async fn settled_words_never_move_back_or_show_twice_while_paragraphs_close() {
        use crate::provider::mock::{ToneTranscriber, tone};
        let lines = ["Shipping is Thursday.", "Tests are done but payments remain open for now.", "Next topic."];
        let mut audio = vec![0.0; 8_000];
        let mut script = Vec::new();
        for (i, line) in lines.iter().enumerate() {
            audio.extend(tone(i, 1.5));
            audio.extend(vec![0.0; 12_000]);
            script.push((line.to_string(), 1.5));
        }
        let store = Arc::new(Store::open_in_memory().unwrap());
        let asr = ToneTranscriber::new(script, Duration::from_millis(5), Duration::ZERO);
        let handle = spawn(TranscriptionDeps {
            audio: ScriptedAudio::new(vec![(AudioSource::System, audio)]),
            detectors: Arc::new(EnergyDetectors),
            engines: Arc::new(FixedEngines::new(
                Arc::new(asr),
                Arc::new(MockTextModel::default().with_delay(Duration::from_millis(20))),
            )),
            config: config(),
            store: store.clone(),
        });
        let mut rx = handle.subscribe();
        handle.start(Sources::default());
        let mut settled = String::new();
        let mut stopping = false;
        let check = async {
            loop {
                rx.changed().await.expect("actor alive");
                let status = rx.borrow_and_update().clone();
                let Some(id) = status.state.transcript_id() else {
                    if stopping {
                        return;
                    }
                    continue;
                };
                let t = store.get_transcript(id).unwrap().unwrap();
                let mut now: String = t
                    .paragraphs
                    .iter()
                    .filter(|p| p.state != ParagraphState::Listening)
                    .take(status.closed)
                    .map(|p| p.raw.clone() + " ")
                    .collect();
                now.extend(status.live.iter().map(|l| l.settled.clone()));
                assert!(now.starts_with(&settled), "settled text went back:\n was {settled}\n now {now}");
                settled = now;
                if !stopping && status.closed >= 1 && status.live.is_empty() && settled.contains("Next") {
                    handle.stop();
                    stopping = true;
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(10), check).await.expect("timed out");
        assert!(settled.contains("Shipping is Thursday."), "{settled}");
    }

    #[tokio::test]
    async fn the_microphone_alone_is_recorded_as_the_user_without_opening_the_macs_audio() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let handle = spawn(TranscriptionDeps {
            // No system script: opening the Mac's audio would fail the start.
            audio: ScriptedAudio::new(vec![(AudioSource::Microphone, speech(0.8))]),
            detectors: Arc::new(EnergyDetectors),
            engines: Arc::new(FixedEngines::demo()),
            config: config(),
            store: store.clone(),
        });
        let mic_only = Sources { system: false, microphone: true };
        handle.start(mic_only);
        let t = record_once(&handle, &store).await;
        assert_eq!(t.summary.sources, mic_only);
        assert!(!t.paragraphs.is_empty());
        assert!(t.paragraphs.iter().all(|p| p.speaker == Speaker::Me));
    }

    #[tokio::test]
    async fn a_source_that_cannot_open_ends_the_start_with_an_error_and_no_transcript() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let handle = spawn(TranscriptionDeps {
            audio: ScriptedAudio::new(vec![(AudioSource::System, speech(0.5))]),
            detectors: Arc::new(EnergyDetectors),
            engines: Arc::new(FixedEngines::demo()),
            config: config(),
            store: store.clone(),
        });
        handle.start(Sources { system: true, microphone: true });
        let done = wait_until(&handle, |s| s.state == SessionState::Idle && s.error.is_some()).await;
        assert_eq!(done.error.as_deref(), Some(config().get().general.lang().tr(Tr::TranscriptionAudioOpenFailed)));
        assert!(store.list_transcripts().unwrap().is_empty());
    }

    #[tokio::test]
    async fn agents_stop_what_an_agent_started_and_nothing_the_user_started_or_continued() {
        let dir = tempfile::tempdir().unwrap();
        let (silent, store) = SilentSession::in_dir(dir.path());
        let handle = silent.session().clone();
        let sources = Sources { system: true, microphone: false };
        let start = |title: Option<&str>| {
            let (handle, title) = (handle.clone(), title.map(str::to_owned));
            async move { handle.start_for_agent(sources, title, Box::new(|| true)).await }
        };
        let idle = || wait_until(&handle, |s| s.state == SessionState::Idle && !s.by_agent);
        let recording = || wait_until(&handle, |s| matches!(s.state, SessionState::Recording { .. }));
        assert_eq!(handle.stop_for_agent().await, Err(NotStopped::NothingRuns));

        silent.audio.hold(true);
        let starting = tokio::spawn(start(Some("Weekly planning")));
        wait_until(&handle, |s| s.state == SessionState::Starting && s.by_agent).await;
        assert_eq!(handle.stop_for_agent().await, Err(NotStopped::Starting));
        silent.audio.hold(false);
        let id = starting.await.unwrap().unwrap();
        assert_eq!(handle.status().state.transcript_id(), Some(id));
        assert_eq!(store.get_transcript(id).unwrap().unwrap().summary.title, "Weekly planning");
        assert_eq!(start(None).await, Err(NotStarted::Running));
        assert!(handle.status().by_agent, "a refused start changes nothing");
        handle.toggle_pause();
        wait_until(&handle, |s| matches!(s.state, SessionState::Recording { segment_start: None, .. })).await;
        assert_eq!(handle.stop_for_agent().await, Ok(id), "also a paused one");
        idle().await;

        handle.resume(id, sources);
        recording().await;
        assert_eq!(handle.stop_for_agent().await, Err(NotStopped::ByUser), "the user went on with it");
        handle.stop();
        idle().await;

        handle.start(sources);
        recording().await;
        assert_eq!(handle.stop_for_agent().await, Err(NotStopped::ByUser));
        handle.stop();
        idle().await;

        silent.audio.break_down(|| RecorderError::NoInputDevice);
        let meetings = store.list_transcripts().unwrap().len();
        let Err(NotStarted::Failed(reason)) = start(Some("Never")).await else { panic!("nothing can record") };
        assert_eq!(handle.status().error, Some(reason));
        assert_eq!(store.list_transcripts().unwrap().len(), meetings);
    }

    #[tokio::test]
    async fn turning_a_source_off_and_on_again_keeps_recording_it() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let audio =
            ScriptedAudio::new(vec![(AudioSource::System, speech(1.0)), (AudioSource::Microphone, speech(0.8))]);
        let handle = spawn(TranscriptionDeps {
            audio: audio.clone(),
            detectors: Arc::new(EnergyDetectors),
            engines: Arc::new(FixedEngines::new(
                Arc::new(MockTranscriber::new("えーと決済の件です")),
                Arc::new(MockTextModel::default()),
            )),
            config: config(),
            store: store.clone(),
        });
        let both = Sources { system: true, microphone: true };
        let system_only = Sources { system: true, microphone: false };

        handle.start(both);
        let recording = wait_until(&handle, |s| matches!(s.state, SessionState::Recording { .. })).await;
        let id = recording.state.transcript_id().unwrap();

        handle.set_sources(system_only);
        wait_until(&handle, |s| matches!(&s.state, SessionState::Recording { sources, .. } if *sources == system_only))
            .await;
        // Neither source set: the session keeps the sources it records.
        handle.set_sources(Sources { system: false, microphone: false });
        tokio::time::sleep(Duration::from_millis(100)).await;
        let unchanged = handle.status();
        assert!(
            matches!(&unchanged.state, SessionState::Recording { sources, .. } if *sources == system_only),
            "{:?}",
            unchanged.state
        );

        handle.set_sources(both);
        wait_until(&handle, |s| matches!(&s.state, SessionState::Recording { sources, .. } if *sources == both)).await;
        handle.stop();
        let done = wait_until(&handle, |s| s.state == SessionState::Idle).await;
        assert_eq!(done.error, None);
        let t = store.get_transcript(id).unwrap().unwrap();
        assert!(t.summary.ended_ts.is_some());
        assert_eq!(t.summary.sources, both);
        let opened = audio.opened.lock().unwrap();
        assert_eq!(opened.iter().filter(|s| **s == AudioSource::Microphone).count(), 2, "{opened:?}");
    }

    fn demo_deps(audio: Arc<ScriptedAudio>, store: Arc<Store>) -> TranscriptionDeps {
        TranscriptionDeps {
            audio,
            detectors: Arc::new(EnergyDetectors),
            engines: Arc::new(FixedEngines::new(
                Arc::new(MockTranscriber::new("えーと決済の件です")),
                Arc::new(MockTextModel::default()),
            )),
            config: config(),
            store,
        }
    }

    #[tokio::test]
    async fn a_lost_source_turns_off_and_the_other_keeps_recording() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let audio =
            ScriptedAudio::new(vec![(AudioSource::System, speech(1.0)), (AudioSource::Microphone, speech(0.8))]);
        let handle = spawn(demo_deps(audio.clone(), store));
        let both = Sources { system: true, microphone: true };
        let system_only = Sources { system: true, microphone: false };
        handle.start(both);
        wait_until(&handle, |s| matches!(s.state, SessionState::Recording { .. })).await;

        audio.unplug(AudioSource::Microphone, true);
        let lost = wait_until(&handle, |s| {
            matches!(&s.state, SessionState::Recording { sources, segment_start: Some(_), .. } if *sources == system_only)
        })
        .await;
        assert_eq!(lost.error.as_deref(), Some(config().get().general.lang().tr(Tr::TranscriptionMicrophoneLost)));
        handle.stop();
        wait_until(&handle, |s| s.state == SessionState::Idle).await;
    }

    #[tokio::test]
    async fn losing_the_last_source_pauses_and_the_resume_opens_it_again() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let audio = ScriptedAudio::new(vec![(AudioSource::Microphone, speech(0.8))]);
        let handle = spawn(demo_deps(audio.clone(), store));
        let mic_only = Sources { system: false, microphone: true };
        handle.start(mic_only);
        wait_until(&handle, |s| matches!(s.state, SessionState::Recording { .. })).await;

        audio.unplug(AudioSource::Microphone, true);
        let paused = wait_until(&handle, |s| {
            matches!(&s.state, SessionState::Recording { sources, segment_start: None, .. } if *sources == mic_only)
        })
        .await;
        assert_eq!(paused.error.as_deref(), Some(config().get().general.lang().tr(Tr::TranscriptionMicrophoneLost)));

        audio.unplug(AudioSource::Microphone, false);
        handle.toggle_pause();
        wait_until(&handle, |s| matches!(&s.state, SessionState::Recording { segment_start: Some(_), .. })).await;
        tokio::time::sleep(Duration::from_millis(600)).await;
        assert!(
            matches!(handle.status().state, SessionState::Recording { segment_start: Some(_), .. }),
            "the reopened stream keeps recording"
        );
        let opened = audio.opened.lock().unwrap().clone();
        assert_eq!(opened, vec![AudioSource::Microphone, AudioSource::Microphone]);
        handle.stop();
        wait_until(&handle, |s| s.state == SessionState::Idle).await;
    }

    #[tokio::test]
    async fn a_source_turned_on_while_paused_after_a_loss_opens_once_on_resume() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let audio =
            ScriptedAudio::new(vec![(AudioSource::System, speech(1.0)), (AudioSource::Microphone, speech(0.8))]);
        let handle = spawn(demo_deps(audio.clone(), store));
        let mic_only = Sources { system: false, microphone: true };
        let both = Sources { system: true, microphone: true };
        handle.start(mic_only);
        wait_until(&handle, |s| matches!(s.state, SessionState::Recording { .. })).await;

        audio.unplug(AudioSource::Microphone, true);
        wait_until(&handle, |s| matches!(&s.state, SessionState::Recording { segment_start: None, .. })).await;
        handle.set_sources(both);
        let shown =
            wait_until(&handle, |s| matches!(&s.state, SessionState::Recording { sources, .. } if *sources == both))
                .await;
        assert!(matches!(shown.state, SessionState::Recording { segment_start: None, .. }), "still paused");
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert_eq!(
            *audio.opened.lock().unwrap(),
            vec![AudioSource::Microphone, AudioSource::System],
            "the new source opens silent; the lost one waits for the resume"
        );

        audio.unplug(AudioSource::Microphone, false);
        handle.toggle_pause();
        wait_until(&handle, |s| matches!(&s.state, SessionState::Recording { segment_start: Some(_), .. })).await;
        tokio::time::sleep(Duration::from_millis(600)).await;
        let mut opened = audio.opened.lock().unwrap().clone();
        opened.sort_by_key(|s| *s == AudioSource::System);
        assert_eq!(opened, vec![AudioSource::Microphone, AudioSource::Microphone, AudioSource::System]);
        assert_eq!(audio.streams.lock().unwrap().len(), 2, "one stream per source");
        handle.stop();
        wait_until(&handle, |s| s.state == SessionState::Idle).await;
    }

    /// The elapsed time a view computes from the status alone: ticking while recording, frozen while paused,
    /// and continuing from where it froze after the resume.
    #[tokio::test]
    async fn pausing_freezes_the_recorded_time_until_the_session_resumes() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let handle = spawn(TranscriptionDeps {
            audio: ScriptedAudio::new(vec![(AudioSource::Microphone, speech(0.1))]),
            detectors: Arc::new(EnergyDetectors),
            engines: Arc::new(FixedEngines::demo()),
            config: config(),
            store: store.clone(),
        });
        handle.start(Sources { system: false, microphone: true });
        let recording =
            wait_until(&handle, |s| matches!(&s.state, SessionState::Recording { segment_start: Some(_), .. })).await;
        let id = recording.state.transcript_id().unwrap();

        // A second passes while recording, so the open stretch holds at least that much time.
        tokio::time::sleep(Duration::from_millis(1_100)).await;
        handle.toggle_pause();
        let paused =
            wait_until(&handle, |s| matches!(&s.state, SessionState::Recording { segment_start: None, .. })).await;
        let frozen = paused.state.elapsed_ms();
        assert!(frozen >= 1_000, "{frozen}");

        // However long the pause lasts, the recorded time stays where it froze.
        tokio::time::sleep(Duration::from_millis(1_100)).await;
        assert_eq!(handle.status().state.elapsed_ms(), frozen);

        handle.toggle_pause();
        wait_until(&handle, |s| matches!(&s.state, SessionState::Recording { segment_start: Some(_), .. })).await;
        tokio::time::sleep(Duration::from_millis(1_100)).await;
        let resumed = handle.status().state.elapsed_ms();
        assert!(resumed >= frozen + 1_000, "{resumed} < {frozen} + 1000");

        handle.stop();
        let done = wait_until(&handle, |s| s.state == SessionState::Idle).await;
        assert_eq!(done.error, None);
        assert!(store.get_transcript(id).unwrap().unwrap().summary.ended_ts.is_some());
    }

    /// Audio that arrives while paused never becomes words; the same audio does after the resume.
    #[tokio::test]
    async fn audio_while_paused_is_dropped_and_recording_resumes() {
        use crate::provider::mock::{ToneTranscriber, tone};

        let mut script = vec![0.0; 8_000];
        script.extend(tone(0, 1.5));
        script.extend(vec![0.0; 12_000]);
        let mut pushed = tone(1, 1.5);
        pushed.extend(vec![0.0; 12_000]);
        let lines = vec![("First words.".to_string(), 1.5), ("Second words.".to_string(), 1.5)];
        let store = Arc::new(Store::open_in_memory().unwrap());
        let asr = ToneTranscriber::new(lines, Duration::from_millis(5), Duration::ZERO);
        let audio = ScriptedAudio::new(vec![(AudioSource::System, script)]);
        let handle = spawn(TranscriptionDeps {
            audio: audio.clone(),
            detectors: Arc::new(EnergyDetectors),
            engines: Arc::new(FixedEngines::new(Arc::new(asr), Arc::new(MockTextModel::default()))),
            config: config(),
            store: store.clone(),
        });
        handle.start(Sources { system: true, microphone: false });
        let recording = wait_until(&handle, |s| matches!(s.state, SessionState::Recording { .. })).await;
        let id = recording.state.transcript_id().unwrap();
        // Whether a word is settled: on screen as live text, or stored with its paragraph.
        let heard = |s: &TranscriptionStatus, word: &str| {
            s.live.iter().any(|l| l.settled.contains(word))
                || store.get_transcript(id).unwrap().unwrap().paragraphs.iter().any(|p| p.raw.contains(word))
        };
        // Nothing is in flight once the first words have settled.
        wait_until(&handle, |s| heard(s, "First")).await;

        handle.toggle_pause();
        wait_until(&handle, |s| matches!(&s.state, SessionState::Recording { segment_start: None, .. })).await;
        audio.push(AudioSource::System, &pushed);
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!heard(&handle.status(), "Second"), "audio while paused became words");

        handle.toggle_pause();
        wait_until(&handle, |s| matches!(&s.state, SessionState::Recording { segment_start: Some(_), .. })).await;
        audio.push(AudioSource::System, &pushed);
        wait_until(&handle, |s| heard(s, "Second")).await;

        handle.stop();
        let done = wait_until(&handle, |s| s.state == SessionState::Idle).await;
        assert_eq!(done.error, None);
        let t = store.get_transcript(id).unwrap().unwrap();
        assert!(t.summary.ended_ts.is_some());
        assert!(t.paragraphs.iter().any(|p| p.raw.contains("Second")), "resume recorded nothing: {:?}", t.paragraphs);
    }

    #[tokio::test]
    async fn a_quit_keeps_the_last_words_and_waits_for_no_polish() {
        for stopped_before in [false, true] {
            let store = Arc::new(Store::open_in_memory().unwrap());
            let mut still_talking = speech(1.0);
            still_talking.truncate(still_talking.len() - 16_000);
            let slow = MockTranscriber::new("last words").with_delay(Duration::from_millis(300));
            let polisher = MockTextModel::default().with_delay(Duration::from_secs(60));
            let handle = spawn(TranscriptionDeps {
                engines: Arc::new(FixedEngines::new(Arc::new(slow), Arc::new(polisher))),
                ..demo_deps(ScriptedAudio::new(vec![(AudioSource::System, still_talking)]), store.clone())
            });
            handle.start(Sources { system: true, microphone: false });
            let recording = wait_until(&handle, |s| matches!(s.state, SessionState::Recording { .. })).await;
            let id = recording.state.transcript_id().unwrap();
            if stopped_before {
                handle.stop();
                wait_until(&handle, |s| s.state == SessionState::Finishing { id }).await;
                assert!(store.get_transcript(id).unwrap().unwrap().paragraphs.is_empty(), "not recognized yet");
            }
            tokio::time::timeout(Duration::from_secs(5), handle.shut_down()).await.expect("it ends without a polish");
            let transcript = store.get_transcript(id).unwrap().unwrap();
            let words: Vec<_> = transcript.paragraphs.iter().map(|p| p.text.as_str()).collect();
            assert_eq!(words, ["last words"]);
            assert!(transcript.summary.ended_ts.is_some());
        }
    }

    #[tokio::test]
    async fn stopping_while_paused_finishes_the_session() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let handle = spawn(TranscriptionDeps {
            audio: ScriptedAudio::new(vec![(AudioSource::System, speech(1.0)), (AudioSource::Microphone, speech(0.8))]),
            detectors: Arc::new(EnergyDetectors),
            engines: Arc::new(FixedEngines::demo()),
            config: config(),
            store: store.clone(),
        });
        handle.start(Sources { system: true, microphone: false });
        let recording = wait_until(&handle, |s| matches!(s.state, SessionState::Recording { .. })).await;
        let id = recording.state.transcript_id().unwrap();

        handle.toggle_pause();
        wait_until(&handle, |s| matches!(&s.state, SessionState::Recording { segment_start: None, .. })).await;
        // The sources still follow the user while paused; the new one just stays silent until the resume.
        let mic_only = Sources { system: false, microphone: true };
        handle.set_sources(mic_only);
        wait_until(&handle, |s| {
            matches!(&s.state, SessionState::Recording { sources, segment_start: None, .. } if *sources == mic_only)
        })
        .await;

        handle.stop();
        let done = wait_until(&handle, |s| s.state == SessionState::Idle).await;
        assert_eq!(done.error, None);
        let t = store.get_transcript(id).unwrap().unwrap();
        assert!(t.summary.ended_ts.is_some());
        assert_eq!(t.summary.sources, Sources { system: true, microphone: true });
    }

    /// The notes follow a real session from its first words to its end: the session writes paragraphs, the context
    /// reads them with the live words, the runner writes notes, the pause holds them and the end covers the rest.
    #[tokio::test]
    async fn live_notes_follow_a_real_session_through_pause_and_end() {
        use crate::controller::HudState;
        use crate::meeting_notes::{Cadence, ModelFuture, NotesDeps, NotesModel, NotesModelSource, NotesPhase};
        use crate::provider::{ChatCancel, ChatDelta, ChatRequest};
        use std::sync::atomic::AtomicUsize;

        struct Notes(AtomicUsize, Mutex<Vec<String>>);
        #[async_trait::async_trait]
        impl TextModel for Notes {
            async fn polish(&self, request: &TextRequest<'_>) -> crate::error::ProviderResult<String> {
                Ok(crate::prompts::unfenced(request.text).to_string())
            }
            async fn chat(
                &self,
                request: &ChatRequest,
                _: ChatDelta<'_>,
                _: &ChatCancel,
            ) -> crate::error::ProviderResult<String> {
                self.0.fetch_add(1, Ordering::SeqCst);
                self.1.lock().unwrap().push(request.messages.last().unwrap().content.clone());
                let reply = if request.messages[0].content.contains("You keep the memo of a meeting") {
                    "DECIDED: 決済の件\nEND"
                } else {
                    "NOW: 決済の件"
                };
                Ok(reply.into())
            }
        }
        struct Source(Arc<Notes>);
        impl NotesModelSource for Source {
            fn cloud(&self) -> Option<String> {
                None
            }

            fn model(&self) -> ModelFuture<'_> {
                Box::pin(async {
                    Ok(NotesModel {
                        model: self.0.clone(),
                        limits: crate::chat::Limits::local(None),
                        cloud: None,
                        thinking_off: true,
                        max_tokens: None,
                    })
                })
            }
        }

        let store = Arc::new(Store::open_in_memory().unwrap());
        let handle = spawn(TranscriptionDeps {
            audio: ScriptedAudio::new(vec![(AudioSource::System, speech(1.0))]),
            detectors: Arc::new(EnergyDetectors),
            engines: Arc::new(FixedEngines::new(
                Arc::new(MockTranscriber::new("決済の件です")),
                Arc::new(MockTextModel::default()),
            )),
            config: config(),
            store: store.clone(),
        });
        handle.start(Sources::default());
        let recording = wait_until(&handle, |s| matches!(s.state, SessionState::Recording { .. })).await;
        let id = recording.state.transcript_id().unwrap();
        let model = Arc::new(Notes(AtomicUsize::new(0), Mutex::new(Vec::new())));
        let notes = crate::meeting_notes::MeetingNotes::default();
        let mut view = notes.open(
            NotesDeps {
                store: store.clone(),
                status: handle.subscribe(),
                dictation: watch::channel(HudState::Hidden).1,
                source: Arc::new(Source(model.clone())),
                me: "自分".into(),
                others: "相手".into(),
                prior: None,
                offset_secs: 0,
                cadence: Cadence {
                    look_every: Duration::from_millis(10),
                    hint_every: Duration::from_millis(300),
                    final_gap: Duration::from_millis(50),
                },
            },
            id,
        );
        let first = tokio::time::timeout(Duration::from_secs(5), view.wait_for(|v| v.notes.is_some()))
            .await
            .expect("notes written")
            .unwrap()
            .clone();
        assert_eq!(first.phase, NotesPhase::Ready);
        assert_eq!(first.notes.as_ref().unwrap().now.as_ref().unwrap().topic, "決済の件");
        assert!(model.1.lock().unwrap()[0].contains("決済の件です"), "the request carries the transcript");

        handle.toggle_pause();
        wait_until(&handle, |s| matches!(&s.state, SessionState::Recording { segment_start: None, .. })).await;
        let calls = model.0.load(Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(700)).await;
        assert_eq!(model.0.load(Ordering::SeqCst), calls, "nothing new was said, and a pause holds the notes");

        handle.stop();
        wait_until(&handle, |s| s.state == SessionState::Idle).await;
        let covered = store.get_transcript(id).unwrap().unwrap().paragraphs.iter().map(|p| p.end_ms).max().unwrap();
        let last = tokio::time::timeout(
            Duration::from_secs(5),
            view.wait_for(|v| {
                v.ended && v.notes.as_ref().is_some_and(|n| n.memo.covered_ms == covered && !n.memo.is_empty())
            }),
        )
        .await
        .expect("the memo covers the finished meeting")
        .unwrap()
        .clone();
        assert_eq!(last.phase, NotesPhase::Ready);
        assert_eq!(model.0.load(Ordering::SeqCst), calls + 1);
    }
}
