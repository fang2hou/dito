//! The rules of the confirmation card (`design:hud/agent-confirm`, ADR-0017): which request may ask the user, for how
//! long, and what ends it. The HUD draws [`Card`] and sends the user's click back.

use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use dito_agent::{Permission, Right};
use serde_json::Value;
use tokio::sync::{oneshot, watch};
use tokio::time::{Instant, sleep, sleep_until, timeout};
use tokio_util::sync::CancellationToken;

use super::consequence::{Consequence, consequences};
use super::difference::PromptChange;
use super::recording::Recording;
use super::settings::{Setting, SettingChange};
use crate::config::{Config, ConfigStore};
use crate::controller::{HudState, RunKind};
use crate::i18n::Tr;
use crate::prompts::{AppRules, PromptId};
use crate::transcription::{NotStarted, RecordingGate, SessionState, StillAllowed};

/// With the wait for a dictation this stays within the 60 seconds an agent waits for a tool.
pub const ANSWER_TIME: Duration = Duration::from_secs(45);
const MAX_WAIT: Duration = Duration::from_secs(10);
const BLOCK_TIME: Duration = Duration::from_secs(10 * 60);
const OUTCOME_TIME: Duration = Duration::from_millis(1200);
/// Of a failed start and of the message about a stop.
const MESSAGE_TIME: Duration = Duration::from_secs(4);
const LOCK_POLL: Duration = Duration::from_millis(500);

pub trait ScreenLock: Send + Sync {
    fn locked(&self) -> bool;
}

/// What one card asks about.
#[derive(Debug, Clone, PartialEq)]
pub enum Change {
    Settings(Vec<SettingChange>),
    Prompt(PromptChange),
    Recording(Recording),
    /// Asks nothing: an agent has stopped a recording.
    RecordingStopped,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Card {
    /// A click answers the card it was made on, never the one after it.
    pub id: u64,
    pub agent: String,
    pub change: Change,
    pub consequences: Vec<Consequence>,
    pub phase: Phase,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Phase {
    Asking {
        until: std::time::Instant,
    },
    /// The user allowed a recording, and its audio is not open yet.
    Starting,
    Changed,
    /// Nothing was changed, because the settings could not be written.
    NotSaved,
    /// Nothing is recorded, for this reason.
    NotRecorded(String),
}

/// The configuration with the change, or `None` once an old value is no longer the one the card shows.
pub type Apply = Box<dyn Fn(&Config) -> Option<Config> + Send + Sync>;

pub struct Request {
    pub agent: String,
    pub change: Change,
    pub apply: Apply,
}

/// Why nothing was changed, in the words the agent gets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum NotChanged {
    #[error("The user refused. Nothing was changed, and Dito refuses the same change for the next 10 minutes.")]
    Refused,
    #[error(
        "Nothing was changed. The user refused this change or did not answer twice, so Dito does not ask again for up \
         to 10 minutes."
    )]
    Blocked,
    #[error("Nothing was changed. The user turned agent access off or locked the screen.")]
    NotAllowed,
    #[error("The user did not answer within 45 seconds. Nothing was changed.")]
    NoAnswer,
    #[error("Dito is busy with a dictation or a command. Nothing was changed; try again later.")]
    Busy,
    #[error("Another request is waiting for the user's answer. Nothing was changed; try again later.")]
    AnotherWaits,
    #[error("The request was cancelled. Nothing was changed.")]
    Cancelled,
    #[error("The old value changed while the user was asked. Nothing was changed; read it again.")]
    Outdated,
    #[error("The user is editing this prompt in Dito. Nothing was changed; try again later.")]
    UserEdits,
    #[error("The user started a meeting. Nothing was changed.")]
    MeetingRuns,
    #[error("The user's screen has no room to show this change. Nothing was changed.")]
    NoRoom,
    #[error("Dito could not save its settings. Nothing was changed.")]
    NotSaved,
}

type Answered = Result<(), NotChanged>;

/// The meeting a recording the user allowed became, or why what they allowed no longer held when its audio opened.
pub type Recorded = Result<Result<i64, NotStarted>, NotChanged>;

pub struct Confirmations {
    cfg: Arc<ConfigStore>,
    hud: watch::Receiver<HudState>,
    run_kind: watch::Receiver<RunKind>,
    screen: Arc<dyn ScreenLock>,
    recordings: Arc<RecordingGate>,
    card: watch::Sender<Option<Card>>,
    last_id: AtomicU64,
    /// Held by the one request that waits for its card or for the answer.
    turn: tokio::sync::Mutex<()>,
    answer: Mutex<Option<(u64, oneshot::Sender<Answered>)>>,
    unwanted: Mutex<Vec<Unwanted>>,
    edited: watch::Sender<HashSet<PromptId>>,
}

