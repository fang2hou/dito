use std::fs::{File, Permissions, TryLockError};
use std::io::{self, ErrorKind};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use tokio::net::{UnixListener, UnixStream};

#[derive(Debug, thiserror::Error)]
pub enum ClaimError {
    #[error("another running Dito already serves agents")]
    AnotherInstance,
    #[error("the path of the data directory is too long for a socket: {}", .0.display())]
    PathTooLong(PathBuf),
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// The socket this process owns. Dropping it removes the socket and then gives up the lock. The directory and the lock
/// file stay: if one instance removed the file while another opened it, both could hold a lock.
pub(super) struct Socket {
    listener: UnixListener,
    path: PathBuf,
    pub(super) owner: u32,
    _lock: File,
}

impl Socket {
    /// Only the holder of the lock may remove the socket a crash left behind. Without the lock, a second Dito would
    /// take the path away from the one that is serving.
    pub(super) fn claim(data_dir: &Path) -> Result<Self, ClaimError> {
        let dir = dito_agent::socket_dir(data_dir);
        std::fs::create_dir_all(&dir)?;
        std::fs::set_permissions(&dir, Permissions::from_mode(0o700))?;
        let lock = File::create(dir.join("agent.lock"))?;
        lock.try_lock().map_err(|e| match e {
            TryLockError::WouldBlock => ClaimError::AnotherInstance,
            TryLockError::Error(e) => ClaimError::Io(e),
        })?;
        let path = dito_agent::socket_path(data_dir);
        match std::fs::remove_file(&path) {
            Err(e) if e.kind() != ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
        let listener = UnixListener::bind(&path).map_err(|e| match e.kind() {
            ErrorKind::InvalidInput => ClaimError::PathTooLong(path.clone()),
            _ => ClaimError::Io(e),
        })?;
        Ok(Self { listener, path, owner: std::fs::metadata(&dir)?.uid(), _lock: lock })
    }

    /// The next connection of the account that owns the directory; one of another account is closed.
    pub(super) async fn accept(&self) -> io::Result<UnixStream> {
        loop {
            let (stream, _) = self.listener.accept().await?;
            match stream.peer_cred() {
                Ok(peer) if peer.uid() == self.owner => return Ok(stream),
                Ok(_) => tracing::warn!("agent access refused a connection from another account"),
                // The other end has already left, so nobody is there to be named or served.
                Err(_) => {}
            }
        }
    }
}

impl Drop for Socket {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}
