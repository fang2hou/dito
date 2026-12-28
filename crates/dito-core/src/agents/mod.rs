//! Agent access (ADR-0017): an opt-in MCP server on a Unix socket in the data directory, reached through the `dito`
//! command. It follows `ConfigStore` as the Local API does, and asks for the rights at every call.

mod confirm;
mod connection;
mod consequence;
mod server;
mod settings;
mod socket;
mod status;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

pub use confirm::{ANSWER_TIME, Card, Confirmations, NotChanged, Phase, Request, ScreenLock};
pub use consequence::Consequence;
use server::AgentServer;
pub use settings::{Setting, SettingChange};
pub use socket::ClaimError;
use socket::Socket;
pub use status::PermissionStates;

use crate::config::ConfigStore;
use crate::controller::HudState;
use crate::factory::LocalBackend;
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
}

#[derive(Debug)]
pub enum ServiceStatus {
    Stopped,
    Running,
    /// The next settings change tries again.
    Failed(ClaimError),
}

pub fn spawn(deps: Deps, rt: &tokio::runtime::Handle) -> watch::Receiver<ServiceStatus> {
    let (tx, status) = watch::channel(ServiceStatus::Stopped);
    rt.spawn(supervise(Arc::new(deps), tx));
    status
}

struct Listener {
    cancel: CancellationToken,
    task: tokio::task::JoinHandle<()>,
}

impl Listener {
    fn start(deps: &Arc<Deps>) -> Result<Self, ClaimError> {
        let socket = Socket::claim(&deps.data_dir)?;
        let cancel = CancellationToken::new();
        let task = tokio::spawn(accept(socket, deps.clone(), cancel.clone()));
        Ok(Self { cancel, task })
    }

    /// Returns once every connection is closed.
    async fn stop(self) {
        self.cancel.cancel();
        let _ = self.task.await;
    }
}

async fn accept(socket: Socket, deps: Arc<Deps>, cancel: CancellationToken) {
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
                connections.spawn(server::serve(AgentServer::new(deps.clone()), stream, cancel.clone()));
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

async fn supervise(deps: Arc<Deps>, status: watch::Sender<ServiceStatus>) {
    let mut config = deps.cfg.subscribe();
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
                match Listener::start(&deps) {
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
