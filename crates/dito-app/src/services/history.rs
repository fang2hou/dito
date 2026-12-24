//! Re-running transcription or polish on saved history entries, updating the stored row.

use std::sync::Arc;

use anyhow::Result;
use dito_core::controller::{self, HistoryRerunError};
use dito_core::store::{HistoryEntry, Store};

use crate::state::AppState;

pub async fn history_entry(st: Arc<AppState>, id: i64) -> Result<Option<HistoryEntry>> {
    let store = st.store.clone();
    st.rt
        .spawn_blocking(move || store.get_history(id))
        .await
        .map_err(|e| anyhow::anyhow!("history lookup task failed: {e}"))?
        .map_err(Into::into)
}

/// Delete a history row and any audio file it kept.
pub async fn delete_history_entry(st: Arc<AppState>, id: i64) -> Result<()> {
    let store = st.store.clone();
    st.rt
        .spawn_blocking(move || delete_with_audio(&store, id))
        .await
        .map_err(|e| anyhow::anyhow!("history delete task failed: {e}"))?
}

/// The row goes last, so a recording that cannot be deleted keeps the row that shows it is still there.
fn delete_with_audio(store: &Store, id: i64) -> Result<()> {
    if let Some(path) = store.get_history(id)?.and_then(|e| e.audio_path)
        && let Err(error) = std::fs::remove_file(path)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        return Err(error.into());
    }
    Ok(store.delete_history(id)?)
}

pub async fn transcribe_again(st: Arc<AppState>, entry: HistoryEntry) -> Result<(), HistoryRerunError> {
    let cfg = st.cfg.get();
    let factory = st.factory.clone();
    let store = st.store.clone();
    st.rt.spawn(async move { controller::transcribe_again(factory.as_ref(), store, &cfg, entry).await }).await??;
    Ok(())
}

pub async fn polish_again(st: Arc<AppState>, entry: HistoryEntry) -> Result<(), HistoryRerunError> {
    let cfg = st.cfg.get();
    let factory = st.factory.clone();
    let store = st.store.clone();
    st.rt.spawn(async move { controller::polish_again(factory.as_ref(), store, &cfg, entry).await }).await??;
    Ok(())
}

#[cfg(test)]
mod tests {
    use dito_core::config::EngineLabels;
    use dito_core::prompts::AppTarget;
    use dito_core::store::{HistoryKind, NewHistory, StepMillis};

    use super::*;

    fn row_with_audio(store: &Store, path: &std::path::Path) -> i64 {
        store
            .add_history(&NewHistory {
                ts: 1,
                kind: HistoryKind::Dictation,
                style: AppTarget::General,
                app: "Editor".into(),
                lang: "en".into(),
                duration_ms: 1_000,
                raw: "hello".into(),
                polished: None,
                error: None,
                audio_path: Some(path.to_string_lossy().into_owned()),
                engines: EngineLabels::default(),
                timings: StepMillis::default(),
                source: None,
                command: None,
            })
            .unwrap()
    }

    #[test]
    fn a_row_stays_while_its_recording_cannot_be_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open_in_memory().unwrap();
        // A folder in the place of the recording is something `remove_file` refuses.
        let id = row_with_audio(&store, dir.path());
        assert!(delete_with_audio(&store, id).is_err());
        assert!(store.get_history(id).unwrap().is_some());
    }

    #[test]
    fn a_row_goes_with_its_recording_or_without_one_that_is_already_gone() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open_in_memory().unwrap();
        let path = dir.path().join("a.wav");
        std::fs::write(&path, "audio").unwrap();
        for _ in 0..2 {
            let id = row_with_audio(&store, &path);
            delete_with_audio(&store, id).unwrap();
            assert!(!path.exists());
            assert!(store.get_history(id).unwrap().is_none());
        }
    }
}
