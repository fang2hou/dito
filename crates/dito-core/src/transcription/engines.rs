//! The engines a session uses: the ones the settings select now, asked for again by every utterance and every
//! paragraph. The session holds none of them in between, so a model that was replaced can leave memory (ADR-0002).

use std::sync::Arc;
use std::time::Duration;

use crate::config::{Config, ConfigStore, EngineConfig};
use crate::error::ProviderResult;
use crate::factory::Engines;
use crate::health::EngineStatus;
use crate::provider::{TextModel, Transcriber};

/// A stopped worker gets a few seconds to exit, and a model stopped while it loads ends with its load.
const STOP_LIMIT: Duration = Duration::from_secs(30);
const STOP_POLL: Duration = Duration::from_millis(50);

#[derive(Clone)]
pub(super) struct CurrentEngines {
    pub engines: Arc<dyn Engines>,
    pub config: Arc<ConfigStore>,
}

impl CurrentEngines {
    /// The speech engine and the settings that selected it. A local model that is not running is loaded.
    pub async fn transcriber(&self) -> (Arc<Config>, ProviderResult<Arc<dyn Transcriber>>) {
        let status = |cfg: &Config| self.engines.transcriber_status(cfg);
        self.follow(|cfg| &cfg.asr, status, |cfg| async move { self.engines.transcriber(&cfg).await }).await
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
        let status = |cfg: &Config| self.engines.text_model_status(cfg);
        self.follow(|cfg| &cfg.text_model, status, |cfg| async move { self.engines.text_model(&cfg).await }).await
    }

    /// Asks for the engine once the model has finished stopping, and starts over when the settings select another one
    /// meanwhile: a load that still waits would bring back a model that was already released, for good.
    async fn follow<T, F: Future<Output = T>>(
        &self,
        selected: impl Fn(&Config) -> &EngineConfig,
        status: impl Fn(&Config) -> Option<EngineStatus>,
        resolve: impl Fn(Arc<Config>) -> F,
    ) -> (Arc<Config>, T) {
        let mut settings = self.config.subscribe();
        loop {
            let cfg = settings.borrow_and_update().clone();
            let engine = async {
                let stopped = async {
                    while status(&cfg) == Some(EngineStatus::Stopping) {
                        tokio::time::sleep(STOP_POLL).await;
                    }
                };
                let _ = tokio::time::timeout(STOP_LIMIT, stopped).await;
                resolve(cfg.clone()).await
            };
            let replaced = async {
                let _ = settings.wait_for(|now| selected(now) != selected(&cfg)).await;
            };
            let engine = tokio::select! {
                biased;
                engine = engine => Some(engine),
                () = replaced => None,
            };
            if let Some(engine) = engine {
                return (cfg, engine);
            }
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

    /// Local models as the real backend serves them: asking for one that is not running loads it.
    pub struct StubModels {
        pub asr: Arc<dyn Transcriber>,
        pub text: Arc<dyn TextModel>,
        pub status: Mutex<HashMap<String, EngineStatus>>,
        pub loads: Mutex<Vec<String>>,
        /// How many of the next loads fail.
        pub refuse: AtomicUsize,
        /// A model whose load never ends.
        pub stuck: Option<String>,
    }

    impl Default for StubModels {
        fn default() -> Self {
            Self {
                asr: Arc::new(MockTranscriber::new("heard")),
                text: Arc::new(MockTextModel::default()),
                status: Mutex::default(),
                loads: Mutex::default(),
                refuse: AtomicUsize::new(0),
                stuck: None,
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
            match self.status_of(id) {
                EngineStatus::Running => return Ok(()),
                EngineStatus::Stopping => {
                    return Err(ProviderError::retryable(ErrorKind::Unavailable, "model is stopping"));
                }
                _ => self.loads.lock().unwrap().push(id.into()),
            }
            if self.stuck.as_deref() == Some(id) {
                std::future::pending::<()>().await;
            }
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
    pub fn current(engines: Arc<StubModels>) -> (CurrentEngines, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let config = Arc::new(ConfigStore::open(dir.path().join("config.toml")).unwrap());
        config
            .update(|c| {
                c.asr.local_model = "speech-a".into();
                c.text_model.local_model = "text-a".into();
            })
            .unwrap();
        (CurrentEngines { engines, config }, dir)
    }

    #[tokio::test(start_paused = true)]
    async fn a_load_that_never_ended_is_given_up_when_another_model_is_selected() {
        let models = Arc::new(StubModels { stuck: Some("speech-a".into()), ..StubModels::default() });
        let (engines, _dir) = current(models.clone());
        let config = engines.config.clone();
        let asked = tokio::spawn(async move { engines.transcriber().await });
        tokio::time::sleep(Duration::from_secs(1)).await;
        config.update(|c| c.text_model.local_model = "text-b".into()).unwrap();
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(models.loads(), ["speech-a"], "another setting leaves the load alone");

        config.update(|c| c.asr.local_model = "speech-b".into()).unwrap();
        let (cfg, asr) = asked.await.unwrap();
        assert!(asr.is_ok());
        assert_eq!(cfg.asr.local_model, "speech-b");
        assert_eq!(models.loads(), ["speech-a", "speech-b"]);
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
