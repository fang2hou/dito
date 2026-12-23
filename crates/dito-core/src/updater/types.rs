use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::config::{Appearance, DisplayLanguage, UpdateChannel};
use crate::download::DownloadError;

/// The only manifest schema this build reads; a later one is a breaking change and fails the check.
pub const MANIFEST_SCHEMA: u32 = 1;

/// `releases/v1.json` on GitHub Pages: the newest published release of each channel (docs/IMPLEMENTATION.md, Release
/// manifest). Fields added later within schema 1 are ignored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseManifest {
    pub schema: u32,
    #[serde(default)]
    pub generated_at: Option<String>,
    pub channels: ManifestChannels,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ManifestChannels {
    #[serde(default)]
    pub stable: Option<ManifestRelease>,
    #[serde(default)]
    pub beta: Option<ManifestRelease>,
    #[serde(default)]
    pub alpha: Option<ManifestRelease>,
}

impl ManifestChannels {
    pub fn get(&self, channel: UpdateChannel) -> Option<&ManifestRelease> {
        match channel {
            UpdateChannel::Stable => self.stable.as_ref(),
            UpdateChannel::Beta => self.beta.as_ref(),
            UpdateChannel::Alpha => self.alpha.as_ref(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestRelease {
    /// SemVer without the tag's leading `v`.
    pub version: String,
    pub tag: String,
    #[serde(default)]
    pub published_at: Option<String>,
    #[serde(default)]
    pub html_url: String,
    /// The release body in Markdown.
    #[serde(default)]
    pub notes: String,
    pub asset: ManifestAsset,
    #[serde(default)]
    pub checksums_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestAsset {
    pub name: String,
    pub url: String,
    #[serde(default)]
    pub size: u64,
    /// 64 hex digits.
    #[serde(default)]
    pub sha256: Option<String>,
}

/// A release newer than the running build that has an installable macOS arm64 disk image.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AvailableRelease {
    /// SemVer without the tag's leading `v`.
    pub version: String,
    pub tag: String,
    /// The channel of its prerelease label, shown as a badge (none for Stable).
    pub channel: UpdateChannel,
    pub html_url: String,
    pub published_at: Option<String>,
    /// The release body in Markdown, capped in size. An offer written before this field existed reads as empty.
    #[serde(default)]
    pub notes_markdown: String,
    pub asset_name: String,
    pub asset_url: String,
    pub asset_size: u64,
    /// Lowercase hex, from the manifest.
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

impl From<DownloadError> for UpdateError {
    fn from(error: DownloadError) -> Self {
        match error {
            DownloadError::Cancelled => Self::Cancelled,
            DownloadError::Network(detail) => Self::Network(detail),
            DownloadError::TooLarge(_) => Self::Network(error.to_string()),
            DownloadError::Io(detail) => Self::Io(detail),
        }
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
