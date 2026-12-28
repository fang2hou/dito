use std::sync::Arc;

use dito_agent::{AgentTool, Right, Rights};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, JsonObject, ListToolsResult,
    PaginatedRequestParams, ServerConfig,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer, ServerHandler, ServiceExt};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::net::UnixStream;
use tokio_util::sync::CancellationToken;

use super::access::{self, AccessList, Action, Outcome};
use super::confirm::{Change, NotChanged, Request};
use super::connection::Connection;
use super::difference::PromptChange;
use super::generate::{self, Prompt};
use super::history::{self, Entry, Search};
use super::meetings::{self, Meeting};
use super::prompts::{self, PromptLanguage, WantedPrompt};
use super::recording;
use super::settings::{self, Reviewed, SettingChange, Wanted};
use super::words::{self, Words};
use super::{Deps, Found, RIGHT_TAKEN, status};
use crate::config::Config;
use crate::local_api::model_listing;
use crate::prompts::AppRules;

#[derive(Clone)]
pub(super) struct AgentServer {
    pub(super) deps: Arc<Deps>,
    pub(super) accesses: Arc<AccessList>,
}

struct Caller {
    /// The name is a claim of the agent, so it is only ever shown.
    agent: String,
    /// Nobody waits for the answer any more.
    left: CancellationToken,
}

/// What the agent gets, and what the access list says about it (`None`: not listed).
struct Answer {
    result: Result<Value, String>,
    access: Option<(Action, Outcome)>,
}

