//! Cloud speech and polish engines against the mock server.

use std::sync::Arc;
use std::time::Duration;

use dito_core::audio::AudioClip;
use dito_core::config::{
    CloudAsrConfigurations, CloudTextConfiguration, CloudTextParams, Config, ReasoningEffort, Source,
};
use dito_core::error::ErrorKind;
use dito_core::factory::{EngineFactory, Engines};
use dito_core::pipeline::CancellationToken;
use dito_core::pipeline::{self, PipelineError, PipelineJob};
use dito_core::prompts::AppTarget;
use dito_core::provider::{
    AsrRequest, ChatCancel, ChatMessage, ChatRequest, ChatRole, TestOutcome, TextRequest, Thinking, test_text_model,
    test_transcriber,
};
use dito_core::secrets::{MemorySecrets, SecretStore, text_account};
use dito_core::surrounding::Surrounding;
use dito_testkit::{Cut, CutProxy, MockServer, mock_cloud_asr_config};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn tone() -> AudioClip {
    AudioClip::new(vec![0.3; 16_000])
}

fn active(cfg: &mut Config) -> &mut CloudTextConfiguration {
    cfg.text_model.text_configurations_mut(cfg.general.lang()).active_mut().expect("a configuration is selected")
}

fn mock_cfg(url: &str) -> Config {
    let mut c = Config::dev_azure();
    let configurations = c.asr.cloud_asr.as_mut().expect("the dev defaults use a cloud speech configuration");
    *configurations.active_mut().expect("the selected configuration is in the list") = mock_cloud_asr_config(url);
    *active(&mut c).target.address_mut() = url.into();
    c
}

fn compat_cfg(base_url: &str) -> Config {
    let mut cfg = Config::default();
    cfg.text_model.source = Source::Provider;
    cfg.text_model.text_configurations_mut(cfg.general.lang()).select("compat");
    *active(&mut cfg).target.address_mut() = base_url.into();
    *active(&mut cfg).target.model_mut() = "gpt-4o-mini".into();
    cfg
}

fn factory(key: Option<&str>) -> EngineFactory {
    let secrets = Arc::new(MemorySecrets::default());
    if let Some(k) = key {
        secrets.set(&CloudAsrConfigurations::default().active().unwrap().account(), k).unwrap();
        secrets.set(&text_account("azure"), k).unwrap();
        secrets.set(&text_account("compat"), k).unwrap();
    }
    EngineFactory::new(secrets)
}

#[tokio::test]
async fn cloud_asr_and_azure_polish_hit_their_routes_with_models_and_key() {
    let srv = MockServer::start().await.unwrap();
    srv.behavior(|b| b.expected_key = Some("secret".into()));
    let cfg = mock_cfg(&srv.url);
    let f = factory(Some("secret"));

    let asr = f.transcriber(&cfg).await.unwrap();
    let clip = tone();
    let t = asr.transcribe(&AsrRequest { clip: &clip, language: Some("ja"), hotwords: &[] }).await.unwrap();
    assert_eq!(t.text, "えーと 明日の3時に会議があります");
    assert_eq!(t.language.as_deref(), Some("ja"));

    let polish = f.text_model(&cfg).await.unwrap().unwrap();
    let out = polish.polish(&TextRequest { system: "sys", examples: &[], text: "えーと 会議です" }).await.unwrap();
    assert_eq!(out, "会議です。");

    let reqs = srv.requests();
    assert_eq!(reqs[0].path, "audio/transcriptions");
    assert!(reqs[0].headers.iter().any(|(k, v)| k == "authorization" && v == "Bearer secret"));
    assert_eq!(reqs[0].model.as_deref(), Some("mock-asr"));
    assert_eq!(reqs[0].language.as_deref(), Some("ja"));
    assert_eq!(reqs[0].audio_bytes, 44 + 32_000, "WAV header + 1 s of 16-bit samples");
    assert_eq!(reqs[1].model.as_deref(), Some("gpt-6.1-terra"));
    assert_eq!(reqs[1].reasoning_effort.as_deref(), Some("low"));
    assert_eq!(reqs[1].system.as_deref(), Some("sys"));
}

