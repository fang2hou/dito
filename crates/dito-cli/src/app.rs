use std::io::{self, ErrorKind};
use std::path::PathBuf;
use std::time::Duration;

use rmcp::ServiceExt;
use rmcp::model::{CallToolRequestParams, CallToolResult, ClientCapabilities, ClientConfig, Implementation};
use rmcp::service::ServiceError;
use serde::Deserialize;
use tokio::net::UnixStream;

/// Dito answers every call within 55 seconds, the time a user has for the card included.
const ANSWER_LIMIT: Duration = Duration::from_secs(60);

/// Written for the agent that reads it: what is wrong and what helps.
#[derive(Debug, thiserror::Error)]
pub enum Unavailable {
    #[error("Dito is not running. Ask the user to open it, or run `dito open`.")]
    NotRunning,
    #[error(
        "Agent access is switched off in Dito. Only the user can turn it on. If it is on, this command looks in the \
         wrong folder for Dito's data: {}.",
        .0.display()
    )]
    SwitchedOff(PathBuf),
    #[error(
        "The sandbox of this agent blocks the connection to Dito, so Dito may well be running. Use Dito's MCP server \
         instead of this command, or ask the user to allow the socket {}.",
        .0.display()
    )]
    Blocked(PathBuf),
    #[error("Dito is busy and did not get this call. Try again in a moment.")]
    Busy,
    #[error("Dito did not answer within a minute. Check what happened before you try again.")]
    Silent,
    #[error("Dito ended the connection before it answered. Check what happened before you try again.")]
    Lost,
    /// Dito's own words.
    #[error("{0}")]
    Refused(String),
    #[error("Dito did not accept the call: {0}")]
    Rejected(String),
    #[error("Dito could not be started: {0}")]
    NotStarted(String),
    #[error("Input or output failed: {0}")]
    Io(#[from] io::Error),
}

impl Unavailable {
    /// Documented in `manual.md`; 2 is a wrong call of the command itself.
    pub fn exit_code(&self) -> u8 {
        match self {
            Self::NotRunning => 3,
            Self::SwitchedOff(_) => 4,
            Self::Blocked(_) => 5,
            Self::Refused(_) => 6,
            Self::Busy => 7,
            Self::Silent | Self::Lost | Self::Rejected(_) | Self::NotStarted(_) | Self::Io(_) => 1,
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
            ErrorKind::NotFound | ErrorKind::ConnectionRefused if self.is_switched_off() => {
                Unavailable::SwitchedOff(self.data_dir.clone())
            }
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
        let answer = async {
            let stream = self.connect().await?;
            let client = ClientConfig::new(ClientCapabilities::default(), agent);
            // Dito closes a connection at once when too many are open, so the call was never sent.
            let session = client.serve(stream).await.map_err(|_| Unavailable::Busy)?;
            session.call_tool(request).await.map_err(|e| match e {
                ServiceError::McpError(e) => Unavailable::Rejected(e.message.into_owned()),
                _ => Unavailable::Lost,
            })
        };
        tokio::time::timeout(ANSWER_LIMIT, answer).await.unwrap_or(Err(Unavailable::Silent))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_dito_that_never_answers_ends_the_call() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dito_agent::socket_dir(dir.path())).unwrap();
        let _silent = tokio::net::UnixListener::bind(dito_agent::socket_path(dir.path())).unwrap();
        let app = App::new(dir.path().to_owned());
        let answer = app.call(Implementation::new("test", "1"), CallToolRequestParams::new("status"));
        let ended = tokio::time::timeout(Duration::from_secs(120), answer).await.expect("it has a limit");
        assert!(matches!(ended, Err(Unavailable::Silent)), "{ended:?}");
    }
}
