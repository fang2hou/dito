//! Agents start and stop meeting recordings (`design:hud/agent-confirm/recording`). The user allows every start with a
//! click, and Dito refuses what cannot be recorded before it asks.

use std::time::Duration;

use dito_agent::Permission;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::time::{Instant, timeout_at};
use tokio_util::sync::CancellationToken;

use super::Deps;
use super::access::{Outcome, shown_text};
use super::confirm::NotChanged;
use super::consequence::{Consequence, speech_model_host, text_model_host};
use crate::config::{Config, Source};
use crate::health::EngineStatus;
use crate::transcription::{NotStarted, NotStopped, Readiness, SessionState, Sources};

/// Agents stop waiting for a tool after 60 seconds.
const LIMIT: Duration = Duration::from_secs(55);
const MAX_TITLE: usize = 200;

/// A recording as the settings of the user make it. An agent can only give it a title.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recording {
    pub sources: Sources,
    pub speech_model: SpeechModel,
    pub title: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpeechModel {
    /// The id of the model.
    Local(String),
    /// A name to show.
    Cloud(String),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Wanted {
    title: Option<String>,
}

impl Recording {
    pub fn of(cfg: &Config, title: Option<String>) -> Self {
        let speech_model = match cfg.asr.source {
            Source::Local => SpeechModel::Local(cfg.asr.local_model.clone()),
            Source::Provider => SpeechModel::Cloud(cfg.asr.speech_configurations().active_model().to_owned()),
        };
        Self { sources: cfg.transcription.sources(), speech_model, title }
    }

    /// Everything that leaves the Mac, each on a line of its own even when it goes to one server, and what the user owes
    /// the others in the meeting.
    pub(super) fn consequences(&self, cfg: &Config) -> Vec<Consequence> {
        let audio = cfg.asr.source == Source::Provider;
        let text = cfg.polish.enabled && cfg.text_model.source == Source::Provider;
        let mut found = Vec::new();
        found.extend(audio.then(|| Consequence::SendsAudio { host: speech_model_host(cfg) }));
        found.extend(text.then(|| Consequence::SendsText { host: text_model_host(cfg) }));
        found.extend(self.sources.system.then_some(Consequence::RecordsOthers));
        found
    }
}

/// Why there is nothing to ask the user about.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
enum Obstacle {
    #[error("A meeting is already being recorded. Nothing was started.")]
    Running,
    #[error("Dito is still writing down the last meeting. Nothing was recorded; try again in a moment.")]
    Finishing,
    #[error(
        "macOS does not let Dito record {0} yet. Nothing was recorded. Dito does not ask for this on an agent's request: \
         the user allows it on the meeting page of Dito."
    )]
    NoPermission(&'static str),
    #[error(
        "The model that finds speech is not installed. Nothing was recorded. The user installs it on the meeting page of \
         Dito."
    )]
    NoVoiceDetector,
    #[error("The speech model Dito is set to is not installed. Nothing was recorded. The user installs it in Dito.")]
    NoSpeechModel,
    #[error("The speech model Dito is set to could not be loaded. Nothing was recorded. The user sees why in Dito.")]
    SpeechModelFailed,
    #[error("The cloud speech model Dito is set to cannot be used: {0}. Nothing was recorded.")]
    NoCloudModel(String),
}

impl Obstacle {
    fn outcome(&self) -> Outcome {
        match self {
            Self::Running | Self::Finishing => Outcome::Busy,
            _ => Outcome::Refused,
        }
    }

    fn of(readiness: Readiness) -> Option<Self> {
        let missing = |permission| permission != Permission::Granted;
        match (missing(readiness.microphone), missing(readiness.system_audio)) {
            (true, true) => Some(Self::NoPermission("the microphone and the audio of the Mac")),
            (true, false) => Some(Self::NoPermission("the microphone")),
            (false, true) => Some(Self::NoPermission("the audio of the Mac")),
            (false, false) => (!readiness.voice_detector).then_some(Self::NoVoiceDetector),
        }
    }
}

