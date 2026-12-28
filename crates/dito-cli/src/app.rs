use std::io::{self, ErrorKind};
use std::path::PathBuf;

use rmcp::ServiceExt;
use rmcp::model::{CallToolRequestParams, CallToolResult, ClientCapabilities, ClientConfig, Implementation};
use rmcp::service::ServiceError;
use serde::Deserialize;
use tokio::net::UnixStream;

/// Written for the agent that reads it: what is wrong and what helps.
#[derive(Debug, thiserror::Error)]
pub enum Unavailable {
    #[error("Dito is not running. Ask the user to open it, or run `dito open`.")]
    NotRunning,
    #[error("Agent access is switched off in Dito. Only the user can turn it on.")]
    SwitchedOff,
    #[error(
        "The sandbox of this agent blocks the connection to Dito, so Dito may well be running. Use Dito's MCP server \
         instead of this command, or ask the user to allow the socket {}.",
        .0.display()
    )]
    Blocked(PathBuf),
    #[error("Dito ended the connection before it answered. Check what happened before you try again.")]
    Lost,
    /// Dito's own words.
    #[error("{0}")]
    Refused(String),
    #[error("Dito did not accept the call: {0}")]
    Rejected(String),
    #[error("Dito could not be started: {0}")]
    NotStarted(String),
    #[error("Dito could not be reached: {0}")]
    Io(#[from] io::Error),
}

impl Unavailable {
    /// Documented in `manual.md`; 2 is a wrong call of the command itself.
    pub fn exit_code(&self) -> u8 {
        match self {
            Self::NotRunning => 3,
            Self::SwitchedOff => 4,
            Self::Blocked(_) => 5,
            Self::Refused(_) => 6,
            Self::Lost | Self::Rejected(_) | Self::NotStarted(_) | Self::Io(_) => 1,
        }
    }
}

/// The Dito that uses one data directory.
#[derive(Clone)]
pub struct App {
    pub data_dir: PathBuf,
}

impl App {
    pub fn new(data_dir: PathBuf) -> Self {
        Self { data_dir }
    }

    pub async fn connect(&self) -> Result<UnixStream, Unavailable> {
        let socket = dito_agent::socket_path(&self.data_dir);
        UnixStream::connect(&socket).await.map_err(|e| match e.kind() {
            // No socket, or one that a crash left behind.
            ErrorKind::NotFound | ErrorKind::ConnectionRefused if self.is_switched_off() => Unavailable::SwitchedOff,
            ErrorKind::NotFound | ErrorKind::ConnectionRefused => Unavailable::NotRunning,
            ErrorKind::PermissionDenied => Unavailable::Blocked(socket),
            _ => Unavailable::Io(e),
        })
    }

    /// One connection for one call, under the name of the agent that makes it. Dropping the future closes the
    /// connection, which is how Dito learns that nobody waits for the answer any more.
    pub async fn call(
        &self,
        agent: Implementation,
        request: CallToolRequestParams,
    ) -> Result<CallToolResult, Unavailable> {
        let stream = self.connect().await?;
        let client = ClientConfig::new(ClientCapabilities::default(), agent);
        let session = client.serve(stream).await.map_err(|_| Unavailable::Lost)?;
        session.call_tool(request).await.map_err(|e| match e {
            ServiceError::McpError(e) => Unavailable::Rejected(e.message.into_owned()),
            _ => Unavailable::Lost,
        })
    }

    fn is_switched_off(&self) -> bool {
        #[derive(Deserialize, Default)]
        #[serde(default)]
        struct Config {
            agents: Agents,
        }
        #[derive(Deserialize, Default)]
        #[serde(default)]
        struct Agents {
            enabled: bool,
        }
        match std::fs::read_to_string(self.data_dir.join("config.toml")) {
            Ok(text) => toml::from_str::<Config>(&text).is_ok_and(|config| !config.agents.enabled),
            // Dito writes the file with the first change of a setting, and the switch is off until then.
            Err(e) => e.kind() == ErrorKind::NotFound,
        }
    }
}
