//! Operations that talk to the configured engines.

use std::sync::Arc;

use dito_core::config::{CloudTextConfiguration, EngineConfig, Source};
use dito_core::error::ErrorKind;
use dito_core::pipeline::{self, PolishJob};
use dito_core::provider::{TestOutcome, test_text_model, test_transcriber_with_language};
use dito_core::secrets::Role;

use crate::state::AppState;

/// Tests a newly built engine, which then replaces the shared one: the test sees what changed outside the app, such
/// as AWS credentials, and what it tested is what the next request uses.
pub async fn test_connection(st: Arc<AppState>, role: Role) -> TestOutcome {
    let cfg = st.cfg.get();
    let engine = match role {
        Role::Asr => &cfg.asr,
        Role::Text => &cfg.text_model,
    };
    test_engine(st, role, engine.clone()).await
}

/// The saved cloud speech configuration, also while speech is still recognized on this Mac.
pub async fn test_cloud_speech(st: Arc<AppState>) -> TestOutcome {
    let engine = EngineConfig { source: Source::Provider, ..st.cfg.get().asr.clone() };
    test_engine(st, Role::Asr, engine).await
}

async fn test_engine(st: Arc<AppState>, role: Role, engine: EngineConfig) -> TestOutcome {
    let language = st.cfg.get().general.preferred_language.code();
    let st2 = st.clone();
    let job = st.rt.spawn(async move {
        match role {
            Role::Asr => match st2.factory.rebuild_transcriber_for(&engine).await {
                Ok(t) => test_transcriber_with_language(t.as_ref(), language).await,
                Err(e) => TestOutcome::Failed { kind: e.kind, message: e.message },
            },
            Role::Text => match st2.factory.rebuild_text_model_for(&engine).await {
                Ok(p) => test_text_model(p.as_ref()).await,
                Err(e) => TestOutcome::Failed { kind: e.kind, message: e.message },
            },
        }
    });
    job.await.unwrap_or_else(|e| TestOutcome::Failed { kind: ErrorKind::Other, message: e.to_string() })
}

/// Uses the draft and its transient key; saved settings stay untouched.
pub async fn test_asr_draft(
    st: Arc<AppState>,
    config: serde_json::Value,
    key: String,
    language: dito_core::config::PreferredLanguage,
) -> TestOutcome {
    st.rt
        .spawn(async move {
            match dito_core::provider::configured_asr::ConfiguredAsr::new(config, key) {
                Ok(engine) => test_transcriber_with_language(&engine, language.code()).await,
                Err(error) => TestOutcome::Failed { kind: error.kind, message: error.message },
            }
        })
        .await
        .unwrap_or_else(|error| TestOutcome::Failed { kind: ErrorKind::Other, message: error.to_string() })
}

/// Uses the draft and its transient key; saved settings stay untouched.
pub async fn test_text_draft(st: Arc<AppState>, draft: CloudTextConfiguration, key: String) -> TestOutcome {
    let factory = st.factory.clone();
    st.rt
        .spawn(async move {
            match factory.text_model_for_draft(&draft, key).await {
                Ok(engine) => test_text_model(engine.as_ref()).await,
                Err(error) => TestOutcome::Failed { kind: error.kind, message: error.message },
            }
        })
        .await
        .unwrap_or_else(|error| TestOutcome::Failed { kind: ErrorKind::Other, message: error.to_string() })
}

/// Uses the given prompts rather than the saved ones, and the saved wordbook when polishing takes it.
pub async fn try_polish(
    st: Arc<AppState>,
    prompts: dito_core::prompts::Prompts,
    target: dito_core::prompts::AppTarget,
    lang: dito_core::i18n::Lang,
    text: String,
) -> Result<(String, u64), String> {
    let st2 = st.clone();
    st.rt
        .spawn(async move {
            let cfg = st2.cfg.get();
            let text_model = st2.factory.text_model_for(&cfg.text_model).await.map_err(|e| e.to_string())?;
            let store = st2.store.clone();
            let loaded = st2
                .rt
                .spawn_blocking(move || store.words(None))
                .await
                .map_err(|e| e.to_string())
                .and_then(|words| words.map_err(|e| e.to_string()));
            let words = loaded.unwrap_or_else(|error| {
                tracing::warn!(operation = "load wordbook", %error, "the polish preview runs without wordbook words");
                Vec::new()
            });
            let polish_job = PolishJob {
                prompts: &prompts,
                target,
                text: &text,
                wordbook: pipeline::polish_wordbook(&cfg, &words),
                lang,
            };
            let started = std::time::Instant::now();
            let out = pipeline::polish_text(text_model.as_ref(), polish_job).await.map_err(|e| e.to_string())?;
            Ok((out, started.elapsed().as_millis() as u64))
        })
        .await
        .map_err(|e| e.to_string())?
}
