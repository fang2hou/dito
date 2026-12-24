//! Meeting notes written by a cloud chat model, through the real engine against the mock server.

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use dito_core::chat::Limits;
use dito_core::config::{CloudTextConfiguration, Config};
use dito_core::controller::HudState;
use dito_core::factory::EngineFactory;
use dito_core::meeting_notes::{
    Cadence, Left, MeetingNotes, ModelFuture, Notes, NotesDeps, NotesModel, NotesModelSource, NotesView, Unavailable,
};
use dito_core::secrets::{MemorySecrets, SecretStore, text_account};
use dito_core::store::Store;
use dito_core::transcription::{SessionState, Sources, Speaker, TranscriptionStatus};
use dito_testkit::MockServer;
use tokio::sync::watch;

/// The chat model as the app hands it to the notes when the chat uses a cloud configuration.
struct Cloud {
    factory: EngineFactory,
    cfg: Config,
}

impl NotesModelSource for Cloud {
    fn cloud(&self) -> Option<String> {
        Some("cloud".into())
    }

    fn model(&self) -> ModelFuture<'_> {
        Box::pin(async {
            let engine = self.cfg.chat_engine().into_owned();
            let model =
                self.factory.text_model_for(&engine).await.map_err(|e| Unavailable::ModelFailed(e.to_string()))?;
            Ok(NotesModel {
                model,
                limits: Limits::CLOUD,
                cloud: self.cloud(),
                thinking_off: false,
                max_tokens: engine.active_text().and_then(|text| text.params.max_tokens),
            })
        })
    }
}

fn active(cfg: &mut Config) -> &mut CloudTextConfiguration {
    cfg.text_model.text_configurations_mut(cfg.general.lang()).active_mut().expect("a configuration is selected")
}

/// The Azure configuration of the dev defaults, or an OpenAI-compatible one naming a reasoning model.
fn cloud(srv: &MockServer, azure: bool) -> (Config, &'static str) {
    let mut cfg = Config::dev_azure();
    if azure {
        *active(&mut cfg).target.address_mut() = srv.url.clone();
        return (cfg, "azure");
    }
    cfg.text_model.text_configurations_mut(cfg.general.lang()).select("compat");
    *active(&mut cfg).target.address_mut() = format!("{}/v1", srv.url);
    *active(&mut cfg).target.model_mut() = "o3".into();
    (cfg, "compat")
}

struct Meeting {
    store: Arc<Store>,
    id: i64,
    status: watch::Sender<TranscriptionStatus>,
    source: Arc<Cloud>,
    notes: Arc<MeetingNotes>,
}

impl Meeting {
    /// A meeting that has just begun, with one thing said and the panel closed.
    fn start(srv: &MockServer, azure: bool) -> Self {
        let (cfg, account) = cloud(srv, azure);
        let secrets = Arc::new(MemorySecrets::default());
        secrets.set(&text_account(account), "secret").unwrap();
        let factory = EngineFactory::new(secrets);

        let store = Arc::new(Store::open_in_memory().unwrap());
        let id = store.create_transcript(0, Sources::default()).unwrap();
        let recording = SessionState::Recording {
            id,
            started_ts: 0,
            sources: Sources::default(),
            recorded_ms: 0,
            segment_start: Some(SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64),
        };
        let status = watch::Sender::new(TranscriptionStatus { state: recording, ..Default::default() });
        let source = Arc::new(Cloud { factory, cfg });
        let meeting = Self { store, id, status, source, notes: Arc::default() };
        meeting.say(0, "金曜に再テストを実施します。");
        meeting
    }

    fn deps(&self) -> NotesDeps {
        NotesDeps {
            store: self.store.clone(),
            status: self.status.subscribe(),
            dictation: watch::channel(HudState::Hidden).1,
            source: self.source.clone(),
            me: "自分".into(),
            others: "相手".into(),
            prior: None,
            offset_secs: 0,
            cadence: Cadence {
                look_every: Duration::from_millis(20),
                hint_every: Duration::from_millis(200),
                final_gap: Duration::from_millis(20),
            },
        }
    }

    fn open(&self) -> watch::Receiver<NotesView> {
        self.notes.open(self.deps(), self.id)
    }

    /// Ends the recording as the app sees it.
    fn end(&self) {
        self.status.send_modify(|s| s.state = SessionState::Idle);
    }

