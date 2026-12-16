//! Resumable download of the release disk image. The file only takes its final name once its SHA-256 matches, so a
//! file at `dest` is always a verified image.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use reqwest::header::{RANGE, USER_AGENT};
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;

use super::client::{check_status, is_allowed_url, send, user_agent};
use super::types::{DownloadProgress, UpdateError};
use super::version::is_sha256_hex;

const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);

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
        if hash_matches(dest, request.sha256, cancel).await? {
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
    if !hash_matches(&part, request.sha256, cancel).await? {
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
    let mut builder = client.get(request.url).header(USER_AGENT, user_agent());
    if have > 0 {
        builder = builder.header(RANGE, format!("bytes={have}-"));
    }
    let response = send(builder, cancel).await?;
    // The part already holds the whole file: verification decides whether it is the right one.
    if have > 0 && response.status().as_u16() == 416 {
        return Ok(());
    }
    check_status(&response)?;
    // A server that ignores the range answers 200 with the whole file: start over.
    let (mut file, start) = if have > 0 && response.status().as_u16() == 206 {
        (tokio::fs::OpenOptions::new().append(true).open(part).await?, have)
    } else {
        (tokio::fs::File::create(part).await?, 0)
    };
    let total = expected_size.or_else(|| response.content_length().map(|len| len + start)).unwrap_or(0);
    let mut stream = response.bytes_stream();
    let started = Instant::now();
    let mut last_report = started;
    let mut done = start;
    loop {
        let next = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                file.flush().await?;
                return Err(UpdateError::Cancelled);
            }
            chunk = stream.next() => chunk,
        };
        let Some(chunk) = next else { break };
        let chunk = match chunk {
            Ok(chunk) => chunk,
            Err(e) => {
                file.flush().await?;
                return Err(UpdateError::Network(e.to_string()));
            }
        };
        file.write_all(&chunk).await?;
        done += chunk.len() as u64;
        if last_report.elapsed() >= PROGRESS_INTERVAL {
            last_report = Instant::now();
            on_progress(progress(done, start, total, started));
        }
    }
    file.flush().await?;
    on_progress(progress(done, start, total, started));
    Ok(())
}

fn progress(done: u64, start: u64, total: u64, started: Instant) -> DownloadProgress {
    let secs = started.elapsed().as_secs_f64().max(0.001);
    DownloadProgress { done, total, bytes_per_sec: ((done - start) as f64 / secs) as u64 }
}

async fn hash_matches(path: &Path, want: &str, cancel: &CancellationToken) -> Result<bool, UpdateError> {
    let path = path.to_owned();
    let hashing = tokio::task::spawn_blocking(move || sha256_file(&path));
    let actual = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Err(UpdateError::Cancelled),
        result = hashing => result.map_err(|e| UpdateError::Io(e.to_string()))??,
    };
    Ok(actual.eq_ignore_ascii_case(want))
}

fn sha256_file(path: &Path) -> std::io::Result<String> {
    use std::io::Read;
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}