#[tokio::test]
async fn wrong_key_is_classified_as_auth_for_both_engines() {
    let srv = MockServer::start().await.unwrap();
    srv.behavior(|b| b.expected_key = Some("right".into()));
    let cfg = mock_cfg(&srv.url);
    let f = factory(Some("wrong"));
    match test_transcriber(f.transcriber(&cfg).await.unwrap().as_ref()).await {
        TestOutcome::Failed { kind, .. } => assert_eq!(kind, ErrorKind::Auth),
        other => panic!("{other:?}"),
    }
    match test_text_model(f.text_model(&cfg).await.unwrap().unwrap().as_ref()).await {
        TestOutcome::Failed { kind, .. } => assert_eq!(kind, ErrorKind::Auth),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn http_statuses_map_to_error_kinds() {
    let srv = MockServer::start().await.unwrap();
    let cfg = mock_cfg(&srv.url);
    let f = factory(None);
    for (status, kind) in [(429, ErrorKind::RateLimit), (404, ErrorKind::ModelNotFound), (500, ErrorKind::Other)] {
        srv.behavior(|b| b.fail_status = Some(status));
        let engine = f.text_model(&cfg).await.unwrap().unwrap();
        let err = engine.polish(&TextRequest { system: "s", examples: &[], text: "t" }).await.unwrap_err();
        assert_eq!(err.kind, kind, "status {status}");
    }
}

#[tokio::test]
async fn a_server_that_hangs_up_is_a_network_error_not_a_hang() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let hang_up = tokio::spawn(async move {
        loop {
            let _ = listener.accept().await;
        }
    });
    let f = factory(None);
    let engine = f.text_model(&mock_cfg(&url)).await.unwrap().unwrap();
    let err = tokio::time::timeout(
        Duration::from_secs(15),
        engine.polish(&TextRequest { system: "s", examples: &[], text: "t" }),
    )
    .await
    .expect("must fail fast")
    .unwrap_err();
    assert_eq!(err.kind, ErrorKind::Network);
    hang_up.abort();
}

#[tokio::test]
async fn connection_test_reports_latency_and_treats_no_speech_as_reachable() {
    let srv = MockServer::start().await.unwrap();
    srv.behavior(|b| {
        b.latency = Duration::from_millis(5);
        b.transcript = String::new();
    });
    let f = factory(None);
    let asr = f.transcriber(&mock_cfg(&srv.url)).await.unwrap();
    match test_transcriber(asr.as_ref()).await {
        TestOutcome::Ok { latency_ms } => assert!(latency_ms >= 5, "latency {latency_ms}"),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn compat_accepts_a_pasted_chat_completions_url_and_uses_bearer_auth() {
    let srv = MockServer::start().await.unwrap();
    srv.behavior(|b| b.expected_key = Some("tok".into()));
    let cfg = compat_cfg(&format!("{}/v1/chat/completions", srv.url));
    let f = factory(Some("tok"));
    let p = f.text_model(&cfg).await.unwrap().unwrap();
    assert_eq!(p.polish(&TextRequest { system: "s", examples: &[], text: "um hello" }).await.unwrap(), "hello.");
    let r = &srv.requests()[0];
    assert!(r.headers.iter().any(|(k, v)| k == "authorization" && v == "Bearer tok"));
}

#[tokio::test]
async fn reasoning_effort_is_dropped_and_retried_for_models_that_reject_it() {
    let srv = MockServer::start().await.unwrap();
    srv.behavior(|b| b.reject_reasoning_effort = true);
    let mut cfg = mock_cfg(&srv.url);
    active(&mut cfg).params.reasoning_effort = ReasoningEffort::High;
    active(&mut cfg).params.temperature = Some(0.3);
    let p = factory(None).text_model(&cfg).await.unwrap().unwrap();
    assert_eq!(p.polish(&TextRequest { system: "s", examples: &[], text: "ok" }).await.unwrap(), "ok.");
    let reqs = srv.requests();
    assert_eq!(reqs.len(), 2);
    assert_eq!(reqs[0].reasoning_effort.as_deref(), Some("high"));
    assert_eq!(reqs[1].reasoning_effort, None);
    assert_eq!(reqs[1].body.as_ref().unwrap()["temperature"], json!(0.3), "the retry keeps the other parameters");
}

#[tokio::test]
async fn a_refused_max_tokens_is_sent_again_as_max_completion_tokens_and_remembered() {
    let srv = MockServer::start().await.unwrap();
    srv.behavior(|b| {
        b.reject_max_tokens = true;
        b.reject_reasoning_effort = true;
        b.chat_chunk_delay = Duration::ZERO;
    });
    let cfg = compat_cfg(&format!("{}/v1", srv.url));
    let engine = factory(Some("k")).text_model(&cfg).await.unwrap().unwrap();
    let limited = ChatRequest { max_tokens: Some(2048), ..question("ok") };
    assert_eq!(engine.chat(&limited, &mut |_| {}, &ChatCancel::default()).await.unwrap(), "ok.");
    engine.chat(&limited, &mut |_| {}, &ChatCancel::default()).await.unwrap();

    let limits: Vec<_> = srv
        .requests()
        .iter()
        .map(|r| {
            let body = r.body.as_ref().unwrap();
            (body.get("max_tokens").is_some(), body.get("max_completion_tokens").cloned(), r.reasoning_effort.is_some())
        })
        .collect();
    assert_eq!(
        limits,
        [(true, None, true), (true, None, false), (false, Some(json!(2048)), false), (false, Some(json!(2048)), false)],
        "each refused field is set aside once, and later requests start without both"
    );
}

fn body_keys(body: &serde_json::Value) -> Vec<&str> {
    let mut keys: Vec<_> = body.as_object().expect("a JSON object").keys().map(String::as_str).collect();
    keys.sort_unstable();
    keys
}

async fn polish_body(cfg: &Config, srv: &MockServer) -> serde_json::Value {
    let before = srv.requests().len();
    let p = factory(None).text_model(cfg).await.unwrap().unwrap();
    p.polish(&TextRequest { system: "s", examples: &[], text: "ok" }).await.unwrap();
    srv.requests()[before].body.clone().expect("the chat route records its body")
}

#[tokio::test]
async fn a_parameter_that_is_not_set_is_not_sent() {
    let srv = MockServer::start().await.unwrap();
    for mut cfg in [mock_cfg(&srv.url), compat_cfg(&format!("{}/v1", srv.url))] {
        active(&mut cfg).params =
            CloudTextParams { reasoning_effort: ReasoningEffort::Custom(String::new()), ..Default::default() };
        let body = polish_body(&cfg, &srv).await;
        assert_eq!(body_keys(&body), ["messages", "model"], "nothing but the prompt and the model");
    }
}

#[tokio::test]
async fn set_parameters_are_sent_under_the_token_limit_name_of_their_api() {
    let srv = MockServer::start().await.unwrap();
    let params = CloudTextParams {
        temperature: Some(0.3),
        top_p: Some(0.9),
        max_tokens: Some(256),
        reasoning_effort: ReasoningEffort::Medium,
        ..Default::default()
    };

    let mut azure = mock_cfg(&srv.url);
    active(&mut azure).params = params.clone();
    let body = polish_body(&azure, &srv).await;
    assert_eq!(
        body_keys(&body),
        ["max_completion_tokens", "messages", "model", "reasoning_effort", "temperature", "top_p"]
    );
    assert_eq!(
        (&body["temperature"], &body["top_p"], &body["max_completion_tokens"], &body["reasoning_effort"]),
        (&json!(0.3), &json!(0.9), &json!(256), &json!("medium"))
    );

    let mut compat = compat_cfg(&format!("{}/v1", srv.url));
    active(&mut compat).params = params;
    let body = polish_body(&compat, &srv).await;
    assert_eq!(body_keys(&body), ["max_tokens", "messages", "model", "reasoning_effort", "temperature", "top_p"]);
    assert_eq!(body["max_tokens"], json!(256));
}

#[tokio::test]
async fn extra_is_merged_over_the_request_body_last() {
    let srv = MockServer::start().await.unwrap();
    let mut cfg = mock_cfg(&srv.url);
    active(&mut cfg).params = CloudTextParams {
        temperature: Some(0.3),
        extra: serde_json::from_value(json!({"temperature": 0.9, "seed": 42, "response_format": {"type": "text"}}))
            .unwrap(),
        ..Default::default()
    };
    let body = polish_body(&cfg, &srv).await;
    assert_eq!(body["temperature"], json!(0.9), "extra overrides a parameter with a field of its own");
    assert_eq!((&body["seed"], &body["response_format"]), (&json!(42), &json!({"type": "text"})));
    assert_eq!(body["model"], json!("gpt-6.1-terra"), "the rest of the body stays");
}

#[tokio::test]
async fn every_configuration_authenticates_with_the_key_under_its_own_account() {
    let srv = MockServer::start().await.unwrap();
    srv.behavior(|b| b.expected_key = Some("key-of-the-copy".into()));
    let secrets = Arc::new(MemorySecrets::default());
    let f = EngineFactory::new(secrets.clone());
    let mut cfg = mock_cfg(&srv.url);
    let original = active(&mut cfg).id.clone();
    let configurations = cfg.text_model.text_configurations_mut(cfg.general.lang());
    let copy = configurations.duplicate(&original, "Copy").unwrap();
    secrets.set(&text_account(&original), "key-of-the-original").unwrap();
    assert_eq!(secrets.get(&text_account(&copy)).unwrap(), None, "a copy starts without a key");
    secrets.set(&text_account(&copy), "key-of-the-copy").unwrap();
    let request = TextRequest { system: "s", examples: &[], text: "ok" };

    f.text_model(&cfg).await.unwrap().unwrap().polish(&request).await.unwrap();
    cfg.text_model.text_configurations_mut(cfg.general.lang()).select(&original);
    let err = f.text_model(&cfg).await.unwrap().unwrap().polish(&request).await.unwrap_err();
    assert_eq!(err.kind, ErrorKind::Auth, "the original sends its own key");
}

#[tokio::test]
async fn a_changed_key_is_picked_up_once_the_engines_are_invalidated() {
    let srv = MockServer::start().await.unwrap();
    srv.behavior(|b| b.expected_key = Some("new".into()));
    let secrets = Arc::new(MemorySecrets::default());
    let f = EngineFactory::new(secrets.clone());
    let cfg = mock_cfg(&srv.url);
    let account = text_account("azure");
    let request = TextRequest { system: "s", examples: &[], text: "ok" };

    secrets.set(&account, "old").unwrap();
    let first = f.text_model(&cfg).await.unwrap().unwrap().polish(&request).await.unwrap_err();
    assert_eq!(first.kind, ErrorKind::Auth);
    secrets.set(&account, "new").unwrap();
    f.invalidate_engines();
    f.text_model(&cfg).await.unwrap().unwrap().polish(&request).await.unwrap();
}

#[tokio::test]
async fn a_polish_reply_cut_off_at_the_token_limit_is_a_bad_response() {
    let srv = MockServer::start().await.unwrap();
    srv.behavior(|b| b.truncate_chat = true);
    let cfg = mock_cfg(&srv.url);
    let p = factory(None).text_model(&cfg).await.unwrap().unwrap();
    let err = p.polish(&TextRequest { system: "s", examples: &[], text: "ok" }).await.unwrap_err();
    assert_eq!(err.kind, ErrorKind::BadResponse);
}

#[tokio::test]
async fn a_blank_base_url_or_model_fails_before_any_request() {
    let srv = MockServer::start().await.unwrap();
    for field in ["base_url", "model"] {
        let mut cfg = mock_cfg(&srv.url);
        let config = cfg.asr.cloud_asr.as_mut().unwrap().active_mut().unwrap();
        config["connection"][field] = "".into();
        let err = factory(None).transcriber(&cfg).await.err().unwrap();
        assert_eq!(err.kind, ErrorKind::Unavailable, "blank {field}");
    }
    assert!(srv.requests().is_empty());
}

#[tokio::test]
async fn full_pipeline_over_http_with_polish_outage_still_delivers_raw_text() {
    let srv = MockServer::start().await.unwrap();
    let cfg = mock_cfg(&srv.url);
    let f = factory(None);
    // ASR healthy; flip the server to fail only after the transcription has been served.
    struct Flip<'a>(&'a MockServer, EngineFactory);
    #[async_trait::async_trait]
    impl Engines for Flip<'_> {
        async fn transcriber(
            &self,
            c: &Config,
        ) -> dito_core::error::ProviderResult<Arc<dyn dito_core::provider::Transcriber>> {
            let t = self.1.transcriber(c).await?;
            Ok(t)
        }
        async fn text_model(
            &self,
            c: &Config,
        ) -> dito_core::error::ProviderResult<Option<Arc<dyn dito_core::provider::TextModel>>> {
            self.0.behavior(|b| b.fail_status = Some(503));
            self.1.text_model(c).await
        }
        async fn router(&self, c: &Config) -> dito_core::error::ProviderResult<Arc<dyn dito_core::provider::Router>> {
            self.1.router(c).await
        }
    }
    let engines = Flip(&srv, f);
    let clip = tone();
    let out = pipeline::run(
        &engines,
        &cfg,
        &PipelineJob { clip: &clip, target: AppTarget::General, wordbook: &[], pre: None, context: None },
        &|_| {},
        &CancellationToken::new(),
    )
    .await
    .map_err(|e| match e {
        PipelineError::Cancelled => "cancelled".to_string(),
        PipelineError::Failed(e) => e.to_string(),
    })
    .unwrap();
    assert_eq!(out.text(), "えーと 明日の3時に会議があります");
    assert!(out.polish_error.is_some());
}

#[tokio::test]
async fn a_cloud_polish_request_holds_the_text_around_the_cursor_only_when_it_is_allowed() {
    let srv = MockServer::start().await.unwrap();
    let clip = tone();
    for allowed in [false, true] {
        let mut cfg = mock_cfg(&srv.url);
        cfg.general.cursor_text_to_cloud = allowed;
        let sent = srv.requests().len();
        // As after a switch from a local model: the text is there, and the request decides.
        let context = Surrounding::Around { before: "Dear Tanaka, ".into(), after: " Best regards".into() };
        let job =
            PipelineJob { clip: &clip, target: AppTarget::General, wordbook: &[], pre: None, context: Some(context) };
        pipeline::run(&factory(None), &cfg, &job, &|_| {}, &CancellationToken::new()).await.unwrap();
        let bodies: Vec<String> =
            srv.requests().split_off(sent).into_iter().filter_map(|r| Some(r.body?.to_string())).collect();
        assert!(!bodies.is_empty());
        for part in ["Dear Tanaka", "Best regards"] {
            assert_eq!(bodies.iter().any(|body| body.contains(part)), allowed, "{bodies:?}");
        }
    }
}

fn question(text: &str) -> ChatRequest {
    ChatRequest {
        messages: vec![ChatMessage::new(ChatRole::System, "s"), ChatMessage::new(ChatRole::User, text)],
        ..ChatRequest::default()
    }
}

#[tokio::test]
async fn a_streamed_chat_arrives_in_pieces_that_add_up_to_the_reply() {
    let srv = MockServer::start().await.unwrap();
    srv.behavior(|b| b.chat_chunk_delay = Duration::ZERO);
    let mut cfg = mock_cfg(&srv.url);
    active(&mut cfg).params.temperature = Some(0.3);
    let engine = factory(None).text_model(&cfg).await.unwrap().unwrap();
    let mut pieces: Vec<String> = Vec::new();
    let request = ChatRequest { temperature: Some(0.8), max_tokens: Some(64), ..question("um hello there my friend") };
    let reply =
        engine.chat(&request, &mut |piece| pieces.push(piece.to_string()), &ChatCancel::default()).await.unwrap();
    assert_eq!(reply, "hello there my friend.");
    assert!(pieces.len() > 1, "{pieces:?}");
    assert_eq!(pieces.concat(), reply);
    let body = srv.requests()[0].body.clone().unwrap();
    assert_eq!(body["stream"], json!(true));
    assert_eq!(body["temperature"], json!(0.8), "the request wins over the configuration");
    assert_eq!(body["max_completion_tokens"], json!(64));
}

#[tokio::test]
async fn cancelling_a_stream_returns_the_text_so_far() {
    let srv = MockServer::start().await.unwrap();
    srv.behavior(|b| b.chat_chunk_delay = Duration::from_millis(5));
    let engine = factory(None).text_model(&mock_cfg(&srv.url)).await.unwrap().unwrap();
    let cancel = ChatCancel::default();
    let mut pieces: Vec<String> = Vec::new();
    let reply = engine
        .chat(
            &question("um this is a fairly long answer to cut short"),
            &mut |piece| {
                pieces.push(piece.to_string());
                cancel.cancel();
            },
            &cancel,
        )
        .await
        .unwrap();
    assert_eq!(pieces.len(), 1);
    assert_eq!(reply, pieces[0]);
    assert!(engine.chat(&question("hi"), &mut |_| panic!("no delta after cancel"), &cancel).await.unwrap().is_empty());
}

#[tokio::test]
async fn a_stream_retries_without_reasoning_effort_and_reports_http_errors() {
    let srv = MockServer::start().await.unwrap();
    srv.behavior(|b| {
        b.reject_reasoning_effort = true;
        b.chat_chunk_delay = Duration::ZERO;
    });
    let mut cfg = mock_cfg(&srv.url);
    active(&mut cfg).params.reasoning_effort = ReasoningEffort::High;
    let engine = factory(None).text_model(&cfg).await.unwrap().unwrap();
    let reply = engine.chat(&question("ok"), &mut |_| {}, &ChatCancel::default()).await.unwrap();
    assert_eq!(reply, "ok.");
    assert_eq!(srv.requests().len(), 2);

    srv.behavior(|b| b.fail_status = Some(429));
    let err = engine.chat(&question("ok"), &mut |_| {}, &ChatCancel::default()).await.unwrap_err();
    assert_eq!(err.kind, ErrorKind::RateLimit);
}

#[tokio::test]
async fn a_refused_reasoning_effort_is_left_out_of_later_requests_until_the_engine_is_rebuilt() {
    let srv = MockServer::start().await.unwrap();
    srv.behavior(|b| {
        b.reject_reasoning_effort = true;
        b.chat_chunk_delay = Duration::ZERO;
    });
    let mut cfg = mock_cfg(&srv.url);
    active(&mut cfg).params.reasoning_effort = ReasoningEffort::High;
    let f = factory(None);
    let request = TextRequest { system: "s", examples: &[], text: "ok" };
    let efforts = || srv.requests().into_iter().map(|r| r.reasoning_effort).collect::<Vec<_>>();
    let (high, low) = (Some("high".to_string()), Some("low".to_string()));

    f.text_model(&cfg).await.unwrap().unwrap().polish(&request).await.unwrap();
    assert_eq!(efforts(), [high.clone(), None]);

    let engine = f.text_model(&cfg).await.unwrap().unwrap();
    engine.polish(&request).await.unwrap();
    engine.chat(&question("ok"), &mut |_| {}, &ChatCancel::default()).await.unwrap();
    assert_eq!(efforts()[2..], [None, None], "one request each, without the field");

    let other_level = ChatRequest { thinking: Some(Thinking::Level("low".into())), ..question("ok") };
    engine.chat(&other_level, &mut |_| {}, &ChatCancel::default()).await.unwrap();
    assert_eq!(efforts()[4..], [low, None], "a level that was not refused is still tried");

    f.invalidate_engines();
    f.text_model(&cfg).await.unwrap().unwrap().polish(&request).await.unwrap();
    assert_eq!(efforts()[6..], [high, None]);
}

#[tokio::test]
async fn a_refused_reasoning_effort_is_remembered_for_every_caller_of_the_configuration() {
    let srv = MockServer::start().await.unwrap();
    srv.behavior(|b| {
        b.reject_reasoning_effort = true;
        b.chat_chunk_delay = Duration::ZERO;
    });
    let mut cfg = mock_cfg(&srv.url);
    active(&mut cfg).params.reasoning_effort = ReasoningEffort::High;
    let f = factory(None);
    let efforts = || srv.requests().into_iter().map(|r| r.reasoning_effort).collect::<Vec<_>>();

    for _ in 0..2 {
        let engine = f.text_model_for(&cfg.text_model).await.unwrap();
        engine.chat(&question("ok"), &mut |_| {}, &ChatCancel::default()).await.unwrap();
    }
    assert_eq!(efforts(), [Some("high".to_string()), None, None], "the second chat does not repeat the refusal");

    let polish = f.text_model(&cfg).await.unwrap().unwrap();
    polish.polish(&TextRequest { system: "s", examples: &[], text: "ok" }).await.unwrap();
    assert_eq!(efforts()[3..], [None], "and neither does a dictation that follows a chat");
}

#[tokio::test]
async fn cancelling_stops_a_stream_that_is_waiting_for_the_next_chunk() {
    let srv = MockServer::start().await.unwrap();
    srv.behavior(|b| b.chat_chunk_delay = Duration::from_secs(20));
    let engine = factory(None).text_model(&mock_cfg(&srv.url)).await.unwrap().unwrap();
    let cancel = ChatCancel::default();
    let stop = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(150)).await;
        stop.cancel();
    });
    let started = std::time::Instant::now();
    let reply = engine.chat(&question("um a reply that never arrives"), &mut |_| {}, &cancel).await.unwrap();
    assert!(reply.is_empty());
    assert!(started.elapsed() < Duration::from_secs(5), "Stop waited {:?} for the server", started.elapsed());
}

