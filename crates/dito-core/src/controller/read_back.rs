//! Reads an inserted dictation again, once, to suggest the words the user corrected (ADR-0008). It runs beside the
//! actor, which only says when the next recording is under way; no text of the field reaches the actor or the log.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{oneshot, watch};
use tracing::{Instrument, Span};

use super::env::{CorrectionSource, Deps};
use crate::config::{Config, ConfigStore};
use crate::i18n::Lang;
use crate::pipeline::Output;
use crate::store::Store;
use crate::trace_log;
use crate::wordbook_learn::{LearnedCandidate, extract_candidates};
use crate::wordbook_suggestions::WordbookSuggestions;

/// Long enough to read a sentence, move the caret to a word and type it again through an input method, which takes
/// five to nine seconds. Much longer, and a chat message is sent and its field empty before it is read.
pub(super) const READ_BACK_DELAY: Duration = Duration::from_secs(10);

/// A dictation waiting to be read again.
pub(super) struct ReadBack {
    now: oneshot::Sender<()>,
}

struct Dictated {
    raw: String,
    inserted: String,
    lang: Option<Lang>,
}

impl ReadBack {
    /// For a dictation that was just inserted. `None` while the suggestions are off: the field is not even looked at.
    pub(super) fn schedule(
        deps: &Deps,
        suggestions: Arc<WordbookSuggestions>,
        out: &Output,
        span: Span,
    ) -> Option<Self> {
        if !deps.config.get().wordbook_suggestions {
            return None;
        }
        let (now, next_recording) = oneshot::channel();
        let dictated = Dictated { raw: out.raw.clone(), inserted: out.text().to_owned(), lang: out.spoken_lang };
        let (source, config, store) = (deps.env.corrections.clone(), deps.config.clone(), deps.store.clone());
        tokio::spawn(
            async move {
                let found = read_back(source, &config, store, dictated, next_recording).await;
                suggestions.record(found.unwrap_or_default());
            }
            .instrument(span),
        );
        Some(Self { now })
    }

    /// The next recording is under way, so the user is done with this text.
    pub(super) fn now(self) {
        let _ = self.now.send(());
    }
}

async fn read_back(
    source: Arc<dyn CorrectionSource>,
    config: &ConfigStore,
    store: Arc<Store>,
    dictated: Dictated,
    next_recording: oneshot::Receiver<()>,
) -> Option<Vec<LearnedCandidate>> {
    let mut settings = config.subscribe();
    let marking = tokio::task::spawn_blocking({
        let source = source.clone();
        move || source.mark(&dictated.inserted).map(|span| (span, dictated))
    });
    let (span, dictated) = marking.await.ok()??;
    tokio::select! {
        biased;
        _ = settings.wait_for(|config| !config.wordbook_suggestions) => return None,
        () = tokio::time::sleep(READ_BACK_DELAY) => {}
        Ok(()) = next_recording => {}
    }
    let learning = tokio::task::spawn_blocking(move || {
        let edited = span.read_back()?;
        let existing = store.wordbook_entries(None).ok()?;
        let Dictated { raw, inserted, lang } = dictated;
        let reading = |text: &str| source.reading(text, lang);
        Some(extract_candidates(&raw, &inserted, &edited, &existing, lang, &reading))
    });
    // The error of a task that panicked quotes the panic, which can hold the text, so it is not logged.
    let found = learning.await.ok()??;
    trace_log!(suggestions = found.len(), "inserted text read again");
    Some(found)
}

/// Empties the list whenever the suggestions are switched off, wherever that happens.
pub(super) async fn clear_when_switched_off(
    mut settings: watch::Receiver<Arc<Config>>,
    suggestions: Arc<WordbookSuggestions>,
) {
    while settings.changed().await.is_ok() {
        if !settings.borrow_and_update().wordbook_suggestions {
            suggestions.clear();
        }
    }
}
