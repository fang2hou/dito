//! The service end to end: a real socket in a temporary data directory, driven with the lines an MCP client writes.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use dito_agent::{AgentTool, Permission, Permissions, Right, Rights, socket_dir, socket_path};
use rmcp::model::{CallToolRequestParams, CallToolResponse, CallToolResult};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer, ServerHandler};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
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
    access: AgentAccess,
}

fn deps_in(data_dir: &Path) -> (Deps, watch::Sender<HudState>, watch::Sender<TranscriptionStatus>) {
    let cfg = Arc::new(ConfigStore::open(data_dir.join("config.toml")).unwrap());
    let (hud, _) = watch::channel(HudState::Hidden);
    let (transcription, _) = watch::channel(TranscriptionStatus::default());
    let deps = Deps {
        cfg,
        data_dir: data_dir.to_owned(),
        hud: hud.subscribe(),
        transcription: transcription.subscribe(),
        local: Arc::new(Stopped),
        permissions: Arc::new(MicrophoneOnly),
    };
    (deps, hud, transcription)
}

fn dito_in(data_dir: &Path) -> Fixture {
    let (deps, hud, transcription) = deps_in(data_dir);
    let cfg = deps.cfg.clone();
    let access = spawn(deps, &tokio::runtime::Handle::current());
    Fixture { cfg, hud, transcription, access }
}

impl Fixture {
    async fn set(&mut self, change: impl FnOnce(&mut Config), reached: fn(&ServiceStatus) -> bool) {
        self.cfg.update(change).unwrap();
        self.reaches(reached).await;
    }

    async fn reaches(&mut self, reached: fn(&ServiceStatus) -> bool) {
        tokio::time::timeout(Duration::from_secs(5), self.access.status.wait_for(reached)).await.unwrap().unwrap();
    }

    async fn turn_off(&mut self) {
        self.set(|cfg| cfg.agents.enabled = false, |status| matches!(status, ServiceStatus::Stopped)).await;
    }

    async fn turn_on(&mut self) {
        self.set(|cfg| cfg.agents.enabled = true, |status| matches!(status, ServiceStatus::Running)).await;
    }
}

struct Agent(BufReader<UnixStream>);

impl Agent {
    async fn connect(data_dir: &Path) -> Self {
        Self::greet(UnixStream::connect(socket_path(data_dir)).await.unwrap()).await
    }

