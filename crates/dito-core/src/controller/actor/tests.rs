use std::collections::{HashMap, VecDeque};
use std::ops::Range;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;
use crate::config::{Config, ConfigStore, DEFAULT_ASR_LOCAL, DEFAULT_TEXT_LOCAL, InsertMethod, Source};
use crate::controller::{
    CapturedSelection, CorrectionSource, Env, FocusWarmer, Frontmost, InsertedSpan, MusicMute, MuteSession, Recorder,
    RecorderError, ResultWrite, SampleTap, SelectionSource, Sink,
};
use crate::error::{ProviderError, ProviderResult};
use crate::factory::{Engines, FixedEngines};
use crate::health::EngineStatus;
use crate::i18n::Lang;
use crate::intent::{Decision, Intent};
use crate::provider::mock::{MockRouter, MockTextModel, MockTranscriber, decision};
use crate::provider::{AsrRequest, Router, TextModel, TextRequest, Transcriber, Transcript};
use crate::store::{CommandOutcome, HistoryFilter, InstructionOrigin, SourceKind, ToolChoice};
use crate::surrounding::Surrounding;
use crate::transcription::{EnergyDetectors, VoiceDetector, VoiceDetectors};
use crate::wordbook_learn::Linguist;

struct FakeRecorder {
    fail: bool,
    clip: AudioClip,
    starts: Arc<AtomicUsize>,
    /// The live buffer a test speaks into; each recording starts it empty and ends with what it holds.
    live: Option<Arc<Mutex<Vec<f32>>>>,
    /// Leading samples of the live buffer a stopped recording drops, as Bluetooth digital zeros are trimmed.
    lead_trimmed: usize,
    aborts: Arc<AtomicUsize>,
    /// Held by a test to keep `abort` waiting, as a microphone that is still opening does.
    opening: Arc<Mutex<()>>,
}
impl Recorder for FakeRecorder {
    fn start(&self) -> Result<(), RecorderError> {
        self.starts.fetch_add(1, Ordering::SeqCst);
        if let Some(live) = &self.live {
            live.lock().unwrap().clear();
        }
        if self.fail { Err(RecorderError::Device("no permission".into())) } else { Ok(()) }
    }
    fn stop(&self) -> AudioClip {
        match &self.live {
            Some(live) => {
                let live = live.lock().unwrap();
                let trimmed = self.lead_trimmed.min(live.len());
                AudioClip::new(live[trimmed..].to_vec()).with_lead_trimmed(trimmed)
            }
            None => self.clip.clone(),
        }
    }
    fn abort(&self) -> AudioClip {
        self.aborts.fetch_add(1, Ordering::SeqCst);
        let _opened = self.opening.lock().unwrap();
        match &self.live {
            Some(live) => AudioClip::new(live.lock().unwrap().clone()),
            None => self.clip.clone(),
        }
    }
    fn level(&self) -> f32 {
        0.5
    }
    fn tap(&self) -> Option<SampleTap> {
        self.live.clone().map(SampleTap::new)
    }
}

/// Level-based detectors that count how many were made: one per dictation whose spans are recognized early.
#[derive(Default)]
struct CountingDetectors(Arc<AtomicUsize>);
impl VoiceDetectors for CountingDetectors {
    fn create(&self) -> Result<Box<dyn VoiceDetector>, String> {
        self.0.fetch_add(1, Ordering::SeqCst);
        EnergyDetectors.create()
    }
}

/// What [`SpanAsr`] answers to one request.
#[derive(Clone)]
enum SpanReply {
    Text(&'static str, Option<&'static str>),
    Fails(ErrorKind),
    /// Answers only when dropped, as a request cut off by the end of its recording.
    Hangs,
}

/// A speech engine that keeps how many samples each request carried and answers from a script, then with its
/// fallback text.
struct SpanAsr {
    script: Mutex<VecDeque<SpanReply>>,
    fallback: &'static str,
    heard: Mutex<Vec<usize>>,
    hanging: Arc<AtomicUsize>,
}

impl SpanAsr {
    fn new(fallback: &'static str, script: impl IntoIterator<Item = SpanReply>) -> Arc<Self> {
        Arc::new(Self {
            script: Mutex::new(script.into_iter().collect()),
            fallback,
            heard: Mutex::default(),
            hanging: Arc::default(),
        })
    }

    fn heard(&self) -> Vec<usize> {
        self.heard.lock().unwrap().clone()
    }
}

struct Hanging(Arc<AtomicUsize>);
impl Drop for Hanging {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

#[async_trait::async_trait]
impl Transcriber for SpanAsr {
    async fn transcribe(&self, req: &AsrRequest<'_>) -> ProviderResult<Transcript> {
        self.heard.lock().unwrap().push(req.clip.samples.len());
        let next = self.script.lock().unwrap().pop_front().unwrap_or(SpanReply::Text(self.fallback, None));
        match next {
            SpanReply::Text(text, language) => {
                Ok(Transcript { text: text.into(), language: language.map(str::to_string) })
            }
            SpanReply::Fails(kind) => Err(ProviderError::new(kind, "scripted failure")),
            SpanReply::Hangs => {
                self.hanging.fetch_add(1, Ordering::SeqCst);
                let _hanging = Hanging(self.hanging.clone());
                std::future::pending().await
            }
        }
    }
}

#[derive(Default)]
struct FakeSink {
    delivered: Mutex<Vec<String>>,
    copied: Mutex<Vec<String>>,
    no_target: bool,
    gate: Option<Gate>,
}
impl Sink for FakeSink {
    fn copy(&self, text: &str) -> Delivery {
        self.copied.lock().unwrap().push(text.into());
        Delivery::Copied
    }

    fn deliver(&self, text: &str, _: InsertMethod) -> Delivery {
        self.delivered.lock().unwrap().push(text.into());
        if let Some(gate) = &self.gate {
            let _ = gate.entered.send(());
            // Dropping the test's end releases a delivery that nobody waits for any more.
            let _ = gate.release.lock().unwrap().recv();
        }
        if self.no_target { Delivery::Copied } else { Delivery::Inserted }
    }
}

/// As slow as the real sink, which sleeps while it polls focus: reports that it started, then blocks until released.
struct Gate {
    entered: tokio::sync::mpsc::UnboundedSender<()>,
    release: Mutex<std::sync::mpsc::Receiver<()>>,
}

struct GateControl {
    entered: tokio::sync::mpsc::UnboundedReceiver<()>,
    release: std::sync::mpsc::Sender<()>,
}

struct SelectionGate {
    entered: tokio::sync::mpsc::UnboundedSender<usize>,
    finished: tokio::sync::mpsc::UnboundedSender<usize>,
    releases: Mutex<HashMap<usize, std::sync::mpsc::Receiver<()>>>,
}

struct SelectionGateControl {
    entered: tokio::sync::mpsc::UnboundedReceiver<usize>,
    finished: tokio::sync::mpsc::UnboundedReceiver<usize>,
    releases: HashMap<usize, std::sync::mpsc::Sender<()>>,
}

impl SelectionGateControl {
    async fn entered(&mut self, capture: usize) {
        assert_eq!(self.entered.recv().await, Some(capture));
    }

    async fn finished(&mut self, capture: usize) {
        assert_eq!(self.finished.recv().await, Some(capture));
    }

    fn release(&mut self, capture: usize) {
        self.releases.remove(&capture).expect("capture is gated").send(()).expect("capture is still waiting");
    }
}

fn selection_gate(captures: &[usize]) -> (SelectionGate, SelectionGateControl) {
    let (entered_tx, entered_rx) = tokio::sync::mpsc::unbounded_channel();
    let (finished_tx, finished_rx) = tokio::sync::mpsc::unbounded_channel();
    let (mut receivers, mut senders) = (HashMap::new(), HashMap::new());
    for capture in captures {
        let (release, wait) = std::sync::mpsc::channel();
        receivers.insert(*capture, wait);
        senders.insert(*capture, release);
    }
    (
        SelectionGate { entered: entered_tx, finished: finished_tx, releases: Mutex::new(receivers) },
        SelectionGateControl { entered: entered_rx, finished: finished_rx, releases: senders },
    )
}

/// What a command run replaces, shared with the source that captured it.
type Replaced = Arc<Mutex<Vec<String>>>;

struct FakeSelection {
    text: String,
    surrounding: Option<Surrounding>,
    editable: bool,
    replaced: Replaced,
}
impl CapturedSelection for FakeSelection {
    fn text(&self) -> &str {
        &self.text
    }
    fn surrounding(&self) -> Option<&Surrounding> {
        self.surrounding.as_ref()
    }
    fn editable(&self) -> bool {
        self.editable
    }
    fn replace(&self, text: &str, _: InsertMethod) -> Delivery {
        self.replaced.lock().unwrap().push(text.into());
        Delivery::Inserted
    }
}

/// Captures when there is a selection or text around the caret, as the real source does. A reading that is not asked for
/// the text around the selection has none.
struct FakeSelectionSource {
    text: Option<&'static str>,
    surrounding: Option<Surrounding>,
    /// What every reading after the first returns: `Some(None)` fails, `Some(Some(text))` selects `text` with the
    /// surrounding of [`later_around`]. `None` repeats the first reading.
    later: Option<Option<&'static str>>,
    /// Whether the first reading, and the later ones, can be written over.
    editable: bool,
    later_editable: bool,
    replaced: Replaced,
    captures: Arc<AtomicUsize>,
    /// Whether each reading asked for the text around the selection.
    surrounding_asked: Arc<Mutex<Vec<bool>>>,
    readings: Option<Vec<Option<&'static str>>>,
    gate: Option<SelectionGate>,
    /// What each cursor context read returns in turn; `None` once they run out.
    cursor_contexts: Vec<Option<Surrounding>>,
    cursor_reads: Arc<AtomicUsize>,
}
impl SelectionSource for FakeSelectionSource {
    fn cursor_context(&self) -> Option<Surrounding> {
        let read = self.cursor_reads.fetch_add(1, Ordering::SeqCst);
        self.cursor_contexts.get(read).cloned().flatten()
    }

