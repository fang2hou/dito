//! The HTTP transfer shared by updates and local models. What to accept (sizes, hashes, hosts, status codes) stays with
//! each caller.

use std::path::Path;
use std::time::{Duration, Instant};

use reqwest::header::RANGE;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// The longest silence in the middle of a response, not a limit on the whole download.
const READ_TIMEOUT: Duration = Duration::from_secs(30);
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DownloadError {
    #[error("cancelled")]
    Cancelled,
    #[error("network: {0}")]
    Network(String),
    #[error("response larger than {0} bytes")]
    TooLarge(usize),
    #[error("disk: {0}")]
    Io(String),
}

impl From<std::io::Error> for DownloadError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error.to_string())
    }
}

impl From<reqwest::Error> for DownloadError {
    fn from(error: reqwest::Error) -> Self {
        Self::Network(error.to_string())
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Progress {
    pub done: u64,
    /// From the response; `None` when the server does not say.
    pub total: Option<u64>,
    pub bytes_per_sec: f64,
}

pub fn user_agent() -> String {
    format!("Dito/{}", env!("CARGO_PKG_VERSION"))
}

pub fn client_builder() -> reqwest::ClientBuilder {
    reqwest::Client::builder().user_agent(user_agent()).connect_timeout(CONNECT_TIMEOUT).read_timeout(READ_TIMEOUT)
}

pub async fn send(
    request: reqwest::RequestBuilder,
    cancel: &CancellationToken,
) -> Result<reqwest::Response, DownloadError> {
    unless_cancelled(cancel, request.send()).await
}

async fn unless_cancelled<T>(
    cancel: &CancellationToken,
    work: impl Future<Output = reqwest::Result<T>>,
) -> Result<T, DownloadError> {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(DownloadError::Cancelled),
        result = work => Ok(result?),
    }
}

/// A request for `url` from byte `have` on.
pub fn request_from(client: &reqwest::Client, url: &str, have: u64) -> reqwest::RequestBuilder {
    let request = client.get(url);
    if have > 0 { request.header(RANGE, format!("bytes={have}-")) } else { request }
}

/// Writes the body of a [`request_from`] response, whose status and host the caller has accepted, to `part`. A cancel or
/// a lost connection keeps what has arrived.
pub async fn transfer(
    mut response: reqwest::Response,
    part: &Path,
    have: u64,
    cancel: &CancellationToken,
    on_progress: &mut (dyn FnMut(Progress) + Send),
) -> Result<(), DownloadError> {
    // A server that ignores the range answers 200 with the whole file: start over.
    let (mut file, start) = if have > 0 && response.status().as_u16() == 206 {
        (tokio::fs::OpenOptions::new().append(true).open(part).await?, have)
    } else {
        (tokio::fs::File::create(part).await?, 0)
    };
    let total = response.content_length().map(|len| len + start);
    let started = Instant::now();
    let mut last_report = started;
    let mut done = start;
    let progress = |done: u64| Progress {
        done,
        total,
        bytes_per_sec: (done - start) as f64 / started.elapsed().as_secs_f64().max(0.001),
    };
    let result = loop {
        match unless_cancelled(cancel, response.chunk()).await {
            Ok(Some(chunk)) => {
                file.write_all(&chunk).await?;
                done += chunk.len() as u64;
                if last_report.elapsed() >= PROGRESS_INTERVAL {
                    last_report = Instant::now();
                    on_progress(progress(done));
                }
            }
            Ok(None) => break Ok(()),
            Err(error) => break Err(error),
        }
    };
    file.flush().await?;
    if result.is_ok() {
        on_progress(progress(done));
    }
    result
}

pub async fn read_capped(
    mut response: reqwest::Response,
    cap: usize,
    cancel: &CancellationToken,
) -> Result<Vec<u8>, DownloadError> {
    if response.content_length().is_some_and(|len| len > cap as u64) {
        return Err(DownloadError::TooLarge(cap));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = unless_cancelled(cancel, response.chunk()).await? {
        if bytes.len() + chunk.len() > cap {
            return Err(DownloadError::TooLarge(cap));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

/// Lowercase hex.
pub async fn sha256_file(path: &Path) -> std::io::Result<String> {
    let path = path.to_owned();
    tokio::task::spawn_blocking(move || {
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
    })
    .await
    .map_err(std::io::Error::other)?
}

/// Whether the file has this SHA-256, in either letter case.
pub async fn sha256_matches(path: &Path, want: &str, cancel: &CancellationToken) -> Result<bool, DownloadError> {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(DownloadError::Cancelled),
        actual = sha256_file(path) => Ok(actual?.eq_ignore_ascii_case(want)),
    }
}
