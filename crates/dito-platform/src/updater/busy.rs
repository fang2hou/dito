//! Whether Dito is recording or transcribing, shared with the updater helper through a small file so the helper never
//! asks Dito to quit mid-dictation. The pid ties the file to one run: a file left by an earlier run reads as absent.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

pub const BUSY_FILE_NAME: &str = "updater_busy.json";

/// A busy marker older than this without a heartbeat refresh is treated as stale so a hung main app never locks
/// restarts forever.
pub const BUSY_STALE_AFTER: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BusyState {
    pub pid: u32,
    pub recording: bool,
    pub updated_at_ms: u64,
}

pub fn busy_path(data_dir: &Path) -> PathBuf {
    data_dir.join(BUSY_FILE_NAME)
}

fn now_unix_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

pub fn write_busy_state(path: &Path, pid: u32, recording: bool) -> std::io::Result<()> {
    let state = BusyState { pid, recording, updated_at_ms: now_unix_ms() };
    let bytes = serde_json::to_vec(&state).map_err(std::io::Error::other)?;
    dito_core::updater::write_atomically(path, &bytes)
}

pub fn clear_busy_state(path: &Path) {
    let _ = std::fs::remove_file(path);
}

pub fn read_busy_state(path: &Path, expected_pid: u32) -> Option<BusyState> {
    let bytes = std::fs::read(path).ok()?;
    let state: BusyState = serde_json::from_slice(&bytes).ok()?;
    (state.pid == expected_pid).then_some(state)
}

/// Checks whether a process with `pid` still exists using `kill(pid, 0)`.
pub fn is_pid_alive(pid: u32) -> bool {
    let Ok(pid) = i32::try_from(pid) else { return false };
    if pid <= 0 {
        return false;
    }
    // SAFETY: signal 0 delivers no signal and only checks process existence and permissions.
    let rc = unsafe { libc::kill(pid, 0) };
    if rc == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// True only when the busy file belongs to `expected_pid`, reports `recording`, was updated within `max_age`, and the
/// process is still alive.
pub fn is_main_app_busy(path: &Path, expected_pid: u32, max_age: Duration) -> bool {
    is_busy_at(path, expected_pid, max_age, now_unix_ms(), is_pid_alive)
}

fn is_busy_at(
    path: &Path,
    expected_pid: u32,
    max_age: Duration,
    now_ms: u64,
    pid_alive: impl FnOnce(u32) -> bool,
) -> bool {
    let Some(state) = read_busy_state(path, expected_pid) else {
        return false;
    };
    if !state.recording {
        return false;
    }
    let max_age_ms = u64::try_from(max_age.as_millis()).unwrap_or(u64::MAX);
    if now_ms.saturating_sub(state.updated_at_ms) > max_age_ms {
        return false;
    }
    pid_alive(expected_pid)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_state_is_read_back_only_for_the_same_run() {
        let dir = tempfile::tempdir().unwrap();
        let path = busy_path(dir.path());
        assert_eq!(read_busy_state(&path, 7), None);
        write_busy_state(&path, 7, true).unwrap();
        let state = read_busy_state(&path, 7).unwrap();
        assert!(state.recording && state.updated_at_ms > 0);
        assert_eq!(read_busy_state(&path, 8), None, "another run's file is stale");
        write_busy_state(&path, 7, false).unwrap();
        assert!(!read_busy_state(&path, 7).unwrap().recording);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        std::fs::write(&path, b"{").unwrap();
        assert_eq!(read_busy_state(&path, 7), None);
    }

    #[test]
    fn busy_guard_requires_live_pid_and_fresh_timestamp() {
        let dir = tempfile::tempdir().unwrap();
        let path = busy_path(dir.path());
        let pid = std::process::id();
        write_busy_state(&path, pid, true).unwrap();
        let written = read_busy_state(&path, pid).unwrap();

        assert!(is_main_app_busy(&path, pid, BUSY_STALE_AFTER));
        assert!(is_busy_at(&path, pid, Duration::from_secs(60), written.updated_at_ms + 30_000, |_| true));
        assert!(
            !is_busy_at(&path, pid, Duration::from_secs(60), written.updated_at_ms + 60_001, |_| true),
            "expired marker releases the guard"
        );
        assert!(
            !is_busy_at(&path, pid, Duration::from_secs(60), written.updated_at_ms + 1_000, |_| false),
            "dead process releases the guard"
        );
        clear_busy_state(&path);
        assert!(!is_main_app_busy(&path, pid, BUSY_STALE_AFTER));
        assert!(!is_pid_alive(0));
    }
}
