//! Keeps the local models in memory in step with the settings, whichever screen changed them.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Duration;

use dito_core::config::{Config, Source};
use dito_core::factory::LocalBackend;
use dito_core::health::EngineStatus;
use dito_local::LocalEngines;
use tokio::sync::watch;
use tokio::task::AbortHandle;

/// How often a model that was still in use when its selection ended is tried again.
const RELEASE_RETRY: Duration = Duration::from_secs(1);

/// Follows every settings change: releases the models that nothing selects any more, then loads the ones that are new.
/// A model that a request still uses is released after it. A model the user stopped by hand stays
/// stopped: only newly selected ones start.
pub async fn follow_local_models(local: Arc<LocalEngines>, mut cfg: watch::Receiver<Arc<Config>>) {
    let (mut held, mut started) = (BTreeSet::new(), BTreeSet::new());
    let mut loads: HashMap<String, AbortHandle> = HashMap::new();
    loop {
        let config = cfg.borrow_and_update().clone();
        let selected = selected_models(&config);
        for id in &held - &selected {
            // A load that still waits for another one has nothing to release and would start later. One that runs is
            // left to finish, because a request may be waiting for it.
            if let Some(load) = loads.remove(&id).filter(|_| local.status(&id) == EngineStatus::Stopped) {
                load.abort();
            }
            let (local, model) = (local.clone(), id.clone());
            if tokio::task::spawn_blocking(move || local.release(&model)).await.unwrap_or(true) {
                held.remove(&id);
            }
        }
        let still_used = !held.is_subset(&selected);
        held.extend(selected);
        let wanted = config.local_models_in_use();
        for id in wanted.difference(&started) {
            if local.status(id) == EngineStatus::Stopped {
                let (local, model) = (local.clone(), id.clone());
                let load = tokio::spawn(async move { local.warm(&model).await });
                loads.insert(id.clone(), load.abort_handle());
            }
        }
        started = wanted;
        tokio::select! {
            changed = cfg.changed() => if changed.is_err() { break },
            () = tokio::time::sleep(RELEASE_RETRY), if still_used => {}
        }
    }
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
            tokio::spawn(follow_local_models(local.clone(), cfg.subscribe()));
            Self { loads, local, cfg, _dir: dir }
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
    async fn a_model_in_use_is_released_once_nobody_holds_its_engine() {
        let r = Rig::new();
        r.both_running().await;
        // Any request holds its engine until it ends.
        let speech = r.local.transcriber("speech-a").await.unwrap();
        let text = r.local.router("text-a").await.unwrap();
        r.cfg
            .update(|c| {
                c.asr.source = Source::Provider;
                c.text_model.local_model = "text-b".into();
            })
            .unwrap();
        r.until("text-b", EngineStatus::Running).await;
        r.cfg.update(|c| c.text_model.source = Source::Provider).unwrap();
        r.until("text-b", EngineStatus::Stopped).await;
        assert_eq!(r.local.status("speech-a"), EngineStatus::Running);
        assert_eq!(r.local.status("text-a"), EngineStatus::Running);

        drop((speech, text));
        r.until("speech-a", EngineStatus::Stopped).await;
        r.until("text-a", EngineStatus::Stopped).await;
        assert_eq!((r.loads_of("speech-a"), r.loads_of("text-a")), (1, 1));
    }

    #[tokio::test]
    async fn a_model_deselected_while_it_loads_or_waits_to_load_does_not_stay() {
        let r = Rig::new();
        r.both_running().await;
        r.cfg
            .update(|c| {
                c.text_model.source = Source::Provider;
                c.chat.same_as_text = false;
                c.chat.local_model = "text-b".into();
            })
            .unwrap();
        r.until("text-b", EngineStatus::Running).await;
        r.loads.busy.store(true, Ordering::SeqCst);
        r.cfg
            .update(|c| {
                c.asr.local_model = "speech-b".into();
                c.text_model.source = Source::Local;
            })
            .unwrap();
        r.until("speech-b", EngineStatus::Loading).await;
        r.cfg
            .update(|c| {
                c.asr.source = Source::Provider;
                c.text_model.source = Source::Provider;
                c.chat.same_as_text = true;
            })
            .unwrap();
        // Models are released in the order of their ids, so by now the follower is past the other two.
        r.until("text-b", EngineStatus::Stopped).await;
        assert_eq!(r.local.status("speech-b"), EngineStatus::Loading, "a request may be waiting for it");
        r.loads.busy.store(false, Ordering::SeqCst);
        r.until("speech-b", EngineStatus::Stopped).await;
        // Loads take turns, so this one ends after any that was waiting before it.
        r.local.warm("speech-a").await;
        assert_eq!(r.loads_of("text-a"), 1, "only the first selection loaded it");
    }

    #[tokio::test]
    async fn a_model_another_request_waits_to_load_is_released_after_it_was_deselected() {
        let r = Rig::new();
        r.both_running().await;
        r.local.unload("speech-a");
        r.loads.busy.store(true, Ordering::SeqCst);
        let first = tokio::spawn({
            let local = r.local.clone();
            async move { local.warm("speech-b").await }
        });
        r.until("speech-b", EngineStatus::Loading).await;
        // A meeting that starts asks for the selected model, behind the load that runs.
        let meeting = tokio::spawn({
            let local = r.local.clone();
            async move { local.transcriber("speech-a").await.is_ok() }
        });
        tokio::task::yield_now().await;
        r.cfg.update(|c| c.asr.source = Source::Provider).unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        r.loads.busy.store(false, Ordering::SeqCst);
        first.await.unwrap();
        assert!(meeting.await.unwrap());
        assert_eq!(r.loads_of("speech-a"), 2);
        r.until("speech-a", EngineStatus::Stopped).await;
    }

    #[tokio::test]
    async fn a_model_selected_again_while_it_loads_loads_once() {
        let r = Rig::new();
        r.both_running().await;
        r.loads.busy.store(true, Ordering::SeqCst);
        r.cfg.update(|c| c.asr.local_model = "speech-b".into()).unwrap();
        r.until("speech-b", EngineStatus::Loading).await;
        r.cfg
            .update(|c| {
                c.asr.source = Source::Provider;
                c.text_model.source = Source::Provider;
            })
            .unwrap();
        r.until("text-a", EngineStatus::Stopped).await;
        r.cfg.update(|c| c.asr.source = Source::Local).unwrap();
        r.loads.busy.store(false, Ordering::SeqCst);
        r.until("speech-b", EngineStatus::Running).await;
        assert_eq!(r.loads_of("speech-b"), 1);
    }
}
