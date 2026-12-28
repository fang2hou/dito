use std::sync::Arc;

use dito_agent::{AgentTool, INSTRUCTIONS, Right, Rights};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation, ListToolsResult,
    PaginatedRequestParams, ServerCapabilities, ServerConfig,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer, ServerHandler, ServiceExt};
use serde_json::json;
use tokio::net::UnixStream;
use tokio_util::sync::CancellationToken;

use super::connection::Connection;
use super::{Deps, status};

const MAX_LOGGED_NAME: usize = 64;

pub(super) struct AgentServer {
    pub(super) deps: Arc<Deps>,
    /// `AgentTool::right`, except in the test of a refused call: no tool needs a right yet.
    pub(super) right_of: fn(AgentTool) -> Option<Right>,
}

impl AgentServer {
    pub(super) fn new(deps: Arc<Deps>) -> Self {
        Self { deps, right_of: AgentTool::right }
    }

    fn call(&self, tool: AgentTool) -> CallToolResult {
        if let Some(reason) = refusal((self.right_of)(tool), &self.deps.cfg.get().agents.rights) {
            return CallToolResult::error(vec![ContentBlock::text(reason)]);
        }
        match tool {
            AgentTool::Status => CallToolResult::structured(json!(status::current(&self.deps))),
        }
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
    };
    Some(format!("The user has not allowed agents to {what}. Only the user can turn this on in Dito."))
}

/// The name is a claim of the agent, so it is cut and only ever logged.
fn claimed_name(context: &RequestContext<RoleServer>) -> String {
    context.client_info().map(|client| client.name.chars().take(MAX_LOGGED_NAME).collect()).unwrap_or_default()
}

impl ServerHandler for AgentServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("dito", env!("CARGO_PKG_VERSION")))
            .with_instructions(INSTRUCTIONS)
    }

    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(AgentTool::ALL.map(AgentTool::definition).into()))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let Some(tool) = AgentTool::named(&request.name) else {
            return Err(ErrorData::invalid_params(format!("unknown tool: {}", request.name), None));
        };
        let result = self.call(tool);
        let refused = result.is_error == Some(true);
        tracing::info!(agent = ?claimed_name(&context), tool = tool.name(), refused, "agent call");
        Ok(result.into())
    }
}
