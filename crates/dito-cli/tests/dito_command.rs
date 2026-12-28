//! The built command against the real service, and against a stand-in that holds a call for as long as a test needs.

use std::path::Path;
use std::process::{Output, Stdio};
use std::sync::Arc;
use std::time::Duration;

use dito_agent::{Permission, Permissions, Rights, socket_dir, socket_path};
use dito_core::agents::{Confirmations, Deps, PermissionStates, ScreenLock, ServiceStatus, spawn};
use dito_core::config::ConfigStore;
use dito_core::controller::{HudState, RecorderError, RunKind};
use dito_core::factory::EngineFactory;
use dito_core::local_api::{InstalledModel, InstalledModels};
use dito_core::provider::mock::MockLocal;
use dito_core::secrets::MemorySecrets;
use dito_core::store::Store;
use dito_core::transcription::{
    self, AudioSource, ChunkSink, EnergyDetectors, LiveAudio, LiveInput, Readiness, RecordingGate, RecordingNeeds,
    TranscriptionDeps,
};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::runtime::Runtime;
use tokio::sync::watch;

struct Granted;

impl PermissionStates for Granted {
    fn current(&self) -> Permissions {
        let granted = Permission::Granted;
        Permissions { microphone: granted, accessibility: granted, system_audio: granted }
    }
}

struct Unlocked;

impl ScreenLock for Unlocked {
    fn locked(&self) -> bool {
        false
    }
}

/// The user has given Dito no permission to record, so nothing ever opens the audio.
struct NothingToRecord;

impl RecordingNeeds for NothingToRecord {
    fn current(&self) -> Readiness {
        let denied = Permission::Denied;
        Readiness { microphone: denied, system_audio: denied, voice_detector: true }
    }

    fn voice_detector(&self) -> bool {
        true
    }
}

impl LiveAudio for NothingToRecord {
    fn open(&self, _: AudioSource, _: ChunkSink) -> Result<Box<dyn LiveInput>, RecorderError> {
        unreachable!("the gate lets nothing through")
    }
}

fn recordings(config: Arc<ConfigStore>) -> Arc<RecordingGate> {
    let deps = TranscriptionDeps {
        audio: Arc::new(NothingToRecord),
        detectors: Arc::new(EnergyDetectors),
        engines: Arc::new(EngineFactory::new(Arc::new(MemorySecrets::default()))),
        config,
        store: Arc::new(Store::open_in_memory().unwrap()),
    };
    Arc::new(RecordingGate::new(transcription::spawn(deps), Arc::new(NothingToRecord)))
}

struct NoneInstalled;

impl InstalledModels for NoneInstalled {
    fn installed(&self) -> Vec<InstalledModel> {
        Vec::new()
    }
}

/// Dito's agent service on a runtime of its own, which takes everything with it like the end of the app.
struct Dito {
    cfg: Arc<ConfigStore>,
    status: watch::Receiver<ServiceStatus>,
    runtime: Runtime,
}

impl Dito {
    fn start(data_dir: &Path) -> Self {
        let cfg = Arc::new(ConfigStore::open(data_dir.join("config.toml")).unwrap());
        let hud = watch::channel(HudState::Hidden).1;
        let run_kind = watch::channel(RunKind::Dictation).1;
        let runtime = Runtime::new().unwrap();
        let recordings = {
            let _guard = runtime.enter();
            recordings(cfg.clone())
        };
        let deps = Deps {
            cfg: cfg.clone(),
            data_dir: data_dir.to_owned(),
            confirmations: Confirmations::new(
                cfg.clone(),
                hud.clone(),
                run_kind,
                Arc::new(Unlocked),
                recordings.clone(),
            ),
            hud,
            recordings,
            local: Arc::new(MockLocal),
            permissions: Arc::new(Granted),
            store: Arc::new(Store::open_in_memory().unwrap()),
            models: Arc::new(EngineFactory::new(Arc::new(MemorySecrets::default())).with_local(Arc::new(MockLocal))),
            installed: Arc::new(NoneInstalled),
        };
        Self { cfg, status: spawn(deps, runtime.handle()).status, runtime }
    }