/// A local model that is not running is no obstacle: it is loaded, as when the user starts the recording.
async fn obstacle(deps: &Deps, cfg: &Config) -> Option<Obstacle> {
    match deps.recordings.session().status().state {
        SessionState::Idle => {}
        SessionState::Finishing { .. } => return Some(Obstacle::Finishing),
        SessionState::Starting | SessionState::Recording { .. } => return Some(Obstacle::Running),
    }
    if let Some(missing) = Obstacle::of(deps.recordings.readiness()) {
        return Some(missing);
    }
    match cfg.asr.source {
        Source::Local => match deps.local.status(&cfg.asr.local_model) {
            EngineStatus::NotInstalled => Some(Obstacle::NoSpeechModel),
            EngineStatus::Failed(_) => Some(Obstacle::SpeechModelFailed),
            _ => None,
        },
        Source::Provider => deps.models.transcriber(cfg).await.err().map(|e| Obstacle::NoCloudModel(e.message)),
    }
}

/// Answers once the audio is open, or before the agent stops waiting.
pub(super) async fn start(
    deps: &Deps,
    wanted: Wanted,
    agent: &str,
    left: &CancellationToken,
) -> (Result<Value, String>, Outcome) {
    let asked = Instant::now();
    let title = wanted.title.map(|title| shown_text(&title)).filter(|title| !title.is_empty());
    if title.as_ref().is_some_and(|title| title.chars().count() > MAX_TITLE) {
        let reason = format!("A title has at most {MAX_TITLE} characters. Nothing was recorded.");
        return (Err(reason), Outcome::Refused);
    }
    let cfg = deps.cfg.get();
    if let Some(obstacle) = obstacle(deps, &cfg).await {
        return (Err(obstacle.to_string()), obstacle.outcome());
    }
    let recording = Recording::of(&cfg, title);
    let refused = |why: NotChanged| (Err(not_recorded(why).to_owned()), why.into());
    let started = match deps.confirmations.ask_to_record(agent.to_owned(), recording, left.clone()).await {
        Ok(started) => started,
        Err(why) => return refused(why),
    };
    let done = Outcome::Done { count: None };
    let Ok(started) = timeout_at(asked + LIMIT, started).await else {
        let note =
            "The user allowed the recording. Dito is still loading the speech model; status shows when it records.";
        return (Ok(json!({ "state": "starting", "note": note })), done);
    };
    let started = match started.unwrap_or(Ok(Err(NotStarted::Stopped))) {
        Ok(started) => started,
        Err(why) => return refused(why),
    };
    match started {
        Ok(id) => (Ok(json!({ "state": "recording", "meeting": id })), done),
        Err(NotStarted::Running) => (Err(Obstacle::Running.to_string()), Outcome::Busy),
        Err(NotStarted::Stopped) => {
            (Err("The user stopped the recording before it began.".to_owned()), Outcome::Cancelled)
        }
        Err(NotStarted::NotReady(readiness)) => {
            let missing = Obstacle::of(readiness).unwrap_or(Obstacle::NoVoiceDetector);
            (Err(missing.to_string()), missing.outcome())
        }
        Err(NotStarted::Failed(reason)) => (
            Err(format!("The recording could not start, so nothing was recorded. Dito says: {reason}")),
            Outcome::Refused,
        ),
    }
}

pub(super) async fn stop(deps: &Deps, agent: &str) -> (Result<Value, String>, Outcome) {
    let (reason, outcome) = match deps.recordings.session().stop_for_agent().await {
        Ok(id) => {
            deps.confirmations.show_stopped(agent.to_owned());
            let note = "The meeting is saved. Dito may still be writing down its last words.";
            return (Ok(json!({ "meeting": id, "note": note })), Outcome::Done { count: None });
        }
        Err(NotStopped::NothingRuns) => ("No meeting is being recorded.", Outcome::Refused),
        Err(NotStopped::ByUser) => {
            ("The user started or continued this recording, so only they can stop it. It goes on.", Outcome::Refused)
        }
        Err(NotStopped::Starting) => {
            ("The recording is only just starting. Nothing was stopped; try again in a moment.", Outcome::Busy)
        }
        Err(NotStopped::Finishing) => {
            ("The recording has already ended. Dito is writing down its last words.", Outcome::Busy)
        }
    };
    (Err(reason.to_owned()), outcome)
}

