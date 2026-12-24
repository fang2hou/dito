//! The rules for one model file on top of `dito_core::download`: its size is known, and a partial file is only resumed
//! when a SHA-256 can prove the result.

use std::path::Path;

use dito_core::download::{DownloadError, Progress, request_from, send, sha256_matches, transfer};
use dito_core::trace_log;
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum DlError {
    #[error("cancelled")]
    Cancelled,
    #[error("HTTP {0}")]
    Http(u16),
    #[error("network: {0}")]
    Network(String),
    #[error("checksum mismatch")]
    ChecksumMismatch,
    #[error("size mismatch: expected {expected}, got {got}")]
    SizeMismatch { expected: u64, got: u64 },
    #[error("not enough free disk space")]
    InsufficientSpace,
    #[error("disk: {0}")]
    Io(String),
}

impl From<std::io::Error> for DlError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e.to_string())
    }
}

impl From<DownloadError> for DlError {
    fn from(error: DownloadError) -> Self {
        match error {
            DownloadError::Cancelled => Self::Cancelled,
            DownloadError::Network(detail) => Self::Network(detail),
            DownloadError::TooLarge(_) => Self::Network(error.to_string()),
            DownloadError::Io(detail) => Self::Io(detail),
        }
    }
}

/// Verifying takes seconds for multi-GB files, so the UI shows it apart from transferring.
#[derive(Debug, Clone, Copy)]
pub enum Phase {
    Fetching(Progress),
    Verifying,
}

pub struct Target<'a> {
    pub url: &'a str,
    pub part: &'a Path,
    pub dest: &'a Path,
    pub size: u64,
    pub sha256: Option<&'a str>,
}

/// The checksum pass is cancel-aware: `Cancelled` keeps the completed `.part` so a later attempt skips straight to
/// verifying.
pub async fn fetch(
    client: &reqwest::Client,
    t: &Target<'_>,
    cancel: &CancellationToken,
    on_progress: &mut (dyn FnMut(Phase) + Send),
) -> Result<(), DlError> {
    let have = resumable_len(t).await?;
    let name = t.dest.file_name().map(|name| name.to_string_lossy().into_owned());
    trace_log!(file = ?name, size = t.size, resume_from = have, "model file transfer");
    if have < t.size {
        let response = send(request_from(client, t.url, have), cancel).await?;
        let status = response.status().as_u16();
        if !matches!(status, 200 | 206) {
            return Err(DlError::Http(status));
        }
        trace_log!(file = ?name, status, "model file response accepted");
        transfer(response, t.part, have, cancel, &mut |progress| on_progress(Phase::Fetching(progress))).await?;
    }
    let verified = verify_and_install(t, cancel, on_progress).await;
    match &verified {
        Ok(()) => trace_log!(file = ?name, "model file verified and installed"),
        Err(error) => trace_log!(file = ?name, %error, "model file was not installed"),
    }
    verified
}

/// Bytes already in `.part`; a file larger than expected cannot be resumed and is discarded, and so is a partial one
/// without a SHA-256.
async fn resumable_len(t: &Target<'_>) -> Result<u64, DlError> {
    if let Some(dir) = t.part.parent() {
        tokio::fs::create_dir_all(dir).await?;
    }
    let have = tokio::fs::metadata(t.part).await.map(|m| m.len()).unwrap_or(0);
    // Without a pinned SHA-256 nothing would notice a prefix from another host, so only a complete file is kept.
    if have > t.size || (have > 0 && have < t.size && t.sha256.is_none()) {
        tokio::fs::remove_file(t.part).await?;
        return Ok(0);
    }
    Ok(have)
}

async fn verify_and_install(
    t: &Target<'_>,
    cancel: &CancellationToken,
    on_progress: &mut (dyn FnMut(Phase) + Send),
) -> Result<(), DlError> {
    let got = tokio::fs::metadata(t.part).await?.len();
    if got != t.size {
        // Truncated by the server or connection: keep the bytes so the next attempt resumes.
        return Err(DlError::SizeMismatch { expected: t.size, got });
    }
    if let Some(want) = t.sha256 {
        on_progress(Phase::Verifying);
        if !sha256_matches(t.part, want, cancel).await? {
            let _ = tokio::fs::remove_file(t.part).await;
            return Err(DlError::ChecksumMismatch);
        }
    }
    tokio::fs::rename(t.part, t.dest).await?;
    Ok(())
}
