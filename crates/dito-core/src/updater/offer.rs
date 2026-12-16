//! The offer Dito currently selects, shared with an open `dito-updater` helper through one file in the updater work
//! directory. Dito rewrites it whenever its published result changes, including channel changes; the helper is never
//! signalled and re-reads it before acting on the release it shows.

use std::path::{Path, PathBuf};

use serde::Deserialize;

use super::cache::write_atomically;
use super::types::AvailableRelease;

pub const OFFER_FILE_NAME: &str = "current_offer.json";

pub fn offer_path(work_dir: &Path) -> PathBuf {
    work_dir.join(OFFER_FILE_NAME)
}

/// `None` records that Dito offers nothing: the user is up to date on the selected channel.
pub fn write_current_offer(path: &Path, release: Option<&AvailableRelease>) -> std::io::Result<()> {
    let bytes = serde_json::to_vec(&serde_json::json!({ "release": release })).map_err(std::io::Error::other)?;
    write_atomically(path, &bytes)
}

/// `None` when the file is missing or unreadable, so the reader keeps what it has; `Some(None)` when Dito offers
/// nothing.
pub fn read_current_offer(path: &Path) -> Option<Option<AvailableRelease>> {
    #[derive(Deserialize)]
    struct CurrentOffer {
        release: Option<AvailableRelease>,
    }
    let bytes = std::fs::read(path).ok()?;
    serde_json::from_slice::<CurrentOffer>(&bytes).ok().map(|offer| offer.release)
}
