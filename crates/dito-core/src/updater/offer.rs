//! The offer a running Dito currently selects, shared with an open `dito-updater` helper through one file in the
//! updater work directory. Dito rewrites it whenever its published result changes, including channel changes, and
//! names itself as the publisher; the helper is never signalled and re-reads it before acting on the release it shows.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::cache::write_atomically;
use super::types::AvailableRelease;

pub const OFFER_FILE_NAME: &str = "current_offer.json";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CurrentOffer {
    /// The Dito process that recorded it; a helper launched by another Dito run must not act on it.
    pub publisher_pid: u32,
    /// `None` when Dito offers nothing: the user is up to date on the selected channel.
    pub release: Option<AvailableRelease>,
}

pub fn offer_path(work_dir: &Path) -> PathBuf {
    work_dir.join(OFFER_FILE_NAME)
}

pub fn write_current_offer(path: &Path, offer: &CurrentOffer) -> std::io::Result<()> {
    let bytes = serde_json::to_vec(offer).map_err(std::io::Error::other)?;
    write_atomically(path, &bytes)
}

/// `None` when the file is missing or unreadable, so the reader keeps what it has.
pub fn read_current_offer(path: &Path) -> Option<CurrentOffer> {
    let bytes = std::fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}
