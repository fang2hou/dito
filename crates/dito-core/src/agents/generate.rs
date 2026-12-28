use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use super::Deps;
use super::access::Outcome;
use crate::local_api::{failure_message, thinking_for};
use crate::provider::{ChatCancel, ChatMessage, ChatRequest, ChatRole};

/// Agents stop waiting for a tool after 60 seconds.
const LIMIT: Duration = Duration::from_secs(55);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Prompt {
    prompt: String,
    system: Option<String>,
    temperature: Option<f32>,
    max_tokens: Option<u32>,
    reasoning_effort: Option<String>,
}

/// One text from the text model Dito is set to, whatever the polish switch says. It ends early when the agent leaves
/// or the user takes the right back, because a cloud model costs money.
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
    let mut so_far = String::new();
    let mut on_delta = |piece: &str| so_far.push_str(piece);
    let reply = tokio::select! {
        reply = async { deps.models.text_model(&cfg).await?.chat(&request, &mut on_delta, &cancel).await } => Some(reply),
        () = tokio::time::sleep(LIMIT) => None,
        _ = config.wait_for(|cfg| !cfg.agents.rights.use_models) => {
            cancel.cancel();
            return (Err("The user no longer allows agents to use models.".to_owned()), Outcome::Cancelled);
        }
        () = left.cancelled() => {
            cancel.cancel();
            return (Err("The call was cancelled.".to_owned()), Outcome::Cancelled);
        }
    };
    let answer = |text: &str, finished: bool| Ok(json!({ "finished": finished, "content": { "text": text } }));
    match reply {
        Some(Ok(text)) => (answer(&text, true), Outcome::Done { count: Some(1) }),
        Some(Err(e)) => (Err(failure_message(&e)), Outcome::Done { count: Some(0) }),
        None => {
            cancel.cancel();
            (answer(&so_far, false), Outcome::TimedOut)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::super::tests::{Models, deps_in};
    use super::*;
    use crate::error::ProviderResult;
    use crate::provider::{ChatDelta, TextModel, TextRequest};

    /// Writes a word every ten seconds until it is cancelled, and leaves its cancel flag to look at.
    #[derive(Default)]
    struct Slow(Mutex<Option<ChatCancel>>);

    #[async_trait::async_trait]
    impl TextModel for Slow {
        async fn polish(&self, _: &TextRequest<'_>) -> ProviderResult<String> {
            unreachable!()
        }

        async fn chat(&self, _: &ChatRequest, on_delta: ChatDelta<'_>, cancel: &ChatCancel) -> ProviderResult<String> {
            *self.0.lock().unwrap() = Some(cancel.clone());
            loop {
                tokio::time::sleep(Duration::from_secs(10)).await;
                on_delta("word ");
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_slow_text_ends_at_the_limit_or_when_nobody_wants_it_any_more() {
        for ends in ["at the limit", "the agent leaves", "the right is taken back"] {
            let dir = tempfile::tempdir().unwrap();
            let (mut deps, ..) = deps_in(dir.path());
            deps.cfg.update(|cfg| cfg.agents.rights.use_models = true).unwrap();
            let model = Arc::new(Slow::default());
            deps.models = Arc::new(Models(model.clone()));
            let left = CancellationToken::new();
            let prompt = serde_json::from_value(json!({ "prompt": "Write" })).unwrap();
            let begun = tokio::time::Instant::now();
            let stop = async {
                tokio::time::sleep(Duration::from_secs(25)).await;
                match ends {
                    "the agent leaves" => left.cancel(),
                    "the right is taken back" => {
                        deps.cfg.update(|cfg| cfg.agents.rights.use_models = false).unwrap();
                    }
                    _ => {}
                }
            };
            let ((answer, outcome), ()) = tokio::join!(generate(&deps, prompt, &left), stop);
            let took = begun.elapsed().as_secs();
            if ends == "at the limit" {
                let so_far = json!({ "finished": false, "content": { "text": "word ".repeat(5) } });
                assert_eq!((answer, outcome, took), (Ok(so_far), Outcome::TimedOut, 55));
            } else {
                assert_eq!((answer.is_err(), outcome, took), (true, Outcome::Cancelled, 25), "{ends}");
            }
            assert!(model.0.lock().unwrap().as_ref().unwrap().is_cancelled(), "{ends}: the model hears of it");
        }
    }
}