impl Answer {
    fn listed(result: Result<Value, String>, action: Action, outcome: Outcome) -> Self {
        Self { result, access: Some((action, outcome)) }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChangeSettings {
    changes: Vec<Wanted>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadPrompts {
    language: PromptLanguage,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UndoPromptChange {
    language: PromptLanguage,
    target: String,
}

fn arguments<T: DeserializeOwned>(arguments: JsonObject) -> Result<T, ErrorData> {
    serde_json::from_value(Value::Object(arguments)).map_err(|e| ErrorData::invalid_params(e.to_string(), None))
}

impl AgentServer {
    async fn call(&self, tool: AgentTool, given: JsonObject, caller: &Caller) -> Result<Answer, ErrorData> {
        let Answer { result, access } = self.run(tool, given, caller).await?;
        // The user may have taken the right back while Dito was reading.
        let taken = tool.reads() && refusal(tool.right(), &self.deps.cfg.get().agents.rights).is_some();
        if taken && result.is_ok() {
            let access = access.map(|(action, _)| (action, Outcome::Cancelled));
            return Ok(Answer { result: Err(RIGHT_TAKEN.to_owned()), access });
        }
        Ok(Answer { result, access })
    }

    async fn run(&self, tool: AgentTool, given: JsonObject, caller: &Caller) -> Result<Answer, ErrorData> {
        let cfg = self.deps.cfg.get();
        if let Some(reason) = refusal(tool.right(), &cfg.agents.rights) {
            let access = listed_as(tool).map(|action| (action, Outcome::NoRight));
            return Ok(Answer { result: Err(reason), access });
        }
        let done = Outcome::Done { count: None };
        Ok(match tool {
            AgentTool::Status => Answer { result: Ok(json!(status::current(&self.deps))), access: None },
            AgentTool::ReadSettings => Answer::listed(Ok(settings::listing(&cfg)), Action::ReadSettings, done),
            AgentTool::ChangeSettings => {
                self.change_settings(arguments::<ChangeSettings>(given)?.changes, caller).await
            }
            AgentTool::ReadPrompts => {
                let ReadPrompts { language } = arguments(given)?;
                Answer::listed(Ok(prompts::listing(&cfg.prompts, language)), Action::ReadPrompts, done)
            }
            AgentTool::ChangePrompt => {
                let wanted: WantedPrompt = arguments(given)?;
                let named = prompts::named(&cfg.prompts, wanted.language, &wanted.target);
                let action = Action::ChangePrompt(named.as_ref().ok().cloned());
                let change = named.and_then(|prompt| prompts::change(&cfg.prompts, prompt, wanted));
                self.change_prompt(change, action, caller).await
            }
            AgentTool::UndoPromptChange => {
                let UndoPromptChange { language, target } = arguments(given)?;
                let named = prompts::named(&cfg.prompts, language, &target);
                let action = Action::UndoPromptChange(named.as_ref().ok().cloned());
                let change = named.and_then(|prompt| prompts::undo(&cfg, prompt));
                self.change_prompt(change, action, caller).await
            }
            AgentTool::SearchHistory => {
                let wanted: Search = arguments(given)?;
                self.read(Action::SearchHistory, move |deps| history::search(&deps.store, &wanted)).await
            }
            AgentTool::ReadHistory => {
                let wanted: Entry = arguments(given)?;
                self.read(Action::SearchHistory, move |deps| history::read(&deps.store, &wanted)).await
            }
            AgentTool::ListMeetings => {
                let wanted: Search = arguments(given)?;
                let status = self.deps.recordings.session().status();
                self.read(Action::ReadMeetings, move |deps| meetings::list(&deps.store, &status, &wanted)).await
            }
            AgentTool::ReadMeeting => {
                let wanted: Meeting = arguments(given)?;
                let status = self.deps.recordings.session().status();
                self.read(Action::ReadMeetings, move |deps| meetings::read(&deps.store, &status, &wanted)).await
            }
            AgentTool::StartRecording => {
                let wanted: recording::Wanted = arguments(given)?;
                let (result, outcome) = recording::start(&self.deps, wanted, &caller.agent, &caller.left).await;
                Answer::listed(result, Action::StartRecording, outcome)
            }
            AgentTool::StopRecording => {
                let (result, outcome) = recording::stop(&self.deps, &caller.agent).await;
                Answer::listed(result, Action::StopRecording, outcome)
            }
            AgentTool::AddWords => self.add_words(&arguments(given)?),
            AgentTool::GenerateText => {
                let wanted: Prompt = arguments(given)?;
                let (result, outcome) = generate::generate(&self.deps, wanted, &caller.left).await;
                Answer::listed(result, Action::GenerateText, outcome)
            }
            AgentTool::ListLocalModels => {
                Answer { result: Ok(model_listing(&cfg, self.deps.installed.as_ref())), access: None }
            }
        })
    }

    async fn read(&self, action: Action, find: impl FnOnce(&Deps) -> Found + Send + 'static) -> Answer {
        let deps = self.deps.clone();
        let found = tokio::task::spawn_blocking(move || find(&deps)).await.unwrap_or_else(|e| Err(e.to_string()));
        let (result, count) = match found {
            Ok((value, count)) => (Ok(value), count),
            Err(reason) => (Err(reason), 0),
        };
        Answer::listed(result, action, Outcome::Done { count: Some(count) })
    }

    fn add_words(&self, wanted: &Words) -> Answer {
        match words::add(&self.deps.store, wanted) {
            Ok((added, known)) => {
                let done = Outcome::Done { count: Some(added.len()) };
                Answer::listed(Ok(words::answer(&added, &known)), Action::AddWords(added), done)
            }
            Err(reason) => Answer::listed(Err(reason), Action::AddWords(Vec::new()), Outcome::Refused),
        }
    }

    async fn change_settings(&self, wanted: Vec<Wanted>, caller: &Caller) -> Answer {
        let mut reviewed = None;
        let mut blocked = false;
        let saved = self.deps.cfg.update(|cfg| {
            let review = settings::review(cfg, wanted.clone());
            if let Ok(review) = &review
                && !review.needs_click
            {
                // Also a change without a click, when the user refused it together with others.
                blocked = self.deps.confirmations.is_blocked(&Change::Settings(real(&review.changes)));
                if !blocked {
                    *cfg = review.config.clone();
                }
            }
            reviewed = Some(review);
        });
        let refused =
            |reason: String, changes| Answer::listed(Err(reason), Action::ChangeSettings(changes), Outcome::Refused);
        let Reviewed { changes, needs_click, .. } = match reviewed.expect("the update ran") {
            Ok(reviewed) => reviewed,
            Err(refusal) => return refused(refusal.to_string(), Vec::new()),
        };
        if needs_click {
            if let Err(why) = self.ask_user(wanted, &changes, caller).await {
                return Answer::listed(Err(why.to_string()), Action::ChangeSettings(changes), why.into());
            }
        } else if blocked {
            return refused(NotChanged::Blocked.to_string(), changes);
        } else if let Err(e) = saved {
            tracing::warn!("a change by an agent could not be saved: {e}");
            return refused("Dito could not save its settings, so nothing was changed.".to_owned(), changes);
        }
        let changed: Vec<_> = changes
            .iter()
            .map(|SettingChange { setting, old, new }| json!({ "name": setting.name(), "old": old, "new": new }))
            .collect();
        let done = Outcome::Done { count: None };
        Answer::listed(Ok(json!({ "changed": changed })), Action::ChangeSettings(changes), done)
    }

    async fn ask_user(
        &self,
        wanted: Vec<Wanted>,
        changes: &[SettingChange],
        caller: &Caller,
    ) -> Result<(), NotChanged> {
        let shown = real(changes);
        let expected = shown.clone();
        let apply = move |cfg: &Config| {
            let reviewed = settings::review(cfg, wanted.clone()).ok()?;
            (real(&reviewed.changes) == expected).then_some(reviewed.config)
        };
        let request = Request { agent: caller.agent.clone(), change: Change::Settings(shown), apply: Box::new(apply) };
        self.deps.confirmations.ask(request, caller.left.clone()).await
    }

    async fn change_prompt(
        &self,
        change: Result<PromptChange, prompts::Refusal>,
        action: Action,
        caller: &Caller,
    ) -> Answer {
        let change = match change {
            Ok(change) => change,
            Err(refusal) => return Answer::listed(Err(refusal.to_string()), action, Outcome::Refused),
        };
        if change.old != change.new {
            let shown = change.clone();
            let request = Request {
                agent: caller.agent.clone(),
                change: Change::Prompt(change.clone()),
                apply: Box::new(move |cfg| prompts::apply(cfg, &shown)),
            };
            if let Err(why) = self.deps.confirmations.ask(request, caller.left.clone()).await {
                return Answer::listed(Err(why.to_string()), action, why.into());
            }
        }
        let text = |rules: &AppRules| json!({ "instruction": rules.instruction, "examples": rules.samples });
        let answer = json!({ "old": text(&change.old), "new": text(&change.new) });
        Answer::listed(Ok(answer), action, Outcome::Done { count: None })
    }
}

/// Without the values that stay as they are.
fn real(changes: &[SettingChange]) -> Vec<SettingChange> {
    changes.iter().filter(|change| change.old != change.new).cloned().collect()
}

impl From<NotChanged> for Outcome {
    fn from(why: NotChanged) -> Self {
        match why {
            NotChanged::Refused
            | NotChanged::Blocked
            | NotChanged::NotAllowed
            | NotChanged::NoRoom
            | NotChanged::NotSaved => Self::Refused,
            NotChanged::NoAnswer => Self::TimedOut,
            NotChanged::Cancelled | NotChanged::Outdated => Self::Cancelled,
            NotChanged::Busy | NotChanged::AnotherWaits | NotChanged::UserEdits | NotChanged::MeetingRuns => Self::Busy,
        }
    }
}

/// The entry of a call that was turned away before Dito looked at its arguments.
fn listed_as(tool: AgentTool) -> Option<Action> {
    match tool {
        AgentTool::Status | AgentTool::ListLocalModels => None,
        AgentTool::SearchHistory | AgentTool::ReadHistory => Some(Action::SearchHistory),
        AgentTool::ListMeetings | AgentTool::ReadMeeting => Some(Action::ReadMeetings),
        AgentTool::StartRecording => Some(Action::StartRecording),
        AgentTool::StopRecording => Some(Action::StopRecording),
        AgentTool::AddWords => Some(Action::AddWords(Vec::new())),
        AgentTool::GenerateText => Some(Action::GenerateText),
        AgentTool::ReadSettings => Some(Action::ReadSettings),
        AgentTool::ChangeSettings => Some(Action::ChangeSettings(Vec::new())),
        AgentTool::ReadPrompts => Some(Action::ReadPrompts),
        AgentTool::ChangePrompt => Some(Action::ChangePrompt(None)),
        AgentTool::UndoPromptChange => Some(Action::UndoPromptChange(None)),
    }
}

pub(super) async fn serve(server: impl ServerHandler, stream: UnixStream, switched_off: CancellationToken) {
    // A child, because rmcp cancels the token of a session that ends.
    let session = switched_off.child_token();
    let connection = Connection::new(stream, switched_off, session.clone());
    match server.serve_with_ct(connection, session).await {
        Ok(session) => drop(session.waiting().await),
        Err(e) => tracing::debug!("an agent connection ended before it began: {e}"),
    }
}

pub(super) fn refusal(right: Option<Right>, rights: &Rights) -> Option<String> {
    let right = right.filter(|right| !rights.allow(*right))?;
    let what = match right {
        Right::ReadHistoryAndMeetings => "read history and meetings",
        Right::AddWords => "add words",
        Right::UseModels => "use models",
        Right::ChangeSettingsAndPrompts => "change settings and prompts",
        Right::RecordMeetings => "record meetings",
    };
    Some(format!("The user has not allowed agents to {what}. Only the user can turn this on in Dito."))
}

fn claimed_name(context: &RequestContext<RoleServer>) -> String {
    context.client_info().map(|client| access::shown_name(&client.name)).unwrap_or_default()
}

impl ServerHandler for AgentServer {
    fn get_info(&self) -> ServerConfig {
        dito_agent::server_config()
    }

    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(dito_agent::tool_list())
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let Some(tool) = AgentTool::named(&request.name) else {
            return Err(ErrorData::invalid_params(format!("unknown tool: {}", request.name), None));
        };
        let caller = Caller { agent: claimed_name(&context), left: context.ct.clone() };
        let called = self.call(tool, request.arguments.unwrap_or_default(), &caller).await;
        let agent = caller.agent;
        let Answer { result, access } = match called {
            Ok(answer) => answer,
            Err(wrong) => {
                tracing::info!(?agent, tool = tool.name(), "agent call with wrong arguments");
                if let Some(action) = listed_as(tool) {
                    self.accesses.add(agent, action, Outcome::Refused);
                }
                return Err(wrong);
            }
        };
        let outcome = access.as_ref().map(|(_, outcome)| outcome);
        tracing::info!(?agent, tool = tool.name(), ?outcome, "agent call");
        if let Some((action, outcome)) = access {
            self.accesses.add(agent, action, outcome);
        }
        let result = match result {
            Ok(value) => CallToolResult::structured(value),
            Err(reason) => CallToolResult::error(vec![ContentBlock::text(reason)]),
        };
        Ok(result.into())
    }
}
