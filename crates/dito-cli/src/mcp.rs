use dito_agent::AgentTool;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation, ListToolsResult,
    PaginatedRequestParams, ServerConfig,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer, ServerHandler, ServiceExt};
use tokio_util::io::InspectReader;
use tokio_util::sync::CancellationToken;

use crate::app::{App, Unavailable};

/// Ends the agent's session here, so that it survives a restart or an update of Dito. The tools come from the table in
/// this binary, so an agent sees them while Dito is closed too.
struct Bridge {
    app: App,
}

pub async fn serve(app: App) -> Result<(), Unavailable> {
    let agent_left = CancellationToken::new();
    let session = agent_left.clone();
    let (stdin, stdout) = rmcp::transport::stdio();
    // rmcp gives running calls 5 more seconds after the end of the input, in which Dito would still ask the user.
    let stdin = InspectReader::new(stdin, move |read| {
        if read.is_empty() {
            agent_left.cancel();
        }
    });
    // An agent that leaves before it says hello ends the command like one that leaves later.
    if let Ok(session) = (Bridge { app }).serve_with_ct((stdin, stdout), session).await {
        let _ = session.waiting().await;
    }
    Ok(())
}

impl ServerHandler for Bridge {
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
        if AgentTool::named(&request.name).is_none() {
            return Err(ErrorData::invalid_params(format!("unknown tool: {}", request.name), None));
        }
        let agent = context.client_info().unwrap_or_else(|| Implementation::new("unknown", ""));
        let answer = tokio::select! {
            answer = self.app.call(agent, request) => answer.map_err(|problem| problem.to_string()),
            () = context.ct.cancelled() => Err("The call was cancelled.".to_owned()),
        };
        Ok(answer.unwrap_or_else(|problem| CallToolResult::error(vec![ContentBlock::text(problem)])).into())
    }
}
