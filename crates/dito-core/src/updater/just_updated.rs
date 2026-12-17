//! The one-time note `dito-updater` leaves after it swapped in a new Dito, so the relaunched app can confirm the
//! update once (ADR-0014). Only the helper writes it: a manual install never leaves one.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::cache::write_atomically;

pub const JUST_UPDATED_FILE_NAME: &str = "just_updated.json";

/// A relaunch takes seconds; an older marker belongs to a launch that never read it, such as one that crashed.
pub const JUST_UPDATED_MAX_AGE: Duration = Duration::from_secs(10 * 60);

const MAX_MARKER_BYTES: u64 = 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JustUpdated {
    pub version: String,
    pub written_at_unix: u64,
}

pub fn just_updated_path(work_dir: &Path) -> PathBuf {
    work_dir.join(JUST_UPDATED_FILE_NAME)
}

pub fn write_just_updated(path: &Path, version: &str, now: SystemTime) -> std::io::Result<()> {
    let marker = JustUpdated { version: version.to_owned(), written_at_unix: unix_secs(now) };
    let bytes = serde_json::to_vec(&marker).map_err(std::io::Error::other)?;
    write_atomically(path, &bytes)
}

pub fn remove_just_updated(path: &Path) {
    let _ = std::fs::remove_file(path);
}

/// Claims the marker by renaming it, then reads and deletes the claimed copy, so it counts for one launch whatever it
/// holds, even when two instances start together or the original cannot be deleted. It is accepted only for the running
/// version, which rules out a rollback to the old build, and only while it is fresh.
pub fn take_just_updated(path: &Path, running_version: &str, now: SystemTime) -> Option<JustUpdated> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let mut claimed = path.as_os_str().to_owned();
    claimed.push(format!(".claimed.{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
    let claimed = PathBuf::from(claimed);
    std::fs::rename(path, &claimed).ok()?;
    let bytes = read_capped(&claimed);
    remove_just_updated(&claimed);
    let marker: JustUpdated = serde_json::from_slice(&bytes?).ok()?;
    let age = unix_secs(now).checked_sub(marker.written_at_unix)?;
    (marker.version == running_version && age <= JUST_UPDATED_MAX_AGE.as_secs()).then_some(marker)
}

fn read_capped(path: &Path) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    std::fs::File::open(path).ok()?.take(MAX_MARKER_BYTES + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= MAX_MARKER_BYTES).then_some(bytes)
}

fn unix_secs(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;

    const VERSION: &str = "1.0.0-alpha.245";

    fn setup() -> (tempfile::TempDir, PathBuf, SystemTime) {
        let dir = tempfile::tempdir().unwrap();
        let path = just_updated_path(dir.path());
        (dir, path, SystemTime::now())
    }

    #[test]
    fn a_fresh_marker_for_the_running_version_counts_once() {
        let (_dir, path, now) = setup();
        write_just_updated(&path, VERSION, now).unwrap();
        let later = now + Duration::from_secs(5);
        assert_eq!(take_just_updated(&path, VERSION, later).map(|m| m.version).as_deref(), Some(VERSION));
        assert!(!path.exists());
        assert_eq!(take_just_updated(&path, VERSION, later), None, "a second launch stays silent");
    }

    #[test]
    fn a_stale_marker_is_dropped() {
        let (_dir, path, now) = setup();
        write_just_updated(&path, VERSION, now).unwrap();
        let later = now + JUST_UPDATED_MAX_AGE + Duration::from_secs(1);
        assert_eq!(take_just_updated(&path, VERSION, later), None);
        assert!(!path.exists());
    }

    #[test]
    fn a_marker_for_another_version_is_dropped() {
        let (_dir, path, now) = setup();
        write_just_updated(&path, VERSION, now).unwrap();
        assert_eq!(take_just_updated(&path, "1.0.0-alpha.244", now), None, "the old build after a rollback");
        assert!(!path.exists());
    }

    #[test]
    fn a_marker_from_the_future_is_dropped() {
        let (_dir, path, now) = setup();
        write_just_updated(&path, VERSION, now + Duration::from_secs(60)).unwrap();
        assert_eq!(take_just_updated(&path, VERSION, now), None);
        assert!(!path.exists());
    }

    #[test]
    fn an_oversized_marker_is_dropped() {
        let (dir, path, now) = setup();
        let padding = " ".repeat(MAX_MARKER_BYTES as usize);
        let json = format!(r#"{{"version":"{VERSION}","written_at_unix":{}{padding}}}"#, unix_secs(now));
        std::fs::write(&path, json).unwrap();
        assert_eq!(take_just_updated(&path, VERSION, now), None);
        assert_eq!(
            std::fs::read_dir(dir.path()).unwrap().count(),
            0,
            "neither the marker nor its claimed copy remains"
        );
    }

    #[test]
    fn a_malformed_or_missing_marker_is_ignored() {
        let (_dir, path, now) = setup();
        assert_eq!(take_just_updated(&path, VERSION, now), None);
        std::fs::write(&path, b"{not json").unwrap();
        assert_eq!(take_just_updated(&path, VERSION, now), None);
        assert!(!path.exists());
    }
}
