//! Whether Dito is recording or transcribing, shared with the updater helper through a small file so the helper never
//! asks Dito to quit mid-dictation. The pid ties the file to one run: a file left by an earlier run reads as absent.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

pub const BUSY_FILE_NAME: &str = "updater_busy.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BusyState {
    pub pid: u32,
    pub recording: bool,
    pub updated_at_ms: u64,
}

pub fn busy_path(data_dir: &Path) -> PathBuf {
    data_dir.join(BUSY_FILE_NAME)
}

pub fn write_busy_state(path: &Path, pid: u32, recording: bool) -> std::io::Result<()> {
    let updated_at_ms = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
    let state = BusyState { pid, recording, updated_at_ms };
    let bytes = serde_json::to_vec(&state).map_err(std::io::Error::other)?;
    dito_core::updater::write_atomically(path, &bytes)
}

pub fn read_busy_state(path: &Path, expected_pid: u32) -> Option<BusyState> {
    let bytes = std::fs::read(path).ok()?;
    let state: BusyState = serde_json::from_slice(&bytes).ok()?;
    (state.pid == expected_pid).then_some(state)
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
}
