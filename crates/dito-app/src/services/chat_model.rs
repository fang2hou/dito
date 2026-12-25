//! Keeps a separate local chat model in memory only as long as its loading choice asks
//! (`design:settings/local-models/chat-model`): always, or from opening the chat until a while after leaving it. A model
//! that only the meeting notes loaded leaves memory the same way.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dito_core::chat::{self, Limits};
use dito_core::config::{ChatLoading, Config, Source};
use dito_core::provider::ThinkingCapabilities;

use crate::state::AppState;

/// Coming back within this long keeps the model, so switching pages does not reload it.
const RELEASE_AFTER: Duration = Duration::from_secs(60);
const BUSY_RECHECK: Duration = Duration::from_secs(5);

#[derive(Default)]
pub struct ChatModelKeeper {
    open: AtomicBool,
    /// How many runs of meeting notes are going on: the model is in use for them even with the chat closed.
    notes: AtomicUsize,
    /// The model the meeting notes brought into memory, until the chat uses it or it is released.
    notes_model: Mutex<Option<String>>,
    /// Bumped by every open and leave, so a release timer older than the latest one does nothing.
    epoch: AtomicU64,
}

impl ChatModelKeeper {
    /// The chat or the meeting notes need the model now.
    fn in_use(&self) -> bool {
        self.open.load(Ordering::SeqCst) || self.notes.load(Ordering::SeqCst) > 0
    }

    /// The notes loaded the model `id`, which leaves memory after them unless the chat or the settings keep it there.
    pub(super) fn loaded_for_notes(&self, id: &str) {
        if !self.open.load(Ordering::SeqCst) {
            self.set_notes_model(Some(id.to_owned()));
        }
    }

    fn set_notes_model(&self, id: Option<String>) {
        *self.notes_model.lock().expect("notes model mutex poisoned") = id;
    }

    /// The models that may leave memory while neither the chat nor the notes need them.
    fn idle_models(&self, cfg: &Config) -> BTreeSet<String> {
        let notes_model = self.notes_model.lock().expect("notes model mutex poisoned").clone();
        let idle: BTreeSet<_> = notes_model.into_iter().chain(on_demand_model(cfg)).collect();
        &idle - &cfg.local_models_in_use()
    }
}

pub fn chat_opened(st: &Arc<AppState>) {
    st.chat_model.open.store(true, Ordering::SeqCst);
    st.chat_model.set_notes_model(None);
    in_use_again(st);
}

pub fn chat_left(st: &Arc<AppState>) {
    st.chat_model.open.store(false, Ordering::SeqCst);
    release_after(st, RELEASE_AFTER);
}

/// A run of meeting notes. A model that loads only while it is needed, or that the notes loaded, stays as long as one
/// lasts, and is released a while after the last one unless the chat has it. Its first request loads it, so a run
/// that has nothing to write loads nothing.
pub(super) struct NotesUse(Arc<AppState>);

impl NotesUse {
    pub fn begin(st: &Arc<AppState>) -> Self {
        st.chat_model.notes.fetch_add(1, Ordering::SeqCst);
        st.chat_model.epoch.fetch_add(1, Ordering::SeqCst);
        Self(st.clone())
    }
}

impl Drop for NotesUse {
    fn drop(&mut self) {
        if self.0.chat_model.notes.fetch_sub(1, Ordering::SeqCst) == 1 {
            release_after(&self.0, RELEASE_AFTER);
        }
    }
}

fn in_use_again(st: &Arc<AppState>) {
    st.chat_model.epoch.fetch_add(1, Ordering::SeqCst);
    warm_on_demand(st);
}

/// Loads a model that loads only while it is needed, ahead of its first request.
pub fn warm_on_demand(st: &Arc<AppState>) {
    if let Some(id) = on_demand_model(&st.cfg.get()) {
        warm(st, id);
    }
}

/// Releases the idle models after `delay`, or once the reply in flight has ended, unless it is needed again first.
fn release_after(st: &Arc<AppState>, delay: Duration) {
    let keeper = &st.chat_model;
    let epoch = keeper.epoch.fetch_add(1, Ordering::SeqCst) + 1;
    let st = st.clone();
    st.rt.clone().spawn(async move {
        tokio::time::sleep(delay).await;
        while st.chat_model.epoch.load(Ordering::SeqCst) == epoch && !st.chat_model.in_use() {
            let releasing = st.clone();
            if tokio::task::spawn_blocking(move || release(&releasing)).await.unwrap_or(true) {
                return;
            }
            tokio::time::sleep(BUSY_RECHECK).await;
        }
    });
}