/// [`NotChanged`] in the words of a recording.
fn not_recorded(why: NotChanged) -> &'static str {
    match why {
        NotChanged::Refused => {
            "The user refused. Nothing was recorded, and Dito refuses every request to record for the next 10 minutes."
        }
        NotChanged::Blocked => {
            "Nothing was recorded. The user refused a recording or did not answer twice, so Dito does not ask again for up \
             to 10 minutes, whatever the title."
        }
        NotChanged::NotAllowed => "Nothing was recorded. The user turned agent access off or locked the screen.",
        NotChanged::NoAnswer => "The user did not answer within 45 seconds. Nothing was recorded.",
        NotChanged::Busy => "Dito is busy with a dictation or a command. Nothing was recorded; try again later.",
        NotChanged::AnotherWaits => {
            "Another request is waiting for the user's answer. Nothing was recorded; try again later."
        }
        NotChanged::Cancelled => "The request was cancelled. Nothing was recorded.",
        NotChanged::MeetingRuns => "The user started a meeting while Dito asked them. Nothing was started for you.",
        NotChanged::Outdated | NotChanged::UserEdits | NotChanged::NotSaved => {
            "The settings for recordings changed while the user was asked. Nothing was recorded; you can ask again."
        }
        NotChanged::NoRoom => "The user's screen has no room for the question. Nothing was recorded.",
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    use tokio::sync::watch;
    use tokio::task::JoinHandle;
    use tokio::time::{sleep, timeout};

    use super::super::tests::deps_in;
    use super::*;
    use crate::agents::{Card, Change, Confirmations, Phase, ScreenLock};
    use crate::config::{CloudAsrConfigurations, LocalTextParams, RecordMode};
    use crate::controller::{HudState, RecorderError, RunKind};
    use crate::error::{ErrorKind, ProviderError, ProviderResult};
    use crate::factory::LocalBackend;
    use crate::i18n::{Lang, Tr};
    use crate::local_api::Backend;
    use crate::provider::{Router, TextModel, Transcriber};
    use crate::transcription::silent_session::{READY, SilentSession};

    struct Local(Mutex<EngineStatus>);

    #[async_trait::async_trait]
    impl LocalBackend for Local {
        async fn transcriber(&self, _: &str) -> ProviderResult<Arc<dyn Transcriber>> {
            unreachable!("the session has engines of its own")
        }
        async fn text_model(&self, _: &str, _: &LocalTextParams) -> ProviderResult<Arc<dyn TextModel>> {
            unreachable!("the session has engines of its own")
        }
        async fn router(&self, _: &str) -> ProviderResult<Arc<dyn Router>> {
            unreachable!("nothing is routed")
        }
        fn status(&self, _: &str) -> EngineStatus {
            self.0.lock().unwrap().clone()
        }
    }

    struct NoKey;

    #[async_trait::async_trait]
    impl Backend for NoKey {
        async fn text_model(&self, _: &Config) -> ProviderResult<Arc<dyn TextModel>> {
            unreachable!("a recording asks for no text model first")
        }
        async fn transcriber(&self, _: &Config) -> ProviderResult<Arc<dyn Transcriber>> {
            Err(ProviderError::new(ErrorKind::Auth, "no API key is saved"))
        }
    }

    #[derive(Default)]
    struct Screen(AtomicBool);

    impl ScreenLock for Screen {
        fn locked(&self) -> bool {
            self.0.load(Ordering::SeqCst)
        }
    }

    type Answer = (Result<Value, String>, Outcome);

    struct Dito {
        deps: Arc<Deps>,
        silent: SilentSession,
        local: Arc<Local>,
        screen: Arc<Screen>,
        hud: watch::Sender<HudState>,
        run_kind: watch::Sender<RunKind>,
        card: watch::Receiver<Option<Card>>,
        _dir: tempfile::TempDir,
    }

    const DONE: Outcome = Outcome::Done { count: None };

    impl Dito {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let (mut deps, hud, _) = deps_in(dir.path());
            deps.cfg
                .update(|cfg| {
                    cfg.agents.enabled = true;
                    cfg.agents.rights.record_meetings = true;
                })
                .unwrap();
            let silent = SilentSession::new(deps.cfg.clone(), deps.store.clone());
            let local = Arc::new(Local(Mutex::new(EngineStatus::Stopped)));
            let (run_kind, kinds) = watch::channel(RunKind::Dictation);
            let gate = silent.gate.clone();
            let screen = Arc::new(Screen::default());
            deps.confirmations =
                Confirmations::new(deps.cfg.clone(), hud.subscribe(), kinds, screen.clone(), gate.clone());
            deps.recordings = gate;
            deps.local = local.clone();
            let card = deps.confirmations.card();
            Self { deps: Arc::new(deps), silent, local, screen, hud, run_kind, card, _dir: dir }
        }

        fn ask(&self, title: Option<&str>) -> JoinHandle<Answer> {
            let (deps, wanted) = (self.deps.clone(), Wanted { title: title.map(str::to_owned) });
            tokio::spawn(async move { start(&deps, wanted, "asking", &CancellationToken::new()).await })
        }

        async fn shows(&mut self, wanted: impl FnMut(&Option<Card>) -> bool) -> Option<Card> {
            let shown = timeout(Duration::from_secs(60), self.card.wait_for(wanted)).await;
            shown.expect("the card changes").unwrap().clone()
        }

        async fn card(&mut self) -> Card {
            self.shows(Option::is_some).await.unwrap()
        }

        async fn card_gone(&mut self) {
            self.shows(Option::is_none).await;
        }

        /// The phase of the open card once it asks nothing any more.
        async fn outcome(&mut self) -> Phase {
            let settled = |card: &Option<Card>| {
                card.as_ref().is_some_and(|card| !matches!(card.phase, Phase::Asking { .. } | Phase::Starting))
            };
            self.shows(settled).await.unwrap().phase
        }

        async fn allowed(&mut self, title: Option<&str>) -> Answer {
            let call = self.ask(title);
            let card = self.card().await;
            self.deps.confirmations.answer(card.id, true);
            call.await.unwrap()
        }

        /// A request the user allowed, held while its model loads or its audio opens.
        async fn starts_slowly(&mut self, loading: bool) -> JoinHandle<Answer> {
            if loading {
                self.silent.loading.send_replace(true);
            } else {
                self.silent.audio.hold(true);
            }
            let call = self.ask(None);
            let card = self.card().await;
            self.deps.confirmations.answer(card.id, true);
            self.until(|state| *state == SessionState::Starting).await;
            while !loading && self.silent.audio.opened() == 0 {
                tokio::task::yield_now().await;
            }
            call
        }

        fn go_on(&self) {
            self.silent.loading.send_replace(false);
            self.silent.audio.hold(false);
        }

        fn meetings(&self) -> usize {
            self.deps.store.list_transcripts().unwrap().len()
        }

        fn untouched(&self) -> bool {
            self.silent.audio.opened() == 0 && self.meetings() == 0
        }

        async fn until(&self, reached: impl FnMut(&SessionState) -> bool) {
            let mut reached = reached;
            self.silent.session().subscribe().wait_for(|status| reached(&status.state)).await.unwrap();
        }

        async fn user_records(&self) {
            self.silent.session().start(Sources { system: false, microphone: true });
            self.until(|state| matches!(state, SessionState::Recording { .. })).await;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn nothing_is_opened_or_saved_before_the_click_and_the_card_says_what_the_settings_record() {
        let mut dito = Dito::new();
        let long = format!("Weekly\u{202e} planning\n{}", "x".repeat(150));
        let call = dito.ask(Some(&long));
        let card = dito.card().await;
        let title = format!("Weekly planning {}", "x".repeat(150));
        let cfg = dito.deps.cfg.get();
        let expected = Recording {
            sources: cfg.transcription.sources(),
            speech_model: SpeechModel::Local(cfg.asr.local_model.clone()),
            title: Some(title.clone()),
        };
        assert_eq!((card.agent.as_str(), card.change), ("asking", Change::Recording(expected)));
        sleep(Duration::from_secs(5)).await;
        assert!(dito.untouched());

        dito.deps.confirmations.answer(card.id, true);
        let (answer, outcome) = call.await.unwrap();
        let id = answer.unwrap()["meeting"].as_i64().unwrap();
        assert_eq!(outcome, DONE);
        assert_eq!(dito.silent.session().status().state.transcript_id(), Some(id));
        assert_eq!(dito.deps.store.get_transcript(id).unwrap().unwrap().summary.title, title);
        assert_eq!(dito.outcome().await, Phase::Changed);
        let shown = Instant::now();
        dito.card_gone().await;
        assert_eq!(shown.elapsed(), Duration::from_millis(1200));
    }

    #[tokio::test(start_paused = true)]
    async fn whatever_a_recording_still_needs_is_told_to_the_agent_without_a_card() {
        type Event = fn(&Dito);
        let events: [(Event, &str); 6] = [
            (
                |d| *d.silent.needs.lock().unwrap() = Readiness { microphone: Permission::Denied, ..READY },
                "record the microphone yet",
            ),
            (
                |d| *d.silent.needs.lock().unwrap() = Readiness { system_audio: Permission::NotDetermined, ..READY },
                "record the audio of the Mac yet",
            ),
            (|d| *d.silent.needs.lock().unwrap() = Readiness { voice_detector: false, ..READY }, "finds speech"),
            (|d| *d.local.0.lock().unwrap() = EngineStatus::NotInstalled, "is not installed"),
            (|d| *d.local.0.lock().unwrap() = EngineStatus::Failed("broken".into()), "could not be loaded"),
            (|d| d.deps.cfg.update(|cfg| cfg.asr.source = Source::Provider).unwrap(), "no API key is saved"),
        ];
        for (event, reason) in events {
            let mut dito = Dito::new();
            Arc::get_mut(&mut dito.deps).unwrap().models = Arc::new(NoKey);
            event(&dito);
            let (answer, outcome) = dito.ask(None).await.unwrap();
            let told = answer.unwrap_err();
            assert!(told.contains(reason), "{reason}: {told}");
            assert_eq!(outcome, Outcome::Refused, "{reason}");
            assert!(!dito.card.has_changed().unwrap() && dito.untouched(), "{reason}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_meeting_that_runs_or_is_being_finished_is_told_without_a_card() {
        let dito = Dito::new();
        dito.user_records().await;
        let (answer, outcome) = dito.ask(None).await.unwrap();
        assert_eq!((answer, outcome), (Err(Obstacle::Running.to_string()), Outcome::Busy));

        let dir = tempfile::tempdir().unwrap();
        let (deps, _hud, transcription) = deps_in(dir.path());
        transcription.send_modify(|status| status.state = SessionState::Finishing { id: 1 });
        let (answer, _) = start(&deps, Wanted { title: None }, "asking", &CancellationToken::new()).await;
        assert_eq!(answer, Err(Obstacle::Finishing.to_string()));
        assert!(!dito.card.has_changed().unwrap());
    }

    #[tokio::test(start_paused = true)]
    async fn what_the_user_changes_meanwhile_closes_the_card_and_records_nothing() {
        type Event = fn(&Dito);
        let events: [(&str, Event, Outcome); 5] = [
            ("sources", |d| d.deps.cfg.update(|c| c.transcription.microphone ^= true).unwrap(), Outcome::Cancelled),
            ("model", |d| d.deps.cfg.update(|c| c.asr.local_model = "other".into()).unwrap(), Outcome::Cancelled),
            (
                "where the text goes",
                |d| d.deps.cfg.update(|c| c.text_model = Config::dev_azure().text_model).unwrap(),
                Outcome::Cancelled,
            ),
            ("right", |d| d.deps.cfg.update(|c| c.agents.rights.record_meetings = false).unwrap(), Outcome::Refused),
            ("own meeting", |d| d.silent.session().start(Sources { system: false, microphone: true }), Outcome::Busy),
        ];
        for (name, event, expected) in events {
            let mut dito = Dito::new();
            dito.deps.cfg.update(|cfg| cfg.polish.enabled = true).unwrap();
            let call = dito.ask(None);
            dito.card().await;
            let asked = Instant::now();
            event(&dito);
            let (answer, outcome) = call.await.unwrap();
            assert!(answer.is_err(), "{name}");
            assert_eq!(outcome, expected, "{name}");
            assert_eq!(asked.elapsed(), Duration::ZERO, "{name}: at once");
            assert!(dito.card.borrow().is_none(), "{name}");
            assert!(!dito.silent.session().status().by_agent, "{name}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_refusal_counts_for_every_recording_whatever_its_title() {
        let mut dito = Dito::new();
        let call = dito.ask(Some("One"));
        let card = dito.card().await;
        dito.deps.confirmations.answer(card.id, false);
        assert_eq!(call.await.unwrap(), (Err(not_recorded(NotChanged::Refused).to_owned()), Outcome::Refused));
        for title in [Some("Two"), None] {
            let (answer, _) = dito.ask(title).await.unwrap();
            assert_eq!(answer, Err(not_recorded(NotChanged::Blocked).to_owned()));
        }
        sleep(Duration::from_secs(10 * 60)).await;
        assert_eq!(dito.allowed(None).await.1, DONE);
    }

    #[tokio::test(start_paused = true)]
    async fn audio_that_cannot_be_opened_shows_the_reason_for_four_seconds() {
        type Settings = fn(&mut Config);
        type Event = fn(&Dito);
        let only_microphone = |cfg: &mut Config| {
            cfg.transcription.system = false;
            cfg.transcription.microphone = true;
        };
        let events: [(Settings, Event, Tr); 5] = [
            (
                |_| {},
                |d| d.silent.audio.break_down(|| RecorderError::OpenTimeout),
                Tr::TranscriptionSystemAudioOpenFailed,
            ),
            (
                |_| {},
                |d| d.silent.audio.break_down(|| RecorderError::OutputHasMicrophone),
                Tr::TranscriptionOutputHasMicrophone,
            ),
            (
                only_microphone,
                |d| d.silent.audio.break_down(|| RecorderError::NoInputDevice),
                Tr::TranscriptionAudioOpenFailed,
            ),
            (
                |_| {},
                |d| *d.silent.needs.lock().unwrap() = Readiness { system_audio: Permission::Denied, ..READY },
                Tr::TranscriptionSystemAudioOpenFailed,
            ),
            (
                only_microphone,
                |d| *d.silent.needs.lock().unwrap() = Readiness { microphone: Permission::Denied, ..READY },
                Tr::TranscriptionAudioOpenFailed,
            ),
        ];
        for (sources, event, reason) in events {
            let mut dito = Dito::new();
            dito.deps.cfg.update(sources).unwrap();
            let call = dito.ask(None);
            let card = dito.card().await;
            event(&dito);
            dito.deps.confirmations.answer(card.id, true);
            let (answer, outcome) = call.await.unwrap();
            assert!(answer.is_err());
            assert_eq!(outcome, Outcome::Refused);
            let reason = dito.deps.cfg.get().general.lang().tr(reason);
            assert_eq!(dito.outcome().await, Phase::NotRecorded(reason.to_owned()));
            let shown = Instant::now();
            dito.card_gone().await;
            assert_eq!(shown.elapsed(), Duration::from_secs(4));
            assert_eq!(dito.meetings(), 0);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn what_the_user_takes_back_after_the_click_records_nothing() {
        type Event = fn(&mut Config);
        let events: [(&str, Event, NotChanged); 5] = [
            ("right", |c| c.agents.rights.record_meetings = false, NotChanged::NotAllowed),
            ("switch", |c| c.agents.enabled = false, NotChanged::NotAllowed),
            ("sources", |c| c.transcription.microphone ^= true, NotChanged::Outdated),
            ("model", |c| c.asr.local_model = "other".into(), NotChanged::Outdated),
            ("where the text goes", |c| c.text_model = Config::dev_azure().text_model, NotChanged::Outdated),
        ];
        for (name, event, why) in events {
            for loading in [true, false] {
                let mut dito = Dito::new();
                dito.deps.cfg.update(|cfg| cfg.polish.enabled = true).unwrap();
                let call = dito.starts_slowly(loading).await;
                dito.deps.cfg.update(event).unwrap();
                dito.go_on();
                assert_eq!(call.await.unwrap(), (Err(not_recorded(why).to_owned()), why.into()), "{name}");
                assert!(dito.card.borrow().is_none(), "{name}: the user did it");
                assert_eq!(dito.meetings(), 0, "{name}");
                assert_eq!(dito.silent.audio.opened(), usize::from(!loading), "{name}");
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_recording_the_user_stops_before_it_runs_leaves_no_meeting() {
        for loading in [true, false] {
            let mut dito = Dito::new();
            let call = dito.starts_slowly(loading).await;
            dito.silent.session().stop();
            for _ in 0..100 {
                tokio::task::yield_now().await;
            }
            dito.go_on();
            let (answer, outcome) = call.await.unwrap();
            assert!(answer.unwrap_err().contains("The user stopped the recording"));
            assert_eq!(outcome, Outcome::Cancelled);
            assert!(dito.card.borrow().is_none());
            assert_eq!((dito.meetings(), dito.silent.audio.opened()), (0, usize::from(!loading)));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_screen_locked_before_the_click_records_nothing_and_after_it_changes_nothing() {
        let mut dito = Dito::new();
        let call = dito.ask(None);
        let card = dito.card().await;
        // macOS does not tell when the screen gets locked, so the open card has not seen it yet.
        dito.screen.0.store(true, Ordering::SeqCst);
        dito.deps.confirmations.answer(card.id, true);
        let expected = (Err(not_recorded(NotChanged::NotAllowed).to_owned()), Outcome::Refused);
        assert_eq!(call.await.unwrap(), expected);
        assert!(dito.untouched());

        dito.screen.0.store(false, Ordering::SeqCst);
        let call = dito.starts_slowly(true).await;
        dito.screen.0.store(true, Ordering::SeqCst);
        dito.go_on();
        assert_eq!(call.await.unwrap().1, DONE);
    }

    #[tokio::test(start_paused = true)]
    async fn an_agent_gets_its_answer_in_time_while_the_recording_is_still_starting() {
        let mut dito = Dito::new();
        dito.silent.audio.hold(true);
        let call = dito.ask(None);
        let card = dito.card().await;
        dito.deps.confirmations.answer(card.id, true);
        dito.until(|state| *state == SessionState::Starting).await;
        tokio::time::advance(LIMIT).await;
        // The clock of a test stands still while the audio is being opened.
        for _ in 0..100 {
            tokio::task::yield_now().await;
        }
        let (in_time, seen) = (call.is_finished(), dito.card.borrow().clone());
        // First of all, because a test that fails would wait for the audio forever.
        dito.silent.audio.hold(false);
        assert!(in_time);
        assert_eq!(seen.map(|card| card.phase), Some(Phase::Starting), "the user still sees it");
        let (answer, outcome) = call.await.unwrap();
        assert_eq!((answer.unwrap()["state"].as_str(), outcome), (Some("starting"), DONE));
        assert_eq!(dito.outcome().await, Phase::Changed);
        assert!(dito.silent.session().status().by_agent);
    }

    #[tokio::test(start_paused = true)]
    async fn a_command_gets_the_place_of_the_card_while_the_recording_still_starts() {
        let mut dito = Dito::new();
        dito.silent.audio.hold(true);
        let call = dito.ask(None);
        let card = dito.card().await;
        dito.deps.confirmations.answer(card.id, true);
        dito.until(|state| *state == SessionState::Starting).await;
        dito.run_kind.send_replace(RunKind::Command);
        dito.hud.send_replace(HudState::Listening { mode: RecordMode::Toggle });
        for _ in 0..100 {
            tokio::task::yield_now().await;
        }
        let gone = dito.card.borrow().is_none();
        dito.silent.audio.hold(false);
        assert!(gone);
        assert_eq!(call.await.unwrap().1, DONE);
        assert!(dito.card.borrow().is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn the_message_about_a_stop_waits_for_cards_and_commands_and_stays_four_seconds() {
        let mut dito = Dito::new();
        dito.allowed(None).await.0.unwrap();
        assert_eq!(dito.outcome().await, Phase::Changed);
        let (answer, outcome) = stop(&dito.deps, "another").await;
        assert_eq!((answer.is_ok(), outcome), (true, DONE));
        assert!(matches!(dito.card().await.change, Change::Recording(_)), "the card before stays its time");
        let told = |card: &Option<Card>| card.as_ref().is_some_and(|card| card.change == Change::RecordingStopped);
        let card = dito.shows(told).await.unwrap();
        assert_eq!(card.agent, "another");
        sleep(Duration::from_secs(1)).await;
        dito.run_kind.send_replace(RunKind::Command);
        dito.hud.send_replace(HudState::Listening { mode: RecordMode::Toggle });
        dito.card_gone().await;
        sleep(Duration::from_secs(30)).await;
        assert!(dito.card.borrow().is_none());
        dito.hud.send_replace(HudState::Hidden);
        assert_eq!(dito.card().await, card, "shown again after the command");
        let shown = Instant::now();
        dito.card_gone().await;
        assert_eq!(shown.elapsed(), Duration::from_secs(4));

        dito.until(|state| *state == SessionState::Idle).await;
        dito.allowed(None).await.0.unwrap();
        dito.outcome().await;
        dito.card_gone().await;
        dito.screen.0.store(true, Ordering::SeqCst);
        stop(&dito.deps, "another").await.0.unwrap();
        sleep(Duration::from_secs(30)).await;
        assert!(dito.card.borrow().is_none(), "nobody can read it on a locked screen");
        dito.screen.0.store(false, Ordering::SeqCst);
        assert_eq!(dito.card().await.change, Change::RecordingStopped);
        dito.card_gone().await;

        dito.until(|state| *state == SessionState::Idle).await;
        assert_eq!(stop(&dito.deps, "another").await.1, Outcome::Refused);
        dito.user_records().await;
        let (answer, outcome) = stop(&dito.deps, "another").await;
        assert!(answer.unwrap_err().contains("only they can stop it"));
        assert_eq!(outcome, Outcome::Refused);
        sleep(Duration::from_secs(5)).await;
        assert!(dito.card.borrow().is_none(), "nothing stopped, nothing to tell");
    }

    #[test]
    fn a_recording_names_every_server_and_the_others_in_the_meeting() {
        const HOST: &str = "models.example.net";
        let mut cfg = Config::dev_azure();
        *cfg.text_model.text_configurations_mut(Lang::Ja).active_mut().unwrap().target.address_mut() =
            format!("https://{HOST}/v1");
        cfg.asr.source = Source::Provider;
        let mut speech = CloudAsrConfigurations::default();
        speech.active_mut().unwrap()["connection"]["base_url"] = format!("https://{HOST}/api").into();
        cfg.asr.cloud_asr = Some(speech);
        cfg.polish.enabled = true;
        cfg.transcription.system = true;
        let said = |cfg: &Config| Recording::of(cfg, None).consequences(cfg);
        let host = || HOST.to_owned();
        let audio = Consequence::SendsAudio { host: host() };
        let text = Consequence::SendsText { host: host() };
        assert_eq!(said(&cfg), [audio.clone(), text, Consequence::RecordsOthers]);
        assert_eq!(Recording::of(&cfg, None).speech_model, SpeechModel::Cloud("FunASR".into()));

        cfg.polish.enabled = false;
        cfg.transcription.system = false;
        cfg.transcription.microphone = true;
        assert_eq!(said(&cfg), [audio]);
        cfg.asr.source = Source::Local;
        assert!(said(&cfg).is_empty());
    }
}