/// One new value or text, whatever it replaces.
#[derive(Debug, Clone, PartialEq)]
enum Wish {
    Setting(Setting, Value),
    Prompt(PromptId, AppRules),
    /// Whatever the title.
    Recording,
}

/// A change the user did not allow.
struct Unwanted {
    wish: Wish,
    at: Instant,
    /// Refused by a click, or left without an answer twice.
    blocked: bool,
}

impl Confirmations {
    pub fn new(
        cfg: Arc<ConfigStore>,
        hud: watch::Receiver<HudState>,
        run_kind: watch::Receiver<RunKind>,
        screen: Arc<dyn ScreenLock>,
        recordings: Arc<RecordingGate>,
    ) -> Arc<Self> {
        Arc::new(Self {
            cfg,
            hud,
            run_kind,
            screen,
            recordings,
            card: watch::Sender::new(None),
            last_id: AtomicU64::default(),
            turn: tokio::sync::Mutex::default(),
            answer: Mutex::default(),
            unwanted: Mutex::default(),
            edited: watch::Sender::default(),
        })
    }

    pub fn card(&self) -> watch::Receiver<Option<Card>> {
        self.card.subscribe()
    }

    /// The prompts with text the user has typed and Dito has not saved. No agent changes them meanwhile.
    pub fn set_edited_prompts(&self, prompts: HashSet<PromptId>) {
        self.edited.send_if_modified(|edited| {
            let changed = *edited != prompts;
            *edited = prompts;
            changed
        });
    }

    pub fn answer(&self, id: u64, allow: bool) {
        self.end(id, if allow { Ok(()) } else { Err(NotChanged::Refused) });
    }

    /// The screen is too low to show the change together with the buttons.
    pub fn cannot_show(&self, id: u64) {
        self.end(id, Err(NotChanged::NoRoom));
    }

    fn end(&self, id: u64, answered: Answered) {
        let mut waiting = lock(&self.answer);
        if waiting.as_ref().is_some_and(|(open, _)| *open == id)
            && let Some((_, answer)) = waiting.take()
        {
            let _ = answer.send(answered);
        }
    }

    /// Shows the card and makes the change of `request` once the user allows it. `cancelled` says that the agent
    /// no longer waits.
    pub async fn ask(self: &Arc<Self>, request: Request, cancelled: CancellationToken) -> Result<(), NotChanged> {
        let card = self.allowed(&request, cancelled).await?;
        let made = self.make(&request, &card.consequences);
        match made {
            Ok(()) => self.show_outcome(card.id, Phase::Changed, OUTCOME_TIME),
            Err(NotChanged::NotSaved) => self.show_outcome(card.id, Phase::NotSaved, OUTCOME_TIME),
            Err(_) => {}
        }
        made
    }

    /// Shows the card and starts `recording` once the user allows it. The receiver is told when its audio is
    /// open. The start goes on when the agent leaves, because the user has allowed it.
    pub async fn ask_to_record(
        self: &Arc<Self>,
        agent: String,
        recording: Recording,
        cancelled: CancellationToken,
    ) -> Result<oneshot::Receiver<Recorded>, NotChanged> {
        let Recording { sources, title, .. } = recording.clone();
        let shown = recording.clone();
        let apply = move |cfg: &Config| (Recording::of(cfg, shown.title.clone()) == shown).then(|| cfg.clone());
        let request = Request { agent, change: Change::Recording(recording), apply: Box::new(apply) };
        let card = self.allowed(&request, cancelled).await?;
        self.judge_again(&request, &self.cfg.get(), &card.consequences)?;
        self.set_phase(card.id, Phase::Starting);
        let (tell, started) = oneshot::channel();
        let (this, id) = (self.clone(), card.id);
        let withdrawn = Arc::new(OnceLock::new());
        let still_allowed: StillAllowed = {
            let (this, withdrawn, shown) = (self.clone(), withdrawn.clone(), card.consequences.clone());
            Box::new(move || match this.effect(&request, &this.cfg.get()).and_then(|effect| as_shown(effect, &shown)) {
                Ok(_) => true,
                Err(why) => {
                    let _ = withdrawn.set(why);
                    false
                }
            })
        };
        tokio::spawn(async move {
            let start = this.recordings.start_for_agent(sources, title, still_allowed);
            tokio::pin!(start);
            // Loading a model can take long, and a command needs the place of the card.
            let answer = tokio::select! {
                answer = &mut start => answer,
                () = this.command_started() => {
                    this.take_down(id);
                    start.await
                }
            };
            match &answer {
                Ok(_) => this.show_outcome(id, Phase::Changed, OUTCOME_TIME),
                Err(NotStarted::Failed(reason)) => {
                    this.show_outcome(id, Phase::NotRecorded(reason.clone()), MESSAGE_TIME);
                }
                Err(NotStarted::NotReady(missing)) => {
                    let reason = if missing.microphone == Permission::Granted {
                        Tr::TranscriptionSystemAudioOpenFailed
                    } else {
                        Tr::TranscriptionAudioOpenFailed
                    };
                    let reason = this.cfg.get().general.lang().tr(reason).to_owned();
                    this.show_outcome(id, Phase::NotRecorded(reason), MESSAGE_TIME);
                }
                // The user did it, so there is nothing to tell them.
                Err(NotStarted::Running | NotStarted::Stopped) => this.take_down(id),
            }
            let _ = tell.send(withdrawn.get().map_or(Ok(answer), |why| Err(*why)));
        });
        Ok(started)
    }

