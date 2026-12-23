//! Keeps the local models in memory in step with the settings, whichever screen changed them.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use dito_core::config::{Config, Source};
use dito_core::factory::LocalBackend;
use dito_core::health::EngineStatus;
use dito_core::transcription::{SessionState, TranscriptionStatus};
use dito_local::LocalEngines;
use tokio::sync::watch;
use tokio::task::AbortHandle;

/// Follows every settings change: unloads the models that nothing selects any more, then loads the ones that are new.
/// A model the user stopped by hand stays stopped: only newly selected ones start. A meeting keeps the engines it
/// started with, so nothing is unloaded before it ends.
pub async fn follow_local_models(
    local: Arc<LocalEngines>,
    mut cfg: watch::Receiver<Arc<Config>>,
    mut meeting: watch::Receiver<TranscriptionStatus>,
) {
    let (mut held, mut started) = (BTreeSet::new(), BTreeSet::new());
    let mut loads: HashMap<String, AbortHandle> = HashMap::new();
    loop {
        let config = cfg.borrow_and_update().clone();
        let selected = selected_models(&config);
        let in_meeting = is_running(&meeting.borrow());
        let retired = if in_meeting { BTreeSet::new() } else { &held - &selected };
        held.extend(selected);
        for id in &retired {
            held.remove(id);
            // A load that still waits for another one has nothing to unload and would start later. One that runs is left
            // to `unload`: aborted, it would let the next load start beside it.
            if let Some(load) = loads.remove(id).filter(|_| local.status(id) == EngineStatus::Stopped) {
                load.abort();
            }
            let (local, model) = (local.clone(), id.clone());
            let _ = tokio::task::spawn_blocking(move || local.unload(&model)).await;
        }
        let wanted = config.local_models_in_use();
        for id in wanted.difference(&started) {
            // A model selected again while its cancelled load still runs is loaded after it.
            if matches!(local.status(id), EngineStatus::Stopped | EngineStatus::Stopping) {
                let (local, model) = (local.clone(), id.clone());
                let load = tokio::spawn(async move { local.warm(&model).await });
                loads.insert(id.clone(), load.abort_handle());
            }
        }
        started = wanted;
        tokio::select! {
            changed = cfg.changed() => if changed.is_err() { break },
            _ = meeting.wait_for(|status| !is_running(status)), if in_meeting => {}
        }
    }
}

/// From the start of a meeting until its last words are recognized and polished.
pub(super) fn is_running(meeting: &TranscriptionStatus) -> bool {
    meeting.state != SessionState::Idle
}

