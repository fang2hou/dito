use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::config::{Appearance, DisplayLanguage};

/// The fields Dito reads from one entry of the GitHub releases list; the rest of the payload is ignored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitHubRelease {
    pub tag_name: String,
    #[serde(default)]
    pub draft: bool,
    #[serde(default)]
    pub prerelease: bool,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub html_url: String,
    #[serde(default)]
    pub published_at: Option<String>,
    #[serde(default)]
    pub assets: Vec<GitHubAsset>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitHubAsset {
    pub name: String,
    pub browser_download_url: String,
    #[serde(default)]
    pub size: u64,
    /// `sha256:<hex>` on releases uploaded after GitHub started computing asset digests.
    #[serde(default)]
    pub digest: Option<String>,
}

/// A release newer than the running build that has an installable macOS arm64 disk image.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AvailableRelease {
    /// SemVer without the tag's leading `v`.
    pub version: String,
    pub tag: String,
    pub prerelease: bool,
    pub html_url: String,
    pub published_at: Option<String>,
    pub notes: Vec<String>,
    pub asset_name: String,
    pub asset_url: String,
    pub asset_size: u64,
    /// Lowercase hex, from the asset digest when GitHub published one.
    pub sha256: Option<String>,
    /// `SHA256SUMS.txt` of the same release, the fallback when `sha256` is absent.
    pub checksums_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateCheckOutcome {
    UpToDate,
    Available(Box<AvailableRelease>),
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum UpdateError {
    #[error("network: {0}")]
    Network(String),
    #[error("rate limited by the release feed")]
    RateLimited,
    #[error("verification failed: {0}")]
    VerificationFailed(String),
    #[error("disk: {0}")]
    Io(String),
    #[error("Dito did not quit in time")]
    QuitTimeout,
    #[error("the swap was rolled back: {0}")]
    SwapRolledBack(String),
    #[error("the swap failed: {0}")]
    SwapFailed(String),
    #[error("cancelled")]
    Cancelled,
    #[error("update checks are disabled")]
    Disabled,
}

impl From<std::io::Error> for UpdateError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error.to_string())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DownloadProgress {
    pub done: u64,
    /// Zero while the size is unknown.
    pub total: u64,
    pub bytes_per_sec: u64,
}

/// What Dito hands the standalone `dito-updater` helper, as JSON, when the user starts an install.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdaterLaunchPayload {
    pub release: AvailableRelease,
    pub target_app: PathBuf,
    pub main_pid: u32,
    pub busy_file: PathBuf,
    pub language: DisplayLanguage,
    pub appearance: Appearance,
    /// `None` when update checks are disabled by `DITO_UPDATE_FEED_URL`.
    pub feed_url: Option<String>,
}

impl UpdaterLaunchPayload {
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("the launch payload encodes as JSON")
    }

    pub fn from_json(text: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(text)
    }
}
