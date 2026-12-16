//! Who decides the fate of an open helper's offer. The helper claims it when the user starts the download; Dito claims
//! it when the selected release changes and the offer is stale. Both create the same per-helper file exclusively, so
//! exactly one of them wins: Dito never closes a helper that has started, and a withdrawn helper never starts.

use std::fs::OpenOptions;
use std::io;
use std::path::{Path, PathBuf};

pub fn offer_claim_path(work_dir: &Path, helper_pid: u32) -> PathBuf {
    work_dir.join(format!("offer-{helper_pid}.claim"))
}

/// `Ok(true)` when this caller made the claim, `Ok(false)` when the other side already had.
pub fn claim_offer(path: &Path) -> io::Result<bool> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    match OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        Err(error) => Err(error),
    }
}

/// Sends `SIGTERM`; only for a helper whose offer Dito has claimed.
pub fn terminate_pid(pid: u32) -> bool {
    let Ok(pid) = i32::try_from(pid) else { return false };
    if pid <= 0 {
        return false;
    }
    // SAFETY: plain signal delivery to a positive pid; no memory is shared.
    unsafe { libc::kill(pid, libc::SIGTERM) == 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_first_claim_wins() {
        let dir = tempfile::tempdir().unwrap();
        let path = offer_claim_path(&dir.path().join("updater"), 42);
        assert!(claim_offer(&path).unwrap());
        assert!(!claim_offer(&path).unwrap());
        assert_ne!(path, offer_claim_path(&dir.path().join("updater"), 43));
    }
}
