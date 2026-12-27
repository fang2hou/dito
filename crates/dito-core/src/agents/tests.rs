//! The service end to end: a real socket in a temporary data directory, driven with the lines an MCP client writes.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use dito_agent::{AgentTool, Permission, Permissions, Right, Rights, socket_dir, socket_path};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

use super::*;
use crate::config::{Config, LocalTextParams, RecordMode};
use crate::error::ProviderResult;
use crate::health::EngineStatus;
use crate::provider::{Router, TextModel, Transcriber};
use crate::transcription::SessionState;

struct Stopped;

#[async_trait::async_trait]
impl LocalBackend for Stopped {
    async fn transcriber(&self, _: &str) -> ProviderResult<Arc<dyn Transcriber>> {
        unreachable!("agent access runs no model")
    }
    async fn text_model(&self, _: &str, _: &LocalTextParams) -> ProviderResult<Arc<dyn TextModel>> {
        unreachable!("agent access runs no model")
    }
    async fn router(&self, _: &str) -> ProviderResult<Arc<dyn Router>> {
        unreachable!("agent access runs no model")
    }
    fn status(&self, _: &str) -> EngineStatus {
        EngineStatus::Stopped
    }
}

struct MicrophoneOnly;

impl PermissionStates for MicrophoneOnly {
    fn current(&self) -> Permissions {
        Permissions {
            microphone: Permission::Granted,
            accessibility: Permission::Denied,
            system_audio: Permission::NotDetermined,
        }
    }
}

struct Fixture {
    cfg: Arc<ConfigStore>,
    hud: watch::Sender<HudState>,
    transcription: watch::Sender<TranscriptionStatus>,
    status: watch::Receiver<ServiceStatus>,
}

fn dito_in(data_dir: &Path) -> Fixture {
    let cfg = Arc::new(ConfigStore::open(data_dir.join("config.toml")).unwrap());
    let (hud, _) = watch::channel(HudState::Hidden);
    let (transcription, _) = watch::channel(TranscriptionStatus::default());
    let deps = Deps {
        cfg: cfg.clone(),
        data_dir: data_dir.to_owned(),
        hud: hud.subscribe(),
        transcription: transcription.subscribe(),
        local: Arc::new(Stopped),
        permissions: Arc::new(MicrophoneOnly),
    };
    let status = spawn(deps, &tokio::runtime::Handle::current());
    Fixture { cfg, hud, transcription, status }
}

impl Fixture {
    async fn set(&mut self, change: impl FnOnce(&mut Config), reached: fn(&ServiceStatus) -> bool) {
        self.cfg.update(change).unwrap();
        tokio::time::timeout(Duration::from_secs(5), self.status.wait_for(reached)).await.unwrap().unwrap();
    }

    async fn turn_on(&mut self) {
        self.set(|cfg| cfg.agents.enabled = true, |status| matches!(status, ServiceStatus::Running)).await;
    }
}

struct Agent(BufReader<UnixStream>);

impl Agent {
    async fn connect(data_dir: &Path) -> Self {
        let mut agent = Self(BufReader::new(UnixStream::connect(socket_path(data_dir)).await.unwrap()));
        let hello = json!({
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": { "name": "test-agent", "version": "1" }
        });
        agent.request("initialize", hello).await;
        agent.write(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })).await;
        agent
    }

    async fn write(&mut self, message: Value) {
        self.0.write_all(format!("{message}\n").as_bytes()).await.unwrap();
    }

    async fn request(&mut self, method: &str, params: Value) -> Value {
        self.write(json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params })).await;
        serde_json::from_str(&self.line().await).unwrap()
    }

    /// Empty once Dito has closed the connection.
    async fn line(&mut self) -> String {
        let mut line = String::new();
        tokio::time::timeout(Duration::from_secs(5), self.0.read_line(&mut line)).await.unwrap().unwrap();
        line
    }

    async fn status(&mut self) -> Value {
        let answer = self.request("tools/call", json!({ "name": "status", "arguments": {} })).await;
        answer["result"]["structuredContent"].clone()
    }
}

#[tokio::test]
async fn agents_reach_dito_only_while_the_switch_is_on() {
    let dir = tempfile::tempdir().unwrap();
    let mut dito = dito_in(dir.path());
    assert!(!dito.cfg.get().agents.enabled);
    assert!(!socket_dir(dir.path()).exists());

    dito.turn_on().await;
    let mut agent = Agent::connect(dir.path()).await;
    let tools = agent.request("tools/list", json!({})).await;
    assert_eq!(tools["result"]["tools"][0]["name"], "status");
    assert_eq!(tools["result"]["tools"][0]["annotations"]["readOnlyHint"], true);

    dito.set(|cfg| cfg.agents.enabled = false, |status| matches!(status, ServiceStatus::Stopped)).await;
    assert_eq!(agent.line().await, "", "an open connection ends with the switch");
    assert!(!socket_path(dir.path()).exists());
}

