//! The read-only release check (ADR-0008): one GET of the release manifest on GitHub Pages, conditional on the cached
//! ETag.

use std::path::Path;
use std::time::Duration;

use futures_util::StreamExt;
use reqwest::header::{ACCEPT, ETAG, IF_NONE_MATCH, USER_AGENT};
use semver::Version;
use tokio_util::sync::CancellationToken;

use super::cache::{self, UpdateCache};
use super::types::{AvailableRelease, MANIFEST_SCHEMA, ReleaseManifest, UpdateCheckOutcome, UpdateError};
use super::version::{is_sha256_hex, select_latest_update};
use crate::config::UpdateChannel;

pub const DEFAULT_UPDATE_FEED_URL: &str = "https://fang2hou.github.io/dito/releases/v1.json";
pub const UPDATE_FEED_URL_ENV: &str = "DITO_UPDATE_FEED_URL";

const FETCH_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_FEED_BYTES: usize = 2 * 1024 * 1024;
const MAX_CHECKSUMS_BYTES: usize = 64 * 1024;
const MAX_REDIRECTS: usize = 10;

/// The feed for production runs. An empty `DITO_UPDATE_FEED_URL` disables checks; any other value replaces the
/// default, as `DITO_MODEL_MANIFEST_URL` does for the model manifest.
pub fn default_feed_url() -> Option<String> {
    feed_url_from(std::env::var(UPDATE_FEED_URL_ENV).ok().as_deref())
}

pub fn feed_url_from(env_value: Option<&str>) -> Option<String> {
    match env_value {
        Some(value) => {
            let trimmed = value.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        }
        None => Some(DEFAULT_UPDATE_FEED_URL.to_owned()),
    }
}

fn parse_safe_url(url: &str) -> Option<reqwest::Url> {
    if url.is_empty() || url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    let parsed = reqwest::Url::parse(url).ok()?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    let after_scheme = url.get(parsed.scheme().len()..)?;
    if !after_scheme.starts_with("://") || after_scheme[3..].starts_with(['/', '\\']) {
        return None;
    }
    Some(parsed)
}

/// HTTPS anywhere, plain HTTP only on loopback for tests and local mirrors.
pub fn is_allowed_url(url: &str) -> bool {
    let Some(parsed) = parse_safe_url(url) else {
        return false;
    };
    match parsed.scheme() {
        "https" => parsed.host_str().is_some_and(|host| !host.is_empty()),
        "http" => matches!(parsed.host_str(), Some("127.0.0.1" | "localhost" | "[::1]")),
        _ => false,
    }
}

/// Strict HTTPS-only validation for URLs opened in the user's browser (release notes and manual download links).
/// Loopback plain HTTP is never permitted here.
pub fn is_https_browser_url(url: &str) -> bool {
    let Some(parsed) = parse_safe_url(url) else {
        return false;
    };
    parsed.scheme() == "https" && parsed.host_str().is_some_and(|host| !host.is_empty())
}

/// Rejects any redirect target outside `is_allowed_url` (including HTTPS downgrades to non-loopback HTTP).
pub fn redirect_policy() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= MAX_REDIRECTS {
            attempt.error("too many redirects")
        } else if !is_allowed_url(attempt.url().as_str()) {
            let message = format!("refused redirect URL {}", attempt.url());
            attempt.error(message)
        } else {
            attempt.follow()
        }
    })
}

pub fn updater_http_client() -> Result<reqwest::Client, reqwest::Error> {
    reqwest::Client::builder().redirect(redirect_policy()).build()
}

pub fn user_agent() -> String {
    format!("Dito/{}", env!("CARGO_PKG_VERSION"))
}

pub async fn check_for_update(
    client: &reqwest::Client,
    feed_url: Option<&str>,
    cache_path: &Path,
    current: &Version,
    channel: UpdateChannel,
    cancel: &CancellationToken,
) -> Result<UpdateCheckOutcome, UpdateError> {
    let manifest = fetch_manifest(client, feed_url, cache_path, cancel).await?;
    Ok(match select_latest_update(current, &manifest, channel) {
        Some(release) => UpdateCheckOutcome::Available(Box::new(release)),
        None => UpdateCheckOutcome::UpToDate,
    })
}