    fn say(&self, start_ms: u64, text: &str) {
        let p = self.store.add_paragraph(self.id, Speaker::Others, start_ms, start_ms + 2_000, text).unwrap();
        self.store.finish_paragraph(p, text, None).unwrap();
        self.status.send_modify(|s| s.closed += 1);
    }

    /// Five minutes of recording make the memo due.
    fn reach_five_minutes(&self) {
        self.status.send_modify(|s| {
            if let SessionState::Recording { recorded_ms, .. } = &mut s.state {
                *recorded_ms = 300_000;
            }
        });
    }

    async fn until<T>(&self, what: &str, srv: &MockServer, mut seen: impl FnMut(&Notes) -> Option<T>) -> T {
        let mut view = self.open();
        let found = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Some(found) = view.borrow_and_update().notes.as_ref().and_then(&mut seen) {
                    return found;
                }
                view.changed().await.unwrap();
            }
        })
        .await;
        found
            .unwrap_or_else(|_| panic!("no {what} after {} requests: {:?}", srv.requests().len(), self.open().borrow()))
    }
}

async fn writes_the_hint_and_the_memo(azure: bool) -> MockServer {
    let srv = MockServer::start().await.unwrap();
    srv.behavior(|b| {
        b.expected_key = Some("secret".into());
        b.reject_temperature = true;
        b.reject_max_tokens = true;
        b.chat_chunk_delay = Duration::ZERO;
    });
    let meeting = Meeting::start(&srv, azure);
    meeting.open();

    // The memo is not due before five minutes, so the hint stays the newest note until it has been seen.
    let topic = meeting.until("hint", &srv, |notes| notes.now.as_ref().map(|hint| hint.topic.clone())).await;
    assert_eq!(topic, "金曜に再テストを実施します。");

    meeting.say(150_000, "佐藤さんが設定を確認します。");
    meeting.reach_five_minutes();
    let memo = meeting.until("memo", &srv, |notes| (!notes.memo.is_empty()).then(|| notes.memo.clone())).await;
    assert_eq!(memo.flow.len(), 2, "{memo:?}");
    assert!(
        srv.requests().iter().all(|r| r.body.as_ref().is_some_and(|b| b.get("temperature").is_none())),
        "the configuration names no temperature, so the notes send none"
    );
    srv
}

#[tokio::test]
async fn an_azure_reasoning_model_writes_the_hint_and_the_memo() {
    writes_the_hint_and_the_memo(true).await;
}

#[tokio::test]
async fn an_openai_reasoning_model_writes_the_hint_and_the_memo() {
    let srv = writes_the_hint_and_the_memo(false).await;
    let last = srv.requests().pop().unwrap().body.unwrap();
    assert!(last.get("max_tokens").is_none() && last.get("max_completion_tokens").is_some(), "{last}");
}

#[tokio::test]
async fn an_ended_meeting_sends_nothing_until_the_user_asks() {
    let srv = MockServer::start().await.unwrap();
    srv.behavior(|b| b.chat_chunk_delay = Duration::ZERO);
    let meeting = Meeting::start(&srv, true);
    let (notes, status, deps) = (meeting.notes.clone(), meeting.status.subscribe(), meeting.deps());
    tokio::spawn(async move { notes.follow(status, || deps.clone()).await });
    tokio::time::sleep(Duration::from_millis(50)).await;
    meeting.end();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(srv.requests().len(), 0, "the meeting ended with the panel closed");

    for _ in 0..2 {
        let mut view = meeting.open();
        let opened = tokio::time::timeout(Duration::from_secs(5), view.wait_for(|v| v.left != Left::Unread)).await;
        assert_eq!(opened.unwrap().unwrap().left, Left::Speech);
        tokio::time::sleep(Duration::from_millis(100)).await;
        meeting.notes.close(meeting.id);
    }
    assert_eq!(srv.requests().len(), 0, "opening the notes only reads them");

    meeting.notes.write(meeting.deps(), meeting.id, meeting.source.cloud());
    meeting.notes.close(meeting.id);
    let memo = meeting.until("memo", &srv, |notes| (!notes.memo.is_empty()).then(|| notes.memo.clone())).await;
    assert_eq!((memo.covered_ms, srv.requests().len()), (2_000, 1), "writing goes on with the panel closed");
}