#[tokio::test]
async fn a_request_that_loses_its_connection_before_the_answer_is_sent_once_more_and_only_once() {
    let srv = MockServer::start().await.unwrap();
    let link = CutProxy::start(&srv.url).await.unwrap();
    let (cfg, f) = (mock_cfg(&link.url), factory(None));
    let (asr, text) = (f.transcriber(&cfg).await.unwrap(), f.text_model(&cfg).await.unwrap().unwrap());
    let clip = tone();
    let speech = AsrRequest { clip: &clip, language: Some("ja"), hotwords: &[] };
    let polish = TextRequest { system: "s", examples: &[], text: "えーと 会議です" };

    // From here on each engine has a connection in its pool, which the next request picks.
    asr.transcribe(&speech).await.unwrap();
    text.polish(&polish).await.unwrap();

    link.cut([Cut::BeforeAnswer]);
    assert_eq!(asr.transcribe(&speech).await.unwrap().text, "えーと 明日の3時に会議があります");
    link.cut([Cut::BeforeAnswer]);
    assert_eq!(text.polish(&polish).await.unwrap(), "会議です。");
    link.cut([Cut::BeforeAnswer]);
    let reply = text.chat(&question("えーと 会議です"), &mut |_| {}, &ChatCancel::default()).await.unwrap();
    assert_eq!(reply, "会議です。", "a stream that had not begun is opened again");

    let seen = srv.requests();
    assert_eq!(seen.len(), 8, "the two that filled the pools, then each of the three twice");
    assert_eq!(seen[2].audio_bytes, 44 + 32_000, "the copy that lost its connection reached the server whole");
    assert_eq!(seen[3].audio_bytes, seen[2].audio_bytes, "and the second copy carries the same audio");

    link.cut([Cut::BeforeAnswer, Cut::BeforeAnswer]);
    let error = asr.transcribe(&speech).await.unwrap_err();
    assert_eq!(error.kind, ErrorKind::Network, "the second loss is the request's failure, as one loss was before");
    assert_eq!(srv.requests().len(), 10, "two attempts, never a third");
}

