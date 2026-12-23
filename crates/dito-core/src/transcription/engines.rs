//! The engines a session uses: the ones the settings select now, asked for again by every utterance and every
//! paragraph. The session holds none of them in between, so a model that was replaced can leave memory (ADR-0002).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::config::{Config, ConfigStore, EngineConfig, Source};
use crate::error::{ErrorKind, ProviderError, ProviderResult};
use crate::factory::Engines;
use crate::health::EngineStatus;
use crate::provider::{TextModel, Transcriber};

/// A stopped worker gets a few seconds to exit, and a model stopped while it loads ends with its load.
const STOP_LIMIT: Duration = Duration::from_secs(30);
const STOP_POLL: Duration = Duration::from_millis(50);

pub(super) struct CurrentEngines {
    pub engines: Arc<dyn Engines>,
    config: Arc<ConfigStore>,
    speech: Stage,
    text: Stage,
}

struct Stage {
    /// `None` while the stage is switched off.
    selected: fn(&Config) -> Option<&EngineConfig>,
    status: fn(&dyn Engines, &Config) -> Option<EngineStatus>,
    failed: Mutex<Option<FailedLoad>>,
}

/// A local model that could not be loaded, and the status that left it in. While both are unchanged nobody selected or
/// started another load, so asking again would only repeat it.
struct FailedLoad {
    model: String,
    status: EngineStatus,
    error: ProviderError,
}

impl Stage {
    fn local_model<'a>(&self, cfg: &'a Config) -> Option<&'a str> {
        (self.selected)(cfg).filter(|engine| engine.source == Source::Local).map(|engine| engine.local_model.as_str())
    }
}

impl CurrentEngines {
    pub fn new(engines: Arc<dyn Engines>, config: Arc<ConfigStore>) -> Self {
        let speech = Stage {
            selected: |cfg| Some(&cfg.asr),
            status: |engines, cfg| engines.transcriber_status(cfg),
            failed: Mutex::default(),
        };
        let text = Stage {
            selected: |cfg| cfg.polish.enabled.then_some(&cfg.text_model),
            status: |engines, cfg| engines.text_model_status(cfg),
            failed: Mutex::default(),
        };
        Self { engines, config, speech, text }
    }

    /// The speech engine and the settings that selected it. A local model that is not running is loaded.
    pub async fn transcriber(&self) -> (Arc<Config>, ProviderResult<Arc<dyn Transcriber>>) {
        self.ask(&self.speech, |engines, cfg| async move { engines.transcriber(&cfg).await }).await
    }

    /// The speech engine if it is ready. Never loads a model.
    pub async fn ready_transcriber(&self) -> Option<(Arc<Config>, Arc<dyn Transcriber>)> {
        let cfg = self.config.get();
        match self.engines.transcriber_status(&cfg) {
            None | Some(EngineStatus::Remote | EngineStatus::Running) => {
                let asr = self.engines.transcriber(&cfg).await.ok()?;
                Some((cfg, asr))
            }
            Some(_) => None,
        }
    }

    /// The text model, `None` while polishing is off, and the settings that selected it. As [`Self::transcriber`].
    pub async fn text_model(&self) -> (Arc<Config>, ProviderResult<Option<Arc<dyn TextModel>>>) {
        self.ask(&self.text, |engines, cfg| async move { engines.text_model(&cfg).await }).await
    }

