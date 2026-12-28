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
use crate::config::{Appearance, Config, InsertMethod, LocalTextParams, RecordMode};
use crate::controller::RunKind;
use crate::error::ProviderResult;
use crate::health::EngineStatus;
use crate::i18n::Lang;
use crate::prompts::{AppRules, AppTarget, PromptId};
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

struct Unlocked;

impl ScreenLock for Unlocked {
    fn locked(&self) -> bool {
        false
    }
}

struct Fixture {
    confirmations: Arc<Confirmations>,
    cfg: Arc<ConfigStore>,
    hud: watch::Sender<HudState>,
    transcription: watch::Sender<TranscriptionStatus>,
    status: watch::Receiver<ServiceStatus>,
    recent: watch::Receiver<Vec<Access>>,
}

fn deps_in(data_dir: &Path) -> (Deps, watch::Sender<HudState>, watch::Sender<TranscriptionStatus>) {
    let cfg = Arc::new(ConfigStore::open(data_dir.join("config.toml")).unwrap());
    let (hud, _) = watch::channel(HudState::Hidden);
    let (transcription, _) = watch::channel(TranscriptionStatus::default());
    let (_, run_kind) = watch::channel(RunKind::Dictation);
    let deps = Deps {
        confirmations: Confirmations::new(cfg.clone(), hud.subscribe(), run_kind, Arc::new(Unlocked)),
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
    let (cfg, confirmations) = (deps.cfg.clone(), deps.confirmations.clone());
    let AgentAccess { status, recent } = spawn(deps, &tokio::runtime::Handle::current());
    Fixture { confirmations, cfg, hud, transcription, status, recent }
}

impl Fixture {
    async fn set(&mut self, change: impl FnOnce(&mut Config), reached: fn(&ServiceStatus) -> bool) {
        self.cfg.update(change).unwrap();
        tokio::time::timeout(Duration::from_secs(5), self.status.wait_for(reached)).await.unwrap().unwrap();
    }

    /// What agents did, newest first.
    fn accesses(&self) -> Vec<(Action, Outcome)> {
        self.recent.borrow().iter().map(|access| (access.action.clone(), access.outcome)).collect()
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
        self.call("status", json!({})).await.unwrap()
    }

    /// The answer, or the reason why there is none.
    async fn call(&mut self, tool: &str, arguments: Value) -> Result<Value, String> {
        let answer = self.request("tools/call", json!({ "name": tool, "arguments": arguments })).await;
        let result = &answer["result"];
        if result["isError"] == true || result.is_null() {
            let reason = result["content"][0]["text"].as_str().or(answer["error"]["message"].as_str());
            return Err(reason.unwrap().to_owned());
        }
        Ok(result["structuredContent"].clone())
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
async fn a_call_without_its_right_is_refused_and_listed() {
    let dir = tempfile::tempdir().unwrap();
    let mut dito = dito_in(dir.path());
    dito.turn_on().await;
    let mut agent = Agent::connect(dir.path()).await;
    let change = json!({ "changes": [{ "name": "general.record_mode", "value": "hold" }] });
    for (tool, arguments, action) in [
        ("change_settings", change.clone(), Action::ChangeSettings(Vec::new())),
        ("read_prompts", json!({ "language": "ja" }), Action::ReadPrompts),
        ("read_settings", json!({}), Action::ReadSettings),
    ] {
        let refused = agent.call(tool, arguments).await.unwrap_err();
        assert!(refused.contains("change settings and prompts"), "{refused}");
        assert_eq!(dito.accesses()[0], (action, Outcome::NoRight));
    }
    assert_eq!(dito.recent.borrow()[0].agent, "test-agent");
    assert_eq!(dito.cfg.get().general, Config::default().general);

    agent.status().await;
    assert_eq!(dito.accesses().len(), 3, "the status tells nothing about the user's content");
    dito.cfg.update(|cfg| cfg.agents.rights.change_settings_and_prompts = true).unwrap();
    agent.call("change_settings", change).await.expect("the right counts at once");
}

#[tokio::test]
async fn an_agent_changes_all_settings_of_a_request_or_none() {
    let dir = tempfile::tempdir().unwrap();
    let mut dito = dito_in(dir.path());
    dito.cfg.update(|cfg| cfg.agents.rights.change_settings_and_prompts = true).unwrap();
    dito.turn_on().await;
    let mut agent = Agent::connect(dir.path()).await;
    let request = |changes: &[(&str, Value)]| {
        let changes: Vec<_> = changes.iter().map(|(name, value)| json!({ "name": name, "value": value })).collect();
        json!({ "changes": changes })
    };

    let two = request(&[("general.preferred_language", json!("ja")), ("polish.enabled", json!("false"))]);
    let changed = agent.call("change_settings", two).await.unwrap();
    assert_eq!(
        changed["changed"],
        json!([
            { "name": "general.preferred_language", "old": "auto", "new": "ja" },
            { "name": "polish.enabled", "old": true, "new": false }
        ])
    );
    let (listed, outcome) = dito.accesses().remove(0);
    let language = SettingChange { setting: Setting::PreferredLanguage, old: json!("auto"), new: json!("ja") };
    let polish = SettingChange { setting: Setting::Polish, old: json!(true), new: json!(false) };
    assert_eq!((listed, outcome), (Action::ChangeSettings(vec![language, polish]), Outcome::Done { count: None }));

    let before = dito.cfg.get();
    assert_eq!(ConfigStore::open(dir.path().join("config.toml")).unwrap().get(), before, "it is saved");
    let hold = ("general.record_mode", json!("hold"));
    for (changes, reason) in [
        (vec![hold.clone(), ("general.shortcut", json!("Fn"))], "Agents cannot change this setting"),
        (vec![hold.clone(), ("agents.enabled", json!(false))], "Agents cannot change this setting"),
        (vec![hold.clone(), ("general.hud_height_level", json!(13))], r#"{"from":-2,"to":12}"#),
        (vec![hold.clone(), hold.clone()], "each of them once"),
        (vec![], "1 to 3 settings"),
        (
            vec![
                hold,
                ("general.appearance", json!("dark")),
                ("general.show_dock_icon", json!(true)),
                ("general.hud_position", json!("pointer")),
            ],
            "1 to 3 settings",
        ),
    ] {
        let refused = agent.call("change_settings", request(&changes)).await.unwrap_err();
        assert!(refused.contains(reason), "{refused}");
        assert_eq!(dito.cfg.get(), before, "{reason}");
        assert_eq!(dito.accesses()[0].1, Outcome::Refused);
    }
}

#[tokio::test]
async fn a_change_with_a_click_waits_for_the_user_and_the_agent_hears_the_answer() {
    let dir = tempfile::tempdir().unwrap();
    let mut dito = dito_in(dir.path());
    dito.cfg.update(|cfg| cfg.agents.rights.change_settings_and_prompts = true).unwrap();
    dito.turn_on().await;
    let mut cards = dito.confirmations.card();
    let wanted = json!({ "changes": [
        { "name": "general.show_dock_icon", "value": dito.cfg.get().general.show_dock_icon },
        { "name": "general.record_mode", "value": "hold" },
        { "name": "general.insert_method", "value": "paste" }
    ] });
    let before = dito.cfg.get();
    for allow in [true, false] {
        let mut agent = Agent::connect(dir.path()).await;
        let user = async {
            let card = cards.wait_for(Option::is_some).await.unwrap().clone().unwrap();
            assert_eq!(card.agent, "test-agent");
            let Change::Settings(changes) = card.change else { panic!("the card asks about settings") };
            let named: Vec<_> = changes.iter().map(|change| change.setting).collect();
            assert_eq!(named, [Setting::RecordMode, Setting::InsertMethod], "a value that stays is not shown");
            assert_eq!(dito.cfg.get(), before);
            dito.confirmations.answer(card.id, allow);
        };
        let (answer, ()) = tokio::join!(agent.call("change_settings", wanted.clone()), user);
        let general = dito.cfg.get().general.clone();
        if allow {
            assert_eq!(answer.unwrap()["changed"].as_array().unwrap().len(), 3);
            assert_eq!((general.record_mode, general.insert_method), (RecordMode::Hold, InsertMethod::Paste));
            assert_eq!(dito.accesses()[0].1, Outcome::Done { count: None });
            dito.cfg.update(|cfg| *cfg = Config::clone(&before)).unwrap();
        } else {
            assert_eq!(answer.unwrap_err(), NotChanged::Refused.to_string());
            assert_eq!(dito.cfg.get(), before);
            assert_eq!(dito.accesses()[0].1, Outcome::Refused);
        }
        cards.wait_for(Option::is_none).await.unwrap();
    }

    let mut agent = Agent::connect(dir.path()).await;
    let hold = json!({ "changes": [{ "name": "general.record_mode", "value": "hold" }] });
    assert_eq!(agent.call("change_settings", hold).await.unwrap_err(), NotChanged::Blocked.to_string());
    assert_eq!(dito.cfg.get(), before, "what was refused with others needs no click on its own, but stays refused");
    let dark = json!({ "changes": [{ "name": "general.appearance", "value": "dark" }] });
    agent.call("change_settings", dark).await.unwrap();
}

#[tokio::test]
async fn a_card_goes_when_its_old_value_or_the_server_it_names_is_no_longer_true() {
    let dir = tempfile::tempdir().unwrap();
    let mut dito = dito_in(dir.path());
    dito.cfg
        .update(|cfg| {
            *cfg = Config::dev_azure();
            cfg.polish.enabled = false;
            cfg.agents.rights.change_settings_and_prompts = true;
        })
        .unwrap();
    dito.turn_on().await;
    let move_server = |cfg: &mut Config| {
        let configurations = cfg.text_model.text_configurations_mut(cfg.general.lang());
        *configurations.active_mut().unwrap().target.address_mut() = "https://elsewhere.example".into();
    };
    let paste_and_dark = json!([{ "name": "general.insert_method", "value": "paste" }, { "name": "general.appearance", "value": "dark" }]);
    for (changes, overtake) in [
        (paste_and_dark, (|cfg| cfg.general.appearance = Appearance::Light) as fn(&mut Config)),
        (json!([{ "name": "polish.enabled", "value": true }]), move_server),
    ] {
        let mut agent = Agent::connect(dir.path()).await;
        let mut cards = dito.confirmations.card();
        let user = async {
            cards.wait_for(Option::is_some).await.unwrap();
            dito.cfg.update(overtake).unwrap();
        };
        let wanted = json!({ "changes": changes });
        let (answer, ()) = tokio::join!(agent.call("change_settings", wanted), user);
        assert_eq!(answer.unwrap_err(), NotChanged::Outdated.to_string(), "{changes}");
        assert_eq!(dito.accesses()[0].1, Outcome::Cancelled);
        assert!(dito.confirmations.card().borrow().is_none());
        assert!(!dito.cfg.get().polish.enabled);
    }
}

#[tokio::test]
async fn an_agent_changes_a_prompt_and_the_undo_brings_back_what_the_user_had() {
    let dir = tempfile::tempdir().unwrap();
    let mut dito = dito_in(dir.path());
    dito.cfg.update(|cfg| cfg.agents.rights.change_settings_and_prompts = true).unwrap();
    dito.turn_on().await;
    let mut agent = Agent::connect(dir.path()).await;
    let slack = PromptId { language: Lang::Ja, target: AppTarget::builtin("slack") };
    let users = dito.cfg.get().prompts.text(&slack);
    let name = PromptName { id: slack.clone(), app: Some("Slack".into()) };
    let prompt = json!({ "language": "ja", "target": "slack" });
    let with = |instruction: &str| json!({ "language": "ja", "target": "slack", "instruction": instruction });

    let nothing = agent.call("undo_prompt_change", prompt.clone()).await.unwrap_err();
    assert!(nothing.contains("nothing to undo"), "{nothing}");
    assert_eq!(dito.accesses()[0], (Action::UndoPromptChange(Some(name.clone())), Outcome::Refused));

    for (tool, arguments, undo, expected) in [
        ("change_prompt", with("first try"), false, AppRules { instruction: "first try".into(), ..users.clone() }),
        ("change_prompt", with("second try"), false, AppRules { instruction: "second try".into(), ..users.clone() }),
        ("undo_prompt_change", prompt.clone(), true, users.clone()),
    ] {
        let mut cards = dito.confirmations.card();
        cards.wait_for(Option::is_none).await.unwrap();
        let before = dito.cfg.get().prompts.text(&slack);
        let user = async {
            let card = cards.wait_for(Option::is_some).await.unwrap().clone().unwrap();
            let shown = PromptChange { prompt: name.clone(), undo, old: before.clone(), new: expected.clone() };
            assert_eq!(card.change, Change::Prompt(shown));
            assert_eq!(dito.cfg.get().prompts.text(&slack), before);
            dito.confirmations.answer(card.id, true);
        };
        let (answer, ()) = tokio::join!(agent.call(tool, arguments), user);
        assert_eq!(answer.unwrap()["new"]["instruction"], expected.instruction);
        assert_eq!(dito.cfg.get().prompts.text(&slack), expected);
    }
    assert_eq!(dito.accesses()[0], (Action::UndoPromptChange(Some(name)), Outcome::Done { count: None }));
    assert!(dito.cfg.get().agents.kept_prompts.is_empty());

    let unknown = json!({ "language": "ja", "target": "teapot", "instruction": "x" });
    assert!(agent.call("change_prompt", unknown).await.unwrap_err().contains("teapot"));
    assert_eq!(dito.accesses()[0], (Action::ChangePrompt(None), Outcome::Refused));
    let common = json!({ "language": "ja", "target": "common", "instruction": "x", "examples": [] });
    assert!(agent.call("change_prompt", common).await.unwrap_err().contains("no examples"));
}

#[tokio::test]
async fn the_card_goes_when_the_agent_leaves() {
    let dir = tempfile::tempdir().unwrap();
    let mut dito = dito_in(dir.path());
    dito.cfg.update(|cfg| cfg.agents.rights.change_settings_and_prompts = true).unwrap();
    dito.turn_on().await;
    let mut cards = dito.confirmations.card();
    let mut agent = Agent::connect(dir.path()).await;
    let paste = json!({ "changes": [{ "name": "general.insert_method", "value": "paste" }] });
    let call = json!({ "name": "change_settings", "arguments": paste });
    agent.write(json!({ "jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": call })).await;
    cards.wait_for(Option::is_some).await.unwrap();
    drop(agent);
    tokio::time::timeout(Duration::from_secs(5), cards.wait_for(Option::is_none)).await.unwrap().unwrap();
    assert_eq!(dito.cfg.get().general, Config::default().general);
}

#[tokio::test]
async fn an_agent_reads_settings_and_prompts() {
    let dir = tempfile::tempdir().unwrap();
    let mut dito = dito_in(dir.path());
    dito.cfg
        .update(|cfg| {
            cfg.agents.rights.change_settings_and_prompts = true;
            cfg.prompts.ja.base = "the common rules".into();
            cfg.prompts.add_application("com.example.notes", "Notes", &AppTarget::General);
            cfg.prompts.remove_target(&AppTarget::builtin("teams").unwrap());
        })
        .unwrap();
    dito.turn_on().await;
    let mut agent = Agent::connect(dir.path()).await;

    let settings = agent.call("read_settings", json!({})).await.unwrap()["settings"].clone();
    assert_eq!(settings.as_array().unwrap().len(), Setting::ALL.len());
    let insert = json!({
        "name": "general.insert_method",
        "value": "key_input",
        "allowed": ["key_input", "paste"],
        "user_must_confirm": ["paste"]
    });
    assert!(settings.as_array().unwrap().contains(&insert), "{settings}");

    let prompts = agent.call("read_prompts", json!({ "language": "ja" })).await.unwrap();
    assert_eq!(prompts["common"], "the common rules");
    let targets = prompts["targets"].as_array().unwrap();
    let ids: Vec<_> = targets.iter().map(|target| target["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["general", "slack", "herdr", "orca", "rex", "application:com.example.notes"]);
    assert_eq!(targets[5]["name"], "Notes");
    assert_eq!(targets[1]["examples"].as_array().unwrap().len(), 2);
    assert!(agent.call("read_prompts", json!({ "language": "ko" })).await.is_err());

    let read = Outcome::Done { count: None };
    assert_eq!(dito.accesses(), [(Action::ReadPrompts, read), (Action::ReadSettings, read)]);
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