#[tokio::test]
async fn a_request_is_not_sent_again_once_its_answer_has_begun() {
    let srv = MockServer::start().await.unwrap();
    let link = CutProxy::start(&srv.url).await.unwrap();
    let (cfg, f) = (mock_cfg(&link.url), factory(None));
    let clip = tone();

    link.cut([Cut::InAnswer]);
    let asr = f.transcriber(&cfg).await.unwrap();
    asr.transcribe(&AsrRequest { clip: &clip, language: Some("ja"), hotwords: &[] }).await.unwrap_err();
    assert_eq!(srv.requests().len(), 1);

    link.cut([Cut::InAnswer]);
    let text = f.text_model(&cfg).await.unwrap().unwrap();
    text.polish(&TextRequest { system: "s", examples: &[], text: "t" }).await.unwrap_err();
    assert_eq!(srv.requests().len(), 2);
}

#[tokio::test(start_paused = true)]
async fn a_request_that_times_out_is_not_sent_again() {
    let srv = MockServer::start().await.unwrap();
    let link = CutProxy::start(&srv.url).await.unwrap();
    let (cfg, f) = (mock_cfg(&link.url), factory(None));
    let clip = tone();

    // Only the first request gets no answer: a second attempt would succeed and hide the timeout.
    link.cut([Cut::NoAnswer]);
    let asr = f.transcriber(&cfg).await.unwrap();
    let error = asr.transcribe(&AsrRequest { clip: &clip, language: Some("ja"), hotwords: &[] }).await.unwrap_err();
    assert_eq!(error.kind, ErrorKind::Timeout);
    assert!(srv.requests().len() <= 1);
}