    /// Asks for the engine once its model has finished stopping. The request runs as a task of its own, so a caller
    /// that gives up never cancels a load: others may be waiting for it, and the next one could start beside it.
    /// A model that is no longer selected by the time it is ready is released by `follow_local_models`.
    async fn ask<T, F>(
        &self,
        stage: &Stage,
        resolve: impl Fn(Arc<dyn Engines>, Arc<Config>) -> F,
    ) -> (Arc<Config>, ProviderResult<T>)
    where
        T: Send + 'static,
        F: Future<Output = ProviderResult<T>> + Send + 'static,
    {
        let status = |cfg: &Config| (stage.status)(self.engines.as_ref(), cfg);
        loop {
            let stopped = async {
                while status(&self.config.get()) == Some(EngineStatus::Stopping) {
                    tokio::time::sleep(STOP_POLL).await;
                }
            };
            let _ = tokio::time::timeout(STOP_LIMIT, stopped).await;
            let cfg = self.config.get();
            let model = stage.local_model(&cfg);
            if let Some(failed) = stage.failed.lock().expect("failed load mutex poisoned").as_ref()
                && model == Some(failed.model.as_str())
                && status(&cfg).as_ref() == Some(&failed.status)
            {
                return (cfg, Err(failed.error.clone()));
            }
            let engine = tokio::spawn(resolve(self.engines.clone(), cfg.clone()))
                .await
                .unwrap_or_else(|e| Err(ProviderError::new(ErrorKind::Other, e.to_string())));
            let failed = match (&engine, model, status(&cfg)) {
                (Err(error), Some(model), Some(status @ EngineStatus::Failed(_))) => {
                    Some(FailedLoad { model: model.to_owned(), status, error: error.clone() })
                }
                _ => None,
            };
            *stage.failed.lock().expect("failed load mutex poisoned") = failed;
            if engine.is_err() && stage.local_model(&self.config.get()) != model {
                continue;
            }
            return (cfg, engine);
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::error::{ErrorKind, ProviderError};
    use crate::provider::Router;
    use crate::provider::mock::{MockTextModel, MockTranscriber};

    /// Local models as the real backend serves them: asking for one that is not running loads it, one at a time.
    pub struct StubModels {
        pub asr: Arc<dyn Transcriber>,
        pub text: Arc<dyn TextModel>,
        pub status: Mutex<HashMap<String, EngineStatus>>,
        pub loads: Mutex<Vec<String>>,
        /// How many of the next loads fail.
        pub refuse: AtomicUsize,
        /// How long a load takes.
        pub load_time: Duration,
        /// Loads whose caller went away before they ended, which the real backend cancels.
        pub abandoned: AtomicUsize,
        pub load_lock: tokio::sync::Mutex<()>,
    }

    impl Default for StubModels {
        fn default() -> Self {
            Self {
                asr: Arc::new(MockTranscriber::new("heard")),
                text: Arc::new(MockTextModel::default()),
                status: Mutex::default(),
                loads: Mutex::default(),
                refuse: AtomicUsize::new(0),
                load_time: Duration::ZERO,
                abandoned: AtomicUsize::new(0),
                load_lock: tokio::sync::Mutex::default(),
            }
        }
    }

    impl StubModels {
        pub fn set(&self, id: &str, status: EngineStatus) {
            self.status.lock().unwrap().insert(id.into(), status);
        }

        pub fn loads(&self) -> Vec<String> {
            self.loads.lock().unwrap().clone()
        }

        fn status_of(&self, id: &str) -> EngineStatus {
            self.status.lock().unwrap().get(id).cloned().unwrap_or(EngineStatus::Stopped)
        }

        async fn load(&self, id: &str) -> ProviderResult<()> {
            struct Loading<'a>(&'a AtomicUsize);
            impl Drop for Loading<'_> {
                fn drop(&mut self) {
                    self.0.fetch_add(1, Ordering::SeqCst);
                }
            }
            let _one_at_a_time = self.load_lock.lock().await;
            match self.status_of(id) {
                EngineStatus::Running => return Ok(()),
                EngineStatus::Stopping => {
                    return Err(ProviderError::retryable(ErrorKind::Unavailable, "model is stopping"));
                }
                _ => self.loads.lock().unwrap().push(id.into()),
            }
            let loading = Loading(&self.abandoned);
            tokio::time::sleep(self.load_time).await;
            std::mem::forget(loading);
            if self.refuse.try_update(Ordering::SeqCst, Ordering::SeqCst, |left| left.checked_sub(1)).is_ok() {
                self.set(id, EngineStatus::Failed("no memory".into()));
                return Err(ProviderError::retryable(ErrorKind::Unavailable, "no memory"));
            }
            self.set(id, EngineStatus::Running);
            Ok(())
        }
    }

    #[async_trait::async_trait]
    impl Engines for StubModels {
        async fn transcriber(&self, cfg: &Config) -> ProviderResult<Arc<dyn Transcriber>> {
            self.load(&cfg.asr.local_model).await.map(|()| self.asr.clone())
        }
        async fn text_model(&self, cfg: &Config) -> ProviderResult<Option<Arc<dyn TextModel>>> {
            if !cfg.polish.enabled {
                return Ok(None);
            }
            self.load(&cfg.text_model.local_model).await.map(|()| Some(self.text.clone()))
        }
        async fn router(&self, _: &Config) -> ProviderResult<Arc<dyn Router>> {
            unreachable!("a meeting routes nothing")
        }
        fn text_model_status(&self, cfg: &Config) -> Option<EngineStatus> {
            Some(self.status_of(&cfg.text_model.local_model))
        }
        fn transcriber_status(&self, cfg: &Config) -> Option<EngineStatus> {
            Some(self.status_of(&cfg.asr.local_model))
        }
    }

