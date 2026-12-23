//! Live meeting notes written by a cloud chat model, through the real engine against the mock server.

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use dito_core::chat::Limits;
use dito_core::config::{CloudTextConfiguration, Config};
use dito_core::factory::EngineFactory;
use dito_core::meeting_notes::{
    Cadence, ModelFuture, NotesDeps, NotesHandle, NotesModel, NotesModelSource, Unavailable, spawn,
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
    fn model(&self) -> ModelFuture<'_> {
        Box::pin(async {
            let engine = self.cfg.chat_engine().into_owned();
            let model =
                self.factory.text_model_for(&engine).await.map_err(|e| Unavailable::ModelFailed(e.to_string()))?;
            Ok(NotesModel {
                model,
                limits: Limits::CLOUD,
                local: false,
                thinking_off: false,
                max_tokens: engine.active_text().and_then(|text| text.params.max_tokens),
                hold: None,
            })
        })
    }
}

fn active(cfg: &mut Config) -> &mut CloudTextConfiguration {
    cfg.text_model.text_configurations_mut(cfg.general.lang()).active_mut().expect("a configuration is selected")
}

/// A meeting two and a half minutes in, so the first look writes a hint and then a memo.
fn start(srv: &MockServer) -> (NotesHandle, watch::Sender<TranscriptionStatus>) {
    let mut cfg = Config::dev_azure();
    *active(&mut cfg).target.address_mut() = srv.url.clone();
    let secrets = Arc::new(MemorySecrets::default());
    secrets.set(&text_account("azure"), "secret").unwrap();
    let factory = EngineFactory::new(secrets);

    let store = Arc::new(Store::open_in_memory().unwrap());
    let id = store.create_transcript(0, Sources::default()).unwrap();
    for (start_ms, text) in [(0, "金曜に再テストを実施します。"), (150_000, "佐藤さんが設定を確認します。")]
    {
        let p = store.add_paragraph(id, Speaker::Others, start_ms, start_ms + 2_000, text).unwrap();
        store.finish_paragraph(p, text, None).unwrap();
    }
    let recording = SessionState::Recording {
        id,
        started_ts: 0,
        sources: Sources::default(),
        recorded_ms: 160_000,
        segment_start: Some(SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64),
    };
    let (status, rx) = watch::channel(TranscriptionStatus { state: recording, closed: 2, ..Default::default() });
    let deps = NotesDeps {
        store,
        status: rx,
        source: Arc::new(Cloud { factory, cfg }),
        me: "自分".into(),
        others: "相手".into(),
        prior: None,
        offset_secs: 0,
        cadence: Cadence {
            look_every: Duration::from_millis(20),
            hint_every: Duration::from_millis(200),
            final_gap: Duration::from_millis(20),
        },
    };
    (spawn(deps, id, None), status)
}

#[tokio::test]
async fn a_cloud_reasoning_model_writes_the_hint_and_the_memo() {
    let srv = MockServer::start().await.unwrap();
    srv.behavior(|b| {
        b.expected_key = Some("secret".into());
        b.reject_temperature = true;
        b.chat_chunk_delay = Duration::ZERO;
    });
    let (handle, _status) = start(&srv);

    // A memo retires the hints it covers, so the hint is caught while it is the newest note.
    let mut view = handle.subscribe();
    let mut topic = None;
    let written = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let notes = view.borrow_and_update().notes.clone();
            if let Some(notes) = notes {
                topic = topic.take().or(notes.now.map(|hint| hint.topic));
                if topic.is_some() && !notes.memo.is_empty() {
                    return notes.memo;
                }
            }
            view.changed().await.unwrap();
        }
    })
    .await;
    let requests = srv.requests();
    let memo = written.unwrap_or_else(|_| panic!("no notes after {} requests: {:?}", requests.len(), handle.view()));

    assert_eq!(topic.as_deref(), Some("佐藤さんが設定を確認します。"));
    assert_eq!(memo.flow.len(), 2, "{memo:?}");
    assert!(
        requests.iter().all(|r| r.body.as_ref().is_some_and(|b| b.get("temperature").is_none())),
        "the configuration names no temperature, so the notes send none"
    );
}
