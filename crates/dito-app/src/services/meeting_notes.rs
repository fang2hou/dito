//! Where the live meeting notes get their model: the chat model in use, on this Mac or in the cloud, as for any chat
//! (ADR-0008).

use std::sync::Arc;

use dito_core::config::{Config, Source};
use dito_core::factory::LocalBackend;
use dito_core::health::EngineStatus;
use dito_core::meeting_notes::{ModelFuture, NotesModel, NotesModelSource, Unavailable};
use dito_local::{ModelState, Snapshot};
use tokio::sync::watch;

use super::{chat_model_facts, chat_model_is_local};
use crate::state::AppState;

struct ChatNotes {
    st: Arc<AppState>,
}

pub fn notes_model_source(st: &Arc<AppState>) -> Arc<dyn NotesModelSource> {
    Arc::new(ChatNotes { st: st.clone() })
}

impl NotesModelSource for ChatNotes {
    fn loading(&self) -> bool {
        let engine = self.st.cfg.get().chat_engine().into_owned();
        chat_model_is_local(&self.st) && self.st.local.status(&engine.local_model) != EngineStatus::Running
    }

    fn model(&self) -> ModelFuture<'_> {
        Box::pin(async {
            let engine = self.st.cfg.get().chat_engine().into_owned();
            let facts = chat_model_facts(&self.st);
            let model =
                self.st.factory.text_model_for(&engine).await.map_err(|e| Unavailable::ModelFailed(e.to_string()))?;
            let max_tokens = match engine.source {
                Source::Local => engine.local_params_for(&engine.local_model).max_tokens,
                Source::Provider => engine.active_text().and_then(|text| text.params.max_tokens),
            };
            Ok(NotesModel {
                model,
                limits: facts.limits,
                local: engine.source == Source::Local,
                thinking_off: facts.thinking.is_some_and(|t| t.can_disable),
                max_tokens,
            })
        })
    }
}

/// Tells when notes whose model could not start are worth another try.
pub struct ChatModelWatch {
    cfg: watch::Receiver<Arc<Config>>,
    models: watch::Receiver<Snapshot>,
    installed: bool,
}

impl ChatModelWatch {
    pub fn new(cfg: watch::Receiver<Arc<Config>>, models: watch::Receiver<Snapshot>) -> Self {
        let mut watch = Self { cfg, models, installed: false };
        watch.installed = watch.is_installed();
        watch
    }

    fn is_installed(&self) -> bool {
        let cfg = self.cfg.borrow();
        let engine = cfg.chat_engine();
        engine.source == Source::Local && self.models.borrow().get(&engine.local_model) == Some(&ModelState::Installed)
    }

    /// Returns on every settings change and when the local chat model in use has become installed, or `false` once
    /// neither can change any more.
    pub async fn changed(&mut self) -> bool {
        loop {
            let (settings, open) = tokio::select! {
                changed = self.cfg.changed() => (true, changed.is_ok()),
                changed = self.models.changed() => (false, changed.is_ok()),
            };
            let was_installed = self.installed;
            self.installed = self.is_installed();
            if !open || settings || (self.installed && !was_installed) {
                return open;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn downloading(done: u64) -> ModelState {
        ModelState::Downloading { done, total: 2, bytes_per_sec: 1., fell_back: false, custom_host: None }
    }

    /// Everything that can wake it was sent before, so one poll tells.
    async fn wakes(watch: &mut ChatModelWatch) -> bool {
        tokio::select! {
            biased;
            open = watch.changed() => open,
            () = std::future::ready(()) => false,
        }
    }

    #[tokio::test]
    async fn notes_are_tried_again_once_when_the_chat_model_is_installed() {
        let mut config = Config::default();
        config.text_model.source = Source::Local;
        config.text_model.local_model = "chat".into();
        let (cfg, cfg_rx) = watch::channel(Arc::new(config.clone()));
        let (models, models_rx) = watch::channel(Snapshot::default());
        let set = |id: &str, state| models.send_modify(|m| drop(Arc::make_mut(m).insert(id.into(), state)));
        let mut watch = ChatModelWatch::new(cfg_rx, models_rx);

        set("chat", downloading(1));
        assert!(!wakes(&mut watch).await, "a download that runs changes nothing");
        set("other", ModelState::Installed);
        assert!(!wakes(&mut watch).await, "another model is not the one the notes need");
        set("chat", ModelState::Installed);
        assert!(wakes(&mut watch).await);
        set("other", downloading(2));
        assert!(!wakes(&mut watch).await, "an installed model that failed to start is not loaded over and over");

        cfg.send_replace(Arc::new(config));
        assert!(wakes(&mut watch).await, "a settings change is always worth a try");
    }
}
