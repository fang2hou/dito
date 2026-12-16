//! Portable half of the auto-updater: which release a channel is offered, the read-only manifest check with its ETag
//! cache, and the verified download. Installing (mounting, signature checks, the swap) is in `dito-platform::updater`.

pub mod cache;
pub mod client;
pub mod download;
pub mod offer;
pub mod types;
pub mod version;

#[cfg(test)]
mod tests;

pub use cache::{CACHE_FILE_NAME, UpdateCache, cache_path, write_atomically};
pub use client::{
    DEFAULT_UPDATE_FEED_URL, UPDATE_FEED_URL_ENV, check_for_update, default_feed_url, fetch_manifest,
    is_https_browser_url, redirect_policy, resolve_sha256, updater_http_client,
};
pub use download::{DownloadRequest, download_verified, download_verified_with_phase, part_path};
pub use offer::{CurrentOffer, OFFER_FILE_NAME, offer_path, read_current_offer, write_current_offer};
pub use types::{
    AvailableRelease, DownloadProgress, MANIFEST_SCHEMA, ManifestAsset, ManifestChannels, ManifestRelease,
    ReleaseManifest, UpdateCheckOutcome, UpdateError, UpdaterLaunchPayload,
};
pub use version::{current_version, parse_release_tag, select_latest_update};