    async fn serves(&mut self) {
        soon(self.status.wait_for(|status| matches!(status, ServiceStatus::Running))).await.unwrap();
    }

    async fn quit(self, data_dir: &Path) {
        self.runtime.shutdown_background();
        let gone = async {
            while UnixStream::connect(socket_path(data_dir)).await.is_ok() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        soon(gone).await;
    }

    async fn switch(&mut self, on: bool) {
        self.cfg.update(|cfg| cfg.agents.enabled = on).unwrap();
        let reached = |status: &ServiceStatus| matches!(status, ServiceStatus::Running) == on;
        soon(self.status.wait_for(reached)).await.unwrap();
    }
}

async fn soon<F: Future>(future: F) -> F::Output {
    tokio::time::timeout(Duration::from_secs(10), future).await.expect("it happens soon")
}

/// `words` are separated by spaces.
fn dito(data_dir: &Path, words: &str) -> Command {
    let mut dito = Command::new(env!("CARGO_BIN_EXE_dito-cli"));
    dito.args(words.split(' ')).arg("--data-dir").arg(data_dir).kill_on_drop(true);
    dito
}

async fn status(data_dir: &Path) -> (Option<i32>, String) {
    let Output { status, stdout, stderr } = soon(dito(data_dir, "status").output()).await.unwrap();
    (status.code(), String::from_utf8([stdout, stderr].concat()).unwrap())
}

/// One JSON message per line, as both ends of MCP write it.
struct Lines<R, W>(BufReader<R>, W);

impl<R: AsyncRead + Unpin, W: AsyncWrite + Unpin> Lines<R, W> {
    async fn write(&mut self, message: Value) {
        self.1.write_all(format!("{message}\n").as_bytes()).await.unwrap();
    }

    /// `None` once the other end has closed the connection.
    async fn read(&mut self) -> Option<Value> {
        let mut line = String::new();
        soon(self.0.read_line(&mut line)).await.unwrap();
        (!line.is_empty()).then(|| serde_json::from_str(&line).unwrap())
    }
}

struct Agent {
    session: Lines<ChildStdout, ChildStdin>,
    command: Child,
}

impl Agent {
    async fn start(data_dir: &Path) -> Self {
        let mut command = dito(data_dir, "mcp").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        let session = Lines(BufReader::new(command.stdout.take().unwrap()), command.stdin.take().unwrap());
        let mut agent = Self { session, command };
        let hello = json!({
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": { "name": "test-agent", "version": "1" }
        });
        agent.ask(0, "initialize", hello).await;
        agent.session.read().await.unwrap();
        agent.session.write(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })).await;
        agent
    }

    async fn ask(&mut self, id: u32, method: &str, params: Value) {
        self.session.write(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })).await;
    }

    async fn ask_status(&mut self, id: u32) {
        self.ask(id, "tools/call", json!({ "name": "status", "arguments": {} })).await;
    }

    async fn status(&mut self) -> Value {
        self.ask_status(1).await;
        self.session.read().await.unwrap()["result"].clone()
    }
}

type Call = Lines<tokio::net::unix::OwnedReadHalf, tokio::net::unix::OwnedWriteHalf>;

/// Answers the greeting of one connection and leaves the call that follows open.
async fn hold_a_call(listener: &UnixListener) -> (Call, String, Value) {
    let (stream, _): (UnixStream, _) = soon(listener.accept()).await.unwrap();
    let (read, write) = stream.into_split();
    let mut call = Lines(BufReader::new(read), write);
    let hello = call.read().await.unwrap();
    let answer = json!({
        "protocolVersion": hello["params"]["protocolVersion"],
        "capabilities": { "tools": {} },
        "serverInfo": { "name": "dito", "version": "1" }
    });
    call.write(json!({ "jsonrpc": "2.0", "id": hello["id"], "result": answer })).await;
    assert_eq!(call.read().await.unwrap()["method"], "notifications/initialized");
    let request = call.read().await.unwrap();
    assert_eq!(request["method"], "tools/call");
    (call, hello["params"]["clientInfo"]["name"].as_str().unwrap().to_owned(), request["id"].clone())
}