    /// Tells the user that `agent` has stopped the recording, as soon as no other card and no command is on the screen.
    pub fn show_stopped(self: &Arc<Self>, agent: String) {
        let card = Card {
            id: self.next_id(),
            agent,
            change: Change::RecordingStopped,
            consequences: Vec::new(),
            phase: Phase::Changed,
        };
        let this = self.clone();
        tokio::spawn(async move {
            loop {
                this.room_for_a_message().await;
                if !this.put(&card) {
                    continue;
                }
                let interrupted = tokio::select! {
                    () = sleep(MESSAGE_TIME) => false,
                    () = this.command_started() => true,
                };
                this.take_down(card.id);
                if !interrupted {
                    return;
                }
            }
        });
    }

    fn next_id(&self) -> u64 {
        self.last_id.fetch_add(1, Ordering::Relaxed) + 1
    }

    /// Never takes the place of another card.
    fn put(&self, card: &Card) -> bool {
        self.card.send_if_modified(|open| {
            let free = open.is_none();
            if free {
                *open = Some(card.clone());
            }
            free
        })
    }

    fn take_down(&self, id: u64) {
        self.card.send_if_modified(|card| card.take_if(|card| card.id == id).is_some());
    }

    fn set_phase(&self, id: u64, phase: Phase) {
        self.card.send_if_modified(|card| match card {
            Some(card) if card.id == id => {
                card.phase = phase;
                true
            }
            _ => false,
        });
    }