#[tokio::test]
async fn an_agent_that_leaves_does_not_end_the_service_for_the_others() {
    let dir = tempfile::tempdir().unwrap();
    let mut dito = dito_in(dir.path());
    dito.turn_on().await;
    let mut stays = Agent::connect(dir.path()).await;
    let mut leaves = Agent::connect(dir.path()).await;
    leaves.0.shutdown().await.unwrap();
    assert_eq!(leaves.line().await, "", "Dito has finished with it");

    assert_eq!(stays.status().await["dictation"], "idle");
    assert_eq!(Agent::connect(dir.path()).await.status().await["dictation"], "idle");
}

#[tokio::test]
async fn the_status_tool_follows_what_dito_does_and_what_the_user_allows() {
    let dir = tempfile::tempdir().unwrap();
    let mut dito = dito_in(dir.path());
    dito.turn_on().await;
    let mut agent = Agent::connect(dir.path()).await;
    assert_eq!(
        agent.status().await,
        json!({
            "version": env!("CARGO_PKG_VERSION"),
            "dictation": "idle",
            "meeting": "none",
            "speech_model": "stopped",
            "text_model": "stopped",
            "permissions": { "microphone": "granted", "accessibility": "denied", "system_audio": "not_determined" },
            "rights": { "read_history_and_meetings": false, "add_words": false, "change_settings_and_prompts": false }
        })
    );

    dito.hud.send_replace(HudState::Listening { mode: RecordMode::Toggle });
    dito.transcription.send_modify(|status| status.state = SessionState::Finishing { id: 1 });
    dito.cfg
        .update(|cfg| {
            cfg.polish.enabled = false;
            cfg.agents.rights.add_words = true;
        })
        .unwrap();
    let status = agent.status().await;
    assert_eq!(status["dictation"], "listening");
    assert_eq!(status["meeting"], "finishing");
    assert_eq!(status["text_model"], "off");
    assert_eq!(status["rights"]["add_words"], true, "a right counts at once, on an open connection");
}

#[test]
fn a_tool_is_refused_until_its_own_right_is_on() {
    let words = Rights { add_words: true, ..Rights::default() };
    assert_eq!(server::refusal(AgentTool::Status.right(), &Rights::default()), None);
    assert_eq!(server::refusal(Some(Right::AddWords), &words), None);
    let refused = server::refusal(Some(Right::ReadHistoryAndMeetings), &words).unwrap();
    assert!(refused.contains("read history and meetings"), "{refused}");
}

#[tokio::test]
async fn a_second_dito_leaves_the_socket_to_the_first_and_takes_over_after_a_crash() {
    let dir = tempfile::tempdir().unwrap();
    let first = Socket::claim(dir.path()).unwrap();
    assert!(matches!(Socket::claim(dir.path()), Err(ClaimError::AnotherInstance)));
    let _agent = UnixStream::connect(socket_path(dir.path())).await.expect("the first one still listens");
    first.accept().await.unwrap();
    drop(first);

    // A crash releases the lock and leaves the socket file.
    drop(std::os::unix::net::UnixListener::bind(socket_path(dir.path())).unwrap());
    assert!(socket_path(dir.path()).exists());
    let next = Socket::claim(dir.path()).unwrap();
    let _agent = UnixStream::connect(socket_path(dir.path())).await.unwrap();
    next.accept().await.unwrap();
}

#[tokio::test]
async fn the_socket_is_closed_to_other_accounts() {
    let dir = tempfile::tempdir().unwrap();
    let open = std::fs::Permissions::from_mode(0o755);
    std::fs::create_dir(socket_dir(dir.path())).unwrap();
    std::fs::set_permissions(socket_dir(dir.path()), open).unwrap();
    let mut socket = Socket::claim(dir.path()).unwrap();
    let mode = std::fs::metadata(socket_dir(dir.path())).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o700);

    socket.owner += 1;
    let mut stranger = BufReader::new(UnixStream::connect(socket_path(dir.path())).await.unwrap());
    let accepted = tokio::spawn(async move { socket.accept().await });
    let mut line = String::new();
    let read = tokio::time::timeout(Duration::from_secs(5), stranger.read_line(&mut line)).await.unwrap();
    assert_eq!(read.unwrap(), 0, "the connection is closed without an answer");
    assert!(!accepted.is_finished());
}

#[tokio::test]
async fn a_data_directory_with_a_long_path_only_leaves_agent_access_off() {
    let dir = tempfile::tempdir().unwrap();
    let long = dir.path().join("a".repeat(100));
    let mut dito = dito_in(&long);
    let failed = |status: &ServiceStatus| matches!(status, ServiceStatus::Failed(ClaimError::PathTooLong(_)));
    dito.set(|cfg| cfg.agents.enabled = true, failed).await;
}