fn stand_in(data_dir: &Path) -> UnixListener {
    std::fs::create_dir(socket_dir(data_dir)).unwrap();
    UnixListener::bind(socket_path(data_dir)).unwrap()
}

#[tokio::test]
async fn the_session_of_an_agent_outlives_dito() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = Dito::start(dir.path());
    app.switch(true).await;
    let mut agent = Agent::start(dir.path()).await;
    assert_eq!(agent.status().await["structuredContent"]["dictation"], "idle");

    app.quit(dir.path()).await;
    agent.ask(1, "tools/list", json!({})).await;
    assert_eq!(agent.session.read().await.unwrap()["result"]["tools"][0]["name"], "status");
    let closed = agent.status().await;
    assert_eq!(closed["isError"], true);
    assert!(closed["content"][0]["text"].as_str().unwrap().contains("not running"), "{closed}");

    let mut app = Dito::start(dir.path());
    app.serves().await;
    assert_eq!(agent.status().await["structuredContent"]["dictation"], "idle");

    app.switch(false).await;
    let off = agent.status().await;
    assert!(off["content"][0]["text"].as_str().unwrap().contains("switched off"), "{off}");
    app.quit(dir.path()).await;
}

#[tokio::test]
async fn a_call_that_the_agent_cancels_ends_at_dito_and_the_session_goes_on() {
    let dir = tempfile::tempdir().unwrap();
    let listener = stand_in(dir.path());
    let mut agent = Agent::start(dir.path()).await;
    agent.ask_status(7).await;
    let (mut call, name, _) = hold_a_call(&listener).await;
    assert_eq!(name, "test-agent", "Dito logs the agent, not the command");

    let cancelled = json!({ "requestId": 7 });
    agent.session.write(json!({ "jsonrpc": "2.0", "method": "notifications/cancelled", "params": cancelled })).await;
    while call.read().await.is_some() {}

    agent.ask_status(8).await;
    hold_a_call(&listener).await;
}

#[tokio::test]
async fn an_agent_that_leaves_ends_its_call_at_dito_and_the_command() {
    let dir = tempfile::tempdir().unwrap();
    let listener = stand_in(dir.path());
    let mut agent = Agent::start(dir.path()).await;
    agent.ask_status(1).await;
    let (mut call, ..) = hold_a_call(&listener).await;

    drop(agent.session);
    let ended = tokio::time::timeout(Duration::from_secs(1), call.read()).await;
    assert!(ended.expect("at once, because Dito may be asking the user").is_none());
    assert!(soon(agent.command.wait()).await.unwrap().success());
}

#[tokio::test]
async fn an_answer_that_takes_time_finds_the_connection_open_on_both_sides() {
    let dir = tempfile::tempdir().unwrap();
    let listener = stand_in(dir.path());
    let command = dito(dir.path(), "status").stdin(Stdio::null()).stdout(Stdio::piped()).spawn().unwrap();
    let (mut call, _, id) = hold_a_call(&listener).await;
    let ended = tokio::time::timeout(Duration::from_millis(300), call.read()).await;
    assert!(ended.is_err(), "Dito takes the end of the sending side for an agent that left");

    let answer = json!({ "content": [], "structuredContent": { "dictation": "idle" } });
    call.write(json!({ "jsonrpc": "2.0", "id": id, "result": answer })).await;
    let printed = soon(command.wait_with_output()).await.unwrap().stdout;
    assert_eq!(serde_json::from_slice::<Value>(&printed).unwrap()["dictation"], "idle");
}

#[tokio::test]
async fn a_connection_that_dito_drops_says_that_the_outcome_is_unknown() {
    let dir = tempfile::tempdir().unwrap();
    let listener = stand_in(dir.path());
    let mut agent = Agent::start(dir.path()).await;
    agent.ask_status(1).await;
    drop(hold_a_call(&listener).await);

    let lost = agent.session.read().await.unwrap()["result"].clone();
    assert_eq!(lost["isError"], true);
    assert!(lost["content"][0]["text"].as_str().unwrap().contains("Check what happened"), "{lost}");
}