    /// Returns with the card still open once the user has allowed `request`.
    async fn allowed(&self, request: &Request, cancelled: CancellationToken) -> Result<OpenCard<'_>, NotChanged> {
        if self.is_blocked(&request.change) {
            return Err(NotChanged::Blocked);
        }
        let Ok(turn) = self.turn.try_lock() else { return Err(NotChanged::AnotherWaits) };
        let (mut card, answered) = tokio::select! {
            biased;
            () = cancelled.cancelled() => return Err(NotChanged::Cancelled),
            open = timeout(MAX_WAIT, self.open(request, turn)) => open.map_err(|_| NotChanged::Busy)??,
        };
        let answer = tokio::select! {
            biased;
            () = cancelled.cancelled() => return Err(NotChanged::Cancelled),
            why = self.overtaken(request, &card.consequences) => {
                card.unanswered = false;
                return Err(why);
            }
            answer = answered => answer.unwrap_or(Err(NotChanged::Refused)),
            () = sleep_until(card.opened + ANSWER_TIME) => return Err(NotChanged::NoAnswer),
        };
        card.unanswered = false;
        if answer == Err(NotChanged::Refused) {
            self.block(card.wishes.clone());
        }
        answer.map(|()| card)
    }

    async fn open<'a>(
        &'a self,
        request: &Request,
        turn: tokio::sync::MutexGuard<'a, ()>,
    ) -> Result<(OpenCard<'a>, oneshot::Receiver<Answered>), NotChanged> {
        let id = self.next_id();
        loop {
            self.room_for_a_card().await;
            let (_, consequences) = self.judge(request, &self.cfg.get())?;
            let (answer, answered) = oneshot::channel();
            *lock(&self.answer) = Some((id, answer));
            let opened = Instant::now();
            let shown = self.put(&Card {
                id,
                agent: request.agent.clone(),
                change: request.change.clone(),
                consequences: consequences.clone(),
                phase: Phase::Asking { until: (opened + ANSWER_TIME).into_std() },
            });
            if shown {
                let wishes = request.change.wishes();
                let card = OpenCard { owner: self, id, wishes, consequences, opened, unanswered: true, _turn: turn };
                return Ok((card, answered));
            }
        }
    }

    /// The configuration `request` leads to and what follows from it, if the user may be asked now.
    fn judge(&self, request: &Request, cfg: &Config) -> Result<(Config, Vec<Consequence>), NotChanged> {
        if self.screen.locked() {
            return Err(NotChanged::NotAllowed);
        }
        let records = matches!(request.change, Change::Recording(_));
        if records && self.recordings.session().status().state != SessionState::Idle {
            return Err(NotChanged::MeetingRuns);
        }
        self.effect(request, cfg)
    }

    /// What of [`Self::judge`] also has to hold after the click.
    fn effect(&self, request: &Request, cfg: &Config) -> Result<(Config, Vec<Consequence>), NotChanged> {
        if !cfg.agents.enabled || !cfg.agents.rights.allow(request.change.right()) {
            return Err(NotChanged::NotAllowed);
        }
        if let Change::Prompt(change) = &request.change
            && self.edited.borrow().contains(&change.prompt.id)
        {
            return Err(NotChanged::UserEdits);
        }
        let changed = (request.apply)(cfg).ok_or(NotChanged::Outdated)?;
        let consequences = match &request.change {
            Change::Recording(recording) => recording.consequences(cfg),
            _ => consequences(cfg, &changed),
        };
        Ok((changed, consequences))
    }

    /// Fails as well when the change would now have another consequence than the card says.
    fn judge_again(&self, request: &Request, cfg: &Config, shown: &[Consequence]) -> Result<Config, NotChanged> {
        as_shown(self.judge(request, cfg)?, shown)
    }

    /// Judged inside the update, so no other change comes between the check and the write.
    fn make(&self, request: &Request, shown: &[Consequence]) -> Result<(), NotChanged> {
        let mut judged = Ok(());
        let saved = self.cfg.update(|cfg| match self.judge_again(request, cfg, shown) {
            Ok(changed) => *cfg = changed,
            Err(why) => judged = Err(why),
        });
        if let Err(error) = saved {
            tracing::warn!("could not save a change the user allowed: {error}");
            return Err(NotChanged::NotSaved);
        }
        judged
    }

    /// Returns when something other than an answer closes the card.
    async fn overtaken(&self, request: &Request, shown: &[Consequence]) -> NotChanged {
        let (mut config, mut edited) = (self.cfg.subscribe(), self.edited.subscribe());
        let mut meetings = self.recordings.session().subscribe();
        let records = matches!(request.change, Change::Recording(_));
        let settings = async {
            loop {
                let cfg = config.borrow_and_update().clone();
                edited.mark_unchanged();
                meetings.mark_unchanged();
                if let Err(why) = self.judge_again(request, &cfg, shown) {
                    return why;
                }
                // Also after a while without a change, because macOS does not say when the screen gets locked.
                tokio::select! {
                    () = changed(&mut config) => {}
                    () = changed(&mut edited) => {}
                    () = changed(&mut meetings), if records => {}
                    () = sleep(LOCK_POLL) => {}
                }
            }
        };
        tokio::select! {
            why = settings => why,
            () = self.command_started() => NotChanged::Busy,
        }
    }

    /// A command's windows need the place of the card.
    async fn command_started(&self) {
        let (mut hud, mut kind) = (self.hud.clone(), self.run_kind.clone());
        loop {
            hud.mark_unchanged();
            kind.mark_unchanged();
            if self.command_runs() {
                return;
            }
            tokio::select! {
                () = changed(&mut hud) => {}
                () = changed(&mut kind) => {}
            }
        }
    }

    fn command_runs(&self) -> bool {
        *self.hud.borrow() != HudState::Hidden && *self.run_kind.borrow() == RunKind::Command
    }

    async fn room_for_a_card(&self) {
        let (mut hud, mut card) = (self.hud.clone(), self.card.subscribe());
        loop {
            if *hud.borrow_and_update() == HudState::Hidden && card.borrow_and_update().is_none() {
                return;
            }
            tokio::select! {
                () = changed(&mut hud) => {}
                () = changed(&mut card) => {}
            }
        }
    }

    /// Needs no room beside a dictation, which only tells the user something else at the same time.
    async fn room_for_a_message(&self) {
        let (mut hud, mut kind, mut card) = (self.hud.clone(), self.run_kind.clone(), self.card.subscribe());
        loop {
            hud.mark_unchanged();
            kind.mark_unchanged();
            let free = card.borrow_and_update().is_none();
            if free && !self.command_runs() && !self.screen.locked() {
                return;
            }
            tokio::select! {
                () = changed(&mut hud) => {}
                () = changed(&mut kind) => {}
                () = changed(&mut card) => {}
                () = sleep(LOCK_POLL) => {}
            }
        }
    }

    /// Only the user sees this.
    fn show_outcome(self: &Arc<Self>, id: u64, phase: Phase, time: Duration) {
        self.set_phase(id, phase);
        let this = self.clone();
        tokio::spawn(async move {
            tokio::select! {
                () = sleep(time) => {}
                () = this.command_started() => {}
            }
            this.take_down(id);
        });
    }

    /// Whether the user refused a part of `change` in the last 10 minutes, or left it without an answer twice.
    pub fn is_blocked(&self, change: &Change) -> bool {
        let wishes = change.wishes();
        let mut unwanted = lock(&self.unwanted);
        forget_old(&mut unwanted, Instant::now());
        unwanted.iter().any(|known| known.blocked && wishes.contains(&known.wish))
    }

    fn block(&self, wishes: Vec<Wish>) {
        let mut unwanted = lock(&self.unwanted);
        unwanted.retain(|known| !wishes.contains(&known.wish));
        unwanted.extend(wishes.into_iter().map(|wish| Unwanted { wish, at: Instant::now(), blocked: true }));
    }

    /// The user may have been away, so only the second time in a row blocks a change.
    fn left_unanswered(&self, wishes: &[Wish], asked: Instant) {
        let mut unwanted = lock(&self.unwanted);
        forget_old(&mut unwanted, asked);
        for wish in wishes {
            let known = unwanted.iter().position(|known| known.wish == *wish).map(|known| unwanted.remove(known));
            unwanted.push(Unwanted { wish: wish.clone(), at: Instant::now(), blocked: known.is_some() });
        }
    }
}