/// A `304 Not Modified` answer reuses the cached manifest. Failures, including a manifest of another schema, leave the
/// cache as it was.
pub async fn fetch_manifest(
    client: &reqwest::Client,
    feed_url: Option<&str>,
    cache_path: &Path,
    cancel: &CancellationToken,
) -> Result<ReleaseManifest, UpdateError> {
    let Some(feed_url) = feed_url else { return Err(UpdateError::Disabled) };
    if !is_allowed_url(feed_url) {
        return Err(UpdateError::Network(format!("refused feed URL {feed_url}")));
    }
    let cached = cache::load(cache_path).filter(|cached| cached.feed_url == feed_url);
    let mut request =
        client.get(feed_url).timeout(FETCH_TIMEOUT).header(USER_AGENT, user_agent()).header(ACCEPT, "application/json");
    if let Some(etag) = cached.as_ref().and_then(|cached| cached.etag.as_deref()) {
        request = request.header(IF_NONE_MATCH, etag);
    }
    let response = send(request, cancel).await?;
    let status = response.status().as_u16();
    if status == 304 {
        let Some(mut cached) = cached else {
            return Err(UpdateError::Network("304 without a cached release manifest".into()));
        };
        cached.checked_at_unix = crate::unix_seconds();
        let _ = cache::store(cache_path, &cached);
        return Ok(cached.manifest);
    }
    check_status(&response)?;
    let etag = response.headers().get(ETAG).and_then(|value| value.to_str().ok()).map(str::to_owned);
    let body = read_capped(response, MAX_FEED_BYTES, cancel).await?;
    let manifest = parse_manifest(&body)?;
    let fresh = UpdateCache { etag, feed_url: feed_url.to_owned(), manifest, checked_at_unix: crate::unix_seconds() };
    let _ = cache::store(cache_path, &fresh);
    Ok(fresh.manifest)
}

/// The schema is read on its own first, so a later schema is reported as such even when its shape no longer parses.
fn parse_manifest(body: &[u8]) -> Result<ReleaseManifest, UpdateError> {
    #[derive(serde::Deserialize)]
    struct Schema {
        schema: u32,
    }
    let malformed = |e: serde_json::Error| UpdateError::Network(format!("malformed release manifest: {e}"));
    let Schema { schema } = serde_json::from_slice(body).map_err(malformed)?;
    if schema != MANIFEST_SCHEMA {
        return Err(UpdateError::Network(format!("unsupported release manifest schema {schema}")));
    }
    serde_json::from_slice(body).map_err(malformed)
}

/// The asset digest from the manifest, else the line for the asset in the release's `SHA256SUMS.txt`.
pub async fn resolve_sha256(
    client: &reqwest::Client,
    release: &AvailableRelease,
    cancel: &CancellationToken,
) -> Result<String, UpdateError> {
    if let Some(sha256) = &release.sha256 {
        return Ok(sha256.clone());
    }
    let Some(url) = release.checksums_url.as_deref() else {
        return Err(UpdateError::VerificationFailed("the release publishes no checksum".into()));
    };
    if !is_allowed_url(url) {
        return Err(UpdateError::VerificationFailed(format!("refused checksum URL {url}")));
    }
    let request = client.get(url).timeout(FETCH_TIMEOUT).header(USER_AGENT, user_agent());
    let response = send(request, cancel).await?;
    check_status(&response)?;
    let body = read_capped(response, MAX_CHECKSUMS_BYTES, cancel).await?;
    let text = String::from_utf8_lossy(&body);
    checksum_for(&text, &release.asset_name).ok_or_else(|| {
        UpdateError::VerificationFailed(format!("SHA256SUMS.txt has no entry for {}", release.asset_name))
    })
}

/// `shasum -a 256` output: `<hex>  <name>`, or `<hex> *<name>` in binary mode.
fn checksum_for(text: &str, asset_name: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let (hex, name) = line.trim().split_once(char::is_whitespace)?;
        let name = name.trim_start();
        let name = name.strip_prefix('*').unwrap_or(name);
        (name == asset_name && is_sha256_hex(hex)).then(|| hex.to_ascii_lowercase())
    })
}

/// Sends the request under cancellation and rejects any final response URL outside `is_allowed_url`.
pub(crate) async fn send(
    request: reqwest::RequestBuilder,
    cancel: &CancellationToken,
) -> Result<reqwest::Response, UpdateError> {
    let response = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Err(UpdateError::Cancelled),
        r = request.send() => r.map_err(|e| UpdateError::Network(e.to_string()))?,
    };
    if !is_allowed_url(response.url().as_str()) {
        return Err(UpdateError::Network(format!("refused redirect URL {}", response.url())));
    }
    Ok(response)
}

