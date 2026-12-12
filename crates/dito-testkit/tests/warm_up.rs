//! The engine warm-up against loopback servers: what it sends, when, and whether the requests after it reuse its
//! connections.

use std::sync::Arc;

use dito_core::audio::AudioClip;
use dito_core::config::{CloudAsrConfigurations, Config, PolishEscalation, Source, TextModelRef};
use dito_core::factory::{EngineFactory, Engines};
use dito_core::provider::{AsrRequest, TextRequest};
use dito_core::secrets::{MemorySecrets, SecretStore};
use dito_testkit::{Loopback, mock_cloud_asr_config};
use tokio::sync::Barrier;

const TRANSCRIPT: &str = r#"{"text": "会議です"}"#;
const REPLY: &str =
    r#"{"choices": [{"message": {"role": "assistant", "content": "会議です。"}, "finish_reason": "stop"}]}"#;

/// Cloud speech and cloud text on their own servers, each with a stored key.
fn cloud_cfg(speech: &Loopback, text: &Loopback) -> (Config, EngineFactory) {
    let mut cfg = Config::default();
    cfg.polish.enabled = true;
    cfg.asr.source = Source::Provider;
    let speech_configurations = cfg.asr.cloud_asr.insert(CloudAsrConfigurations::default());
    *speech_configurations.active_mut().expect("the first template is selected") = mock_cloud_asr_config(&speech.url);
    let speech_account = speech_configurations.active().expect("the first template is selected").account();

    cfg.text_model.source = Source::Provider;
    let text_configurations = cfg.text_model.text_configurations_mut(cfg.general.lang());
    text_configurations.select("compat");
    let compat = text_configurations.active_mut().expect("the templates include a compat configuration");
    *compat.target.address_mut() = format!("{}/v1", text.url);
    *compat.target.model_mut() = "text-model".into();
    let text_account = compat.account();

    let secrets = Arc::new(MemorySecrets::default());
    secrets.set(&speech_account, "speech-key").unwrap();
    secrets.set(&text_account, "text-key").unwrap();
    (cfg, EngineFactory::new(secrets))
}

#[tokio::test]
async fn speech_and_text_warm_up_together_without_keys_on_the_connections_their_requests_reuse() {
    let gate = Arc::new(Barrier::new(2));
    let speech = Loopback::start_with_gate(TRANSCRIPT, Some(gate.clone())).await.unwrap();
    let text = Loopback::start_with_gate(REPLY, Some(gate)).await.unwrap();
    let (cfg, factory) = cloud_cfg(&speech, &text);

    factory.warm_up(&cfg).await;
    for server in [&speech, &text] {
        let probes = server.requests();
        assert_eq!(probes.len(), 1, "one probe per engine");
        assert_eq!((probes[0].method.as_str(), probes[0].path.as_str()), ("HEAD", "/"));
        assert!(probes[0].met_at_gate, "each probe was waiting while the other was sent");
        assert!(!probes[0].has_header("authorization"), "a probe carries no key");
    }

    let clip = AudioClip::new(vec![0.3; 16_000]);
    let asr = factory.transcriber(&cfg).await.unwrap();
    let transcript = asr.transcribe(&AsrRequest { clip: &clip, language: Some("ja"), hotwords: &[] }).await.unwrap();
    assert_eq!(transcript.text, "会議です");
    let polish = factory.text_model(&cfg).await.unwrap().expect("polish is enabled");
    let polished = polish.polish(&TextRequest { system: "s", examples: &[], text: "会議です" }).await.unwrap();
    assert_eq!(polished, "会議です。");

    for server in [&speech, &text] {
        let requests = server.requests();
        assert_eq!(requests.len(), 2);
        assert!(requests[1].has_header("authorization"), "the request itself is the one with the key");
        assert_eq!(server.connections(), 1, "the request went out on the connection the warm-up opened");
    }
}

#[tokio::test]
async fn local_engines_and_switched_off_polish_warm_up_nothing() {
    let speech = Loopback::start(TRANSCRIPT).await.unwrap();
    let text = Loopback::start(REPLY).await.unwrap();
    let (cloud, factory) = cloud_cfg(&speech, &text);

    let mut local = cloud.clone();
    local.asr.source = Source::Local;
    local.text_model.source = Source::Local;
    factory.warm_up(&local).await;
    factory.warm_up_text(&local).await;

    let mut unpolished = cloud.clone();
    unpolished.asr.source = Source::Local;
    unpolished.polish.enabled = false;
    factory.warm_up(&unpolished).await;
    factory.warm_up_text(&unpolished).await;

    assert_eq!(speech.connections() + text.connections(), 0, "a local engine or no polish sends nothing");
}

#[tokio::test]
async fn the_text_warm_up_leaves_speech_alone() {
    let speech = Loopback::start(TRANSCRIPT).await.unwrap();
    let text = Loopback::start(REPLY).await.unwrap();
    let (cfg, factory) = cloud_cfg(&speech, &text);

    factory.warm_up_text(&cfg).await;
    assert_eq!(speech.connections(), 0, "the speech request opens its own connection");
    assert_eq!(text.requests().len(), 1);
}

#[tokio::test]
async fn a_cloud_tiered_polish_target_warms_up_beside_a_local_text_model() {
    let speech = Loopback::start(TRANSCRIPT).await.unwrap();
    let text = Loopback::start(REPLY).await.unwrap();
    let (mut cfg, factory) = cloud_cfg(&speech, &text);
    cfg.text_model.source = Source::Local;
    cfg.polish.escalation = PolishEscalation {
        enabled: true,
        target: Some(TextModelRef::Cloud("compat".into())),
        min_chars: Some(280),
        app_bundle_ids: Vec::new(),
    };

    factory.warm_up_text(&cfg).await;
    let probes = text.requests();
    assert_eq!(probes.len(), 1, "the target is probed once");
    assert_eq!((probes[0].method.as_str(), probes[0].path.as_str()), ("HEAD", "/"));
    assert!(!probes[0].has_header("authorization"), "a probe carries no key");

    cfg.polish.escalation.enabled = false;
    factory.warm_up_text(&cfg).await;
    assert_eq!(text.requests().len(), 1, "a switched-off target is not warmed up");
}