#[tokio::test]
async fn a_call_that_dito_never_got_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let listener = stand_in(dir.path());
    let command = dito(dir.path(), "status").stderr(Stdio::piped()).spawn().unwrap();
    drop(soon(listener.accept()).await.unwrap());
    let output = soon(command.wait_with_output()).await.unwrap();
    assert_eq!(output.status.code(), Some(7), "{output:?}");
}

#[tokio::test]
async fn the_status_command_answers_or_says_why_dito_is_out_of_reach() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(status(dir.path()).await.0, Some(4), "without a configuration the switch is off");
    std::fs::write(dir.path().join("config.toml"), "[agents]\nenabled = true\n").unwrap();
    assert_eq!(status(dir.path()).await.0, Some(3));

    let mut app = Dito::start(dir.path());
    app.serves().await;
    let (code, answer) = status(dir.path()).await;
    assert_eq!(code, Some(0), "{answer}");
    assert_eq!(serde_json::from_str::<Value>(&answer).unwrap()["speech_model"], "running");

    let open = soon(dito(dir.path(), "open").output()).await.unwrap();
    assert!(open.status.success(), "opening a running Dito again would show its settings window: {open:?}");

    let change = async || {
        let change = "settings change general.hud_height_level=3 general.hud_languages=ja,en";
        soon(dito(dir.path(), change).output()).await.unwrap()
    };
    let refused = change().await;
    assert_eq!(refused.status.code(), Some(6));
    assert!(String::from_utf8(refused.stderr).unwrap().contains("has not allowed"));
    app.cfg.update(|cfg| cfg.agents.rights.change_settings_and_prompts = true).unwrap();
    assert!(change().await.status.success());
    let general = app.cfg.get().general.clone();
    assert_eq!((general.hud_height_level(), general.hud_languages().count()), (3, 2));

    let all = Rights {
        read_history_and_meetings: true,
        add_words: true,
        use_models: true,
        change_settings_and_prompts: true,
        record_meetings: true,
    };
    app.cfg.update(|cfg| cfg.agents.rights = all).unwrap();
    for (words, field) in [
        ("words add Northwind Acme", "added"),
        ("history search --since 2026-12-28 --limit 3 on friday", "entries"),
        ("meeting list friday", "meetings"),
        ("text generate --system Short. Hello", "finished"),
        ("models list", "models"),
    ] {
        let output = soon(dito(dir.path(), words).output()).await.unwrap();
        assert!(output.status.success(), "{words}: {output:?}");
        assert!(serde_json::from_slice::<Value>(&output.stdout).unwrap().get(field).is_some(), "{words}: {output:?}");
    }
    for (words, reason) in [
        ("history read 7", "no history entry with the id 7"),
        ("meeting read 7 --page 2", "no meeting with the id 7"),
        ("meeting read current --notes", "No meeting is being recorded"),
        ("meeting record --title Weekly", "macOS does not let Dito record"),
        ("meeting stop", "No meeting is being recorded"),
    ] {
        let output = soon(dito(dir.path(), words).output()).await.unwrap();
        assert_eq!(output.status.code(), Some(6), "{words}: {output:?}");
        assert!(String::from_utf8(output.stderr).unwrap().contains(reason), "{words}");
    }

    let closed: std::fs::Permissions = std::os::unix::fs::PermissionsExt::from_mode(0o000);
    std::fs::set_permissions(socket_dir(dir.path()), closed).unwrap();
    let (code, reason) = status(dir.path()).await;
    let again: std::fs::Permissions = std::os::unix::fs::PermissionsExt::from_mode(0o700);
    std::fs::set_permissions(socket_dir(dir.path()), again).unwrap();
    assert_eq!(code, Some(5), "{reason}");
    assert!(reason.contains("agent.sock"), "{reason}");
    app.quit(dir.path()).await;
}
