//! Resumable download of the release disk image. The file only takes its final name once its SHA-256 matches, so a
//! file at `dest` is always a verified image.

use std::path::{Path, PathBuf};

use tokio_util::sync::CancellationToken;

use super::client::{check_status, is_allowed_url, send};
use super::types::{DownloadProgress, UpdateError};
use super::version::is_sha256_hex;
use crate::download::{self, Progress, sha256_matches};

pub struct DownloadRequest<'a> {
    pub url: &'a str,
    /// Lowercase or uppercase hex.
    pub sha256: &'a str,
    /// The advertised size; `None` when unknown.
    pub size: Option<u64>,
}

pub fn part_path(dest: &Path) -> PathBuf {
    let mut part = dest.as_os_str().to_owned();
    part.push(".part");
    PathBuf::from(part)
}

/// A cancel keeps the `.part` file so the next attempt resumes with an HTTP range request.
pub async fn download_verified(
    client: &reqwest::Client,
    request: &DownloadRequest<'_>,
    dest: &Path,
    cancel: &CancellationToken,
    on_progress: &mut (dyn FnMut(DownloadProgress) + Send),
) -> Result<(), UpdateError> {
    download_verified_with_phase(client, request, dest, cancel, on_progress, &mut || {}).await
}

/// Same as [`download_verified`], invoking `on_verifying` immediately before SHA-256 verification begins so the UI can
/// transition out of the download phase before hashing starts.
pub async fn download_verified_with_phase(
    client: &reqwest::Client,
    request: &DownloadRequest<'_>,
    dest: &Path,
    cancel: &CancellationToken,
    on_progress: &mut (dyn FnMut(DownloadProgress) + Send),
    on_verifying: &mut (dyn FnMut() + Send),
) -> Result<(), UpdateError> {
    if !is_allowed_url(request.url) {
        return Err(UpdateError::Network(format!("refused download URL {}", request.url)));
    }
    if !is_sha256_hex(request.sha256) {
        return Err(UpdateError::VerificationFailed("the expected SHA-256 is not 64 hex digits".into()));
    }
    if tokio::fs::try_exists(dest).await? {
        on_verifying();
        if sha256_matches(dest, request.sha256, cancel).await? {
            return Ok(());
        }
        tokio::fs::remove_file(dest).await?;
    }
    let part = part_path(dest);
    if let Some(dir) = dest.parent() {
        tokio::fs::create_dir_all(dir).await?;
    }
    let expected_size = request.size.filter(|&size| size > 0);
    let mut have = tokio::fs::metadata(&part).await.map(|m| m.len()).unwrap_or(0);
    if expected_size.is_some_and(|size| have > size) {
        tokio::fs::remove_file(&part).await?;
        have = 0;
    }
    if expected_size != Some(have) {
        transfer(client, request, expected_size, &part, have, cancel, on_progress).await?;
    }
    on_verifying();
    if !sha256_matches(&part, request.sha256, cancel).await? {
        let _ = tokio::fs::remove_file(&part).await;
        let _ = tokio::fs::remove_file(dest).await;
        return Err(UpdateError::VerificationFailed("SHA-256 mismatch".into()));
    }
    tokio::fs::rename(&part, dest).await?;
    Ok(())
}

async fn transfer(
    client: &reqwest::Client,
    request: &DownloadRequest<'_>,
    expected_size: Option<u64>,
    part: &Path,
    have: u64,
    cancel: &CancellationToken,
    on_progress: &mut (dyn FnMut(DownloadProgress) + Send),
) -> Result<(), UpdateError> {
    let response = send(download::request_from(client, request.url, have), cancel).await?;
    // The part already holds the whole file: verification decides whether it is the right one.
    if have > 0 && response.status().as_u16() == 416 {
        return Ok(());
    }
    check_status(&response)?;
    let mut report = |progress: Progress| {
        on_progress(DownloadProgress {
            done: progress.done,
            total: expected_size.or(progress.total).unwrap_or(0),
            bytes_per_sec: progress.bytes_per_sec as u64,
        });
    };
    Ok(download::transfer(response, part, have, cancel, &mut report).await?)
}