/// Every local model the settings select, also one that loads only when it is needed.
fn selected_models(cfg: &Config) -> BTreeSet<String> {
    let engines = [&cfg.asr, &cfg.text_model].into_iter().filter(|engine| engine.source == Source::Local);
    engines.map(|engine| engine.local_model.clone()).chain(cfg.separate_chat_model().map(str::to_owned)).collect()
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use dito_core::config::ConfigStore;
    use dito_core::provider::Example;
    use dito_local::catalog::{FileSpec, ModelFormat};
    use dito_local::{
        AsrOutput, AsrRuntime, LlmRuntime, ModelKind, ModelManager, ModelSpec, RuntimeError, RuntimeLoader, Sampling,
        default_catalog,
    };

    use super::*;

    struct Stub;
    impl AsrRuntime for Stub {
        fn transcribe(
            &self,
            _: &[f32],
            _: Option<&str>,
            _: &[String],
            _: &AtomicBool,
        ) -> Result<AsrOutput, RuntimeError> {
            unreachable!("no test recognizes")
        }
    }
    impl LlmRuntime for Stub {
        fn generate(
            &self,
            _: &str,
            _: &[Example],
            _: &str,
            _: &Sampling,
            _: &AtomicBool,
        ) -> Result<String, RuntimeError> {
            unreachable!("no test writes")
        }
    }

    /// Records every load. A speech load takes as long as `busy` is set, and like an embedded one it cannot be
    /// interrupted.
    #[derive(Default)]
    struct Loads {
        ids: Mutex<Vec<String>>,
        busy: AtomicBool,
    }
    impl RuntimeLoader for Loads {
        fn load_asr(&self, spec: &ModelSpec, _: &Path) -> Result<Arc<dyn AsrRuntime>, RuntimeError> {
            self.ids.lock().unwrap().push(spec.id.clone());
            while self.busy.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(1));
            }
            Ok(Arc::new(Stub))
        }
        fn load_llm(&self, spec: &ModelSpec, _: &Path) -> Result<Arc<dyn LlmRuntime>, RuntimeError> {
            self.ids.lock().unwrap().push(spec.id.clone());
            Ok(Arc::new(Stub))
        }
    }

    struct Rig {
        loads: Arc<Loads>,
        local: Arc<LocalEngines>,
        cfg: Arc<ConfigStore>,
        meeting: watch::Sender<TranscriptionStatus>,
        _dir: tempfile::TempDir,
    }

    impl Rig {
        /// `speech-a` and `text-a` are selected, and `speech-b` and `text-b` are installed as well.
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let cfg = Arc::new(ConfigStore::open(dir.path().join("c.toml")).unwrap());
            cfg.update(|c| {
                c.models_dir = Some(dir.path().join("models"));
                c.asr.local_model = "speech-a".into();
                c.text_model.local_model = "text-a".into();
            })
            .unwrap();
            let base = default_catalog();
            let spec = |id: &str, kind: ModelKind| ModelSpec {
                id: id.into(),
                files: vec![FileSpec { name: "f".into(), url: String::new(), size: 3, sha256: None }],
                format: ModelFormat::SenseVoice { model: "f", tokens: "f" },
                ..base.iter().find(|spec| spec.kind == kind).unwrap().clone()
            };
            let (asr, text) = (ModelKind::Asr, ModelKind::Text);
            let catalog =
                vec![spec("speech-a", asr), spec("speech-b", asr), spec("text-a", text), spec("text-b", text)];
            let models = ModelManager::with_catalog(catalog, cfg.clone());
            for id in ["speech-a", "speech-b", "text-a", "text-b"] {
                std::fs::create_dir_all(models.model_dir(id)).unwrap();
                std::fs::write(models.model_dir(id).join("f"), b"abc").unwrap();
            }
            models.refresh();
            let loads = Arc::new(Loads::default());
            let local = LocalEngines::new(models, loads.clone());
            let meeting = watch::Sender::default();
            tokio::spawn(follow_local_models(local.clone(), cfg.subscribe(), meeting.subscribe()));
            Self { loads, local, cfg, meeting, _dir: dir }
        }

        async fn until(&self, id: &str, status: EngineStatus) {
            tokio::time::timeout(Duration::from_secs(5), async {
                while self.local.status(id) != status {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
            })
            .await
            .unwrap_or_else(|_| panic!("{id} never became {status:?}, it is {:?}", self.local.status(id)));
        }

        async fn both_running(&self) {
            self.until("speech-a", EngineStatus::Running).await;
            self.until("text-a", EngineStatus::Running).await;
        }

        fn loads_of(&self, id: &str) -> usize {
            self.loads.ids.lock().unwrap().iter().filter(|loaded| *loaded == id).count()
        }
    }

    #[tokio::test]
    async fn a_switch_loads_the_new_model_once_and_releases_the_old_one() {
        let r = Rig::new();
        r.both_running().await;
        r.cfg.update(|c| c.asr.local_model = "speech-b".into()).unwrap();
        // The menu's Start asks for the same model while the follower loads it.
        r.local.warm("speech-b").await;
        r.until("speech-b", EngineStatus::Running).await;
        r.until("speech-a", EngineStatus::Stopped).await;
        assert_eq!(r.loads_of("speech-b"), 1);
        assert_eq!(r.local.status("text-a"), EngineStatus::Running, "the other model is untouched");
        assert_eq!(r.loads_of("text-a"), 1);
    }

    #[tokio::test]
    async fn the_cloud_releases_the_local_model_unless_the_chat_uses_it() {
        let r = Rig::new();
        r.both_running().await;
        r.cfg
            .update(|c| {
                c.chat.same_as_text = false;
                c.chat.local_model = "text-a".into();
                c.asr.source = Source::Provider;
                c.text_model.source = Source::Provider;
            })
            .unwrap();
        r.until("speech-a", EngineStatus::Stopped).await;
        assert_eq!(r.local.status("text-a"), EngineStatus::Running, "the chat still uses it");

        r.cfg.update(|c| c.chat.same_as_text = true).unwrap();
        r.until("text-a", EngineStatus::Stopped).await;
        assert_eq!(r.loads_of("text-a"), 1);
    }

    #[tokio::test]
    async fn a_meeting_keeps_its_models_until_it_ends() {
        let r = Rig::new();
        r.both_running().await;
        r.meeting.send_modify(|status| status.state = SessionState::Starting);
        r.cfg
            .update(|c| {
                c.asr.source = Source::Provider;
                c.text_model.local_model = "text-b".into();
            })
            .unwrap();
        r.until("text-b", EngineStatus::Running).await;
        r.meeting.send_modify(|status| status.state = SessionState::Finishing { id: 1 });
        tokio::time::sleep(Duration::from_millis(30)).await;
        r.both_running().await;
        assert_eq!((r.loads_of("speech-a"), r.loads_of("text-a")), (1, 1), "neither was stopped and loaded again");

        r.meeting.send_modify(|status| status.state = SessionState::Idle);
        r.until("speech-a", EngineStatus::Stopped).await;
        r.until("text-a", EngineStatus::Stopped).await;
        assert_eq!(r.local.status("text-b"), EngineStatus::Running);
    }

    #[tokio::test]
    async fn a_model_released_while_it_waits_for_another_load_never_loads() {
        let r = Rig::new();
        r.loads.busy.store(true, Ordering::SeqCst);
        r.until("speech-a", EngineStatus::Loading).await;
        r.cfg.update(|c| c.text_model.source = Source::Provider).unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;
        r.loads.busy.store(false, Ordering::SeqCst);
        r.until("speech-a", EngineStatus::Running).await;
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(r.loads_of("text-a"), 0);
    }

    #[tokio::test]
    async fn a_model_selected_again_during_its_cancelled_load_loads_after_it() {
        let r = Rig::new();
        r.loads.busy.store(true, Ordering::SeqCst);
        r.until("speech-a", EngineStatus::Loading).await;
        r.cfg.update(|c| c.asr.source = Source::Provider).unwrap();
        r.until("speech-a", EngineStatus::Stopping).await;
        r.cfg.update(|c| c.asr.source = Source::Local).unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;
        r.loads.busy.store(false, Ordering::SeqCst);
        r.until("speech-a", EngineStatus::Running).await;
        assert_eq!(r.loads_of("speech-a"), 2);
    }
}