/// GitHub answers an exhausted rate limit with 403 or 429; both stop the check without retrying.
pub(crate) fn check_status(response: &reqwest::Response) -> Result<(), UpdateError> {
    let status = response.status();
    if status.is_success() {
        return Ok(());
    }
    let exhausted = response.headers().get("x-ratelimit-remaining").is_some_and(|value| value.as_bytes() == b"0");
    if matches!(status.as_u16(), 403 | 429) || exhausted {
        return Err(UpdateError::RateLimited);
    }
    Err(UpdateError::Network(format!("HTTP {}", status.as_u16())))
}

async fn read_capped(
    response: reqwest::Response,
    cap: usize,
    cancel: &CancellationToken,
) -> Result<Vec<u8>, UpdateError> {
    let too_large = || UpdateError::Network(format!("response larger than {cap} bytes"));
    if response.content_length().is_some_and(|len| len > cap as u64) {
        return Err(too_large());
    }
    let mut stream = response.bytes_stream();
    let mut bytes = Vec::new();
    loop {
        let next = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(UpdateError::Cancelled),
            chunk = stream.next() => chunk,
        };
        let Some(chunk) = next else { break };
        let chunk = chunk.map_err(|e| UpdateError::Network(e.to_string()))?;
        if bytes.len().saturating_add(chunk.len()) > cap {
            return Err(too_large());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_feed_url_follows_the_environment_value() {
        assert_eq!(feed_url_from(None).as_deref(), Some(DEFAULT_UPDATE_FEED_URL));
        assert_eq!(feed_url_from(Some("")), None);
        assert_eq!(feed_url_from(Some("  ")), None);
        assert_eq!(feed_url_from(Some(" http://127.0.0.1:9/r ")).as_deref(), Some("http://127.0.0.1:9/r"));
    }

    #[test]
    fn only_https_and_loopback_http_are_allowed() {
        for allowed in [
            DEFAULT_UPDATE_FEED_URL,
            "https://github.com/fang2hou/dito/releases/download/v1.0.0/Dito.dmg",
            "http://127.0.0.1:8080/x",
            "http://localhost/x",
            "http://[::1]:1/",
        ] {
            assert!(is_allowed_url(allowed), "{allowed}");
        }
        for refused in [
            "http://example.com/x",
            "http://localhost:80@evil.com/Dito.dmg",
            "https://user:pass@github.com/Dito.dmg",
            "https://user@github.com/Dito.dmg",
            "https://:pass@github.com/Dito.dmg",
            "https://?x",
            "https://",
            "https:///x",
            "https:github.com/x",
            "file:///etc/hosts",
            "https://a b",
            " https://github.com/x",
            "",
        ] {
            assert!(!is_allowed_url(refused), "{refused}");
        }
    }

    #[test]
    fn browser_urls_require_https_and_reject_loopback_http() {
        assert!(is_https_browser_url("https://github.com/fang2hou/dito/releases/tag/v1.0.0-alpha.2"));
        for refused in [
            "http://127.0.0.1:8080/releases",
            "http://localhost/releases",
            "http://[::1]:8080/releases",
            "http://example.com/releases",
            "https://user:pass@github.com/fang2hou/dito",
            "file:///etc/hosts",
            "",
        ] {
            assert!(!is_https_browser_url(refused), "{refused}");
        }
    }

    #[test]
    fn checksum_lines_match_the_asset_name_exactly() {
        let hex = "a".repeat(64);
        let text = format!("{}  Dito-v1-macos-arm64.dmg.part\n{hex}  Dito-v1-macos-arm64.dmg\n", "b".repeat(64));
        assert_eq!(checksum_for(&text, "Dito-v1-macos-arm64.dmg"), Some(hex.clone()));
        let binary = format!("{}  *Dito.dmg\n", hex.to_ascii_uppercase());
        assert_eq!(checksum_for(&binary, "Dito.dmg"), Some(hex));
        assert_eq!(checksum_for("short  Dito.dmg", "Dito.dmg"), None);
        assert_eq!(checksum_for(&text, "Other.dmg"), None);
    }
}
