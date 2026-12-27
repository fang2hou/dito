//! Agent access (ADR-0017): an opt-in MCP server on a Unix socket in the data directory, reached through the `dito`
//! command. It follows `ConfigStore` as the Local API does, and asks for the rights at every call.

mod server;
mod socket;
mod status;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use server::AgentServer;
pub use socket::ClaimError;
use socket::Socket;
pub use status::PermissionStates;

use crate::config::ConfigStore;
use crate::controller::HudState;
use crate::factory::LocalBackend;
use crate::transcription::TranscriptionStatus;

/// Accepting fails when the process has no file descriptor left, so the next try waits.
const ACCEPT_RETRY: Duration = Duration::from_secs(1);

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
    task: tokio::task::JoinHandle<Option<()>>,
}

impl Listener {
    fn start(deps: &Arc<Deps>) -> Result<Self, ClaimError> {
        let socket = Socket::claim(&deps.data_dir)?;
        let cancel = CancellationToken::new();
        let task = tokio::spawn(cancel.clone().run_until_cancelled_owned(accept(socket, deps.clone(), cancel.clone())));
        Ok(Self { cancel, task })
    }

    async fn stop(self) {
        self.cancel.cancel();
        let _ = self.task.await;
    }
}

async fn accept(socket: Socket, deps: Arc<Deps>, cancel: CancellationToken) {
    loop {
        match socket.accept().await {
            Ok(stream) => {
                // A child, because a session cancels its token when its agent leaves.
                tokio::spawn(server::serve(AgentServer::new(deps.clone()), stream, cancel.child_token()));
            }
            Err(e) => {
                tracing::warn!("agent access could not accept a connection: {e}");
                tokio::time::sleep(ACCEPT_RETRY).await;
            }
        }
    }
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