    fn capture(&self, surrounding: bool) -> Option<Arc<dyn CapturedSelection>> {
        let capture = self.captures.fetch_add(1, Ordering::SeqCst) + 1;
        self.surrounding_asked.lock().unwrap().push(surrounding);
        if let Some(gate) = &self.gate {
            let release = gate.releases.lock().unwrap().remove(&capture);
            let Some(release) = release else {
                return self.reading(capture, surrounding);
            };
            let _ = gate.entered.send(capture);
            release.recv().expect("selection release was dropped");
            let _ = gate.finished.send(capture);
        }
        self.reading(capture, surrounding)
    }
}

impl FakeSelectionSource {
    fn reading(&self, capture: usize, surrounding: bool) -> Option<Arc<dyn CapturedSelection>> {
        if let Some(reading) = self.readings.as_ref().and_then(|readings| readings.get(capture - 1)) {
            return reading.map(|text| {
                Arc::new(FakeSelection {
                    text: text.into(),
                    surrounding: (surrounding && capture > 1).then(later_around).flatten(),
                    editable: self.later_editable,
                    replaced: self.replaced.clone(),
                }) as Arc<dyn CapturedSelection>
            });
        }
        if capture > 1
            && let Some(later) = self.later
        {
            return later.map(|text| {
                Arc::new(FakeSelection {
                    text: text.into(),
                    surrounding: surrounding.then(later_around).flatten(),
                    editable: self.later_editable,
                    replaced: self.replaced.clone(),
                }) as Arc<dyn CapturedSelection>
            });
        }
        if self.text.is_none() && self.surrounding.is_none() {
            return None;
        }
        Some(Arc::new(FakeSelection {
            text: self.text.unwrap_or_default().into(),
            surrounding: self.surrounding.clone().filter(|_| surrounding),
            editable: self.editable,
            replaced: self.replaced.clone(),
        }))
    }
}

fn later_around() -> Option<Surrounding> {
    Some(Surrounding::Around { before: "Hello, ".into(), after: " Bye.".into() })
}

/// Records every request a tool sends to the model, as (system prompt, user message).
#[derive(Default)]
struct SpyTextModel {
    seen: Mutex<Vec<(String, String)>>,
}
#[async_trait::async_trait]
impl TextModel for Arc<SpyTextModel> {
    async fn polish(&self, req: &TextRequest<'_>) -> ProviderResult<String> {
        self.seen.lock().unwrap().push((req.system.into(), req.text.into()));
        Ok("result".into())
    }
}

/// The engine warm-ups that were started, of every engine or of text alone, and those still running.
#[derive(Default)]
struct WarmUps {
    started: AtomicUsize,
    text_started: AtomicUsize,
    running: AtomicUsize,
}

impl WarmUps {
    async fn run_until_dropped(self: Arc<Self>, started: &AtomicUsize) {
        started.fetch_add(1, Ordering::SeqCst);
        self.running.fetch_add(1, Ordering::SeqCst);
        let _running = RunningWarmUp(self.clone());
        std::future::pending::<()>().await;
    }
}

struct RunningWarmUp(Arc<WarmUps>);
impl Drop for RunningWarmUp {
    fn drop(&mut self) {
        self.0.running.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The rig's engines with a warm-up that never finishes, so no test passes if a run waits for one.
struct EndlessWarmUp {
    engines: FixedEngines,
    warm_ups: Arc<WarmUps>,
    asr_status: Option<EngineStatus>,
}

#[async_trait::async_trait]
impl Engines for EndlessWarmUp {
    async fn transcriber(&self, cfg: &Config) -> ProviderResult<Arc<dyn Transcriber>> {
        self.engines.transcriber(cfg).await
    }

    async fn text_model(&self, cfg: &Config) -> ProviderResult<Option<Arc<dyn TextModel>>> {
        self.engines.text_model(cfg).await
    }

    async fn router(&self, cfg: &Config) -> ProviderResult<Arc<dyn Router>> {
        self.engines.router(cfg).await
    }

    fn transcriber_status(&self, _: &Config) -> Option<EngineStatus> {
        self.asr_status.clone()
    }

    async fn warm_up(&self, _: &Config) {
        self.warm_ups.clone().run_until_dropped(&self.warm_ups.started).await;
    }

    async fn warm_up_text(&self, _: &Config) {
        self.warm_ups.clone().run_until_dropped(&self.warm_ups.text_started).await;
    }
}

struct FakeFront(&'static str, &'static str);
impl Frontmost for FakeFront {
    fn frontmost(&self) -> AppInfo {
        let Self(name, bundle_id) = self;
        AppInfo { name: (*name).into(), bundle_id: (*bundle_id).into() }
    }
}

struct NoopFocusWarmer;
impl FocusWarmer for NoopFocusWarmer {
    fn warm(&self) {}
}

#[derive(Default, Clone)]
struct FakeMusicMute {
    events: Arc<Mutex<Vec<&'static str>>>,
}

impl FakeMusicMute {
    fn log(&self) -> Vec<String> {
        self.events.lock().unwrap().iter().map(|s| s.to_string()).collect()
    }
}

struct MuteGuardLog(Arc<Mutex<Vec<&'static str>>>);
impl Drop for MuteGuardLog {
    fn drop(&mut self) {
        self.0.lock().unwrap().push("unmute");
    }
}
impl MuteSession for MuteGuardLog {}

impl MusicMute for FakeMusicMute {
    fn mute_if_active(&self) -> Box<dyn MuteSession> {
        self.events.lock().unwrap().push("mute");
        Box::new(MuteGuardLog(self.events.clone()))
    }
}

/// An app whose field holds `edited` once the user is done with an inserted dictation.
#[derive(Default)]
struct FakeCorrections {
    /// `None`: another field has the focus, or the text is not found again.
    edited: Mutex<Option<&'static str>>,
    marked: Mutex<Vec<String>>,
    reads: Arc<AtomicUsize>,
    /// Held by a test to make the app stop answering.
    answering: Mutex<()>,
}
impl CorrectionSource for FakeCorrections {
    fn mark(&self, inserted: &str) -> Option<Box<dyn InsertedSpan>> {
        drop(self.answering.lock());
        self.marked.lock().unwrap().push(inserted.into());
        Some(Box::new(FakeSpan { edited: *self.edited.lock().unwrap(), reads: self.reads.clone() }))
    }
}
impl Linguist for FakeCorrections {
    fn reading(&self, text: &str, _: Option<Lang>) -> Option<String> {
        (text == "ディト").then(|| "dito".into())
    }
    fn person_name(&self, _: &str, _: &Range<usize>, _: Option<Lang>) -> Option<Range<usize>> {
        None
    }
    fn is_ordinary(&self, _: &str, _: Option<Lang>) -> bool {
        false
    }

    fn is_dictionary_word(&self, _: &str) -> bool {
        false
    }
}

struct FakeSpan {
    edited: Option<&'static str>,
    reads: Arc<AtomicUsize>,
}
impl InsertedSpan for FakeSpan {
    fn read_back(&self) -> Option<String> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        self.edited.map(Into::into)
    }
}

struct RigOptions {
    mic_fails: bool,
    no_insertion_target: bool,
    audio_dir_blocked: bool,
    mode: RecordMode,
    music_mute: MusicMuteMode,
    gated_delivery: bool,
    selection: Option<&'static str>,
    surrounding: Option<Surrounding>,
    /// The selection the readings after the first return, see `FakeSelectionSource::later`.
    later_selection: Option<Option<&'static str>>,
    /// Whether the first reading, and the later ones, can be written over.
    editable: bool,
    later_editable: bool,
    selection_reads: Option<Vec<Option<&'static str>>>,
    selection_gate: Option<SelectionGate>,
    router: MockRouter,
    polish_off: bool,
    frontmost: FakeFront,
    config_text: Option<&'static str>,
    /// The recorder has a live buffer to read while recording.
    tap: bool,
    /// Voice detectors are wired.
    detectors: bool,
    asr_status: Option<EngineStatus>,
    /// Takes the place of the rig's `MockTranscriber`.
    speech: Option<Arc<dyn Transcriber>>,
    meeting: Option<tokio::sync::watch::Receiver<crate::transcription::TranscriptionStatus>>,
    /// Leading samples the recorder trims from a stopped recording, as on Bluetooth.
    lead_trimmed: usize,
    cursor_contexts: Vec<Option<Surrounding>>,
    edited: Option<&'static str>,
}

/// Everything dictation needs to recognize spans while recording.
fn streaming(speech: &Arc<SpanAsr>) -> RigOptions {
    RigOptions {
        tap: true,
        detectors: true,
        asr_status: Some(EngineStatus::Running),
        speech: Some(speech.clone()),
        ..Default::default()
    }
}

impl Default for RigOptions {
    fn default() -> Self {
        Self {
            mic_fails: false,
            no_insertion_target: false,
            audio_dir_blocked: false,
            mode: RecordMode::Toggle,
            music_mute: MusicMuteMode::Off,
            gated_delivery: false,
            selection: None,
            surrounding: None,
            later_selection: None,
            editable: true,
            later_editable: true,
            selection_reads: None,
            selection_gate: None,
            router: MockRouter::default(),
            polish_off: false,
            frontmost: FakeFront("Slack", "com.tinyspeck.slackmacgap"),
            config_text: None,
            tap: false,
            detectors: false,
            asr_status: None,
            speech: None,
            meeting: None,
            lead_trimmed: 0,
            cursor_contexts: Vec::new(),
            edited: None,
        }
    }
}

struct Rig {
    h: DictationHandle,
    sink: Arc<FakeSink>,
    replaced: Replaced,
    store: Arc<Store>,
    config: Arc<ConfigStore>,
    asr: Arc<MockTranscriber>,
    router: Arc<MockRouter>,
    warm_ups: Arc<WarmUps>,
    mute: FakeMusicMute,
    /// How often the microphone was opened and the selection was read.
    recordings: Arc<AtomicUsize>,
    captures: Arc<AtomicUsize>,
    surrounding_asked: Arc<Mutex<Vec<bool>>>,
    /// How often a recording was stopped without waiting for its last audio.
    aborts: Arc<AtomicUsize>,
    opening: Arc<Mutex<()>>,
    cursor_reads: Arc<AtomicUsize>,
    gate: Option<GateControl>,
    corrections: Arc<FakeCorrections>,
    /// The live buffer of a recorder built with `tap`.
    live: Arc<Mutex<Vec<f32>>>,
    /// How many voice detectors were made.
    detectors: Arc<AtomicUsize>,
    _dir: tempfile::TempDir,
}

impl Rig {
    async fn delivery_started(&mut self) {
        let gate = self.gate.as_mut().expect("the rig was built with gated_delivery");
        tokio::time::timeout(Duration::from_secs(5), gate.entered.recv())
            .await
            .expect("timed out waiting for delivery to start")
            .expect("the sink was dropped");
    }

    fn release_delivery(&self) {
        let gate = self.gate.as_ref().expect("the rig was built with gated_delivery");
        gate.release.send(()).expect("the sink was dropped");
    }
}

fn rig(asr: MockTranscriber, polish: impl TextModel + 'static, options: RigOptions) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("c.toml");
    if let Some(text) = options.config_text {
        std::fs::write(&path, text).unwrap();
    }
    let config = Arc::new(ConfigStore::open(path).unwrap());
    config
        .update(|c| {
            c.general.record_mode = options.mode;
            c.general.music_mute = options.music_mute;
            c.polish.enabled = !options.polish_off;
        })
        .unwrap();
    let store = Arc::new(Store::open_in_memory().unwrap());
    let (gate, gate_control) = if options.gated_delivery {
        let (entered_tx, entered_rx) = tokio::sync::mpsc::unbounded_channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        (
            Some(Gate { entered: entered_tx, release: Mutex::new(release_rx) }),
            Some(GateControl { entered: entered_rx, release: release_tx }),
        )
    } else {
        (None, None)
    };
    let sink = Arc::new(FakeSink { no_target: options.no_insertion_target, gate, ..Default::default() });
    let asr = Arc::new(asr);
    let music_mute = FakeMusicMute::default();
    let audio_dir = dir.path().join("audio");
    if options.audio_dir_blocked {
        std::fs::write(&audio_dir, "not a directory").unwrap();
    }
    let replaced = Replaced::default();
    let (recordings, captures) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let cursor_reads = Arc::new(AtomicUsize::new(0));
    let surrounding_asked = Arc::new(Mutex::new(Vec::new()));
    let aborts = Arc::new(AtomicUsize::new(0));
    let opening = Arc::new(Mutex::new(()));
    let speech: Arc<dyn Transcriber> = match &options.speech {
        Some(speech) => speech.clone(),
        None => asr.clone(),
    };
    let mut engines = FixedEngines::new(speech, Arc::new(polish));
    let (live, detectors) = (Arc::new(Mutex::new(Vec::new())), Arc::new(AtomicUsize::new(0)));
    let router = Arc::new(options.router);
    engines.router = router.clone();
    let warm_ups = Arc::new(WarmUps::default());
    let corrections = Arc::new(FakeCorrections { edited: Mutex::new(options.edited), ..Default::default() });
    let h = spawn(Deps {
        env: Env {
            recorder: Arc::new(FakeRecorder {
                fail: options.mic_fails,
                clip: AudioClip::new(vec![0.3; 16_000]),
                starts: recordings.clone(),
                live: options.tap.then(|| live.clone()),
                lead_trimmed: options.lead_trimmed,
                aborts: aborts.clone(),
                opening: opening.clone(),
            }),
            sink: sink.clone(),
            frontmost: Arc::new(options.frontmost),
            focus_warmer: Arc::new(NoopFocusWarmer),
            music_mute: Arc::new(music_mute.clone()),
            selection: Arc::new(FakeSelectionSource {
                text: options.selection,
                surrounding: options.surrounding,
                later: options.later_selection,
                editable: options.editable,
                later_editable: options.later_editable,
                replaced: replaced.clone(),
                captures: captures.clone(),
                surrounding_asked: surrounding_asked.clone(),
                readings: options.selection_reads,
                gate: options.selection_gate,
                cursor_contexts: options.cursor_contexts,
                cursor_reads: cursor_reads.clone(),
            }),
            corrections: corrections.clone(),
        },
        config: config.clone(),
        store: store.clone(),
        engines: Arc::new(EndlessWarmUp { engines, warm_ups: warm_ups.clone(), asr_status: options.asr_status }),
        audio_dir: Some(audio_dir),
        detectors: options.detectors.then(|| Arc::new(CountingDetectors(detectors.clone())) as Arc<dyn VoiceDetectors>),
        meeting: options.meeting,
    });
    Rig {
        h,
        sink,
        replaced,
        store,
        config,
        asr,
        router,
        warm_ups,
        mute: music_mute,
        recordings,
        aborts,
        opening,
        captures,
        surrounding_asked,
        cursor_reads,
        gate: gate_control,
        corrections,
        live,
        detectors,
        _dir: dir,
    }
}

fn simple_rig(text: &str) -> Rig {
    rig(MockTranscriber::new(text), MockTextModel::default(), RigOptions::default())
}

fn failing_rig(kind: ErrorKind) -> Rig {
    rig(MockTranscriber::new("x").script([Err(kind)]), MockTextModel::default(), RigOptions::default())
}

async fn wait_for(h: &DictationHandle, want: impl Fn(&HudState) -> bool) -> HudState {
    let mut rx = h.hud();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let cur = rx.borrow_and_update().clone();
            if want(&cur) {
                return cur;
            }
            rx.changed().await.unwrap();
        }
    })
    .await
    .expect("timed out waiting for HUD state")
}

/// History is written on the blocking pool, so a row appears shortly after the HUD state it belongs to.
async fn history_of(store: &Store, count: usize) -> Vec<crate::store::HistoryEntry> {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let rows = store.list_history(&HistoryFilter::default()).unwrap();
        if rows.len() >= count {
            return rows;
        }
        assert!(std::time::Instant::now() < deadline, "history row was not written");
        tokio::task::yield_now().await;
    }
}

fn default_labels() -> EngineLabels {
    EngineLabels {
        asr: Some(format!("local:{DEFAULT_ASR_LOCAL}")),
        polish: Some(format!("local:{DEFAULT_TEXT_LOCAL}")),
    }
}

#[tokio::test(start_paused = true)]
async fn recording_limit_finishes_both_modes_and_ignores_old_timers() {
    for mode in [RecordMode::Toggle, RecordMode::Hold] {
        let r = rig(
            MockTranscriber::new("hello").with_delay(Duration::from_secs(30)),
            MockTextModel::default(),
            RigOptions { mode, ..Default::default() },
        );
        r.h.send(Command::KeyDown);
        wait_for(&r.h, |s| matches!(s, HudState::Listening { .. })).await;
        assert!(r.h.recording_started().is_some());
        // Let the scheduled timer start before advancing virtual time.
        tokio::task::yield_now().await;
        tokio::time::advance(MAX_RECORDING_DURATION - Duration::from_secs(1)).await;
        tokio::task::yield_now().await;
        assert!(matches!(*r.h.hud().borrow(), HudState::Listening { .. }));
        tokio::time::advance(Duration::from_secs(1)).await;
        wait_for(&r.h, |s| *s == HudState::Transcribing).await;
        assert!(r.h.recording_started().is_none());
    }

    let r = simple_rig("hello");
    r.h.send(Command::KeyDown);
    wait_for(&r.h, |s| matches!(s, HudState::Listening { .. })).await;
    r.h.send(Command::Cancel);
    wait_for(&r.h, |s| *s == HudState::Hidden).await;
    r.h.send(Command::KeyDown);
    wait_for(&r.h, |s| matches!(s, HudState::Listening { .. })).await;
    r.h.tx.send(Msg::RecordingLimit(1)).unwrap();
    tokio::task::yield_now().await;
    assert!(matches!(*r.h.hud().borrow(), HudState::Listening { .. }));
}

#[tokio::test(start_paused = true)]
async fn toggle_mode_runs_listen_transcribe_polish_insert_then_hides() {
    let r = simple_rig("えーと 会議です");
    r.h.send(Command::KeyDown);
    wait_for(&r.h, |s| matches!(s, HudState::Listening { mode: RecordMode::Toggle })).await;
    r.h.send(Command::KeyUp); // releasing the key must not end a toggle recording
    r.h.send(Command::KeyDown);
    wait_for(&r.h, |s| *s == HudState::Inserted).await;
    assert_eq!(*r.sink.delivered.lock().unwrap(), ["会議です。"]);
    wait_for(&r.h, |s| *s == HudState::Hidden).await;

    let h = history_of(&r.store, 1).await;
    assert_eq!(h.len(), 1);
    let slack = AppTarget::builtin("slack").unwrap();
    assert_eq!((h[0].app.as_str(), h[0].style.clone()), ("Slack", slack), "style follows the frontmost app");
    assert_eq!(h[0].raw, "えーと 会議です");
    assert!(h[0].audio_path.as_deref().is_some_and(|p| std::path::Path::new(p).exists()));
    assert_eq!(h[0].engines, default_labels(), "the row names the engines of the settings it ran with");
}

#[tokio::test]
async fn rex_dictation_uses_the_builtin_from_a_fresh_profile_and_keeps_an_upgraded_custom_binding() {
    const REX: &str = "com.superlogical.rex";
    const CUSTOM_RULE: &str = "My Rex editor rule";
    const CUSTOM_PROFILE: &str = r#"schema_version = 17
[prompts.applications]
"com.superlogical.rex" = "My Rex"
[prompts.en.applications."com.superlogical.rex"]
instruction = "My Rex editor rule"
"#;
    async fn dictate(
        bundle_id: &'static str,
        config_text: Option<&'static str>,
        target: AppTarget,
    ) -> (String, String) {
        let spy = Arc::new(SpyTextModel::default());
        let rig = rig(
            MockTranscriber::new("Inspect src/main.rs; do not edit it."),
            spy.clone(),
            RigOptions { frontmost: FakeFront("Rex", bundle_id), config_text, ..Default::default() },
        );
        rig.h.send(Command::KeyDown);
        rig.h.send(Command::Finish);
        wait_for(&rig.h, |state| *state == HudState::Inserted).await;
        let history = history_of(&rig.store, 1).await;
        assert_eq!(history[0].style, target);
        let seen = spy.seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        seen[0].clone()
    }

    let fresh = dictate(REX, None, AppTarget::builtin("rex").unwrap()).await;
    let herdr = dictate("dev.herdr.app", None, AppTarget::builtin("herdr").unwrap()).await;
    assert_eq!(fresh, herdr);
    let similar = dictate("com.superlogical.rex.helper", None, AppTarget::General).await;
    let terminal = dictate("com.apple.Terminal", None, AppTarget::General).await;
    assert_eq!(similar, terminal);
    assert_ne!(fresh, terminal);
    let legacy = Some("schema_version = 17\n[prompts.en]\n");
    let upgraded = dictate(REX, legacy, AppTarget::builtin("rex").unwrap()).await;
    let upgraded_terminal = dictate("com.apple.Terminal", legacy, AppTarget::General).await;
    assert_ne!(upgraded, upgraded_terminal);
    let custom = dictate(REX, Some(CUSTOM_PROFILE), AppTarget::Application(REX.into())).await;
    assert!(custom.0.contains(CUSTOM_RULE));
    assert_eq!(custom.1, fresh.1);
}

#[tokio::test]
async fn an_unwritable_audio_folder_never_fails_the_dictation() {
    let r = rig(
        MockTranscriber::new("hello"),
        MockTextModel::default(),
        RigOptions { audio_dir_blocked: true, ..Default::default() },
    );
    r.h.send(Command::KeyDown);
    r.h.send(Command::Finish);
    wait_for(&r.h, |s| *s == HudState::Inserted).await;
    let h = history_of(&r.store, 1).await;
    assert_eq!(h[0].kind, HistoryKind::Dictation);
    assert_eq!(h[0].audio_path, None);
}

