use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use super::access::Outcome;
use super::{Deps, RIGHT_TAKEN};
use crate::config::{Config, Source};
use crate::controller::HudState;
use crate::error::{ErrorKind, ProviderError, ProviderResult};
use crate::health::{EngineStatus, wait_while_stopping};
use crate::local_api::{failure_message, thinking_for};
use crate::provider::{ChatCancel, ChatMessage, ChatRequest, ChatRole, TextModel};

/// Agents stop waiting for a tool after 60 seconds.
const LIMIT: Duration = Duration::from_secs(55);

const BUSY: &str = "The user is dictating with the same model, so nothing was written. Try again in a moment.";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Prompt {
    prompt: String,
    system: Option<String>,
    temperature: Option<f32>,
    max_tokens: Option<u32>,
    reasoning_effort: Option<String>,
}

/// Why a text ends before the model has finished it.
enum Ended {
    Left,
    RightTaken,
    /// A local model writes one text at a time, and a dictation needs it.
    Dictation,
    Limit,
}

/// The text model Dito is set to. Loading it is a task of its own: a load nobody waits for any more would be
/// cancelled, and the model would refuse every dictation until the load is over.
async fn text_model(deps: &Deps, cfg: &Arc<Config>) -> ProviderResult<Arc<dyn TextModel>> {
    let model = &cfg.text_model;
    let stopping = || model.source == Source::Local && deps.local.status(&model.local_model) == EngineStatus::Stopping;
    wait_while_stopping(stopping).await;
    let (models, cfg) = (deps.models.clone(), cfg.clone());
    tokio::spawn(async move { models.text_model(&cfg).await })
        .await
        .unwrap_or_else(|e| Err(ProviderError::new(ErrorKind::Other, e.to_string())))
}