impl Change {
    fn right(&self) -> Right {
        match self {
            Self::Settings(_) | Self::Prompt(_) => Right::ChangeSettingsAndPrompts,
            Self::Recording(_) | Self::RecordingStopped => Right::RecordMeetings,
        }
    }

    fn wishes(&self) -> Vec<Wish> {
        match self {
            Self::Settings(changes) => {
                changes.iter().map(|change| Wish::Setting(change.setting, change.new.clone())).collect()
            }
            Self::Prompt(change) => vec![Wish::Prompt(change.prompt.id.clone(), change.new.clone())],
            Self::Recording(_) => vec![Wish::Recording],
            Self::RecordingStopped => Vec::new(),
        }
    }
}

fn as_shown((changed, consequences): (Config, Vec<Consequence>), shown: &[Consequence]) -> Result<Config, NotChanged> {
    if consequences == shown { Ok(changed) } else { Err(NotChanged::Outdated) }
}

fn forget_old(unwanted: &mut Vec<Unwanted>, now: Instant) {
    unwanted.retain(|known| now.duration_since(known.at) < BLOCK_TIME);
}

/// Takes the card away on every way out that shows no outcome, also when the call itself is dropped.
struct OpenCard<'a> {
    owner: &'a Confirmations,
    id: u64,
    wishes: Vec<Wish>,
    consequences: Vec<Consequence>,
    opened: Instant,
    /// Neither the user nor Dito ended it: the time ran out, or the agent cancelled or left.
    unanswered: bool,
    _turn: tokio::sync::MutexGuard<'a, ()>,
}

impl Drop for OpenCard<'_> {
    fn drop(&mut self) {
        self.owner.card.send_if_modified(|card| {
            let asks =
                card.as_ref().is_some_and(|card| card.id == self.id && matches!(card.phase, Phase::Asking { .. }));
            if asks {
                *card = None;
            }
            asks
        });
        if self.unanswered {
            self.owner.left_unanswered(&self.wishes, self.opened);
        }
    }
}