    async fn greet(stream: UnixStream) -> Self {
        let mut agent = Self(BufReader::new(stream));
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

    dito.turn_off().await;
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
async fn the_switch_ends_a_connection_whose_agent_does_not_read() {
    let dir = tempfile::tempdir().unwrap();
    let mut dito = dito_in(dir.path());
    dito.turn_on().await;
    let mut agent = Agent::connect(dir.path()).await;
    for id in 0..200 {
        let call = json!({ "name": "status", "arguments": {} });
        agent.write(json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call", "params": call })).await;
    }
    tokio::time::sleep(Duration::from_millis(200)).await;

    dito.turn_off().await;
    let written = agent.0.write_all(b"\n").await;
    assert_eq!(written.unwrap_err().kind(), std::io::ErrorKind::BrokenPipe, "nothing is read from it any more");
    let mut answers = 0;
    while !agent.line().await.is_empty() {
        answers += 1;
    }
    assert!(answers < 200, "the answers that did not fit were not delivered");
}

#[tokio::test]
async fn connections_above_the_limit_are_closed_until_one_ends() {
    let dir = tempfile::tempdir().unwrap();
    let mut dito = dito_in(dir.path());
    dito.turn_on().await;
    let mut agents = Vec::new();
    for _ in 0..MAX_CONNECTIONS {
        agents.push(Agent::connect(dir.path()).await);
    }
    let is_closed = async || {
        let mut stream = UnixStream::connect(socket_path(dir.path())).await.unwrap();
        let mut buf = [0];
        let read = tokio::time::timeout(Duration::from_millis(200), stream.read(&mut buf)).await;
        matches!(read, Ok(Ok(0)))
    };
    assert!(is_closed().await);
    assert_eq!(agents[0].status().await["dictation"], "idle");

    agents.pop();
    let room = async { while is_closed().await {} };
    tokio::time::timeout(Duration::from_secs(5), room).await.unwrap();
}

/// Stands for a tool that waits for the user, and reports when its call begins and ends.
struct Waits(tokio::sync::mpsc::UnboundedSender<&'static str>);

impl ServerHandler for Waits {
    async fn call_tool(
        &self,
        _: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        self.0.send("waits").unwrap();
        context.ct.cancelled().await;
        self.0.send("ended").unwrap();
        Ok(CallToolResult::success(Vec::new()).into())
    }
}

#[tokio::test]
async fn a_waiting_tool_hears_at_once_that_nobody_waits_for_its_answer() {
    for how in ["the agent leaves", "the agent cancels", "the switch"] {
        let (stream, dito_side) = UnixStream::pair().unwrap();
        let (tx, mut tool) = tokio::sync::mpsc::unbounded_channel();
        let switch = CancellationToken::new();
        tokio::spawn(server::serve(Waits(tx), dito_side, switch.clone()));
        let mut agent = Agent::greet(stream).await;
        let call = json!({ "name": "waits", "arguments": {} });
        agent.write(json!({ "jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": call })).await;
        assert_eq!(tool.recv().await, Some("waits"));

        match how {
            "the agent leaves" => drop(agent),
            "the agent cancels" => {
                let cancelled = json!({ "requestId": 7 });
                let method = "notifications/cancelled";
                agent.write(json!({ "jsonrpc": "2.0", "method": method, "params": cancelled })).await;
            }
            _ => switch.cancel(),
        }
        let ended = tokio::time::timeout(Duration::from_secs(1), tool.recv()).await;
        assert_eq!(ended, Ok(Some("ended")), "{how}");
    }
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
            "rights": {
                "read_history_and_meetings": false,
                "add_words": false,
                "use_models": false,
                "change_settings_and_prompts": false
            }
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

#[tokio::test]
async fn a_call_without_its_right_is_refused_over_the_socket() {
    let dir = tempfile::tempdir().unwrap();
    let (deps, ..) = deps_in(dir.path());
    let cfg = deps.cfg.clone();
    let server = AgentServer { deps: Arc::new(deps), right_of: |_| Some(Right::AddWords) };
    let (stream, dito_side) = UnixStream::pair().unwrap();
    tokio::spawn(server::serve(server, dito_side, CancellationToken::new()));
    let mut agent = Agent::greet(stream).await;
    let call = json!({ "name": "status", "arguments": {} });
    let refused = agent.request("tools/call", call).await["result"].clone();
    assert_eq!(refused["isError"], true);
    assert_eq!(refused["structuredContent"], Value::Null);
    assert!(refused["content"][0]["text"].as_str().unwrap().contains("add words"), "{refused}");

    cfg.update(|cfg| cfg.agents.rights.add_words = true).unwrap();
    assert_eq!(agent.status().await["dictation"], "idle");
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

#[tokio::test]
async fn dito_serves_agents_by_itself_once_the_other_one_has_quit() {
    let dir = tempfile::tempdir().unwrap();
    let other = Socket::claim(dir.path()).unwrap();
    let mut dito = dito_in(dir.path());
    let blocked = |status: &ServiceStatus| matches!(status, ServiceStatus::Failed(ClaimError::AnotherInstance));
    dito.set(|cfg| cfg.agents.enabled = true, blocked).await;
    dito.access.status.mark_unchanged();
    tokio::time::sleep(TAKE_OVER_CHECK + Duration::from_millis(500)).await;
    assert!(!dito.access.status.has_changed().unwrap(), "waiting for the other one is not news");

    drop(other);
    dito.reaches(|status| matches!(status, ServiceStatus::Running)).await;
    assert_eq!(Agent::connect(dir.path()).await.status().await["dictation"], "idle");
}

#[tokio::test]
async fn a_connection_that_could_not_open_opens_on_retry() {
    let dir = tempfile::tempdir().unwrap();
    let in_the_way = socket_dir(dir.path());
    std::fs::write(&in_the_way, "").unwrap();
    let mut dito = dito_in(dir.path());
    let failed = |status: &ServiceStatus| matches!(status, ServiceStatus::Failed(ClaimError::Io(_)));
    dito.set(|cfg| cfg.agents.enabled = true, failed).await;

    std::fs::remove_file(&in_the_way).unwrap();
    dito.access.retry();
    dito.reaches(|status| matches!(status, ServiceStatus::Running)).await;
}
