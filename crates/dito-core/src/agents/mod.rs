//! Agent access (ADR-0017): an opt-in MCP server on a Unix socket in the data directory, reached through the `dito`
//! command. It follows `ConfigStore` as the Local API does, and asks for the rights at every call.

mod access;
mod confirm;
mod connection;
mod consequence;
mod difference;
mod generate;
mod history;
mod meetings;
mod moment;
mod prompts;
mod server;
mod settings;
mod socket;
mod status;
mod words;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use access::AccessList;
pub use access::{Access, Action, Outcome, PromptName, shown_text};
pub use confirm::{ANSWER_TIME, Card, Change, Confirmations, NotChanged, Phase, Request, ScreenLock};
pub use consequence::Consequence;
pub use difference::{Difference, Line, PromptChange};
use server::AgentServer;
pub use settings::{Setting, SettingChange};
pub use socket::ClaimError;
use socket::Socket;
pub use status::PermissionStates;

use crate::config::ConfigStore;
use crate::controller::HudState;
use crate::factory::LocalBackend;
use crate::local_api::{Backend, InstalledModels};
use crate::store::{Store, StoreError};
use crate::transcription::TranscriptionStatus;

/// Accepting fails when the process has no file descriptor left, so the next try waits.
const ACCEPT_RETRY: Duration = Duration::from_secs(1);

/// macOS gives an app 256 file descriptors, and without a free one Dito cannot save. Each open connection needs one.
const MAX_CONNECTIONS: usize = 32;

pub struct Deps {
    pub cfg: Arc<ConfigStore>,
    pub data_dir: PathBuf,
    pub hud: watch::Receiver<HudState>,
    pub transcription: watch::Receiver<TranscriptionStatus>,
    pub local: Arc<dyn LocalBackend>,
    pub permissions: Arc<dyn PermissionStates>,
    pub confirmations: Arc<Confirmations>,
    pub store: Arc<Store>,
    pub models: Arc<dyn Backend>,
    pub installed: Arc<dyn InstalledModels>,
}

const RIGHT_TAKEN: &str = "The user no longer allows agents to do this.";

/// What a reading tool found: the answer and how many entries it holds, or why there is none.
type Found = Result<(serde_json::Value, usize), String>;

fn unreadable(error: StoreError) -> String {
    tracing::warn!(%error, "an agent asked for data that could not be read");
    "Dito could not read or write its data.".to_owned()
}

#[derive(Debug)]
pub enum ServiceStatus {
    Stopped,
    Running,
    /// The next settings change tries again.
    Failed(ClaimError),
}

/// What the app shows of the service.
pub struct AgentAccess {
    pub status: watch::Receiver<ServiceStatus>,
    /// The newest first.
    pub recent: watch::Receiver<Vec<Access>>,
}

pub fn spawn(deps: Deps, rt: &tokio::runtime::Handle) -> AgentAccess {
    let (tx, status) = watch::channel(ServiceStatus::Stopped);
    let accesses = Arc::new(AccessList::new());
    let recent = accesses.subscribe();
    rt.spawn(supervise(AgentServer { deps: Arc::new(deps), accesses }, tx));
    AgentAccess { status, recent }
}

struct Listener {
    cancel: CancellationToken,
    task: tokio::task::JoinHandle<()>,
}

impl Listener {
    fn start(server: &AgentServer) -> Result<Self, ClaimError> {
        let socket = Socket::claim(&server.deps.data_dir)?;
        let cancel = CancellationToken::new();
        let task = tokio::spawn(accept(socket, server.clone(), cancel.clone()));
        Ok(Self { cancel, task })
    }

    /// Returns once every connection is closed.
    async fn stop(self) {
        self.cancel.cancel();
        let _ = self.task.await;
    }
}

async fn accept(socket: Socket, server: AgentServer, cancel: CancellationToken) {
    let mut connections = JoinSet::new();
    let mut limit_logged = false;
    loop {
        let accepted = tokio::select! {
            () = cancel.cancelled() => break,
            Some(_) = connections.join_next() => continue,
            accepted = socket.accept() => accepted,
        };
        match accepted {
            Ok(_) if connections.len() >= MAX_CONNECTIONS => {
                if !limit_logged {
                    tracing::warn!("agent access closes new connections, because {MAX_CONNECTIONS} are open");
                    limit_logged = true;
                }
            }
            Ok(stream) => {
                connections.spawn(server::serve(server.clone(), stream, cancel.clone()));
            }
            Err(e) => {
                tracing::warn!("agent access could not accept a connection: {e}");
                let _ = tokio::time::timeout(ACCEPT_RETRY, cancel.cancelled()).await;
            }
        }
    }
    drop(socket);
    while connections.join_next().await.is_some() {}
}

async fn supervise(server: AgentServer, status: watch::Sender<ServiceStatus>) {
    let mut config = server.deps.cfg.subscribe();
    let mut listener: Option<Listener> = None;
    loop {
        let wanted = config.borrow_and_update().agents.enabled;
        if wanted != listener.is_some() {
            if let Some(old) = listener.take() {
                old.stop().await;
                tracing::info!("agent access stopped");
            }
            status.send_replace(ServiceStatus::Stopped);
            if wanted {
                match Listener::start(&server) {
                    Ok(started) => {
                        tracing::info!("agent access is on");
                        listener = Some(started);
                        status.send_replace(ServiceStatus::Running);
                    }
                    Err(e) => {
                        tracing::warn!("agent access could not start: {e}");
                        status.send_replace(ServiceStatus::Failed(e));
                    }
                }
            }
        }
        if config.changed().await.is_err() {
            break;
        }
    }
    if let Some(old) = listener {
        old.stop().await;
    }
}

#[cfg(test)]
mod tests;