/// Never returns once nothing can change any more, which happens only while Dito quits.
async fn changed<T>(rx: &mut watch::Receiver<T>) {
    if rx.changed().await.is_err() {
        std::future::pending::<()>().await;
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use serde_json::json;
    use tokio::task::JoinHandle;

    use super::*;
    use crate::agents::PromptName;
    use crate::config::{InsertMethod, RecordMode};
    use crate::i18n::Lang;
    use crate::transcription::silent_session::SilentSession;

    #[derive(Default)]
    struct Screen(AtomicBool);

    impl ScreenLock for Screen {
        fn locked(&self) -> bool {
            self.0.load(Ordering::SeqCst)
        }
    }

    struct Dito {
        cfg: Arc<ConfigStore>,
        hud: watch::Sender<HudState>,
        run_kind: watch::Sender<RunKind>,
        screen: Arc<Screen>,
        confirmations: Arc<Confirmations>,
        card: watch::Receiver<Option<Card>>,
        dir: tempfile::TempDir,
    }

    type Call = JoinHandle<Result<(), NotChanged>>;

    const LISTENING: HudState = HudState::Listening { mode: RecordMode::Toggle };

    fn paste_change() -> SettingChange {
        SettingChange { setting: Setting::InsertMethod, old: json!("key_input"), new: json!("paste") }
    }

    fn updates_change() -> SettingChange {
        SettingChange { setting: Setting::AutoCheckUpdates, old: json!(true), new: json!(false) }
    }

    /// Changes the insert method and the update check, as the tool for settings does.
    fn request(changes: Vec<SettingChange>) -> Request {
        let wanted = changes.clone();
        let apply = move |cfg: &Config| {
            let mut next = cfg.clone();
            for change in &wanted {
                let general = &mut next.general;
                match change.setting {
                    Setting::InsertMethod if general.insert_method == InsertMethod::KeyInput => {
                        general.insert_method = InsertMethod::Paste;
                    }
                    Setting::AutoCheckUpdates if general.auto_check_updates => general.auto_check_updates = false,
                    _ => return None,
                }
            }
            Some(next)
        };
        Request { agent: "test-agent".into(), change: Change::Settings(changes), apply: Box::new(apply) }
    }

    impl Dito {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let cfg = Arc::new(ConfigStore::open(dir.path().join("config.toml")).unwrap());
            cfg.update(|cfg| {
                cfg.agents.enabled = true;
                cfg.agents.rights.change_settings_and_prompts = true;
            })
            .unwrap();
            let (hud, hud_rx) = watch::channel(HudState::Hidden);
            let (run_kind, run_kind_rx) = watch::channel(RunKind::Dictation);
            let screen = Arc::new(Screen::default());
            let (silent, _) = SilentSession::in_dir(dir.path());
            let confirmations =
                Confirmations::new(cfg.clone(), hud_rx, run_kind_rx, screen.clone(), silent.gate.clone());
            let card = confirmations.card();
            Self { cfg, hud, run_kind, screen, confirmations, card, dir }
        }

        fn ask(&self, changes: Vec<SettingChange>) -> (Call, CancellationToken) {
            self.ask_for(request(changes))
        }

        fn ask_for(&self, request: Request) -> (Call, CancellationToken) {
            let cancel = CancellationToken::new();
            let (confirmations, cancelled) = (self.confirmations.clone(), cancel.clone());
            let call = tokio::spawn(async move { confirmations.ask(request, cancelled).await });
            (call, cancel)
        }

        async fn card(&mut self) -> Card {
            let card = timeout(MAX_WAIT * 2, self.card.wait_for(Option::is_some)).await.expect("a card opens");
            card.unwrap().clone().unwrap()
        }

        async fn answered(&mut self, changes: Vec<SettingChange>, allow: bool) -> Result<(), NotChanged> {
            let (call, _) = self.ask(changes);
            let card = self.card().await;
            self.confirmations.answer(card.id, allow);
            call.await.unwrap()
        }

        async fn card_gone(&mut self) {
            timeout(ANSWER_TIME, self.card.wait_for(Option::is_none)).await.expect("the card leaves").unwrap();
        }

        fn no_card(&self) -> bool {
            self.card.borrow().is_none()
        }

        fn untouched(&self) -> bool {
            let general = &self.cfg.get().general;
            general.insert_method == InsertMethod::KeyInput && general.auto_check_updates
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_allowed_request_makes_all_of_its_changes_and_shows_that_for_a_moment() {
        let mut dito = Dito::new();
        let (call, _) = dito.ask(vec![paste_change(), updates_change()]);
        let card = dito.card().await;
        assert_eq!(card.consequences, [Consequence::PassesClipboard, Consequence::DropsUpdateCheck]);
        assert!(dito.untouched(), "nothing changes before the click");

        dito.confirmations.answer(card.id, true);
        assert_eq!(call.await.unwrap(), Ok(()));
        let general = &dito.cfg.get().general;
        assert_eq!((general.insert_method, general.auto_check_updates), (InsertMethod::Paste, false));
        assert_eq!(dito.card().await.phase, Phase::Changed);

        let shown = Instant::now();
        dito.card_gone().await;
        assert_eq!(shown.elapsed(), OUTCOME_TIME);
    }

    #[tokio::test(start_paused = true)]
    async fn the_user_has_the_full_time_even_after_a_wait_for_a_dictation() {
        let mut dito = Dito::new();
        dito.hud.send_replace(LISTENING);
        let asked = Instant::now();
        let (call, _) = dito.ask(vec![paste_change()]);
        sleep(Duration::from_secs(9)).await;
        assert!(dito.no_card());
        dito.hud.send_replace(HudState::Hidden);
        dito.card().await;
        assert_eq!(call.await.unwrap(), Err(NotChanged::NoAnswer));
        assert_eq!(asked.elapsed(), Duration::from_secs(9) + ANSWER_TIME);
        assert!(dito.no_card() && dito.untouched());
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_gives_up_when_dito_stays_busy() {
        let dito = Dito::new();
        dito.hud.send_replace(LISTENING);
        let asked = Instant::now();
        assert_eq!(dito.ask(vec![paste_change()]).0.await.unwrap(), Err(NotChanged::Busy));
        assert_eq!(asked.elapsed(), MAX_WAIT);
    }

    #[tokio::test(start_paused = true)]
    async fn only_one_request_waits_for_the_user_and_an_old_click_does_not_answer_the_next() {
        let mut dito = Dito::new();
        let (first, cancel) = dito.ask(vec![paste_change()]);
        let old = dito.card().await;
        assert_eq!(dito.ask(vec![updates_change()]).0.await.unwrap(), Err(NotChanged::AnotherWaits));
        assert!(!dito.confirmations.put(&Card { id: old.id + 1, ..old.clone() }), "no card takes the place of another");
        cancel.cancel();
        assert_eq!(first.await.unwrap(), Err(NotChanged::Cancelled));
        assert!(dito.no_card());

        let (second, _) = dito.ask(vec![updates_change()]);
        let new = dito.card().await;
        dito.confirmations.answer(old.id, true);
        sleep(Duration::from_secs(1)).await;
        assert!(!second.is_finished() && dito.untouched());
        dito.confirmations.answer(new.id, true);
        assert_eq!(second.await.unwrap(), Ok(()));
    }

    #[tokio::test(start_paused = true)]
    async fn whatever_overtakes_the_card_closes_it_and_changes_nothing() {
        type Event = fn(&Dito);
        let events: [(&str, Event, NotChanged); 6] = [
            ("main switch", |d| d.cfg.update(|c| c.agents.enabled = false).unwrap(), NotChanged::NotAllowed),
            (
                "right",
                |d| d.cfg.update(|c| c.agents.rights.change_settings_and_prompts = false).unwrap(),
                NotChanged::NotAllowed,
            ),
            ("screen", |d| d.screen.0.store(true, Ordering::SeqCst), NotChanged::NotAllowed),
            (
                "old value",
                |d| d.cfg.update(|c| c.general.insert_method = InsertMethod::Paste).unwrap(),
                NotChanged::Outdated,
            ),
            (
                "command",
                |d| {
                    d.run_kind.send_replace(RunKind::Command);
                    d.hud.send_replace(LISTENING);
                },
                NotChanged::Busy,
            ),
            (
                "dictation turned into a command",
                |d| {
                    d.hud.send_replace(LISTENING);
                    d.run_kind.send_replace(RunKind::Command);
                },
                NotChanged::Busy,
            ),
        ];
        for (name, event, why) in events {
            let mut dito = Dito::new();
            let (call, _) = dito.ask(vec![paste_change(), updates_change()]);
            dito.card().await;
            event(&dito);
            assert_eq!(call.await.unwrap(), Err(why), "{name}");
            assert!(dito.no_card(), "{name}");
            assert!(dito.cfg.get().general.auto_check_updates, "{name}: the other change is not made either");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_dictation_and_an_unrelated_setting_leave_the_card_open() {
        let mut dito = Dito::new();
        let (call, _) = dito.ask(vec![paste_change()]);
        let card = dito.card().await;
        dito.hud.send_replace(LISTENING);
        dito.cfg.update(|cfg| cfg.general.show_dock_icon = true).unwrap();
        sleep(Duration::from_secs(5)).await;
        assert_eq!(dito.card().await, card);
        dito.confirmations.answer(card.id, true);
        assert_eq!(call.await.unwrap(), Ok(()));
    }

    /// Something can change between the click and the write, after everything else was checked.
    #[tokio::test(start_paused = true)]
    async fn the_write_itself_checks_the_right_the_old_values_and_what_the_card_said() {
        type Event = fn(&mut Config);
        let events: [(&str, Event, NotChanged); 3] = [
            ("right", |cfg| cfg.agents.rights.change_settings_and_prompts = false, NotChanged::NotAllowed),
            ("old value", |cfg| cfg.general.insert_method = InsertMethod::Paste, NotChanged::Outdated),
            ("consequence", |_| {}, NotChanged::Outdated),
        ];
        for (name, event, why) in events {
            let dito = Dito::new();
            dito.cfg.update(event).unwrap();
            let before = dito.cfg.get();
            let shown: &[Consequence] = if name == "consequence" { &[] } else { &[Consequence::PassesClipboard] };
            assert_eq!(dito.confirmations.make(&request(vec![paste_change()]), shown), Err(why), "{name}");
            assert_eq!(dito.cfg.get(), before, "{name}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_dropped_call_takes_its_card_along() {
        let mut dito = Dito::new();
        let (call, _) = dito.ask(vec![paste_change()]);
        dito.card().await;
        call.abort();
        dito.card_gone().await;
        assert!(dito.untouched());
    }

    #[tokio::test(start_paused = true)]
    async fn a_refused_change_is_not_asked_again_for_ten_minutes() {
        let mut dito = Dito::new();
        assert_eq!(dito.answered(vec![paste_change()], false).await, Err(NotChanged::Refused));
        let bundled = vec![updates_change(), paste_change()];
        assert_eq!(dito.ask(bundled).0.await.unwrap(), Err(NotChanged::Blocked));
        assert!(dito.no_card());
        assert_eq!(dito.answered(vec![updates_change()], true).await, Ok(()), "another change may be asked");

        sleep(BLOCK_TIME).await;
        assert_eq!(dito.answered(vec![paste_change()], true).await, Ok(()));
    }

    #[tokio::test(start_paused = true)]
    async fn only_the_second_missing_answer_in_ten_minutes_blocks_a_change() {
        let dito = Dito::new();
        let ask = async || dito.ask(vec![paste_change()]).0.await.unwrap();
        assert_eq!(ask().await, Err(NotChanged::NoAnswer));
        sleep(BLOCK_TIME).await;
        assert_eq!(ask().await, Err(NotChanged::NoAnswer), "after 10 minutes it is the first again");
        assert_eq!(ask().await, Err(NotChanged::NoAnswer));
        assert_eq!(ask().await, Err(NotChanged::Blocked));
        sleep(BLOCK_TIME).await;
        assert_eq!(ask().await, Err(NotChanged::NoAnswer));
    }

    #[tokio::test(start_paused = true)]
    async fn an_agent_that_leaves_its_card_counts_as_a_missing_answer_but_a_card_dito_closes_does_not() {
        let mut dito = Dito::new();
        let (closed_by_dito, _) = dito.ask(vec![paste_change()]);
        dito.card().await;
        dito.screen.0.store(true, Ordering::SeqCst);
        assert_eq!(closed_by_dito.await.unwrap(), Err(NotChanged::NotAllowed));
        dito.screen.0.store(false, Ordering::SeqCst);

        let (cancelled, cancel) = dito.ask(vec![paste_change()]);
        dito.card().await;
        cancel.cancel();
        assert_eq!(cancelled.await.unwrap(), Err(NotChanged::Cancelled));
        let (left, _) = dito.ask(vec![paste_change()]);
        dito.card().await;
        left.abort();
        dito.card_gone().await;
        assert_eq!(dito.ask(vec![paste_change()]).0.await.unwrap(), Err(NotChanged::Blocked));
    }

    fn new_common_rules(dito: &Dito, language: Lang) -> Request {
        let id = PromptId { language, target: None };
        let old = dito.cfg.get().prompts.text(&id);
        let new = AppRules { instruction: "written by an agent".into(), samples: Vec::new() };
        let change = PromptChange { prompt: PromptName { id, app: None }, undo: false, old, new };
        let wanted = change.clone();
        let apply = move |cfg: &Config| {
            let mut next = cfg.clone();
            next.change_prompt_for_agent(&wanted.prompt.id, wanted.new.clone());
            Some(next)
        };
        Request { agent: "test-agent".into(), change: Change::Prompt(change), apply: Box::new(apply) }
    }

    #[tokio::test(start_paused = true)]
    async fn a_prompt_the_user_edits_is_left_alone_until_it_is_saved() {
        let mut dito = Dito::new();
        let japanese = HashSet::from([PromptId { language: Lang::Ja, target: None }]);
        let before = dito.cfg.get();
        let (call, _) = dito.ask_for(new_common_rules(&dito, Lang::Ja));
        dito.card().await;
        let edited = Instant::now();
        dito.confirmations.set_edited_prompts(japanese);
        assert_eq!(call.await.unwrap(), Err(NotChanged::UserEdits));
        assert_eq!(edited.elapsed(), Duration::ZERO, "the card goes with the first letter");
        assert!(dito.no_card());
        assert_eq!(dito.ask_for(new_common_rules(&dito, Lang::Ja)).0.await.unwrap(), Err(NotChanged::UserEdits));
        assert_eq!(dito.cfg.get(), before);

        let (other, cancel) = dito.ask_for(new_common_rules(&dito, Lang::En));
        dito.card().await;
        cancel.cancel();
        assert_eq!(other.await.unwrap(), Err(NotChanged::Cancelled), "another prompt may be asked about");

        dito.confirmations.set_edited_prompts(HashSet::new());
        let (call, _) = dito.ask_for(new_common_rules(&dito, Lang::Ja));
        let card = dito.card().await;
        dito.confirmations.answer(card.id, true);
        assert_eq!(call.await.unwrap(), Ok(()));
    }

    #[tokio::test(start_paused = true)]
    async fn a_card_without_room_ends_at_once_and_blocks_nothing() {
        let mut dito = Dito::new();
        for _ in 0..3 {
            let (call, _) = dito.ask(vec![paste_change()]);
            let card = dito.card().await;
            dito.confirmations.cannot_show(card.id);
            assert_eq!(call.await.unwrap(), Err(NotChanged::NoRoom));
            assert!(dito.no_card() && dito.untouched());
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_write_changes_nothing_and_says_so_on_the_card() {
        let mut dito = Dito::new();
        std::fs::create_dir(dito.dir.path().join("config.toml.tmp")).unwrap();
        assert_eq!(dito.answered(vec![paste_change()], true).await, Err(NotChanged::NotSaved));
        assert_eq!(dito.card().await.phase, Phase::NotSaved);
        assert!(dito.untouched());
    }
}