#[tokio::test]
async fn cancelling_ends_a_request_that_is_being_sent_again() {
    let srv = MockServer::start().await.unwrap();
    let link = CutProxy::start(&srv.url).await.unwrap();
    let (cfg, f) = (mock_cfg(&link.url), factory(None));
    let clip = tone();

    link.cut([Cut::BeforeAnswer, Cut::NoAnswer]);
    let cancel = CancellationToken::new();
    let job = PipelineJob { clip: &clip, target: AppTarget::General, wordbook: &[], pre: None, context: None };
    let cancel_during_the_second_attempt = async {
        while srv.requests().len() < 2 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        cancel.cancel();
    };
    let run = pipeline::run(&f, &cfg, &job, &|_| {}, &cancel);
    let (result, ()) =
        tokio::time::timeout(Duration::from_secs(10), async { tokio::join!(run, cancel_during_the_second_attempt) })
            .await
            .expect("the cancelled request ended");
    assert!(matches!(result, Err(PipelineError::Cancelled)), "{result:?}");
    assert_eq!(srv.requests().len(), 2);
}

/// A compatible server that sends `answer` to every request and then keeps the connection open.
async fn answering(answer: String) -> Config {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let answer = answer.clone();
            tokio::spawn(async move {
                let _ = socket.read(&mut [0; 4096]).await.unwrap();
                socket.write_all(answer.as_bytes()).await.unwrap();
                std::future::pending::<()>().await;
            });
        }
    });
    compat_cfg(&url)
}