/// Follows every settings change: a chat model that now loads only on demand is released while the chat is closed or
/// loaded while it is open. Keeping one always loaded and releasing a replaced one is `follow_local_models`' job.
pub fn follow_chat_model(st: &Arc<AppState>) {
    let (st, mut cfg) = (st.clone(), st.cfg.subscribe());
    st.rt.clone().spawn(async move {
        loop {
            let on_demand = on_demand_model(&cfg.borrow_and_update());
            match on_demand {
                Some(id) if st.chat_model.in_use() => warm(&st, id),
                Some(_) => release_after(&st, Duration::ZERO),
                None => {}
            }
            if cfg.changed().await.is_err() {
                break;
            }
        }
    });
}

fn on_demand_model(cfg: &Config) -> Option<String> {
    (cfg.chat.loading == ChatLoading::WhileOpen).then(|| cfg.separate_chat_model().map(str::to_owned)).flatten()
}

fn warm(st: &Arc<AppState>, id: String) {
    let local = st.local.clone();
    st.rt.spawn(async move { local.warm(&id).await });
}

/// `false` while a model is still in use, or a dictation or a command is going on: a command lets go of the model
/// between its steps, and a model that is unloading refuses it. A model the settings keep loaded, for dictation or the
/// chat, stays.
fn release(st: &AppState) -> bool {
    if st.dictation.hud().borrow().is_busy() {
        return false;
    }
    let released = st.chat_model.idle_models(&st.cfg.get()).iter().all(|id| st.local.release(id));
    if released {
        st.chat_model.set_notes_model(None);
    }
    released
}

/// What the chat needs to know about the chat model in use.
pub struct ModelFacts {
    /// Names the model in `chat.thinking` of the configuration.
    pub key: String,
    pub limits: Limits,
    pub thinking: Option<ThinkingCapabilities>,
    /// The reasoning effort a cloud configuration names, which is the choice until another is saved.
    pub configured: Option<String>,
}

pub fn chat_model_facts(st: &AppState) -> ModelFacts {
    let cfg = st.cfg.get();
    let engine = cfg.chat_engine();
    match engine.source {
        Source::Local => {
            let capabilities = st.models.spec(&engine.local_model).and_then(|spec| spec.text_capabilities);
            ModelFacts {
                key: format!("local:{}", engine.local_model),
                limits: Limits::local(capabilities.as_ref()),
                thinking: capabilities.and_then(|c| c.thinking),
                configured: None,
            }
        }
        Source::Provider => {
            let active = engine.active_text();
            ModelFacts {
                key: format!("cloud:{}", active.as_ref().map_or("", |t| t.id.as_str())),
                limits: Limits::CLOUD,
                thinking: Some(chat::CLOUD_THINKING),
                configured: active.map(|t| t.params.reasoning_effort.as_str().to_owned()),
            }
        }
    }
}

/// The choice saved for this model, else the effort its cloud configuration names, else the model's default.
pub fn chat_thinking_choice(st: &AppState, facts: &ModelFacts) -> Option<&'static str> {
    let capabilities = facts.thinking.as_ref()?;
    let cfg = st.cfg.get();
    let saved = cfg.chat.thinking.get(&facts.key).map(String::as_str).or(facts.configured.as_deref());
    chat::thinking_choice(capabilities, saved)
}

pub fn chat_model_label(st: &AppState) -> String {
    let cfg = st.cfg.get();
    let engine = cfg.chat_engine();
    match engine.source {
        Source::Local => {
            st.models.spec(&engine.local_model).map_or_else(|| engine.local_model.clone(), |s| s.name.clone())
        }
        Source::Provider => engine.active_text().map(|t| t.target.model().to_owned()).unwrap_or_default(),
    }
}

/// Whether the chat model in use runs on this Mac.
pub fn chat_model_is_local(st: &AppState) -> bool {
    st.cfg.get().chat_engine().source == Source::Local
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_model_only_the_notes_loaded_leaves_after_them_and_one_dictation_keeps_stays() {
        let keeper = ChatModelKeeper::default();
        let mut cfg = Config::default();
        cfg.chat.same_as_text = true;
        let shared = cfg.text_model.local_model.clone();
        cfg.polish.enabled = false;
        assert!(keeper.idle_models(&cfg).is_empty(), "the notes did not load it");
        keeper.loaded_for_notes(&shared);
        assert_eq!(keeper.idle_models(&cfg), BTreeSet::from([shared]));
        cfg.polish.enabled = true;
        assert!(keeper.idle_models(&cfg).is_empty(), "polishing keeps it loaded");
    }
}