/// One text from the text model Dito is set to, whatever the polish switch says. It ends early when the agent leaves
/// or the user takes the right back, because a cloud model costs money, and a local model is left to a dictation.
pub(super) async fn generate(
    deps: &Deps,
    wanted: Prompt,
    left: &CancellationToken,
) -> (Result<Value, String>, Outcome) {
    let cfg = deps.cfg.get();
    let thinking = match thinking_for(wanted.reasoning_effort.as_deref(), &cfg, deps.installed.as_ref()) {
        Ok(thinking) => thinking,
        Err(supported) => {
            let reason = format!("reasoning_effort must be one of: {}", supported.join(", "));
            return (Err(reason), Outcome::Refused);
        }
    };
    let system = wanted.system.map(|system| ChatMessage::new(ChatRole::System, system));
    let request = ChatRequest {
        messages: system.into_iter().chain([ChatMessage::new(ChatRole::User, wanted.prompt)]).collect(),
        temperature: wanted.temperature,
        top_p: None,
        max_tokens: wanted.max_tokens,
        thinking,
    };

    let cancel = ChatCancel::default();
    let mut config = deps.cfg.subscribe();
    let mut hud = deps.hud.clone();
    let mut so_far = String::new();
    let mut on_delta = |piece: &str| so_far.push_str(piece);
    let reply = tokio::select! {
        biased;
        () = left.cancelled() => Err(Ended::Left),
        _ = config.wait_for(|cfg| !cfg.agents.rights.use_models) => Err(Ended::RightTaken),
        () = HudState::wait_until_busy(&mut hud), if cfg.text_model.source == Source::Local => Err(Ended::Dictation),
        () = tokio::time::sleep(LIMIT) => Err(Ended::Limit),
        reply = async { text_model(deps, &cfg).await?.chat(&request, &mut on_delta, &cancel).await } => Ok(reply),
    };
    if reply.is_err() {
        cancel.cancel();
    }
    let answer = |text: &str, finished: bool| Ok(json!({ "finished": finished, "content": { "text": text } }));
    match reply {
        Ok(Ok(text)) => (answer(&text, true), Outcome::Done { count: Some(1) }),
        Ok(Err(e)) => (Err(failure_message(&e)), Outcome::Done { count: Some(0) }),
        Err(Ended::Left) => (Err("The call was cancelled.".to_owned()), Outcome::Cancelled),
        Err(Ended::RightTaken) => (Err(RIGHT_TAKEN.to_owned()), Outcome::Cancelled),
        Err(Ended::Dictation) if so_far.trim().is_empty() => (Err(BUSY.to_owned()), Outcome::Busy),
        Err(Ended::Dictation) => (answer(&so_far, false), Outcome::Busy),
        Err(Ended::Limit) => (answer(&so_far, false), Outcome::TimedOut),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use tokio::sync::watch;

    use super::super::tests::{Models, deps_in};
    use super::*;
    use crate::local_api::Backend;
    use crate::provider::{ChatDelta, TextRequest, Transcriber};

    /// Writes a word every ten seconds until it is cancelled, and leaves its cancel flag and the request to look at.
    #[derive(Default)]
    struct Slow(Mutex<Option<(ChatCancel, ChatRequest)>>);

    impl Slow {
        fn is_cancelled(&self) -> bool {
            self.0.lock().unwrap().as_ref().unwrap().0.is_cancelled()
        }
    }

    #[async_trait::async_trait]
    impl TextModel for Slow {
        async fn polish(&self, _: &TextRequest<'_>) -> ProviderResult<String> {
            unreachable!()
        }

        async fn chat(&self, request: &ChatRequest, on: ChatDelta<'_>, cancel: &ChatCancel) -> ProviderResult<String> {
            *self.0.lock().unwrap() = Some((cancel.clone(), request.clone()));
            loop {
                tokio::time::sleep(Duration::from_secs(10)).await;
                on("word ");
            }
        }
    }

    fn prompt() -> Prompt {
        serde_json::from_value(json!({ "prompt": "Write", "system": "Short." })).unwrap()
    }

    #[tokio::test(start_paused = true)]
    async fn a_slow_text_ends_at_the_limit_for_a_dictation_or_when_nobody_wants_it_any_more() {
        for (ends, source, outcome, took) in [
            ("at the limit", Source::Local, Outcome::TimedOut, 55),
            ("a dictation begins", Source::Local, Outcome::Busy, 25),
            ("a dictation begins", Source::Provider, Outcome::TimedOut, 55),
            ("the agent leaves", Source::Local, Outcome::Cancelled, 25),
            ("the right is taken back", Source::Local, Outcome::Cancelled, 25),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let (mut deps, hud, _transcription) = deps_in(dir.path());
            deps.cfg
                .update(|cfg| {
                    cfg.agents.rights.use_models = true;
                    cfg.text_model.source = source;
                })
                .unwrap();
            let model = Arc::new(Slow::default());
            deps.models = Arc::new(Models(model.clone()));
            let left = CancellationToken::new();
            let begun = tokio::time::Instant::now();
            let stop = async {
                tokio::time::sleep(Duration::from_secs(25)).await;
                match ends {
                    "a dictation begins" => drop(hud.send_replace(HudState::Transcribing)),
                    "the agent leaves" => left.cancel(),
                    "the right is taken back" => {
                        deps.cfg.update(|cfg| cfg.agents.rights.use_models = false).unwrap();
                    }
                    _ => {}
                }
            };
            let ((answer, listed), ()) = tokio::join!(generate(&deps, prompt(), &left), stop);
            assert_eq!((listed, begun.elapsed().as_secs()), (outcome, took), "{ends}");
            if outcome == Outcome::Cancelled {
                assert!(answer.is_err(), "{ends}");
            } else {
                let words = "word ".repeat(took as usize / 10);
                assert_eq!(answer, Ok(json!({ "finished": false, "content": { "text": words } })), "{ends}");
            }
            assert!(model.is_cancelled(), "{ends}: the model hears of it");
            let messages = model.0.lock().unwrap().take().unwrap().1.messages;
            assert_eq!(messages[0], ChatMessage::new(ChatRole::System, "Short."));
        }
    }

    #[tokio::test]
    async fn a_dictation_that_runs_keeps_the_local_model_to_itself() {
        let dir = tempfile::tempdir().unwrap();
        let (mut deps, hud, _transcription) = deps_in(dir.path());
        deps.cfg.update(|cfg| cfg.agents.rights.use_models = true).unwrap();
        let model = Arc::new(Slow::default());
        deps.models = Arc::new(Models(model.clone()));
        hud.send_replace(HudState::Polishing);
        let (answer, outcome) = generate(&deps, prompt(), &CancellationToken::new()).await;
        assert_eq!((answer, outcome), (Err(BUSY.to_owned()), Outcome::Busy));
        assert!(model.0.lock().unwrap().is_none(), "it was not asked");
    }

    struct Failing;

    #[async_trait::async_trait]
    impl TextModel for Failing {
        async fn polish(&self, _: &TextRequest<'_>) -> ProviderResult<String> {
            unreachable!()
        }

        async fn chat(&self, _: &ChatRequest, _: ChatDelta<'_>, _: &ChatCancel) -> ProviderResult<String> {
            Err(ProviderError::new(ErrorKind::Auth, "wrong key sk-123 for a.example"))
        }
    }

    #[tokio::test]
    async fn an_agent_never_gets_the_words_of_the_provider() {
        let dir = tempfile::tempdir().unwrap();
        let (mut deps, _hud, _transcription) = deps_in(dir.path());
        deps.cfg.update(|cfg| cfg.agents.rights.use_models = true).unwrap();
        deps.models = Arc::new(Models(Arc::new(Failing)));
        let reason = generate(&deps, prompt(), &CancellationToken::new()).await.0.unwrap_err();
        assert!(!reason.contains("sk-123") && !reason.contains("a.example"), "{reason}");
    }

    /// Takes a minute to load, and says when it has.
    struct Loading(watch::Sender<bool>);

    #[async_trait::async_trait]
    impl Backend for Loading {
        async fn text_model(&self, _: &Config) -> ProviderResult<Arc<dyn TextModel>> {
            tokio::time::sleep(Duration::from_secs(60)).await;
            self.0.send_replace(true);
            Ok(Arc::new(Slow::default()))
        }

        async fn transcriber(&self, _: &Config) -> ProviderResult<Arc<dyn Transcriber>> {
            unreachable!("agents transcribe nothing")
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_load_goes_on_when_the_call_that_began_it_ends() {
        let dir = tempfile::tempdir().unwrap();
        let (mut deps, _hud, _transcription) = deps_in(dir.path());
        deps.cfg.update(|cfg| cfg.agents.rights.use_models = true).unwrap();
        let (loaded, mut hears) = watch::channel(false);
        deps.models = Arc::new(Loading(loaded));
        let (answer, outcome) = generate(&deps, prompt(), &CancellationToken::new()).await;
        assert_eq!(answer, Ok(json!({ "finished": false, "content": { "text": "" } })));
        assert_eq!(outcome, Outcome::TimedOut);
        let goes_on = tokio::time::timeout(Duration::from_secs(60), hears.wait_for(|loaded| *loaded)).await;
        assert!(goes_on.is_ok(), "a cancelled load refuses every dictation");
    }
}
