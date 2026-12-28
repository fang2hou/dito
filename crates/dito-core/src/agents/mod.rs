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
mod recording;
mod server;
mod settings;
mod socket;
mod status;
mod words;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{Notify, watch};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use access::AccessList;
pub use access::{Access, Action, Outcome, PromptName, shown_text};
pub use confirm::{ANSWER_TIME, Card, Change, Confirmations, NotChanged, Phase, Recorded, Request, ScreenLock};
pub use consequence::Consequence;
pub use difference::{Difference, Line, PromptChange};
pub use recording::{Recording, SpeechModel};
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
use crate::transcription::RecordingGate;

/// Accepting fails when the process has no file descriptor left, so the next try waits.
const ACCEPT_RETRY: Duration = Duration::from_secs(1);

/// How long another Dito may already be gone before this one takes over the socket.
const TAKE_OVER_CHECK: Duration = Duration::from_secs(2);

/// macOS gives an app 256 file descriptors, and without a free one Dito cannot save. Each open connection needs one.
const MAX_CONNECTIONS: usize = 32;

pub struct Deps {
    pub cfg: Arc<ConfigStore>,
    pub data_dir: PathBuf,
    pub hud: watch::Receiver<HudState>,
    pub recordings: Arc<RecordingGate>,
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
    /// While another Dito holds the socket, this one tries again by itself. Otherwise [`AgentAccess::retry`] or the next
    /// settings change does.
    Failed(ClaimError),
}

/// What the app shows of the service.
pub struct AgentAccess {
    pub status: watch::Receiver<ServiceStatus>,
    /// The newest first.
    pub recent: watch::Receiver<Vec<Access>>,
    retry: Arc<Notify>,
}

impl AgentAccess {
    /// Tries to open the connection again after it failed.
    pub fn retry(&self) {
        self.retry.notify_one();
    }
}

pub fn spawn(deps: Deps, rt: &tokio::runtime::Handle) -> AgentAccess {
    let (tx, status) = watch::channel(ServiceStatus::Stopped);
    let retry = Arc::new(Notify::new());
    let accesses = Arc::new(AccessList::new());
    let recent = accesses.subscribe();
    rt.spawn(supervise(AgentServer { deps: Arc::new(deps), accesses }, tx, retry.clone()));
    AgentAccess { status, recent, retry }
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

async fn supervise(server: AgentServer, status: watch::Sender<ServiceStatus>, retry: Arc<Notify>) {
    let mut config = server.deps.cfg.subscribe();
    let mut listener: Option<Listener> = None;
    loop {
        let wanted = config.borrow_and_update().agents.enabled;
        match listener.take() {
            Some(old) if !wanted => {
                old.stop().await;
                tracing::info!("agent access stopped");
                status.send_replace(ServiceStatus::Stopped);
            }
            None if wanted => listener = open(&server, &status),
            None => {
                if !matches!(*status.borrow(), ServiceStatus::Stopped) {
                    status.send_replace(ServiceStatus::Stopped);
                }
            }
            kept => listener = kept,
        }
        let blocked = is_blocked(&status.borrow());
        tokio::select! {
            changed = config.changed() => {
                if changed.is_err() {
                    break;
                }
            }
            () = retry.notified() => {}
            () = tokio::time::sleep(TAKE_OVER_CHECK), if blocked => {}
        }
    }
    if let Some(old) = listener {
        old.stop().await;
    }
}

fn is_blocked(status: &ServiceStatus) -> bool {
    matches!(status, ServiceStatus::Failed(ClaimError::AnotherInstance))
}

/// Says nothing new while another Dito still holds the socket, so waiting for it fills no log and redraws no page.
fn open(server: &AgentServer, status: &watch::Sender<ServiceStatus>) -> Option<Listener> {
    match Listener::start(server) {
        Ok(started) => {
            tracing::info!("agent access is on");
            status.send_replace(ServiceStatus::Running);
            Some(started)
        }
        Err(ClaimError::AnotherInstance) if is_blocked(&status.borrow()) => None,
        Err(e) => {
            tracing::warn!("agent access could not start: {e}");
            status.send_replace(ServiceStatus::Failed(e));
            None
        }
    }
}

#[cfg(test)]
mod tests;