/// What a polish and a chat with this key fail with.
async fn failures(cfg: &Config, key: &str) -> [String; 2] {
    let engine = factory(Some(key)).text_model(cfg).await.unwrap().unwrap();
    let polish = TextRequest { system: "s", examples: &[], text: "ok" };
    let (chat, mut ignore, cancel) = (question("ok"), |_: &str| {}, ChatCancel::default());
    let both = async { tokio::join!(engine.polish(&polish), engine.chat(&chat, &mut ignore, &cancel)) };
    let (polish, chat) = tokio::time::timeout(Duration::from_secs(10), both).await.expect("both end soon");
    [polish.unwrap_err().to_string(), chat.unwrap_err().to_string()]
}

#[tokio::test]
async fn a_refused_text_request_passes_a_short_reason_on_without_the_key() {
    let body = format!(r#"{{"error":"bad key sk\/a\u002Bb, {}"}}"#, "é".repeat(400));
    let cfg = answering(format!("HTTP/1.1 401 Unauthorized\r\ncontent-length: {}\r\n\r\n{body}", body.len())).await;
    for error in failures(&cfg, "sk/a+b").await {
        assert!(error.starts_with(r#"Auth: HTTP 401: {"error":"bad key {{api_key}}, é"#), "{error}");
        assert_eq!(error.chars().count(), "Auth: HTTP 401: ".len() + 200);
    }
}

#[tokio::test]
async fn an_error_inside_a_stream_is_passed_on_short_and_without_the_key() {
    let event = format!(r#"data: {{"error":{{"message":"bad key sk/a+b, {}"}}}}"#, "é".repeat(400));
    let cfg = answering(format!("HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\r\n{event}\n\n")).await;
    let engine = factory(Some("sk/a+b")).text_model(&cfg).await.unwrap().unwrap();
    let error = engine.chat(&question("ok"), &mut |_| {}, &ChatCancel::default()).await.unwrap_err();
    assert_eq!(error.kind, ErrorKind::Other);
    assert!(error.message.starts_with("bad key {{api_key}}, é"), "{error}");
    assert_eq!(error.message.chars().count(), 200);
}

#[tokio::test]
async fn a_text_server_that_stalls_after_an_error_status_is_not_waited_for() {
    let cfg = answering("HTTP/1.1 429 Too Many Requests\r\ncontent-length: 9\r\n\r\nbusy".into()).await;
    assert_eq!(failures(&cfg, "k").await, ["RateLimit: HTTP 429: ", "RateLimit: HTTP 429: "]);
}

#[tokio::test]
async fn a_key_that_is_part_of_a_field_name_does_not_hide_which_field_was_refused() {
    let srv = MockServer::start().await.unwrap();
    srv.behavior(|b| {
        b.reject_max_tokens = true;
        b.reject_reasoning_effort = true;
        b.chat_chunk_delay = Duration::ZERO;
    });
    let mut cfg = compat_cfg(&format!("{}/v1", srv.url));
    active(&mut cfg).params.max_tokens = Some(64);
    for key in ["x", "e"] {
        let polish = factory(Some(key)).text_model(&cfg).await.unwrap().unwrap();
        assert_eq!(polish.polish(&TextRequest { system: "s", examples: &[], text: "ok" }).await.unwrap(), "ok.");
        let chat = factory(Some(key)).text_model(&cfg).await.unwrap().unwrap();
        assert_eq!(chat.chat(&question("ok"), &mut |_| {}, &ChatCancel::default()).await.unwrap(), "ok.");
    }
}
