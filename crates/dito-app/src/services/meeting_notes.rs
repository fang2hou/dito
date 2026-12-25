//! Where the meeting notes get their model: the chat model in use, on this Mac or in the cloud, as for any chat
//! (ADR-0008); and what has them finished after a meeting nobody has open.

use std::sync::Arc;

use dito_core::config::{Config, Source};
use dito_core::factory::LocalBackend;
use dito_core::health::EngineStatus;
use dito_core::i18n::{Lang, Tr};
use dito_core::meeting_notes::{Cadence, ModelFuture, NotesDeps, NotesModel, NotesModelSource, Unavailable};
use dito_core::transcription::TranscriptionStatus;
use dito_local::{ModelState, Snapshot};
use tokio::sync::watch;

use super::chat_model::NotesUse;
use super::{chat_model_facts, chat_model_is_local};
use crate::state::AppState;

struct ChatNotes {
    st: Arc<AppState>,
    _use: NotesUse,
}

/// What a run of notes needs, following the session `status` tells about.
pub fn meeting_notes_deps(st: &Arc<AppState>, status: watch::Receiver<TranscriptionStatus>) -> NotesDeps {
    let cfg = st.cfg.get();
    let lang = cfg.general.lang();
    NotesDeps {
        store: st.store.clone(),
        status,
        dictation: st.dictation.hud(),
        source: Arc::new(ChatNotes { st: st.clone(), _use: NotesUse::begin(st) }),
        me: lang.tr(Tr::TranscriptionMe).to_owned(),
        others: lang.tr(Tr::TranscriptionOthers).to_owned(),
        prior: cfg.general.preferred_language.code().and_then(Lang::from_tag),
        offset_secs: dito_platform::local_utc_offset_secs(),
        cadence: Cadence::default(),
    }
}

/// Has a local chat model finish the notes of every meeting as it ends, and drops what an earlier chat model failed at.
pub fn follow_meeting_notes(st: &Arc<AppState>) {
    let notes = st.clone();
    st.rt.spawn(async move {
        let status = notes.transcription.subscribe();
        notes.meeting_notes.follow(status.clone(), || meeting_notes_deps(&notes, status.clone())).await;
    });
    let st = st.clone();
    st.rt.clone().spawn(async move {
        let mut model = ChatModelWatch::new(st.cfg.subscribe(), st.models.subscribe());
        while model.changed().await {
            st.meeting_notes.model_changed();
        }
    });
}

/// Identifies the cloud chat model in use by its configuration and everything that says where a request goes.
pub fn cloud_chat_model(cfg: &Config) -> Option<String> {
    let engine = cfg.chat_engine();
    (engine.source == Source::Provider)
        .then(|| engine.active_text().map(|text| format!("{} {:?}", text.id, text.target)).unwrap_or_default())
}

impl NotesModelSource for ChatNotes {
    fn loading(&self) -> bool {
        let engine = self.st.cfg.get().chat_engine().into_owned();
        chat_model_is_local(&self.st) && self.st.local.status(&engine.local_model) != EngineStatus::Running
    }

    fn stopping(&self) -> bool {
        let engine = self.st.cfg.get().chat_engine().into_owned();
        chat_model_is_local(&self.st) && self.st.local.status(&engine.local_model) == EngineStatus::Stopping
    }

    fn cloud(&self) -> Option<String> {
        cloud_chat_model(&self.st.cfg.get())
    }

    fn model(&self) -> ModelFuture<'_> {
        Box::pin(async {
            let cfg = self.st.cfg.get();
            let engine = cfg.chat_engine().into_owned();
            let facts = chat_model_facts(&self.st);
            let loads = engine.source == Source::Local
                && matches!(self.st.local.status(&engine.local_model), EngineStatus::Stopped | EngineStatus::Failed(_));
            let model =
                self.st.factory.text_model_for(&engine).await.map_err(|e| Unavailable::ModelFailed(e.to_string()))?;
            if loads {
                self.st.chat_model.loaded_for_notes(&engine.local_model);
            }
            let max_tokens = match engine.source {
                Source::Local => engine.local_params_for(&engine.local_model).max_tokens,
                Source::Provider => engine.active_text().and_then(|text| text.params.max_tokens),
            };
            Ok(NotesModel {
                model,
                limits: facts.limits,
                cloud: cloud_chat_model(&cfg),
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