    /// `speech-a` and `text-a` are selected. The folder holds the settings and goes with the returned guard.
    pub fn current(engines: Arc<StubModels>) -> (Arc<CurrentEngines>, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let config = Arc::new(ConfigStore::open(dir.path().join("config.toml")).unwrap());
        config
            .update(|c| {
                c.asr.local_model = "speech-a".into();
                c.text_model.local_model = "text-a".into();
            })
            .unwrap();
        (Arc::new(CurrentEngines::new(engines, config)), dir)
    }

    const LOAD: Duration = Duration::from_secs(20);

    fn slow_models() -> Arc<StubModels> {
        Arc::new(StubModels { load_time: LOAD, ..StubModels::default() })
    }

    #[tokio::test(start_paused = true)]
    async fn a_load_ends_before_the_next_one_when_another_model_is_selected() {
        let models = slow_models();
        let (engines, _dir) = current(models.clone());
        let (asking, started) = (engines.clone(), tokio::time::Instant::now());
        let asked = tokio::spawn(async move { asking.transcriber().await.1.is_ok() });
        tokio::time::sleep(LOAD / 2).await;
        engines.config.update(|c| c.asr.local_model = "speech-b".into()).unwrap();
        assert!(asked.await.unwrap());
        assert_eq!((models.loads(), started.elapsed().as_secs()), (vec!["speech-a".to_owned()], LOAD.as_secs()));

        assert_eq!(engines.transcriber().await.0.asr.local_model, "speech-b");
        assert_eq!(models.loads(), ["speech-a", "speech-b"]);
        assert_eq!(models.abandoned.load(Ordering::SeqCst), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn a_caller_that_gives_up_leaves_the_load_running_for_the_others() {
        let models = slow_models();
        let (engines, _dir) = current(models.clone());
        assert!(tokio::time::timeout(LOAD / 2, engines.text_model()).await.is_err());
        assert!(models.text_model(&engines.config.get()).await.is_ok(), "the chat waits for the same model");
        assert_eq!((models.loads().len(), models.abandoned.load(Ordering::SeqCst)), (1, 0));
    }

    #[tokio::test(start_paused = true)]
    async fn a_model_that_failed_to_load_is_left_alone_until_it_was_started_or_replaced() {
        let models = Arc::new(StubModels::default());
        models.refuse.store(1, Ordering::SeqCst);
        let (engines, _dir) = current(models.clone());
        for _ in 0..3 {
            assert_eq!(engines.transcriber().await.1.err().unwrap().message, "no memory");
        }
        assert_eq!(models.loads(), ["speech-a"]);

        // Started from the Models page, it runs; a worker that then crashes is loaded again.
        models.set("speech-a", EngineStatus::Running);
        assert!(engines.transcriber().await.1.is_ok());
        models.set("speech-a", EngineStatus::Failed("worker exited".into()));
        assert!(engines.transcriber().await.1.is_ok());
        assert_eq!(models.loads(), ["speech-a", "speech-a"]);

        models.set("speech-a", EngineStatus::Stopped);
        models.refuse.store(1, Ordering::SeqCst);
        assert!(engines.transcriber().await.1.is_err());
        engines.config.update(|c| c.asr.local_model = "speech-b".into()).unwrap();
        assert!(engines.transcriber().await.1.is_ok(), "the model that replaced it is loaded");

        models.refuse.store(1, Ordering::SeqCst);
        assert!(engines.text_model().await.1.is_err());
        engines.config.update(|c| c.polish.enabled = false).unwrap();
        assert!(matches!(engines.text_model().await.1, Ok(None)), "nothing is missing while polishing is off");
    }

    #[tokio::test(start_paused = true)]
    async fn a_model_picked_while_the_other_one_fails_to_load_is_used_at_once() {
        let models = slow_models();
        models.refuse.store(1, Ordering::SeqCst);
        let (engines, _dir) = current(models.clone());
        let asking = engines.clone();
        let asked = tokio::spawn(async move { asking.transcriber().await });
        tokio::time::sleep(LOAD / 2).await;
        engines.config.update(|c| c.asr.local_model = "speech-b".into()).unwrap();
        let (cfg, asr) = asked.await.unwrap();
        assert!(asr.is_ok());
        assert_eq!(cfg.asr.local_model, "speech-b");
    }

    #[tokio::test(start_paused = true)]
    async fn a_model_being_stopped_is_loaded_again_only_once_it_has_stopped() {
        let models = Arc::new(StubModels::default());
        models.set("text-a", EngineStatus::Stopping);
        let (engines, _dir) = current(models.clone());
        let asked = tokio::spawn(async move { engines.text_model().await.1.is_ok() });
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert!(!asked.is_finished() && models.loads().is_empty());
        models.set("text-a", EngineStatus::Stopped);
        assert!(asked.await.unwrap());
        assert_eq!(models.loads(), ["text-a"]);
    }
}