#[tokio::test]
async fn hold_mode_ends_on_key_up_and_ignores_a_second_key_down() {
    let r = rig(
        MockTranscriber::new("hi"),
        MockTextModel::default(),
        RigOptions { mode: RecordMode::Hold, ..Default::default() },
    );
    r.h.send(Command::KeyDown);
    wait_for(&r.h, |s| matches!(s, HudState::Listening { mode: RecordMode::Hold })).await;
    r.h.send(Command::KeyDown);
    r.h.send(Command::KeyUp);
    wait_for(&r.h, |s| *s == HudState::Inserted).await;
    assert_eq!(r.sink.delivered.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn cancelling_while_listening_keeps_the_audio_as_a_cancelled_entry() {
    let r = simple_rig("x");
    r.h.send(Command::KeyDown);
    wait_for(&r.h, |s| matches!(s, HudState::Listening { .. })).await;
    r.h.send(Command::Cancel);
    wait_for(&r.h, |s| *s == HudState::Hidden).await;
    assert!(r.sink.delivered.lock().unwrap().is_empty());
    assert_eq!(r.asr.calls(), 0, "cancel must not recognize");
    let h = history_of(&r.store, 1).await;
    assert_eq!(h[0].kind, HistoryKind::Cancelled);
    assert!(h[0].audio_path.is_some(), "the audio is what 再認識 needs");
    assert_eq!(h[0].engines, EngineLabels::default(), "no engine had run, so there is nothing to name");
}

fn slow_asr_rig() -> Rig {
    rig(
        MockTranscriber::new("会議です").with_delay(Duration::from_secs(2)),
        MockTextModel::default(),
        RigOptions::default(),
    )
}

fn count(counter: &AtomicUsize) -> usize {
    counter.load(Ordering::SeqCst)
}

#[tokio::test]
async fn only_a_finished_recording_waits_for_its_last_audio() {
    let r = simple_rig("x");
    r.h.send(Command::KeyDown);
    wait_for(&r.h, |s| matches!(s, HudState::Listening { .. })).await;
    r.h.send(Command::Finish);
    wait_for(&r.h, |s| *s == HudState::Inserted).await;
    assert_eq!(r.aborts.load(Ordering::SeqCst), 0);

    r.h.send(Command::KeyDown);
    wait_for(&r.h, |s| matches!(s, HudState::Listening { .. })).await;
    r.h.send(Command::Cancel);
    wait_for(&r.h, |s| *s == HudState::Hidden).await;
    assert_eq!(r.aborts.load(Ordering::SeqCst), 1, "a cancel stops the recorder at once");
}

#[tokio::test(start_paused = true)]
async fn the_engine_warm_up_skips_a_typing_chord_and_runs_until_its_dictation_ends() {
    let r = slow_asr_rig();

    r.h.send(Command::KeyDown);
    wait_for(&r.h, |s| matches!(s, HudState::Listening { .. })).await;
    r.h.send(Command::ChordAbort);
    wait_for(&r.h, |s| *s == HudState::Hidden).await;
    tokio::time::sleep(WARM_UP_DELAY * 2).await;
    assert_eq!(count(&r.warm_ups.started) + count(&r.warm_ups.text_started), 0, "typing warms nothing up");

    for (end, ended) in [(Command::Cancel, HudState::Hidden), (Command::Finish, HudState::Inserted)] {
        r.h.send(Command::KeyDown);
        wait_for(&r.h, |s| matches!(s, HudState::Listening { .. })).await;
        tokio::time::sleep(WARM_UP_DELAY * 2).await;
        assert_eq!(count(&r.warm_ups.running), 1, "the warm-up runs while the user speaks");
        let finished = end == Command::Finish;
        r.h.send(end);
        if finished {
            wait_for(&r.h, |s| *s == HudState::Transcribing).await;
            settle().await;
            assert_eq!(count(&r.warm_ups.running), 1, "a connection still opening is left for the requests");
        }
        wait_for(&r.h, |s| *s == ended).await;
        settle().await;
        assert_eq!(count(&r.warm_ups.running), 0, "nothing is left running after {ended:?}");
    }
    assert_eq!(count(&r.warm_ups.started), 2);
    assert_eq!(count(&r.warm_ups.text_started), 0);
    assert_eq!(*r.sink.delivered.lock().unwrap(), ["会議です。"]);
}

#[tokio::test(start_paused = true)]
async fn a_dictation_shorter_than_the_warm_up_delay_warms_up_its_text_engine_at_once() {
    let r = slow_asr_rig();

    r.h.send(Command::KeyDown);
    wait_for(&r.h, |s| matches!(s, HudState::Listening { .. })).await;
    r.h.send(Command::Finish);
    wait_for(&r.h, |s| *s == HudState::Transcribing).await;
    settle().await;
    assert_eq!(count(&r.warm_ups.text_started), 1, "polish connects while speech is transcribed");
    tokio::time::sleep(WARM_UP_DELAY * 2).await;
    assert_eq!(count(&r.warm_ups.started), 0, "the speech request opens its own connection");

    wait_for(&r.h, |s| *s == HudState::Inserted).await;
    settle().await;
    assert_eq!(count(&r.warm_ups.running), 0);
    assert_eq!(*r.sink.delivered.lock().unwrap(), ["会議です。"]);
}

#[tokio::test]
async fn stop_during_processing_cancels_and_records_it() {
    let asr = MockTranscriber::new("x").with_delay(Duration::from_secs(30));
    let r = rig(asr, MockTextModel::default(), RigOptions::default());
    r.h.send(Command::KeyDown);
    r.h.send(Command::Finish);
    wait_for(&r.h, |s| *s == HudState::Transcribing).await;
    r.h.send(Command::Stop);
    wait_for(&r.h, |s| *s == HudState::Hidden).await;
    assert!(r.sink.delivered.lock().unwrap().is_empty());
    let h = history_of(&r.store, 1).await;
    assert_eq!(h[0].kind, HistoryKind::Cancelled);
    assert_eq!(h[0].engines, default_labels(), "a run cancelled while processing still names its engines");
}

struct PanickingAsr;
#[async_trait::async_trait]
impl Transcriber for PanickingAsr {
    async fn transcribe(&self, _: &AsrRequest<'_>) -> ProviderResult<Transcript> {
        panic!("a scripted panic")
    }
}

#[tokio::test]
async fn a_dictation_whose_task_died_can_be_cancelled_and_keeps_its_recording() {
    let r = rig(
        MockTranscriber::new("unused"),
        MockTextModel::default(),
        RigOptions { speech: Some(Arc::new(PanickingAsr)), ..Default::default() },
    );
    r.h.send(Command::KeyDown);
    r.h.send(Command::Finish);
    wait_for(&r.h, |s| *s == HudState::Transcribing).await;
    settle().await;
    r.h.send(Command::Cancel);
    wait_for(&r.h, |s| *s == HudState::Hidden).await;
    let rows = history_of(&r.store, 1).await;
    assert_eq!(rows[0].kind, HistoryKind::Cancelled);
    assert!(rows[0].audio_path.is_some());
    r.h.send(Command::KeyDown);
    wait_for(&r.h, |s| matches!(s, HudState::Listening { .. })).await;
}

#[tokio::test]
async fn auth_failure_shows_error_records_history_and_retry_succeeds() {
    let r = rig(
        MockTranscriber::new("やり直し").script([Err(ErrorKind::Auth)]),
        MockTextModel::default(),
        RigOptions::default(),
    );
    r.h.send(Command::KeyDown);
    r.h.send(Command::Finish);
    let s = wait_for(&r.h, |s| matches!(s, HudState::Error { .. })).await;
    assert!(matches!(s, HudState::Error { kind: ErrorKind::Auth, action: ErrorAction::OpenSettings, .. }));
    let failed = history_of(&r.store, 1).await;
    assert_eq!(failed[0].kind, HistoryKind::Failed);
    assert_eq!(failed[0].engines, default_labels(), "a failed run still names the engines it used");

    // A retry takes a new snapshot of the settings, so its row names the engines as they are by then.
    r.config.update(|c| c.asr.local_model = "retry-asr".into()).unwrap();
    r.h.send(Command::Retry);
    wait_for(&r.h, |s| *s == HudState::Inserted).await;
    assert_eq!(*r.sink.delivered.lock().unwrap(), ["やり直し。"]);
    let rows = history_of(&r.store, 2).await;
    assert_eq!(rows[0].kind, HistoryKind::Dictation, "the retry's row is the newer one");
    assert_eq!(rows[0].engines.asr.as_deref(), Some("local:retry-asr"));
}

#[tokio::test]
async fn microphone_failure_offers_open_settings() {
    let r =
        rig(MockTranscriber::new("x"), MockTextModel::default(), RigOptions { mic_fails: true, ..Default::default() });
    r.h.send(Command::KeyDown);
    let s = wait_for(&r.h, |s| matches!(s, HudState::Error { .. })).await;
    assert!(matches!(s, HudState::Error { kind: ErrorKind::Mic, action: ErrorAction::OpenSettings, .. }));
}

#[tokio::test]
async fn no_insertion_target_reports_copied() {
    let r = rig(
        MockTranscriber::new("hello"),
        MockTextModel::default(),
        RigOptions { no_insertion_target: true, ..Default::default() },
    );
    r.h.send(Command::KeyDown);
    r.h.send(Command::Finish);
    wait_for(&r.h, |s| *s == HudState::Copied).await;
}

#[tokio::test]
async fn a_failed_polish_is_said_in_place_of_the_usual_outcome() {
    for (no_insertion_target, outcome) in [(false, HudState::NotPolished), (true, HudState::NotPolishedCopied)] {
        let r = rig(
            MockTranscriber::new("hello"),
            MockTextModel::default().script([Err(ErrorKind::Auth)]),
            RigOptions { no_insertion_target, ..Default::default() },
        );
        r.h.send(Command::KeyDown);
        r.h.send(Command::Finish);
        wait_for(&r.h, |s| matches!(s, HudState::Inserted | HudState::Copied) || *s == outcome).await;
        assert_eq!(*r.h.hud().borrow(), outcome);
        assert_eq!(*r.sink.delivered.lock().unwrap(), ["hello"], "the original text is delivered");
        let row = history_of(&r.store, 1).await.remove(0);
        assert!(matches!(ErrorKind::decode(row.error.as_deref().unwrap()), Some((ErrorKind::Auth, _))));
    }
}

#[tokio::test]
async fn polishing_that_is_off_or_cancelled_has_not_failed() {
    let r = rig(
        MockTranscriber::new("hello"),
        MockTextModel::default(),
        RigOptions { polish_off: true, ..Default::default() },
    );
    r.h.send(Command::KeyDown);
    r.h.send(Command::Finish);
    wait_for(&r.h, |s| matches!(s, HudState::Inserted | HudState::NotPolished)).await;
    assert_eq!(*r.h.hud().borrow(), HudState::Inserted);
    let row = history_of(&r.store, 1).await.remove(0);
    assert_eq!((row.polished, row.error), (None, None));

    let slow = MockTextModel::default().with_delay(Duration::from_secs(30));
    let r = rig(MockTranscriber::new("hello"), slow, RigOptions::default());
    r.h.send(Command::KeyDown);
    r.h.send(Command::Finish);
    wait_for(&r.h, |s| *s == HudState::Polishing).await;
    r.h.send(Command::Stop);
    wait_for(&r.h, |s| *s == HudState::Hidden).await;
    let row = history_of(&r.store, 1).await.remove(0);
    assert_eq!((row.kind, row.error), (HistoryKind::Cancelled, None));
}

#[tokio::test]
async fn a_key_press_during_delivery_starts_listening_only_after_its_result() {
    let mut r = rig(
        MockTranscriber::new("会議です"),
        MockTextModel::default(),
        RigOptions { gated_delivery: true, ..Default::default() },
    );
    r.h.send(Command::KeyDown);
    r.h.send(Command::Finish);
    r.delivery_started().await;
    assert_eq!(history_of(&r.store, 1).await[0].kind, HistoryKind::Dictation);
    r.h.send(Command::KeyDown);
    r.h.send(Command::KeyUp); // releasing a toggle shortcut must not take the press back
    tokio::task::yield_now().await;
    assert!(matches!(*r.h.hud().borrow(), HudState::Transcribing | HudState::Polishing));
    assert!(r.h.recording_started().is_none(), "the press waits for the first dictation to finish");

    r.release_delivery();
    wait_for(&r.h, |s| matches!(s, HudState::Listening { mode: RecordMode::Toggle })).await;
    assert!(r.h.recording_started().is_some());
    assert_eq!(*r.sink.delivered.lock().unwrap(), ["会議です。"], "the first dictation is typed exactly once");
}

#[tokio::test]
async fn in_hold_mode_releasing_the_key_during_delivery_drops_the_held_back_press() {
    let mut r = rig(
        MockTranscriber::new("会議です"),
        MockTextModel::default(),
        RigOptions { mode: RecordMode::Hold, gated_delivery: true, ..Default::default() },
    );
    r.h.send(Command::KeyDown);
    wait_for(&r.h, |s| matches!(s, HudState::Listening { mode: RecordMode::Hold })).await;
    r.h.send(Command::KeyUp);
    r.delivery_started().await;
    r.h.send(Command::KeyDown);
    r.h.send(Command::KeyUp);
    tokio::task::yield_now().await;

    r.release_delivery();
    wait_for(&r.h, |s| *s == HudState::Inserted).await;
    assert!(r.h.recording_started().is_none(), "a hold recording for a finished press would never end");
}

/// The outcome of a dictation during whose insertion `messages` arrive, and what the HUD shows after it.
async fn press_during_delivery(mode: RecordMode, messages: &[Command]) -> Rig {
    let mut r = rig(
        MockTranscriber::new("make it shorter"),
        MockTextModel::default(),
        RigOptions { mode, gated_delivery: true, ..Default::default() },
    );
    r.h.send(Command::KeyDown);
    r.h.send(Command::Finish);
    r.delivery_started().await;
    press(&r, messages);
    r.release_delivery();
    r
}

#[tokio::test]
async fn a_command_press_during_delivery_starts_a_command_in_either_key_order() {
    for mode in [RecordMode::Toggle, RecordMode::Hold] {
        for down in [&[Command::CommandKeyDown][..], &[Command::KeyDownMayHandOver, Command::KeyToCommand]] {
            let r = press_during_delivery(mode, down).await;
            wait_for(&r.h, |s| matches!(s, HudState::Listening { .. })).await;
            assert_eq!(r.h.run_kind(), RunKind::Command, "{mode:?} {down:?}");
            assert_eq!(counts(&r), (2, 1), "the selection is read for the command");
        }
    }
    let r = press_during_delivery(RecordMode::Toggle, &[Command::CommandKeyDown, Command::CommandToKey]).await;
    wait_for(&r.h, |s| matches!(s, HudState::Listening { .. })).await;
    assert_eq!(r.h.run_kind(), RunKind::Dictation);
}

#[tokio::test]
async fn in_hold_mode_releasing_the_command_keys_during_delivery_drops_the_held_back_press() {
    for messages in [SHIFT_FIRST, MODIFIER_FIRST] {
        let r = press_during_delivery(RecordMode::Hold, messages).await;
        wait_for(&r.h, |s| *s == HudState::Inserted).await;
        settle().await;
        assert_eq!(counts(&r), (1, 0), "{messages:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn commands_during_delivery_cannot_change_its_outcome() {
    let mut r = rig(
        MockTranscriber::new("会議です"),
        MockTextModel::default(),
        RigOptions { gated_delivery: true, ..Default::default() },
    );
    r.h.send(Command::KeyDown);
    r.h.send(Command::Finish);
    r.delivery_started().await;
    for c in [
        Command::Cancel,
        Command::Stop,
        Command::Finish,
        Command::Retry,
        Command::Dismiss,
        Command::ErrorHover(true),
        Command::KeyUp,
    ] {
        r.h.send(c);
    }
    tokio::task::yield_now().await;
    assert!(matches!(*r.h.hud().borrow(), HudState::Transcribing | HudState::Polishing));

    r.release_delivery();
    wait_for(&r.h, |s| *s == HudState::Inserted).await;
    assert_eq!(*r.h.hud().borrow(), HudState::Inserted);
    tokio::time::advance(SUCCESS_FLASH + Duration::from_millis(10)).await;
    wait_for(&r.h, |s| *s == HudState::Hidden).await;
    assert_eq!(*r.sink.delivered.lock().unwrap(), ["会議です。"], "typed once, never retried");
    let rows = history_of(&r.store, 1).await;
    assert_eq!(rows.iter().map(|e| e.kind).collect::<Vec<_>>(), [HistoryKind::Dictation]);
}

#[tokio::test]
async fn no_speech_is_shown_but_not_recorded_as_a_failure() {
    let r = rig(MockTranscriber::new("x"), MockTextModel::default(), RigOptions { tap: true, ..Default::default() });
    r.h.send(Command::KeyDown);
    wait_for(&r.h, |s| matches!(s, HudState::Listening { .. })).await;
    say(&r, &[silence(1.)]);
    r.h.send(Command::Finish);
    let s = wait_for(&r.h, |s| matches!(s, HudState::Error { .. })).await;
    assert!(matches!(s, HudState::Error { kind: ErrorKind::NoSpeech, .. }));
    r.h.shut_down().await;
    assert!(r.store.list_history(&HistoryFilter::default()).unwrap().is_empty());
}

#[tokio::test]
async fn a_loud_recording_that_comes_back_without_text_is_kept() {
    let r = failing_rig(ErrorKind::NoSpeech);
    r.h.send(Command::KeyDown);
    r.h.send(Command::Finish);
    let s = wait_for(&r.h, |s| matches!(s, HudState::Error { .. })).await;
    assert!(matches!(s, HudState::Error { kind: ErrorKind::NoSpeech, .. }));
    let rows = history_of(&r.store, 1).await;
    assert_eq!(rows[0].kind, HistoryKind::Failed);
    assert!(std::path::Path::new(rows[0].audio_path.as_ref().unwrap()).exists());
    r.h.send(Command::Retry);
    wait_for(&r.h, |s| *s == HudState::Inserted).await;
}

#[tokio::test(start_paused = true)]
async fn an_error_closes_after_its_linger_time() {
    let r = failing_rig(ErrorKind::Network);
    r.h.send(Command::KeyDown);
    r.h.send(Command::Finish);
    wait_for(&r.h, |s| matches!(s, HudState::Error { .. })).await;
    tokio::time::advance(ERROR_LINGER - Duration::from_millis(10)).await;
    tokio::task::yield_now().await;
    assert!(matches!(*r.h.hud().borrow(), HudState::Error { .. }));
    tokio::time::advance(Duration::from_millis(20)).await;
    wait_for(&r.h, |s| *s == HudState::Hidden).await;
}

#[tokio::test(start_paused = true)]
async fn an_old_error_timeout_cannot_hide_a_new_recording() {
    let r = failing_rig(ErrorKind::Network);
    r.h.send(Command::KeyDown);
    r.h.send(Command::Finish);
    wait_for(&r.h, |s| matches!(s, HudState::Error { .. })).await;
    tokio::time::advance(ERROR_LINGER * 2 / 3).await;
    r.h.send(Command::KeyDown);
    wait_for(&r.h, |s| matches!(s, HudState::Listening { .. })).await;
    tokio::time::advance(ERROR_LINGER * 2 / 3).await;
    tokio::task::yield_now().await;
    assert!(matches!(*r.h.hud().borrow(), HudState::Listening { .. }));
    r.h.send(Command::Cancel);
}

#[tokio::test(start_paused = true)]
async fn hovering_an_error_cancels_and_restarts_its_full_lifetime() {
    let r = failing_rig(ErrorKind::Network);
    r.h.send(Command::KeyDown);
    r.h.send(Command::Finish);
    wait_for(&r.h, |s| matches!(s, HudState::Error { .. })).await;
    tokio::time::advance(ERROR_LINGER / 3).await;
    r.h.send(Command::ErrorHover(true));
    tokio::task::yield_now().await;
    tokio::time::advance(ERROR_LINGER * 3).await;
    tokio::task::yield_now().await;
    assert!(matches!(*r.h.hud().borrow(), HudState::Error { .. }));
    r.h.send(Command::ErrorHover(false));
    tokio::task::yield_now().await;
    tokio::time::advance(ERROR_LINGER - Duration::from_millis(100)).await;
    tokio::task::yield_now().await;
    assert!(matches!(*r.h.hud().borrow(), HudState::Error { .. }));
    tokio::time::advance(Duration::from_millis(200)).await;
    wait_for(&r.h, |s| *s == HudState::Hidden).await;
}

#[tokio::test]
async fn auto_mode_mutes_while_listening_and_restores_when_recording_ends() {
    let r = rig(
        MockTranscriber::new("x"),
        MockTextModel::default(),
        RigOptions { music_mute: MusicMuteMode::Auto, ..Default::default() },
    );
    r.h.send(Command::KeyDown);
    wait_for(&r.h, |s| matches!(s, HudState::Listening { .. })).await;
    assert_eq!(r.mute.log(), ["mute"], "music is muted for the whole listening phase");
    r.h.send(Command::Finish);
    // Transcription and insertion may still be running; the microphone is done, so music returns.
    wait_for(&r.h, |s| *s == HudState::Inserted).await;
    assert_eq!(r.mute.log(), ["mute", "unmute"]);
}

#[tokio::test]
async fn auto_mode_restores_music_when_listening_is_cancelled() {
    let r = rig(
        MockTranscriber::new("x"),
        MockTextModel::default(),
        RigOptions { music_mute: MusicMuteMode::Auto, ..Default::default() },
    );
    r.h.send(Command::KeyDown);
    wait_for(&r.h, |s| matches!(s, HudState::Listening { .. })).await;
    r.h.send(Command::Cancel);
    wait_for(&r.h, |s| *s == HudState::Hidden).await;
    assert_eq!(r.mute.log(), ["mute", "unmute"], "cancel must not leave the music muted");
}

#[tokio::test]
async fn quitting_while_listening_restores_music_and_keeps_the_recording() {
    let r = rig(
        MockTranscriber::new("x"),
        MockTextModel::default(),
        RigOptions { music_mute: MusicMuteMode::Auto, ..Default::default() },
    );
    r.h.send(Command::KeyDown);
    wait_for(&r.h, |s| matches!(s, HudState::Listening { .. })).await;
    r.h.shut_down().await;
    assert_eq!(r.mute.log(), ["mute", "unmute"], "the process ends next, so nothing else would unmute");
    let rows = r.store.list_history(&HistoryFilter::default()).unwrap();
    assert_eq!(rows.len(), 1, "the row is written before the shutdown returns");
    assert_eq!(rows[0].kind, HistoryKind::Cancelled);
    assert!(std::path::Path::new(rows[0].audio_path.as_ref().unwrap()).exists());

    r.h.send(Command::KeyDown);
    settle().await;
    assert_eq!(r.recordings.load(Ordering::SeqCst), 1, "a press during the quit starts nothing");
}

#[tokio::test(flavor = "multi_thread")]
async fn quitting_restores_music_while_the_microphone_is_still_opening() {
    let r = rig(
        MockTranscriber::new("x"),
        MockTextModel::default(),
        RigOptions { music_mute: MusicMuteMode::Auto, ..Default::default() },
    );
    r.h.send(Command::KeyDown);
    wait_for(&r.h, |s| matches!(s, HudState::Listening { .. })).await;
    let opening = r.opening.clone();
    let (held, holding) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let microphone = std::thread::spawn(move || {
        let _opening = opening.lock().unwrap();
        held.send(()).unwrap();
        let _ = released.recv();
    });
    holding.recv().unwrap();

    // A cancel right before the quit already keeps the actor waiting, so it never reaches the quit in time.
    r.h.send(Command::Cancel);
    let ended = tokio::time::timeout(Duration::from_millis(100), r.h.shut_down()).await;
    assert!(ended.is_err(), "the actor waits for the microphone");
    assert_eq!(r.mute.log(), ["mute", "unmute"]);

    drop(release);
    microphone.join().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn a_microphone_that_blocks_leaves_the_worker_to_other_tasks() {
    let r = simple_rig("x");
    r.h.send(Command::KeyDown);
    wait_for(&r.h, |s| matches!(s, HudState::Listening { .. })).await;
    let opening = r.opening.clone();
    let microphone = opening.lock().unwrap();
    r.h.send(Command::Cancel);
    let deadline = Instant::now() + Duration::from_secs(5);
    while count(&r.aborts) == 0 {
        assert!(Instant::now() < deadline, "the actor did not reach the microphone");
        std::thread::yield_now();
    }

    let (ran, other_task) = std::sync::mpsc::channel();
    tokio::spawn(async move { ran.send(()) });
    let ran = other_task.recv_timeout(Duration::from_secs(5));
    drop(microphone);
    assert!(ran.is_ok(), "the only worker waits for the microphone");
}

#[tokio::test]
async fn quitting_while_a_command_result_is_typed_keeps_it_in_the_history() {
    let mut r = rig(
        MockTranscriber::new("translate this"),
        MockTextModel::default().script([Ok("hallo".to_string())]),
        RigOptions { router: routes_to(Intent::Translate, 0.99), gated_delivery: true, ..Default::default() },
    );
    speak_command(&r).await;
    wait_for(&r.h, |s| *s == HudState::NeedsText).await;
    r.h.send(Command::SubmitText("hello".into()));
    r.delivery_started().await;
    r.h.shut_down().await;
    let rows = r.store.list_history(&HistoryFilter::default()).unwrap();
    assert_eq!(rows.len(), 1, "the row is written before the shutdown returns");
    assert_eq!(rows[0].polished.as_deref(), Some("hallo"));
    assert_eq!(rows[0].command.as_ref().unwrap().outcome, CommandOutcome::Cancelled);
}

#[tokio::test]
async fn quitting_while_processing_keeps_the_recording_as_cancelled() {
    let asr = MockTranscriber::new("x").with_delay(Duration::from_secs(30));
    let r = rig(asr, MockTextModel::default(), RigOptions::default());
    r.h.send(Command::KeyDown);
    r.h.send(Command::Finish);
    wait_for(&r.h, |s| *s == HudState::Transcribing).await;
    r.h.shut_down().await;
    let rows = r.store.list_history(&HistoryFilter::default()).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].kind, HistoryKind::Cancelled);
    assert_eq!(rows[0].engines, default_labels());
}

#[tokio::test]
async fn off_mode_never_mutes() {
    let r = simple_rig("x");
    r.h.send(Command::KeyDown);
    wait_for(&r.h, |s| matches!(s, HudState::Listening { .. })).await;
    r.h.send(Command::Finish);
    wait_for(&r.h, |s| *s == HudState::Inserted).await;
    assert!(r.mute.log().is_empty(), "off must leave other audio untouched");
}

#[tokio::test]
async fn auto_mode_with_mic_failure_never_mutes() {
    let r = rig(
        MockTranscriber::new("x"),
        MockTextModel::default(),
        RigOptions { mic_fails: true, music_mute: MusicMuteMode::Auto, ..Default::default() },
    );
    r.h.send(Command::KeyDown);
    wait_for(&r.h, |s| matches!(s, HudState::Error { .. })).await;
    assert!(r.mute.log().is_empty(), "no recording means nothing to protect");
}

fn command_rig(selection: Option<&'static str>, router: MockRouter, result: &str) -> Rig {
    rig(
        MockTranscriber::new("make it shorter"),
        MockTextModel::default().script([Ok(result.to_string())]),
        RigOptions { selection, router, ..Default::default() },
    )
}

fn routes_to(intent: Intent, confidence: f32) -> MockRouter {
    MockRouter::default().script([Ok(decision(intent, confidence))])
}

/// Presses the command shortcut twice: toggle mode starts the recording, then ends it.
async fn speak_command(r: &Rig) {
    r.h.send(Command::CommandKeyDown);
    wait_for(&r.h, |s| matches!(s, HudState::Listening { .. })).await;
    r.h.send(Command::CommandKeyDown);
}

async fn wait_until(mut ready: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !ready() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("timed out waiting for condition");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_command_starts_recording_while_its_first_selection_is_blocked() {
    let (gate, mut control) = selection_gate(&[1]);
    let r = rig(
        MockTranscriber::new("make it shorter"),
        MockTextModel::default(),
        RigOptions { selection_gate: Some(gate), selection: Some("text"), ..Default::default() },
    );

    r.h.send(Command::CommandKeyDown);
    control.entered(1).await;
    assert_eq!(r.recordings.load(Ordering::SeqCst), 1);
    assert!(r.h.recording_started().is_none(), "the actor is still completing the initial capture");

    control.release(1);
    control.finished(1).await;
    wait_for(&r.h, |s| matches!(s, HudState::Listening { .. })).await;
}

#[tokio::test]
async fn command_transcription_and_routing_wait_only_for_their_required_selection() {
    let (gate, mut control) = selection_gate(&[2]);
    let spy = Arc::new(SpyTextModel::default());
    let r = rig(
        MockTranscriber::new("make it shorter"),
        spy.clone(),
        RigOptions {
            selection_reads: Some(vec![Some("first"), Some("second")]),
            selection_gate: Some(gate),
            router: routes_to(Intent::Rewrite, 0.99),
            ..Default::default()
        },
    );

    speak_command(&r).await;
    control.entered(2).await;
    wait_until(|| r.asr.calls() == 1).await;
    assert_eq!(r.router.calls(), 0, "routing waits for the second selection");
    assert_eq!(*r.h.hud().borrow(), HudState::Transcribing);

    control.release(2);
    control.finished(2).await;
    wait_for(&r.h, |s| *s == HudState::Replaced).await;
    assert!(spy.seen.lock().unwrap()[0].1.contains("===\nsecond\n==="));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelling_a_blocked_selection_keeps_the_next_command_clean() {
    let (gate, mut control) = selection_gate(&[2]);
    let spy = Arc::new(SpyTextModel::default());
    let r = rig(
        MockTranscriber::new("make it shorter"),
        spy.clone(),
        RigOptions {
            selection_reads: Some(vec![Some("old first"), Some("old second"), Some("new first"), Some("new second")]),
            selection_gate: Some(gate),
            router: routes_to(Intent::Rewrite, 0.99),
            ..Default::default()
        },
    );

    speak_command(&r).await;
    control.entered(2).await;
    wait_until(|| r.asr.calls() == 1).await;
    r.h.send(Command::Cancel);
    wait_for(&r.h, |s| *s == HudState::Hidden).await;

    speak_command(&r).await;
    control.release(2);
    control.finished(2).await;
    wait_for(&r.h, |s| *s == HudState::Replaced).await;
    assert!(spy.seen.lock().unwrap()[0].1.contains("===\nnew second\n==="));
    tokio::task::yield_now().await;
    assert!(!spy.seen.lock().unwrap()[0].1.contains("old second"));
}

#[tokio::test]
async fn a_confident_intent_replaces_the_selection_and_records_the_command() {
    let r = command_rig(Some("teh text"), routes_to(Intent::Polish, 0.97), "the text");
    r.h.send(Command::CommandKeyDown);
    wait_for(&r.h, |s| matches!(s, HudState::Listening { .. })).await;
    assert_eq!(r.h.run_kind(), RunKind::Command);
    r.h.send(Command::CommandKeyDown);
    wait_for(&r.h, |s| *s == HudState::Replaced).await;
    assert_eq!(*r.replaced.lock().unwrap(), ["the text"]);
    assert!(r.sink.delivered.lock().unwrap().is_empty());
    wait_for(&r.h, |s| *s == HudState::Hidden).await;

    let rows = history_of(&r.store, 1).await;
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row.kind, HistoryKind::Command);
    assert_eq!((row.raw.as_str(), row.polished.as_deref()), ("make it shorter", Some("the text")));
    assert_eq!(row.source.as_deref(), Some("teh text"));
    assert_eq!((row.app.as_str(), row.duration_ms, row.audio_path.as_deref()), ("Slack", 1_000, None));
    assert_eq!(row.engines, default_labels());
    assert!(row.timings.asr.is_some() && row.timings.polish.is_some());
    let details = row.command.as_ref().expect("a command row has its details");
    assert_eq!(details.origin, Some(InstructionOrigin::Spoken));
    let decision = details.decision.as_ref().expect("the decision is kept");
    assert_eq!((decision.intent, decision.confidence), (Intent::Polish, 0.97));
    assert_eq!(details.choice, Some(ToolChoice::Confident));
    assert_eq!((details.tool, details.source), (Some(Intent::Polish), Some(SourceKind::Selection)));
    assert_eq!(details.outcome, CommandOutcome::Replaced);
    assert!(details.route_ms.is_some());
    assert_eq!(details.router_engine, Some(format!("local:{DEFAULT_TEXT_LOCAL}")));
}

#[tokio::test]
async fn a_command_uses_the_text_model_while_dictation_polishing_is_off() {
    let r = rig(
        MockTranscriber::new("make it shorter"),
        MockTextModel::default().script([Ok("the text".to_string())]),
        RigOptions {
            selection: Some("teh text"),
            router: routes_to(Intent::Polish, 0.97),
            polish_off: true,
            ..Default::default()
        },
    );
    speak_command(&r).await;
    wait_for(&r.h, |s| *s == HudState::Replaced).await;
    assert_eq!(*r.replaced.lock().unwrap(), ["the text"]);

    let row = history_of(&r.store, 1).await.remove(0);
    assert_eq!(row.engines, default_labels(), "the row names the text model that ran the tool");
}

#[tokio::test]
async fn a_typed_instruction_chosen_by_the_user_is_recorded_as_such() {
    let unsure = Decision {
        intent: Intent::Rewrite,
        confidence: 0.5,
        probabilities: [0.3, 0.5, 0.1, 0.03, 0.02, 0.02, 0.02, 0.01],
        rewrite_op: None,
    };
    let r = command_rig(Some("a text"), MockRouter::default().script([Ok(unsure)]), "translated");
    r.h.send(Command::CommandKeyDown);
    wait_for(&r.h, |s| matches!(s, HudState::Listening { .. })).await;
    r.h.send(Command::TypeInstruction);
    wait_for(&r.h, |s| *s == HudState::TypingInstruction).await;
    r.h.send(Command::SubmitInstruction("  to English ".into()));
    wait_for(&r.h, |s| matches!(s, HudState::Choosing { .. })).await;
    r.h.send(Command::Choose(Intent::Translate));
    wait_for(&r.h, |s| *s == HudState::Replaced).await;

    let rows = history_of(&r.store, 1).await;
    let (row, details) = (&rows[0], rows[0].command.as_ref().unwrap());
    assert_eq!((row.raw.as_str(), row.duration_ms, row.timings.asr), ("to English", 0, None));
    assert_eq!(row.engines.asr, None, "no speech recognition ran");
    assert_eq!(details.origin, Some(InstructionOrigin::Typed));
    assert_eq!(details.decision.as_ref().map(|d| d.intent), Some(Intent::Rewrite));
    assert_eq!((details.choice, details.tool), (Some(ToolChoice::UserChoice), Some(Intent::Translate)));
}

#[tokio::test]
async fn the_polish_button_run_has_no_instruction_or_decision() {
    let r = command_rig(Some("teh text"), MockRouter::default(), "the text");
    r.h.send(Command::CommandKeyDown);
    wait_for(&r.h, |s| matches!(s, HudState::Listening { .. })).await;
    r.h.send(Command::PolishSelection);
    wait_for(&r.h, |s| *s == HudState::Replaced).await;

    let row = history_of(&r.store, 1).await.remove(0);
    let details = row.command.as_ref().unwrap();
    assert_eq!(row.raw, "");
    assert_eq!((details.origin, details.decision.as_ref(), details.route_ms), (None, None, None));
    assert_eq!((details.choice, details.outcome), (Some(ToolChoice::PolishButton), CommandOutcome::Replaced));
}

#[tokio::test]
async fn entered_text_an_answer_and_a_closed_window_each_end_in_their_own_row() {
    let r = command_rig(None, routes_to(Intent::Translate, 0.99), "hallo");
    speak_command(&r).await;
    wait_for(&r.h, |s| *s == HudState::NeedsText).await;
    r.h.send(Command::SubmitText("hello".into()));
    wait_for(&r.h, |s| *s == HudState::Inserted).await;
    let row = history_of(&r.store, 1).await.remove(0);
    let details = row.command.as_ref().unwrap();
    assert_eq!((row.source.as_deref(), details.source), (Some("hello"), Some(SourceKind::Entered)));
    assert_eq!(details.outcome, CommandOutcome::Inserted);

    let r = command_rig(None, routes_to(Intent::Ask, 0.99), "It is four.");
    speak_command(&r).await;
    wait_for(&r.h, |s| matches!(s, HudState::Answer { .. })).await;
    r.h.send(Command::Dismiss);
    wait_for(&r.h, |s| *s == HudState::Hidden).await;
    let row = history_of(&r.store, 1).await.remove(0);
    let details = row.command.as_ref().unwrap();
    assert_eq!((row.polished.as_deref(), row.source.as_deref()), (Some("It is four."), None));
    assert_eq!((details.tool, details.outcome), (Some(Intent::Ask), CommandOutcome::Answered));

    let r = command_rig(Some("a long text"), routes_to(Intent::Summarize, 0.99), "short");
    speak_command(&r).await;
    wait_for(&r.h, |s| matches!(s, HudState::Confirm { .. })).await;
    r.h.send(Command::Dismiss);
    let row = history_of(&r.store, 1).await.remove(0);
    assert_eq!(row.command.as_ref().unwrap().outcome, CommandOutcome::Closed);
    assert_eq!(row.polished.as_deref(), Some("short"), "the result the window showed is kept");
}

#[tokio::test]
async fn a_failed_tool_and_a_cancel_intent_are_recorded() {
    let r = rig(
        MockTranscriber::new("make it shorter"),
        MockTextModel::default().script([Err(ErrorKind::Network)]),
        RigOptions { selection: Some("a text"), router: routes_to(Intent::Rewrite, 0.99), ..Default::default() },
    );
    speak_command(&r).await;
    wait_for(&r.h, |s| matches!(s, HudState::Error { .. })).await;
    let row = history_of(&r.store, 1).await.remove(0);
    assert_eq!(row.command.as_ref().unwrap().outcome, CommandOutcome::Failed);
    assert!(row.error.as_deref().is_some_and(|e| e.contains("Network")), "{:?}", row.error);
    assert_eq!(row.polished, None);

    let r = command_rig(Some("a text"), routes_to(Intent::Cancel, 0.98), "unused");
    speak_command(&r).await;
    wait_for(&r.h, |s| *s == HudState::Hidden).await;
    let row = history_of(&r.store, 1).await.remove(0);
    let details = row.command.as_ref().unwrap();
    assert_eq!((details.outcome, details.tool), (CommandOutcome::Cancelled, None));
    assert_eq!(row.source.as_deref(), Some("a text"), "the selection is kept even when no tool ran");
}

#[tokio::test]
async fn low_confidence_offers_the_ranked_choices_and_runs_the_chosen_one() {
    let unsure = Decision {
        intent: Intent::Rewrite,
        confidence: 0.5,
        probabilities: [0.3, 0.5, 0.1, 0.03, 0.02, 0.02, 0.02, 0.01],
        rewrite_op: None,
    };
    let r = command_rig(Some("a text"), MockRouter::default().script([Ok(unsure)]), "translated");
    speak_command(&r).await;
    let HudState::Choosing { choices } = wait_for(&r.h, |s| matches!(s, HudState::Choosing { .. })).await else {
        unreachable!()
    };
    let shown: Vec<_> = choices.iter().map(|c| (c.intent, c.percent)).collect();
    assert_eq!(shown, [(Intent::Rewrite, 50), (Intent::Polish, 30), (Intent::Translate, 10)], "never cancel");

    // Another press of either shortcut must not take over a window that is waiting for a choice.
    r.h.send(Command::KeyDown);
    r.h.send(Command::CommandKeyDown);
    r.h.send(Command::Choose(Intent::Translate));
    wait_for(&r.h, |s| *s == HudState::Replaced).await;
    assert_eq!(*r.replaced.lock().unwrap(), ["translated"]);
}

#[tokio::test]
async fn without_a_selection_the_tool_asks_for_text_and_inserts_the_result() {
    let r = command_rig(None, routes_to(Intent::Translate, 0.99), "hallo");
    speak_command(&r).await;
    wait_for(&r.h, |s| *s == HudState::NeedsText).await;
    r.h.send(Command::SubmitText("hello".into()));
    wait_for(&r.h, |s| *s == HudState::Inserted).await;
    assert_eq!(*r.sink.delivered.lock().unwrap(), ["hallo"]);
    assert!(r.replaced.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_summary_waits_in_a_window_and_replaces_with_the_edited_text() {
    let r = command_rig(Some("a long text"), routes_to(Intent::Summarize, 0.99), "short");
    speak_command(&r).await;
    let confirm = HudState::Confirm { text: "short".into(), write: ResultWrite::ReplaceSelection };
    wait_for(&r.h, |s| *s == confirm).await;
    r.h.send(Command::Replace("short, edited".into()));
    wait_for(&r.h, |s| *s == HudState::Replaced).await;
    assert_eq!(*r.replaced.lock().unwrap(), ["short, edited"]);
}

#[tokio::test(start_paused = true)]
async fn a_window_never_hides_on_its_own_and_dismiss_closes_it() {
    let r = command_rig(Some("a long text"), routes_to(Intent::Summarize, 0.99), "short");
    speak_command(&r).await;
    wait_for(&r.h, |s| matches!(s, HudState::Confirm { .. })).await;
    tokio::time::advance(Duration::from_secs(600)).await;
    tokio::task::yield_now().await;
    assert!(matches!(*r.h.hud().borrow(), HudState::Confirm { .. }));
    r.h.send(Command::Dismiss);
    wait_for(&r.h, |s| *s == HudState::Hidden).await;
    assert!(r.replaced.lock().unwrap().is_empty());
}

#[tokio::test]
async fn the_cancel_intent_closes_the_capsule_and_changes_nothing() {
    let r = command_rig(Some("a text"), routes_to(Intent::Cancel, 0.98), "unused");
    speak_command(&r).await;
    wait_for(&r.h, |s| *s == HudState::Hidden).await;
    assert!(r.replaced.lock().unwrap().is_empty() && r.sink.delivered.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_question_is_answered_in_a_window_and_copy_uses_the_clipboard() {
    let r = command_rig(None, routes_to(Intent::Ask, 0.99), "It is four.");
    speak_command(&r).await;
    wait_for(&r.h, |s| *s == HudState::Answer { text: "It is four.".into() }).await;
    r.h.send(Command::CopyResult("It is four.".into()));
    wait_for(&r.h, |s| *s == HudState::Copied).await;
    assert_eq!(*r.sink.copied.lock().unwrap(), ["It is four."]);
    assert!(r.sink.delivered.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_reply_waits_in_a_copy_only_window_and_never_writes() {
    let r = command_rig(Some("Can you join on Friday?"), routes_to(Intent::Reply, 0.99), "Yes, Friday works.");
    speak_command(&r).await;
    let confirm = HudState::Confirm { text: "Yes, Friday works.".into(), write: ResultWrite::CopyOnly };
    wait_for(&r.h, |s| *s == confirm).await;

    r.h.send(Command::Replace("Yes, Friday works for me.".into()));
    settle().await;
    assert_eq!(*r.h.hud().borrow(), confirm, "Replace does nothing for a reply");

    r.h.send(Command::CopyResult("Yes, Friday works for me.".into()));
    wait_for(&r.h, |s| *s == HudState::Copied).await;
    assert_eq!(*r.sink.copied.lock().unwrap(), ["Yes, Friday works for me."]);
    assert!(r.sink.delivered.lock().unwrap().is_empty() && r.replaced.lock().unwrap().is_empty());

    let row = history_of(&r.store, 1).await.remove(0);
    let details = row.command.as_ref().unwrap();
    assert_eq!((details.tool, details.outcome), (Some(Intent::Reply), CommandOutcome::Copied));
    assert_eq!((row.source.as_deref(), details.source), (Some("Can you join on Friday?"), Some(SourceKind::Selection)));
}

/// A command rig whose selection (a preview, a web page) cannot be written over.
fn read_only_rig(intent: Intent, result: &str) -> Rig {
    let options = RigOptions {
        selection: Some("rendered text"),
        editable: false,
        later_editable: false,
        router: routes_to(intent, 0.99),
        ..Default::default()
    };
    rig(MockTranscriber::new("make it shorter"), MockTextModel::default().script([Ok(result.to_string())]), options)
}

#[tokio::test]
async fn a_tool_over_a_selection_that_cannot_be_edited_waits_in_a_copy_only_window_and_never_writes() {
    // Whatever the confirm setting says, and for every tool that would replace the selection.
    for (intent, confirm_before_replace) in
        [(Intent::Polish, false), (Intent::Rewrite, true), (Intent::Translate, false), (Intent::Summarize, false)]
    {
        let r = read_only_rig(intent, "made");
        r.config.update(|c| c.general.confirm_before_replace = confirm_before_replace).unwrap();
        speak_command(&r).await;
        let confirm = HudState::Confirm { text: "made".into(), write: ResultWrite::CopyOnly };
        wait_for(&r.h, |s| *s == confirm).await;

        r.h.send(Command::Replace("made, edited".into()));
        settle().await;
        assert_eq!(*r.h.hud().borrow(), confirm, "{intent:?}: Replace does nothing");

        r.h.send(Command::CopyResult("made, edited".into()));
        wait_for(&r.h, |s| *s == HudState::Copied).await;
        assert_eq!(*r.sink.copied.lock().unwrap(), ["made, edited"]);
        assert_nothing_ran(&r);
        let row = history_of(&r.store, 1).await.remove(0);
        let details = row.command.as_ref().unwrap();
        assert_eq!((details.tool, details.outcome), (Some(intent), CommandOutcome::Copied));
        assert_eq!(row.source.as_deref(), Some("rendered text"));
    }
}

#[tokio::test]
async fn a_question_about_a_selection_that_cannot_be_edited_is_still_answered_in_its_window() {
    let r = read_only_rig(Intent::Ask, "It is four.");
    speak_command(&r).await;
    wait_for(&r.h, |s| *s == HudState::Answer { text: "It is four.".into() }).await;
}

#[tokio::test]
async fn text_entered_in_the_window_is_inserted_even_if_the_selection_could_not_be_edited() {
    let options = RigOptions {
        surrounding: around(),
        editable: false,
        router: routes_to(Intent::Translate, 0.99),
        ..Default::default()
    };
    let r = rig(MockTranscriber::new("translate"), MockTextModel::default().script([Ok("hallo".into())]), options);
    speak_command(&r).await;
    wait_for(&r.h, |s| *s == HudState::NeedsText).await;
    r.h.send(Command::SubmitText("hello".into()));
    wait_for(&r.h, |s| *s == HudState::Inserted).await;
    assert_eq!(*r.sink.delivered.lock().unwrap(), ["hallo"]);
}

#[tokio::test]
async fn the_second_reading_decides_whether_the_selection_can_be_written_over() {
    // The user clicked from the preview into the editor while speaking.
    let options = RigOptions {
        selection: Some("rendered text"),
        editable: false,
        later_selection: Some(Some("typed text")),
        later_editable: true,
        router: routes_to(Intent::Rewrite, 0.99),
        ..Default::default()
    };
    let r = rig(MockTranscriber::new("make it shorter"), MockTextModel::default().script([Ok("made".into())]), options);
    speak_command(&r).await;
    wait_for(&r.h, |s| *s == HudState::Replaced).await;
    assert_eq!(*r.replaced.lock().unwrap(), ["made"]);

    // And the other way round.
    let options = RigOptions {
        selection: Some("typed text"),
        later_selection: Some(Some("rendered text")),
        later_editable: false,
        router: routes_to(Intent::Rewrite, 0.99),
        ..Default::default()
    };
    let r = rig(MockTranscriber::new("make it shorter"), MockTextModel::default().script([Ok("made".into())]), options);
    speak_command(&r).await;
    let confirm = HudState::Confirm { text: "made".into(), write: ResultWrite::CopyOnly };
    wait_for(&r.h, |s| *s == confirm).await;
    assert!(r.replaced.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_confirmed_result_without_a_selection_still_inserts_at_the_cursor() {
    let r = command_rig(None, routes_to(Intent::Translate, 0.99), "hallo");
    r.config.update(|c| c.general.confirm_before_replace = true).unwrap();
    speak_command(&r).await;
    wait_for(&r.h, |s| *s == HudState::NeedsText).await;
    r.h.send(Command::SubmitText("hello".into()));
    let confirm = HudState::Confirm { text: "hallo".into(), write: ResultWrite::InsertAtCursor };
    wait_for(&r.h, |s| *s == confirm).await;
    r.h.send(Command::Replace("hallo!".into()));
    wait_for(&r.h, |s| *s == HudState::Inserted).await;
    assert_eq!(*r.sink.delivered.lock().unwrap(), ["hallo!"]);
}

#[tokio::test]
async fn a_reply_asks_for_the_text_when_nothing_is_selected() {
    let r = command_rig(None, routes_to(Intent::Reply, 0.99), "Thanks, noted.");
    speak_command(&r).await;
    wait_for(&r.h, |s| *s == HudState::NeedsText).await;
    r.h.send(Command::SubmitText("The invoice is attached.".into()));
    let confirm = HudState::Confirm { text: "Thanks, noted.".into(), write: ResultWrite::CopyOnly };
    wait_for(&r.h, |s| *s == confirm).await;
}

/// Nothing ran: no tool request, no insertion, no replacement.
fn assert_nothing_ran(r: &Rig) {
    assert!(r.replaced.lock().unwrap().is_empty() && r.sink.delivered.lock().unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_confident_none_shows_the_notice_runs_no_tool_and_is_recorded_as_closed() {
    let r = command_rig(Some("a text"), routes_to(Intent::None, 0.98), "unused");
    speak_command(&r).await;
    wait_for(&r.h, |s| *s == HudState::NotRecognized).await;
    assert_nothing_ran(&r);
    tokio::time::advance(ERROR_LINGER - Duration::from_millis(10)).await;
    tokio::task::yield_now().await;
    assert_eq!(*r.h.hud().borrow(), HudState::NotRecognized);
    tokio::time::advance(Duration::from_millis(20)).await;
    wait_for(&r.h, |s| *s == HudState::Hidden).await;

    let row = history_of(&r.store, 1).await.remove(0);
    let details = row.command.as_ref().unwrap();
    assert_eq!(
        (details.outcome, details.tool, details.choice),
        (CommandOutcome::Closed, None, Some(ToolChoice::Confident))
    );
    assert_eq!((row.polished.as_deref(), row.error.as_deref()), (None, None), "no result and no error");
    assert_eq!(row.source.as_deref(), Some("a text"));
}

#[tokio::test(start_paused = true)]
async fn an_unsure_decision_whose_likeliest_intent_is_none_shows_the_notice_not_the_choices() {
    let unsure = Decision {
        intent: Intent::None,
        confidence: 0.4,
        probabilities: [0.05, 0.1, 0.05, 0.05, 0.1, 0.15, 0.1, 0.4],
        rewrite_op: None,
    };
    let r = command_rig(Some("a text"), MockRouter::default().script([Ok(unsure)]), "unused");
    speak_command(&r).await;
    wait_for(&r.h, |s| *s == HudState::NotRecognized).await;
    assert_nothing_ran(&r);
    tokio::time::advance(ERROR_LINGER + Duration::from_millis(10)).await;
    wait_for(&r.h, |s| *s == HudState::Hidden).await;
    let row = history_of(&r.store, 1).await.remove(0);
    assert_eq!(row.command.as_ref().unwrap().outcome, CommandOutcome::Closed);
}

#[tokio::test(start_paused = true)]
async fn the_notice_is_kept_by_hovering_and_a_shortcut_starts_a_new_run() {
    let r = command_rig(Some("a text"), routes_to(Intent::None, 0.98), "unused");
    speak_command(&r).await;
    wait_for(&r.h, |s| *s == HudState::NotRecognized).await;
    r.h.send(Command::ErrorHover(true));
    tokio::task::yield_now().await;
    tokio::time::advance(ERROR_LINGER * 3).await;
    tokio::task::yield_now().await;
    assert_eq!(*r.h.hud().borrow(), HudState::NotRecognized);
    r.h.send(Command::ErrorHover(false));
    tokio::task::yield_now().await;
    tokio::time::advance(ERROR_LINGER - Duration::from_millis(100)).await;
    tokio::task::yield_now().await;
    assert_eq!(*r.h.hud().borrow(), HudState::NotRecognized, "leaving restarts the full timer");
    r.h.send(Command::KeyDown);
    wait_for(&r.h, |s| matches!(s, HudState::Listening { .. })).await;
}

#[tokio::test]
async fn the_choices_offer_reply_and_ask_but_never_none_or_cancel() {
    let unsure = Decision {
        intent: Intent::Reply,
        confidence: 0.4,
        probabilities: [0.05, 0.1, 0.05, 0.05, 0.4, 0.15, 0.03, 0.17],
        rewrite_op: None,
    };
    let r = command_rig(Some("a text"), MockRouter::default().script([Ok(unsure)]), "unused");
    speak_command(&r).await;
    let HudState::Choosing { choices } = wait_for(&r.h, |s| matches!(s, HudState::Choosing { .. })).await else {
        unreachable!()
    };
    let shown: Vec<_> = choices.iter().map(|c| c.intent).collect();
    assert_eq!(shown, [Intent::Reply, Intent::Ask, Intent::Rewrite]);
}

#[tokio::test]
async fn confirm_before_replace_holds_a_polish_result_and_the_polish_button_skips_routing() {
    let r = command_rig(Some("teh text"), MockRouter::default(), "the text");
    r.config.update(|c| c.general.confirm_before_replace = true).unwrap();
    r.h.send(Command::CommandKeyDown);
    wait_for(&r.h, |s| matches!(s, HudState::Listening { .. })).await;
    r.h.send(Command::PolishSelection);
    let confirm = HudState::Confirm { text: "the text".into(), write: ResultWrite::ReplaceSelection };
    wait_for(&r.h, |s| *s == confirm).await;
    assert_eq!(r.asr.calls(), 0, "the button cancels the recording");
}

fn spy_rig(
    selection: Option<&'static str>,
    surrounding: Option<Surrounding>,
    intent: Intent,
) -> (Rig, Arc<SpyTextModel>) {
    let spy = Arc::new(SpyTextModel::default());
    let options = RigOptions { selection, surrounding, router: routes_to(intent, 0.99), ..Default::default() };
    (rig(MockTranscriber::new("make it shorter"), spy.clone(), options), spy)
}

fn around() -> Option<Surrounding> {
    Some(Surrounding::Around { before: "Dear team, ".into(), after: " Thanks, Ken.".into() })
}

#[tokio::test]
async fn a_tool_request_carries_the_text_around_the_selection_as_reference_only() {
    let (r, spy) = spy_rig(Some("the plan"), around(), Intent::Rewrite);
    speak_command(&r).await;
    wait_for(&r.h, |s| *s == HudState::Replaced).await;

    let seen = spy.seen.lock().unwrap().clone();
    let [(system, user)] = seen.as_slice() else { panic!("one tool request expected, got {seen:?}") };
    assert!(system.contains("#Context#") && system.contains("Never rewrite it"), "{system}");
    assert_eq!(
        user,
        "<surrounding_text><before>Dear team, </before><after> Thanks, Ken.</after></surrounding_text>\n===\nthe plan\n===\n<instruction>make it shorter</instruction>"
    );
    assert_eq!(*r.replaced.lock().unwrap(), ["result"], "only the selection is replaced");
    let row = history_of(&r.store, 1).await.remove(0);
    assert_eq!(row.source.as_deref(), Some("the plan"), "the history keeps the selection, not the context");
}

#[tokio::test]
async fn field_text_without_a_selection_is_context_and_the_tool_still_asks_for_text() {
    let (r, spy) = spy_rig(None, around(), Intent::Translate);
    speak_command(&r).await;
    wait_for(&r.h, |s| *s == HudState::NeedsText).await;
    assert!(spy.seen.lock().unwrap().is_empty(), "nothing runs before the user gives the text");
    r.h.send(Command::SubmitText("hello".into()));
    wait_for(&r.h, |s| *s == HudState::Inserted).await;

    let seen = spy.seen.lock().unwrap().clone();
    let [(system, user)] = seen.as_slice() else { panic!("one tool request expected, got {seen:?}") };
    assert!(system.contains("translate into English (the language type the user spoke"), "{system}");
    assert!(user.contains("===\nhello\n==="), "the entered text is what is worked on: {user}");
    assert!(user.contains("<before>Dear team, </before>"), "{user}");
    assert_eq!(*r.sink.delivered.lock().unwrap(), ["result"]);
    assert!(r.replaced.lock().unwrap().is_empty(), "there is no selection to replace");
    let row = history_of(&r.store, 1).await.remove(0);
    assert_eq!(row.command.as_ref().unwrap().source, Some(SourceKind::Entered));

    let (r, spy) = spy_rig(None, around(), Intent::Ask);
    speak_command(&r).await;
    wait_for(&r.h, |s| matches!(s, HudState::Answer { .. })).await;
    let seen = spy.seen.lock().unwrap().clone();
    assert!(seen[0].1.starts_with("<instruction>") && seen[0].1.ends_with("</instruction>"), "{:?}", seen[0].1);
    assert!(!seen[0].1.contains("===") && !seen[0].1.contains("surrounding_text"), "the question stands alone");
    assert!(seen[0].0.contains("No text was selected"), "{}", seen[0].0);
}

#[tokio::test]
async fn polish_works_on_the_selection_alone_and_a_long_context_is_cut() {
    let (r, spy) = spy_rig(Some("teh text"), around(), Intent::Polish);
    speak_command(&r).await;
    wait_for(&r.h, |s| *s == HudState::Replaced).await;
    let user = spy.seen.lock().unwrap()[0].1.clone();
    assert_eq!(
        crate::prompts::unfenced(&user),
        "teh text",
        "the selection is the fenced transcript of the polish prompt"
    );

    let long = Surrounding::Around { before: "あ".repeat(100_000), after: "い".repeat(100_000) };
    let (r, spy) = spy_rig(Some("the plan"), Some(long), Intent::Rewrite);
    speak_command(&r).await;
    wait_for(&r.h, |s| *s == HudState::Replaced).await;
    let user = spy.seen.lock().unwrap()[0].1.clone();
    assert!(user.chars().count() < 3_500, "a field of 200 000 characters stays within the budget: {}", user.len());
    assert!(user.contains("<before>…") && user.contains("…</after>"), "a cut is marked");
}

#[tokio::test]
async fn the_rewrite_op_reaches_only_a_rewrite_the_decision_chose() {
    use crate::intent::RewriteOp;
    let hinted =
        |confidence| Decision { rewrite_op: Some((RewriteOp::Casual, 0.85)), ..decision(Intent::Rewrite, confidence) };
    let run = |router: MockRouter| {
        let spy = Arc::new(SpyTextModel::default());
        let options = RigOptions { selection: Some("the plan"), router, ..Default::default() };
        (rig(MockTranscriber::new("make it friendlier"), spy.clone(), options), spy)
    };
    let hint = "make the tone more casual and friendly";

    let (r, spy) = run(MockRouter::default().script([Ok(hinted(0.95))]));
    speak_command(&r).await;
    wait_for(&r.h, |s| *s == HudState::Replaced).await;
    assert!(spy.seen.lock().unwrap()[0].0.contains(hint), "a confident decision hints the op");

    let (r, spy) = run(MockRouter::default().script([Ok(hinted(0.5))]));
    speak_command(&r).await;
    wait_for(&r.h, |s| matches!(s, HudState::Choosing { .. })).await;
    r.h.send(Command::Choose(Intent::Rewrite));
    wait_for(&r.h, |s| *s == HudState::Replaced).await;
    assert!(!spy.seen.lock().unwrap()[0].0.contains(hint), "a choice made in the window carries no hint");
}

fn command_rig_in(mode: RecordMode, selection: Option<&'static str>, result: &str) -> Rig {
    rig(
        MockTranscriber::new("make it shorter"),
        MockTextModel::default().script([Ok(result.to_string())]),
        RigOptions { mode, selection, router: routes_to(Intent::Polish, 0.97), ..Default::default() },
    )
}

/// The actor handles messages in order, but on its own task: give it a moment before reading what it did.
async fn settle() {
    tokio::time::sleep(Duration::from_millis(30)).await;
}

async fn wait_for_run_kind(r: &Rig, kind: RunKind) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while r.h.run_kind() != kind {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("timed out waiting for the run kind");
}

/// How often the microphone was opened and the selection was read.
fn counts(r: &Rig) -> (usize, usize) {
    (r.recordings.load(Ordering::SeqCst), r.captures.load(Ordering::SeqCst))
}

/// The messages one press of the command combination produces, by which key lands first.
const SHIFT_FIRST: &[Command] = &[Command::CommandKeyDown, Command::CommandKeyUp];
/// Right ⌘ first: the press goes to the dictation shortcut, then Shift hands it over within the chord window.
const MODIFIER_FIRST: &[Command] = &[Command::KeyDown, Command::KeyToCommand, Command::CommandKeyUp];

fn press(r: &Rig, messages: &[Command]) {
    for m in messages {
        r.h.send(m.clone());
    }
}

#[tokio::test]
async fn a_command_started_with_the_modifier_first_stays_one_run_with_one_recording() {
    let r = command_rig_in(RecordMode::Toggle, Some("teh text"), "the text");
    r.h.send(Command::KeyDown);
    wait_for(&r.h, |s| matches!(s, HudState::Listening { mode: RecordMode::Toggle })).await;
    assert_eq!(r.h.run_kind(), RunKind::Dictation);
    let started = r.h.recording_started();
    assert_eq!(counts(&r), (1, 0), "a plain press only records");

    r.h.send(Command::KeyToCommand);
    wait_for_run_kind(&r, RunKind::Command).await;
    r.h.send(Command::CommandKeyUp);
    settle().await;
    assert_eq!(*r.h.hud().borrow(), HudState::Listening { mode: RecordMode::Toggle });
    assert_eq!(r.h.recording_started(), started, "the recording was not restarted");
    assert_eq!(counts(&r), (1, 1), "the selection is read once, at the handover");
    assert!(r.sink.delivered.lock().unwrap().is_empty());

    press(&r, MODIFIER_FIRST);
    wait_for(&r.h, |s| *s == HudState::Replaced).await;
    assert_eq!(*r.replaced.lock().unwrap(), ["the text"]);
    settle().await;
    assert_eq!(counts(&r), (1, 2), "the second press read the selection again and started no run");
    assert_eq!(r.asr.calls(), 1);
    let rows = history_of(&r.store, 1).await;
    assert_eq!((rows.len(), rows[0].kind), (1, HistoryKind::Command));
    assert_eq!(rows[0].source.as_deref(), Some("teh text"));
}

#[tokio::test]
async fn in_toggle_mode_the_command_combination_starts_and_finishes_a_command_in_either_key_order() {
    for start in [SHIFT_FIRST, MODIFIER_FIRST] {
        for finish in [SHIFT_FIRST, MODIFIER_FIRST] {
            let r = command_rig_in(RecordMode::Toggle, Some("teh text"), "the text");
            press(&r, start);
            wait_for(&r.h, |s| matches!(s, HudState::Listening { .. })).await;
            wait_for_run_kind(&r, RunKind::Command).await;
            settle().await;
            assert_eq!(*r.h.hud().borrow(), HudState::Listening { mode: RecordMode::Toggle });
            press(&r, finish);
            // The keys that follow the finishing press, still held or released, must not cancel it or start a run.
            r.h.send(Command::ChordAbort);
            wait_for(&r.h, |s| *s == HudState::Replaced).await;
            settle().await;
            assert_eq!(*r.replaced.lock().unwrap(), ["the text"]);
            assert_eq!(counts(&r), (1, 2), "read at the start and again at the end");
            assert_eq!(r.asr.calls(), 1);
        }
    }
}

#[tokio::test]
async fn either_shortcut_finishes_a_dictation_in_toggle_mode_and_nothing_after_it_starts_another_run() {
    for finish in [&[Command::KeyDown][..], &[Command::CommandKeyDown, Command::CommandKeyUp], MODIFIER_FIRST] {
        let r = simple_rig("会議です");
        r.h.send(Command::KeyDown);
        wait_for(&r.h, |s| matches!(s, HudState::Listening { .. })).await;
        press(&r, finish);
        r.h.send(Command::ChordAbort);
        wait_for(&r.h, |s| *s == HudState::Inserted).await;
        settle().await;
        assert_eq!(*r.sink.delivered.lock().unwrap(), ["会議です。"]);
        assert_eq!(counts(&r), (1, 0), "{finish:?}");
        assert_eq!(r.asr.calls(), 1);
    }
}

#[tokio::test]
async fn repeated_presses_alternate_between_starting_and_finishing() {
    let r = rig(
        MockTranscriber::new("make it shorter"),
        MockTextModel::default().script([Ok("one".into()), Ok("two".into())]),
        RigOptions {
            selection: Some("teh text"),
            router: MockRouter::default()
                .script([Ok(decision(Intent::Polish, 0.97)), Ok(decision(Intent::Polish, 0.97))]),
            ..Default::default()
        },
    );
    for (round, result) in ["one", "two"].into_iter().enumerate() {
        press(&r, SHIFT_FIRST);
        wait_for(&r.h, |s| matches!(s, HudState::Listening { .. })).await;
        settle().await;
        press(&r, MODIFIER_FIRST);
        wait_for(&r.h, |s| *s == HudState::Replaced).await;
        assert_eq!(r.replaced.lock().unwrap().len(), round + 1);
        assert_eq!(r.replaced.lock().unwrap()[round], result);
        wait_for(&r.h, |s| *s == HudState::Hidden).await;
    }
    assert_eq!(counts(&r), (2, 4));
}

/// A command rig whose selection changes while the user speaks: `first` at the start, `later` from then on.
fn changing_rig(
    first: Option<&'static str>,
    later: Option<&'static str>,
    router: MockRouter,
) -> (Rig, Arc<SpyTextModel>) {
    let spy = Arc::new(SpyTextModel::default());
    let options = RigOptions {
        selection: first,
        surrounding: around(),
        later_selection: Some(later),
        router,
        ..Default::default()
    };
    (rig(MockTranscriber::new("make it shorter"), spy.clone(), options), spy)
}

#[tokio::test]
async fn the_selection_is_read_again_when_the_recording_ends_and_the_tool_gets_the_second() {
    // The selection changed while speaking: the tool, the history and the surrounding text all follow the second.
    let (r, spy) = changing_rig(Some("old text"), Some("new text"), routes_to(Intent::Rewrite, 0.99));
    speak_command(&r).await;
    wait_for(&r.h, |s| *s == HudState::Replaced).await;
    let seen = spy.seen.lock().unwrap().clone();
    let [(_, user)] = seen.as_slice() else { panic!("one tool request expected, got {seen:?}") };
    assert!(user.contains("===\nnew text\n==="), "{user}");
    assert!(user.contains("<before>Hello, </before>") && !user.contains("Dear team"), "{user}");
    assert_eq!(counts(&r), (1, 2));
    let row = history_of(&r.store, 1).await.remove(0);
    assert_eq!(row.source.as_deref(), Some("new text"));

    // The polish button ends the recording too.
    let (r, spy) = changing_rig(Some("old text"), Some("new text"), MockRouter::default());
    r.h.send(Command::CommandKeyDown);
    wait_for(&r.h, |s| matches!(s, HudState::Listening { .. })).await;
    r.h.send(Command::PolishSelection);
    wait_for(&r.h, |s| *s == HudState::Replaced).await;
    assert_eq!(crate::prompts::unfenced(&spy.seen.lock().unwrap()[0].1), "new text");
    assert_eq!(counts(&r), (1, 2));

    // So does the keyboard button: the typed instruction runs on the second reading.
    let (r, spy) = changing_rig(Some("old text"), Some("new text"), routes_to(Intent::Rewrite, 0.99));
    r.h.send(Command::CommandKeyDown);
    wait_for(&r.h, |s| matches!(s, HudState::Listening { .. })).await;
    r.h.send(Command::TypeInstruction);
    wait_for(&r.h, |s| *s == HudState::TypingInstruction).await;
    r.h.send(Command::SubmitInstruction("shorter".into()));
    wait_for(&r.h, |s| *s == HudState::Replaced).await;
    assert!(spy.seen.lock().unwrap()[0].1.contains("===\nnew text\n==="));

    // A successful second reading with nothing selected replaces the first: the user deselected.
    let (r, spy) = changing_rig(Some("old text"), Some(""), routes_to(Intent::Translate, 0.99));
    speak_command(&r).await;
    wait_for(&r.h, |s| *s == HudState::NeedsText).await;
    assert!(spy.seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_failed_second_reading_keeps_the_first_selection() {
    let (r, spy) = changing_rig(Some("old text"), None, routes_to(Intent::Rewrite, 0.99));
    speak_command(&r).await;
    wait_for(&r.h, |s| *s == HudState::Replaced).await;
    let seen = spy.seen.lock().unwrap().clone();
    let [(_, user)] = seen.as_slice() else { panic!("one tool request expected, got {seen:?}") };
    assert!(user.contains("===\nold text\n===") && user.contains("<before>Dear team, </before>"), "{user}");
    assert_eq!(counts(&r), (1, 2), "the second reading was tried");
    let row = history_of(&r.store, 1).await.remove(0);
    assert_eq!(row.source.as_deref(), Some("old text"));
}

#[tokio::test]
async fn a_chord_abort_drops_the_recording_its_press_started_and_never_one_the_press_only_ended() {
    // A key right after a lone modifier that started a dictation: that was typing.
    let r = simple_rig("x");
    r.h.send(Command::KeyDown);
    wait_for(&r.h, |s| matches!(s, HudState::Listening { .. })).await;
    r.h.send(Command::ChordAbort);
    wait_for(&r.h, |s| *s == HudState::Hidden).await;
    assert_eq!(r.asr.calls(), 0);
    assert!(r.sink.delivered.lock().unwrap().is_empty());

    // The same for a command the combination started; nothing is kept of it.
    let r = command_rig_in(RecordMode::Toggle, Some("teh text"), "the text");
    r.h.send(Command::CommandKeyDown);
    wait_for(&r.h, |s| matches!(s, HudState::Listening { .. })).await;
    r.h.send(Command::ChordAbort);
    wait_for(&r.h, |s| *s == HudState::Hidden).await;
    settle().await;
    assert!(r.store.list_history(&HistoryFilter::default()).unwrap().is_empty());

    // A run that was listening before the press was finished by it, so the abort has nothing to drop.
    let r = rig(
        MockTranscriber::new("x").with_delay(Duration::from_secs(30)),
        MockTextModel::default(),
        RigOptions::default(),
    );
    r.h.send(Command::KeyDown);
    wait_for(&r.h, |s| matches!(s, HudState::Listening { .. })).await;
    r.h.send(Command::KeyDown);
    r.h.send(Command::ChordAbort);
    r.h.send(Command::KeyToCommand);
    settle().await;
    assert_eq!(*r.h.hud().borrow(), HudState::Transcribing, "not cancelled, not turned into a command");
    assert_eq!(r.h.run_kind(), RunKind::Dictation);
    r.h.send(Command::Stop);
    wait_for(&r.h, |s| *s == HudState::Hidden).await;
}

#[tokio::test]
async fn in_hold_mode_a_command_started_with_the_modifier_first_ends_on_release() {
    let r = command_rig_in(RecordMode::Hold, Some("teh text"), "the text");
    r.h.send(Command::KeyDown);
    wait_for(&r.h, |s| matches!(s, HudState::Listening { mode: RecordMode::Hold })).await;
    r.h.send(Command::KeyToCommand);
    wait_for_run_kind(&r, RunKind::Command).await;
    settle().await;
    assert_eq!(*r.h.hud().borrow(), HudState::Listening { mode: RecordMode::Hold });
    r.h.send(Command::CommandKeyUp);
    wait_for(&r.h, |s| *s == HudState::Replaced).await;
    assert_eq!(*r.replaced.lock().unwrap(), ["the text"]);
    assert_eq!(counts(&r), (1, 2));
}

#[tokio::test]
async fn in_hold_mode_only_the_originating_release_ends_a_recording_but_either_press_ends_it() {
    let r = command_rig_in(RecordMode::Hold, Some("teh text"), "the text");
    r.h.send(Command::CommandKeyDown);
    wait_for(&r.h, |s| matches!(s, HudState::Listening { mode: RecordMode::Hold })).await;
    r.h.send(Command::KeyUp);
    settle().await;
    assert!(matches!(*r.h.hud().borrow(), HudState::Listening { .. }));
    r.h.send(Command::KeyDown);
    wait_for(&r.h, |s| *s == HudState::Replaced).await;

    let r = rig(
        MockTranscriber::new("hi"),
        MockTextModel::default(),
        RigOptions { mode: RecordMode::Hold, ..Default::default() },
    );
    r.h.send(Command::KeyDown);
    wait_for(&r.h, |s| matches!(s, HudState::Listening { .. })).await;
    r.h.send(Command::CommandKeyUp);
    settle().await;
    assert!(matches!(*r.h.hud().borrow(), HudState::Listening { .. }));
    r.h.send(Command::CommandKeyDown);
    wait_for(&r.h, |s| *s == HudState::Inserted).await;
}

#[tokio::test]
async fn escape_cancels_a_listening_command_in_both_modes_and_leaves_nothing_behind() {
    for mode in [RecordMode::Toggle, RecordMode::Hold] {
        let r = command_rig_in(mode, Some("teh text"), "the text");
        r.h.send(Command::CommandKeyDown);
        wait_for(&r.h, |s| matches!(s, HudState::Listening { .. })).await;
        r.h.send(Command::Cancel);
        wait_for(&r.h, |s| *s == HudState::Hidden).await;
        settle().await;
        assert_eq!(r.asr.calls(), 0);
        assert!(r.replaced.lock().unwrap().is_empty());
        assert!(r.store.list_history(&HistoryFilter::default()).unwrap().is_empty());
    }
}

#[tokio::test]
async fn a_command_handed_over_to_the_dictation_shortcut_finishes_as_a_dictation() {
    let r = command_rig_in(RecordMode::Toggle, Some("teh text"), "the text");
    r.h.send(Command::CommandKeyDown);
    wait_for(&r.h, |s| matches!(s, HudState::Listening { .. })).await;
    assert_eq!(r.h.run_kind(), RunKind::Command);
    r.h.send(Command::CommandToKey);
    wait_for_run_kind(&r, RunKind::Dictation).await;
    r.h.send(Command::KeyUp);
    r.h.send(Command::KeyDown);
    wait_for(&r.h, |s| *s == HudState::Inserted).await;
    assert_eq!(r.sink.delivered.lock().unwrap().len(), 1);
    assert!(r.replaced.lock().unwrap().is_empty());
}

#[tokio::test]
async fn handover_and_chord_messages_without_a_recording_do_nothing() {
    let r = command_rig_in(RecordMode::Toggle, Some("teh text"), "the text");
    press(&r, &[Command::KeyToCommand, Command::CommandToKey, Command::ChordAbort]);
    settle().await;
    assert_eq!(*r.h.hud().borrow(), HudState::Hidden);
    assert_eq!(counts(&r), (0, 0));
}

fn speech(secs: f32) -> Vec<f32> {
    (0..(secs * 16_000.) as usize).map(|i| (i as f32 * 0.05).sin() * 0.3).collect()
}

fn silence(secs: f32) -> Vec<f32> {
    vec![0.0; (secs * 16_000.) as usize]
}

/// What the user says next: the audio reaches the recording's live buffer.
fn say(r: &Rig, audio: &[Vec<f32>]) {
    r.live.lock().unwrap().extend(audio.concat());
}

fn said(r: &Rig) -> usize {
    r.live.lock().unwrap().len()
}

/// Lets virtual time run, so the recognition polls the recording, until `ready`.
async fn wait_polled(mut ready: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(60), async {
        while !ready() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("timed out waiting for the recognition while recording");
}

/// Records two spans that are recognized while the user speaks, then a short tail; returns the span lengths.
async fn dictate_two_spans_and_a_tail(r: &Rig, asr: &SpanAsr) -> (usize, usize) {
    r.h.send(Command::KeyDown);
    wait_for(&r.h, |s| matches!(s, HudState::Listening { .. })).await;
    say(r, &[speech(5.0), silence(1.0)]);
    wait_polled(|| asr.heard().len() == 1).await;
    say(r, &[speech(5.0), silence(1.0)]);
    wait_polled(|| asr.heard().len() == 2).await;
    say(r, &[speech(2.0)]);
    settle().await;
    let heard = asr.heard();
    (heard[0], heard[1])
}

#[tokio::test(start_paused = true)]
async fn spans_recognized_while_speaking_join_the_tail_for_one_polish_and_history_keeps_the_whole_clip() {
    let asr =
        SpanAsr::new("and the tail", [SpanReply::Text("First part.", None), SpanReply::Text("Second part,", None)]);
    let spy = Arc::new(SpyTextModel::default());
    let r = rig(MockTranscriber::new("unused"), spy.clone(), streaming(&asr));
    let (first, second) = dictate_two_spans_and_a_tail(&r, &asr).await;
    let total = said(&r);
    r.h.send(Command::Finish);
    wait_for(&r.h, |s| *s == HudState::Inserted).await;

    let heard = asr.heard();
    assert_eq!(heard.len(), 3, "two spans while recording, then only the tail: {heard:?}");
    assert_eq!(first + second + heard[2], total, "the spans and the tail hold every sample once");
    assert!(first >= 4 * 16_000 && heard[2] >= 2 * 16_000);
    let seen = spy.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1, "one polish over the whole transcript");
    assert_eq!(crate::prompts::unfenced(&seen[0].1), "First part. Second part, and the tail");
    assert_eq!(*r.sink.delivered.lock().unwrap(), ["result"]);
    assert_eq!(r.detectors.load(Ordering::SeqCst), 1);

    let h = history_of(&r.store, 1).await;
    assert_eq!((h[0].kind, h[0].raw.as_str()), (HistoryKind::Dictation, "First part. Second part, and the tail"));
    assert_eq!(h[0].duration_ms, total as u64 * 1000 / 16_000, "history keeps the whole recording");
    let path = h[0].audio_path.clone().expect("the audio is saved");
    let saved = AudioClip::from_wav(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(saved.samples.len(), total);
}

#[tokio::test(start_paused = true)]
async fn a_bluetooth_lead_in_trimmed_at_the_stop_drops_no_words_after_the_spans_recognized_early() {
    // AirPods open with digital zeros, which the recorder trims from the stopped clip but which the live buffer the
    // spans were cut in still holds.
    let lead_in = silence(0.4);
    let asr =
        SpanAsr::new("and the tail", [SpanReply::Text("First part.", None), SpanReply::Text("Second part,", None)]);
    let r = rig(
        MockTranscriber::new("unused"),
        MockTextModel::default(),
        RigOptions { lead_trimmed: lead_in.len(), ..streaming(&asr) },
    );
    r.h.send(Command::KeyDown);
    wait_for(&r.h, |s| matches!(s, HudState::Listening { .. })).await;
    say(&r, &[lead_in.clone(), speech(5.0), silence(1.0)]);
    wait_polled(|| asr.heard().len() == 1).await;
    say(&r, &[speech(5.0), silence(1.0)]);
    wait_polled(|| asr.heard().len() == 2).await;
    say(&r, &[speech(2.0)]);
    settle().await;
    let total = said(&r);
    r.h.send(Command::Finish);
    wait_for(&r.h, |s| *s == HudState::Inserted).await;

    let heard = asr.heard();
    assert_eq!(heard.len(), 3, "two spans while recording, then only the tail: {heard:?}");
    assert_eq!(heard[0] + heard[1] + heard[2], total, "the tail starts where the spans ended, not a lead-in later");
    let h = history_of(&r.store, 1).await;
    assert_eq!(h[0].raw, "First part. Second part, and the tail");
    assert_eq!(h[0].duration_ms, (total - lead_in.len()) as u64 * 1000 / 16_000, "the trimmed clip is kept");
}

#[tokio::test(start_paused = true)]
async fn a_press_handed_over_or_typed_within_the_chord_window_never_starts_recognition() {
    let asr = SpanAsr::new("make it shorter", []);
    let r = rig(MockTranscriber::new("unused"), MockTextModel::default(), streaming(&asr));
    for (after, end) in [(CHORD_HOLD, Command::KeyToCommand), (Duration::from_millis(400), Command::ChordAbort)] {
        r.h.send(Command::KeyDown);
        wait_for(&r.h, |s| matches!(s, HudState::Listening { .. })).await;
        say(&r, &[speech(5.0), silence(1.0)]);
        tokio::time::sleep(after).await;
        let ended = format!("{end:?}");
        r.h.send(end);
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert!(asr.heard().is_empty(), "nothing is recognized while recording after {ended}");
        r.h.send(Command::Cancel);
        wait_for(&r.h, |s| *s == HudState::Hidden).await;
    }
    assert_eq!(r.detectors.load(Ordering::SeqCst), 0, "recognition never started");
}

#[tokio::test(start_paused = true)]
async fn cancelling_drops_a_span_in_progress_and_keeps_the_recording_as_cancelled() {
    let asr = SpanAsr::new("x", [SpanReply::Hangs]);
    let r = rig(MockTranscriber::new("unused"), MockTextModel::default(), streaming(&asr));
    r.h.send(Command::KeyDown);
    wait_for(&r.h, |s| matches!(s, HudState::Listening { .. })).await;
    say(&r, &[speech(5.0), silence(1.0)]);
    wait_polled(|| asr.hanging.load(Ordering::SeqCst) == 1).await;
    r.h.send(Command::Cancel);
    wait_for(&r.h, |s| *s == HudState::Hidden).await;
    settle().await;
    assert_eq!(asr.hanging.load(Ordering::SeqCst), 0, "the span in progress was dropped");
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(asr.heard().len(), 1, "nothing more is recognized");
    let h = history_of(&r.store, 1).await;
    assert_eq!(h[0].kind, HistoryKind::Cancelled);
    assert!(r.sink.delivered.lock().unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn finishing_while_a_span_is_recognized_leaves_its_audio_to_the_tail() {
    let asr = SpanAsr::new("the tail", [SpanReply::Text("First.", None), SpanReply::Hangs]);
    let r = rig(MockTranscriber::new("unused"), MockTextModel::default(), streaming(&asr));
    r.h.send(Command::KeyDown);
    wait_for(&r.h, |s| matches!(s, HudState::Listening { .. })).await;
    say(&r, &[speech(5.0), silence(1.0)]);
    wait_polled(|| asr.heard().len() == 1).await;
    say(&r, &[speech(5.0), silence(1.0)]);
    wait_polled(|| asr.hanging.load(Ordering::SeqCst) == 1).await;
    let total = said(&r);
    r.h.send(Command::Finish);
    wait_for(&r.h, |s| *s == HudState::Inserted).await;
    let heard = asr.heard();
    assert_eq!(heard.len(), 3, "{heard:?}");
    assert_eq!(heard[0] + heard[2], total, "the tail starts where the last kept span ended");
    assert_eq!(asr.hanging.load(Ordering::SeqCst), 0);
    assert_eq!(history_of(&r.store, 1).await[0].raw, "First. the tail");
}

#[tokio::test(start_paused = true)]
async fn the_recording_limit_processes_a_recording_with_spans_recognized_early() {
    let asr =
        SpanAsr::new("unused", [SpanReply::Text("Everything I said.", None), SpanReply::Fails(ErrorKind::NoSpeech)]);
    let r = rig(MockTranscriber::new("unused"), MockTextModel::default(), streaming(&asr));
    r.h.send(Command::KeyDown);
    wait_for(&r.h, |s| matches!(s, HudState::Listening { .. })).await;
    say(&r, &[speech(5.0), silence(1.0)]);
    wait_polled(|| asr.heard().len() == 1).await;
    // The limit fires while this sleeps, and the run is over by the time it ends.
    tokio::time::sleep(MAX_RECORDING_DURATION).await;
    assert_eq!(r.sink.delivered.lock().unwrap().len(), 1);
    assert_eq!(asr.heard().len(), 2, "the silent tail is still asked about, and nothing is heard in it");
    let h = history_of(&r.store, 1).await;
    assert_eq!((h[0].kind, h[0].raw.as_str()), (HistoryKind::Dictation, "Everything I said."));
}

#[tokio::test(start_paused = true)]
async fn a_quiet_last_phrase_after_a_span_recognized_early_is_still_recognized() {
    let asr = SpanAsr::new("and a whispered ending", [SpanReply::Text("First part.", None)]);
    let r = rig(MockTranscriber::new("unused"), MockTextModel::default(), streaming(&asr));
    r.h.send(Command::KeyDown);
    wait_for(&r.h, |s| matches!(s, HudState::Listening { .. })).await;
    say(&r, &[speech(5.0), silence(1.0)]);
    wait_polled(|| asr.heard().len() == 1).await;
    // Below the silence gate on its own: rms and peak 0.002.
    let whisper = vec![0.002; 16_000];
    assert!(AudioClip::new(whisper.clone()).is_effectively_silent());
    say(&r, &[whisper]);
    let total = said(&r);
    r.h.send(Command::Finish);
    wait_for(&r.h, |s| *s == HudState::Inserted).await;
    let heard = asr.heard();
    assert_eq!((heard.len(), heard[0] + heard[1]), (2, total), "the quiet tail is sent: {heard:?}");
    assert_eq!(history_of(&r.store, 1).await[0].raw, "First part. and a whispered ending");
}

#[tokio::test(start_paused = true)]
async fn a_span_or_tail_the_engine_fails_on_falls_back_to_the_whole_clip() {
    let span_fails = SpanAsr::new("the whole clip", [SpanReply::Fails(ErrorKind::Network)]);
    let tail_fails = SpanAsr::new(
        "the whole clip",
        [SpanReply::Text("First.", None), SpanReply::Text("Second.", None), SpanReply::Fails(ErrorKind::Timeout)],
    );
    for (asr, recognized_early) in [(span_fails, 1), (tail_fails, 2)] {
        let r = rig(MockTranscriber::new("unused"), MockTextModel::default(), streaming(&asr));
        r.h.send(Command::KeyDown);
        wait_for(&r.h, |s| matches!(s, HudState::Listening { .. })).await;
        say(&r, &[speech(5.0), silence(1.0)]);
        wait_polled(|| asr.heard().len() == 1).await;
        say(&r, &[speech(5.0), silence(1.0)]);
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert_eq!(asr.heard().len(), recognized_early, "a failed span stops the recognition while recording");
        say(&r, &[speech(1.0)]);
        let total = said(&r);
        r.h.send(Command::Finish);
        wait_for(&r.h, |s| *s == HudState::Inserted).await;
        assert_eq!(asr.heard().last(), Some(&total), "the last request is the whole clip");
        let h = history_of(&r.store, 1).await;
        assert_eq!((h[0].kind, h[0].raw.as_str()), (HistoryKind::Dictation, "the whole clip"));
    }
}

#[tokio::test(start_paused = true)]
async fn the_language_of_the_whole_transcript_is_not_decided_by_a_short_span() {
    let asr = SpanAsr::new(
        "unused",
        [SpanReply::Text("明日の会議の資料を共有します。", Some("ja")), SpanReply::Text("OK", Some("en"))],
    );
    let r = rig(MockTranscriber::new("unused"), MockTextModel::default(), streaming(&asr));
    r.h.send(Command::KeyDown);
    wait_for(&r.h, |s| matches!(s, HudState::Listening { .. })).await;
    say(&r, &[speech(5.0), silence(1.0)]);
    wait_polled(|| asr.heard().len() == 1).await;
    say(&r, &[speech(1.0)]);
    r.h.send(Command::Finish);
    wait_for(&r.h, |s| *s == HudState::Inserted).await;
    assert_eq!(asr.heard().len(), 2);
    let h = history_of(&r.store, 1).await;
    assert_eq!((h[0].raw.as_str(), h[0].lang.as_str()), ("明日の会議の資料を共有します。OK", "ja"));
}

#[tokio::test(start_paused = true)]
async fn without_a_detector_a_live_buffer_or_a_running_local_engine_the_whole_clip_is_recognized_at_the_end() {
    let (meeting_tx, meeting) = tokio::sync::watch::channel(crate::transcription::TranscriptionStatus::default());
    meeting_tx.send_modify(|status| status.state = crate::transcription::SessionState::Starting);
    type Adjust = fn(RigOptions) -> RigOptions;
    let gates: [(&str, Adjust); 5] = [
        ("no detector", |o| RigOptions { detectors: false, ..o }),
        ("no live buffer", |o| RigOptions { tap: false, ..o }),
        ("model loading", |o| RigOptions { asr_status: Some(EngineStatus::Loading), ..o }),
        ("cloud speech", |o| RigOptions { asr_status: Some(EngineStatus::Remote), ..o }),
        ("meeting", |o| o),
    ];
    for (gate, options) in gates {
        let asr = SpanAsr::new("all at once", []);
        let mut base = streaming(&asr);
        if gate == "meeting" {
            base.meeting = Some(meeting.clone());
        }
        let r = rig(MockTranscriber::new("unused"), MockTextModel::default(), options(base));
        if gate == "cloud speech" {
            r.config.update(|c| c.asr.source = Source::Provider).unwrap();
        }
        r.h.send(Command::KeyDown);
        wait_for(&r.h, |s| matches!(s, HudState::Listening { .. })).await;
        say(&r, &[speech(5.0), silence(1.0), speech(5.0), silence(1.0)]);
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert!(asr.heard().is_empty(), "{gate}: nothing is recognized while recording");
        r.h.send(Command::Finish);
        wait_for(&r.h, |s| *s == HudState::Inserted).await;
        // Without a live buffer the recorder hands over its fixed second of audio.
        let whole = if gate == "no live buffer" { 16_000 } else { 12 * 16_000 };
        assert_eq!(asr.heard(), [whole], "{gate}: the whole clip in one request");
        assert_eq!(r.detectors.load(Ordering::SeqCst), 0, "{gate}");
    }
}

fn cursor_at(before: &str) -> Option<Surrounding> {
    Some(Surrounding::Around { before: before.into(), after: " Thanks.".into() })
}

fn context_rig(asr: MockTranscriber, contexts: Vec<Option<Surrounding>>) -> (Rig, Arc<SpyTextModel>) {
    let spy = Arc::new(SpyTextModel::default());
    let options = RigOptions { cursor_contexts: contexts, ..Default::default() };
    (rig(asr, spy.clone(), options), spy)
}

/// Reads run on the blocking pool in any order and take the texts of the rig in the order they run, so a test with
/// several of them lets each one take its text before the next one starts.
async fn reads_started(r: &Rig, count: usize) {
    wait_until(|| r.cursor_reads.load(Ordering::SeqCst) == count).await;
}

fn polish_turns(spy: &SpyTextModel) -> Vec<String> {
    spy.seen.lock().unwrap().iter().map(|(_, user)| user.clone()).collect()
}

#[tokio::test]
async fn a_dictation_gives_polish_the_cursor_context_and_never_stores_it() {
    let (r, spy) = context_rig(MockTranscriber::new("see you at noon"), vec![cursor_at("Hi Sam, ")]);
    r.h.send(Command::KeyDown);
    wait_for(&r.h, |s| matches!(s, HudState::Listening { .. })).await;
    r.h.send(Command::KeyDown);
    wait_for(&r.h, |s| *s == HudState::Inserted).await;
    let turns = polish_turns(&spy);
    assert_eq!(turns.len(), 1);
    assert!(turns[0].starts_with("<surrounding_text><before>Hi Sam, </before><after> Thanks.</after>"), "{}", turns[0]);
    assert!(spy.seen.lock().unwrap()[0].0.contains("#Context#"), "the context rule is part of the system prompt");
    let rows = history_of(&r.store, 1).await;
    assert_eq!(rows[0].source, None, "the cursor context is not stored");
    assert_eq!((rows[0].raw.as_str(), rows[0].polished.as_deref()), ("see you at noon", Some("result")));
    assert_eq!(r.cursor_reads.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_cancelled_or_handed_over_recording_drops_its_cursor_context() {
    let contexts = vec![cursor_at("Cancelled "), cursor_at("Kept "), cursor_at("Command "), cursor_at("Back ")];
    let (r, spy) = context_rig(MockTranscriber::new("see you at noon"), contexts);
    r.h.send(Command::KeyDown);
    wait_for(&r.h, |s| matches!(s, HudState::Listening { .. })).await;
    reads_started(&r, 1).await;
    r.h.send(Command::Cancel);
    wait_for(&r.h, |s| *s == HudState::Hidden).await;
    r.h.send(Command::KeyDown);
    wait_for(&r.h, |s| matches!(s, HudState::Listening { .. })).await;
    reads_started(&r, 2).await;
    r.h.send(Command::KeyDown);
    wait_for(&r.h, |s| *s == HudState::Inserted).await;
    let turns = polish_turns(&spy);
    assert!(turns[0].contains("Kept ") && !turns[0].contains("Cancelled "), "{}", turns[0]);
    wait_for(&r.h, |s| *s == HudState::Hidden).await;

    // Into a command and back: the read of the first dictation is dropped and the second one reads again.
    r.h.send(Command::KeyDown);
    wait_for(&r.h, |s| matches!(s, HudState::Listening { .. })).await;
    reads_started(&r, 3).await;
    r.h.send(Command::KeyToCommand);
    wait_for_run_kind(&r, RunKind::Command).await;
    r.h.send(Command::CommandToKey);
    wait_for_run_kind(&r, RunKind::Dictation).await;
    reads_started(&r, 4).await;
    r.h.send(Command::KeyDown);
    wait_for(&r.h, |s| *s == HudState::Inserted).await;
    let turns = polish_turns(&spy);
    assert_eq!(turns.len(), 2);
    assert!(turns[1].contains("Back ") && !turns[1].contains("Command "), "{}", turns[1]);
    assert_eq!(r.cursor_reads.load(Ordering::SeqCst), 4);
}

#[tokio::test]
async fn a_retry_and_a_dictation_without_polish_read_no_cursor_context() {
    let (r, spy) = context_rig(MockTranscriber::new("again").script([Err(ErrorKind::Network)]), vec![cursor_at("Hi ")]);
    r.h.send(Command::KeyDown);
    r.h.send(Command::Finish);
    wait_for(&r.h, |s| matches!(s, HudState::Error { .. })).await;
    r.h.send(Command::Retry);
    wait_for(&r.h, |s| *s == HudState::Inserted).await;
    let turns = polish_turns(&spy);
    assert_eq!(turns.len(), 1);
    assert!(!turns[0].contains("<surrounding_text>"), "a retry polishes without the context: {}", turns[0]);
    assert_eq!(r.cursor_reads.load(Ordering::SeqCst), 1);

    let options = RigOptions { polish_off: true, cursor_contexts: vec![cursor_at("Hi ")], ..Default::default() };
    let r = rig(MockTranscriber::new("hello"), MockTextModel::default(), options);
    r.h.send(Command::KeyDown);
    wait_for(&r.h, |s| matches!(s, HudState::Listening { .. })).await;
    r.h.send(Command::KeyDown);
    wait_for(&r.h, |s| *s == HudState::Inserted).await;
    assert_eq!(r.cursor_reads.load(Ordering::SeqCst), 0);
}

fn use_cloud_text_model(r: &Rig, cursor_text: bool) {
    let edit = |c: &mut Config| {
        c.text_model.source = Source::Provider;
        c.general.cursor_text_to_cloud = cursor_text;
    };
    r.config.update(edit).unwrap();
}

#[tokio::test]
async fn a_cloud_polish_gets_the_cursor_context_only_when_the_user_allows_it() {
    for allowed in [false, true] {
        let (r, spy) = context_rig(MockTranscriber::new("see you at noon"), vec![cursor_at("Hi Sam, ")]);
        use_cloud_text_model(&r, allowed);
        r.h.send(Command::KeyDown);
        wait_for(&r.h, |s| matches!(s, HudState::Listening { .. })).await;
        r.h.send(Command::KeyDown);
        wait_for(&r.h, |s| *s == HudState::Inserted).await;
        let turns = polish_turns(&spy);
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].contains("Hi Sam"), allowed, "{}", turns[0]);
        assert_eq!(r.cursor_reads.load(Ordering::SeqCst), usize::from(allowed), "switched off, it is not even read");
    }
}

#[tokio::test]
async fn cursor_context_read_for_a_local_model_never_reaches_a_cloud_one_chosen_while_speaking() {
    let (r, spy) = context_rig(MockTranscriber::new("see you at noon"), vec![cursor_at("Hi Sam, ")]);
    r.h.send(Command::KeyDown);
    wait_for(&r.h, |s| matches!(s, HudState::Listening { .. })).await;
    use_cloud_text_model(&r, false);
    r.h.send(Command::KeyDown);
    wait_for(&r.h, |s| *s == HudState::Inserted).await;
    assert_eq!(r.cursor_reads.load(Ordering::SeqCst), 1);
    let turns = polish_turns(&spy);
    assert_eq!(turns.len(), 1);
    assert!(!turns[0].contains("<surrounding_text>") && !turns[0].contains("Hi Sam"), "{}", turns[0]);
}

#[tokio::test]
async fn a_cloud_command_gets_only_the_instruction_and_the_selection_unless_the_user_allows_more() {
    for allowed in [false, true] {
        let (r, spy) = spy_rig(Some("the plan"), around(), Intent::Rewrite);
        use_cloud_text_model(&r, allowed);
        speak_command(&r).await;
        wait_for(&r.h, |s| *s == HudState::Replaced).await;
        let seen = spy.seen.lock().unwrap().clone();
        let [(system, user)] = seen.as_slice() else { panic!("one tool request expected, got {seen:?}") };
        let plain = "===\nthe plan\n===\n<instruction>make it shorter</instruction>";
        assert_eq!(user == plain, !allowed, "{user}");
        assert_eq!(system.contains("#Context#"), allowed, "{system}");
        assert_eq!(user.contains("Dear team"), allowed, "{user}");
        let asked = r.surrounding_asked.lock().unwrap().clone();
        assert_eq!(asked, [allowed; 2], "both readings, at the press and at the end of the recording");
    }
}

#[tokio::test]
async fn text_around_a_selection_read_for_a_local_model_never_reaches_a_cloud_one_chosen_later() {
    let (r, spy) = spy_rig(None, around(), Intent::Translate);
    speak_command(&r).await;
    wait_for(&r.h, |s| *s == HudState::NeedsText).await;
    use_cloud_text_model(&r, false);
    r.h.send(Command::SubmitText("hello".into()));
    wait_for(&r.h, |s| *s == HudState::Inserted).await;
    let seen = spy.seen.lock().unwrap().clone();
    let [(_, user)] = seen.as_slice() else { panic!("one tool request expected, got {seen:?}") };
    assert!(user.contains("===\nhello\n===") && !user.contains("Dear team"), "{user}");
}

mod chord_hold;
mod read_back;
