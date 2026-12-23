//! Release check and download against a loopback server that serves the release manifest and its assets.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use futures_util::{StreamExt, stream};
use semver::Version;
use sha2::{Digest, Sha256};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

use super::*;
use crate::config::{Appearance, DisplayLanguage, UpdateChannel};

const ETAG_VALUE: &str = "\"manifest-v1\"";

#[derive(Default)]
struct Feed {
    base_url: Mutex<String>,
    status: Mutex<u16>,
    body: Mutex<String>,
    feed_requests: Mutex<Vec<HeaderMap>>,
    ranges: Mutex<Vec<Option<String>>>,
    dmg: Vec<u8>,
}

struct Fixture {
    url: String,
    feed: Arc<Feed>,
    dir: tempfile::TempDir,
    client: reqwest::Client,
}

impl Fixture {
    async fn start() -> Self {
        let dmg: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
        let feed = Arc::new(Feed { status: Mutex::new(200), dmg, ..Feed::default() });
        let app = Router::new()
            .route("/releases/v1.json", get(manifest))
            .route("/Dito-v9.0.0-macos-arm64.dmg", get(disk_image))
            .route("/silent.dmg", get(silent_disk_image))
            .route("/SHA256SUMS.txt", get(checksums))
            .route("/redirect-ok", get(redirect_ok))
            .route("/redirect-disallowed", get(redirect_disallowed))
            .route("/redirect-userinfo", get(redirect_userinfo))
            .route("/redirect-loop", get(redirect_loop))
            .with_state(feed.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        *feed.base_url.lock().unwrap() = url.clone();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        *feed.body.lock().unwrap() = manifest_json(&url);
        Self { url, feed, dir: tempfile::tempdir().unwrap(), client: updater_http_client().unwrap() }
    }

    fn feed_url(&self) -> String {
        format!("{}/releases/v1.json", self.url)
    }

    fn cache(&self) -> PathBuf {
        cache_path(self.dir.path())
    }

    fn dmg_sha256(&self) -> String {
        hex::encode(Sha256::digest(&self.feed.dmg))
    }

    async fn check(&self) -> Result<UpdateCheckOutcome, UpdateError> {
        let current = Version::parse("1.0.0").unwrap();
        let url = self.feed_url();
        check_for_update(
            &self.client,
            Some(&url),
            &self.cache(),
            &current,
            UpdateChannel::Stable,
            &CancellationToken::new(),
        )
        .await
    }
}

fn manifest_json(base: &str) -> String {
    serde_json::json!({
        "schema": 1,
        "generated_at": "2026-12-16T03:10:00Z",
        "unknown_field": { "ignored": true },
        "channels": {
            "stable": {
                "version": "9.0.0",
                "tag": "v9.0.0",
                "published_at": "2026-12-16T03:05:44Z",
                "html_url": "https://github.com/fang2hou/dito/releases/tag/v9.0.0",
                "notes": "- Faster\n- Smaller",
                "asset": {
                    "name": "Dito-v9.0.0-macos-arm64.dmg",
                    "url": format!("{base}/Dito-v9.0.0-macos-arm64.dmg"),
                    "size": 300000,
                    "sha256": null
                },
                "checksums_url": format!("{base}/SHA256SUMS.txt")
            },
            "beta": {
                "version": "10.0.0-beta.1",
                "tag": "v10.0.0-beta.1",
                "published_at": null,
                "html_url": "",
                "notes": "",
                "asset": { "name": "Dito-v10.0.0-beta.1-macos-arm64.dmg", "url": format!("{base}/beta.dmg"), "size": 1, "sha256": "b".repeat(64) },
                "checksums_url": null
            },
            "alpha": null
        }
    })
    .to_string()
}

async fn manifest(State(feed): State<Arc<Feed>>, headers: HeaderMap) -> Response {
    feed.feed_requests.lock().unwrap().push(headers.clone());
    let status = *feed.status.lock().unwrap();
    match status {
        429 => return StatusCode::TOO_MANY_REQUESTS.into_response(),
        403 => return (StatusCode::FORBIDDEN, [("x-ratelimit-remaining", "0")]).into_response(),
        200 => {}
        other => return StatusCode::from_u16(other).unwrap().into_response(),
    }
    if headers.get(header::IF_NONE_MATCH).is_some_and(|value| value == ETAG_VALUE) {
        return StatusCode::NOT_MODIFIED.into_response();
    }
    let body = feed.body.lock().unwrap().clone();
    ([(header::ETAG, ETAG_VALUE)], body).into_response()
}

async fn disk_image(State(feed): State<Arc<Feed>>, headers: HeaderMap) -> Response {
    let range = headers.get(header::RANGE).and_then(|value| value.to_str().ok()).map(str::to_owned);
    feed.ranges.lock().unwrap().push(range.clone());
    let start = range.as_deref().and_then(|r| r.strip_prefix("bytes=")?.strip_suffix('-')?.parse::<usize>().ok());
    match start {
        Some(start) if start >= feed.dmg.len() => StatusCode::RANGE_NOT_SATISFIABLE.into_response(),
        Some(start) => (StatusCode::PARTIAL_CONTENT, feed.dmg[start..].to_vec()).into_response(),
        None => feed.dmg.clone().into_response(),
    }
}

/// Sends the first 100,000 bytes, then keeps the connection open and sends nothing.
async fn silent_disk_image(State(feed): State<Arc<Feed>>) -> Body {
    let start = Bytes::copy_from_slice(&feed.dmg[..100_000]);
    Body::from_stream(stream::iter([Ok::<_, std::io::Error>(start)]).chain(stream::pending()))
}

async fn checksums(State(feed): State<Arc<Feed>>) -> String {
    let sha = hex::encode(Sha256::digest(&feed.dmg));
    format!("{}  Other.dmg\n{sha}  Dito-v9.0.0-macos-arm64.dmg\n", "0".repeat(64))
}

async fn redirect_ok(State(feed): State<Arc<Feed>>) -> Response {
    let target = format!("{}/Dito-v9.0.0-macos-arm64.dmg", feed.base_url.lock().unwrap());
    (StatusCode::FOUND, [(header::LOCATION, target)]).into_response()
}

async fn redirect_disallowed() -> Response {
    (StatusCode::FOUND, [(header::LOCATION, "http://example.com/Dito.dmg")]).into_response()
}

async fn redirect_userinfo(State(feed): State<Arc<Feed>>) -> Response {
    let base = feed.base_url.lock().unwrap().clone();
    let authority = base.strip_prefix("http://").unwrap();
    let target = format!("http://user@{authority}/Dito-v9.0.0-macos-arm64.dmg");
    (StatusCode::FOUND, [(header::LOCATION, target)]).into_response()
}

async fn redirect_loop(State(feed): State<Arc<Feed>>) -> Response {
    let target = format!("{}/redirect-loop", feed.base_url.lock().unwrap());
    (StatusCode::FOUND, [(header::LOCATION, target)]).into_response()
}

fn available(outcome: UpdateCheckOutcome) -> AvailableRelease {
    match outcome {
        UpdateCheckOutcome::Available(release) => *release,
        UpdateCheckOutcome::UpToDate => panic!("expected an update"),
    }
}

#[tokio::test]
async fn a_repeated_check_is_conditional_and_reuses_the_cached_manifest() {
    let f = Fixture::start().await;
    let first = available(f.check().await.unwrap());
    assert_eq!(
        (first.version.as_str(), first.notes_markdown.as_str()),
        ("9.0.0", "- Faster\n- Smaller"),
        "the stable channel skips the beta"
    );
    let cached = cache::load(&f.cache()).unwrap();
    assert_eq!((cached.etag.as_deref(), cached.feed_url.as_str()), (Some(ETAG_VALUE), f.feed_url().as_str()));

    let second = available(f.check().await.unwrap());
    assert_eq!(second, first);
    let requests = f.feed.feed_requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].get(header::USER_AGENT).unwrap(), &format!("Dito/{}", env!("CARGO_PKG_VERSION")));
    assert_eq!(requests[0].get(header::ACCEPT).unwrap(), "application/json");
    assert!(requests[0].get(header::IF_NONE_MATCH).is_none());
    assert_eq!(requests[1].get(header::IF_NONE_MATCH).unwrap(), ETAG_VALUE);
}

#[tokio::test]
async fn a_cache_for_another_feed_sends_no_etag() {
    let f = Fixture::start().await;
    f.check().await.unwrap();
    let mut other = cache::load(&f.cache()).unwrap();
    other.feed_url = "https://example.com/elsewhere".into();
    other.manifest.channels = ManifestChannels::default();
    cache::store(&f.cache(), &other).unwrap();
    available(f.check().await.unwrap());
    let requests = f.feed.feed_requests.lock().unwrap().clone();
    assert!(requests[1].get(header::IF_NONE_MATCH).is_none());
}

#[tokio::test]
async fn rate_limits_are_reported_and_leave_the_cache_alone() {
    let f = Fixture::start().await;
    f.check().await.unwrap();
    let before = std::fs::read(f.cache()).unwrap();
    for status in [429, 403] {
        *f.feed.status.lock().unwrap() = status;
        assert_eq!(f.check().await, Err(UpdateError::RateLimited), "HTTP {status}");
    }
    *f.feed.status.lock().unwrap() = 500;
    assert_eq!(f.check().await, Err(UpdateError::Network("HTTP 500".into())));
    assert_eq!(std::fs::read(f.cache()).unwrap(), before);
}

#[tokio::test]
async fn the_beta_channel_is_offered_the_beta_over_the_stable_release() {
    let f = Fixture::start().await;
    let url = f.feed_url();
    let current = Version::parse("1.0.0").unwrap();
    let outcome =
        check_for_update(&f.client, Some(&url), &f.cache(), &current, UpdateChannel::Beta, &CancellationToken::new())
            .await
            .unwrap();
    let release = available(outcome);
    assert_eq!((release.version.as_str(), release.channel), ("10.0.0-beta.1", UpdateChannel::Beta));
}

#[tokio::test]
async fn an_unknown_or_malformed_manifest_fails_the_check_and_leaves_the_cache_alone() {
    let f = Fixture::start().await;
    f.check().await.unwrap();
    let before = std::fs::read(f.cache()).unwrap();
    for body in [r#"{"schema": 2, "releases": []}"#, r#"{"schema": 1}"#, "[]", "not json"] {
        *f.feed.body.lock().unwrap() = body.into();
        std::fs::remove_file(f.cache()).unwrap();
        let result = f.check().await;
        assert!(matches!(&result, Err(UpdateError::Network(_))), "{body}: {result:?}");
        assert!(!f.cache().exists(), "{body}");
        std::fs::write(f.cache(), &before).unwrap();
    }
    *f.feed.body.lock().unwrap() = r#"{"schema": 2}"#.into();
    std::fs::remove_file(f.cache()).unwrap();
    let Err(UpdateError::Network(message)) = f.check().await else { panic!("expected a failed check") };
    assert!(message.contains("schema 2"), "{message}");
}

#[tokio::test]
async fn disabled_refused_and_cancelled_checks_send_nothing() {
    let f = Fixture::start().await;
    let current = Version::parse("1.0.0").unwrap();
    let cancel = CancellationToken::new();
    let alpha = UpdateChannel::Alpha;
    let disabled = check_for_update(&f.client, None, &f.cache(), &current, alpha, &cancel).await;
    assert_eq!(disabled, Err(UpdateError::Disabled));
    let plain = check_for_update(&f.client, Some("http://example.com/r"), &f.cache(), &current, alpha, &cancel).await;
    assert!(matches!(plain, Err(UpdateError::Network(_))));
    cancel.cancel();
    let url = f.feed_url();
    let cancelled = check_for_update(&f.client, Some(&url), &f.cache(), &current, alpha, &cancel).await;
    assert_eq!(cancelled, Err(UpdateError::Cancelled));
    assert!(f.feed.feed_requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn the_checksum_file_supplies_a_missing_digest() {
    let f = Fixture::start().await;
    let release = available(f.check().await.unwrap());
    assert_eq!(release.sha256, None);
    let cancel = CancellationToken::new();
    assert_eq!(resolve_sha256(&f.client, &release, &cancel).await.unwrap(), f.dmg_sha256());

    let digest = "f".repeat(64);
    let published = AvailableRelease { sha256: Some(digest.clone()), ..release.clone() };
    assert_eq!(resolve_sha256(&f.client, &published, &cancel).await.unwrap(), digest);
    let none = AvailableRelease { checksums_url: None, ..release };
    assert!(matches!(resolve_sha256(&f.client, &none, &cancel).await, Err(UpdateError::VerificationFailed(_))));
}

#[tokio::test]
async fn a_download_resumes_and_installs_only_after_its_checksum_matches() {
    let f = Fixture::start().await;
    let url = format!("{}/Dito-v9.0.0-macos-arm64.dmg", f.url);
    let dest = f.dir.path().join("downloads/Dito.dmg");
    std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
    std::fs::write(part_path(&dest), &f.feed.dmg[..100_000]).unwrap();
    let sha = f.dmg_sha256();
    let request = DownloadRequest { url: &url, sha256: &sha, size: Some(f.feed.dmg.len() as u64) };
    let mut reports = Vec::new();
    download_verified(&f.client, &request, &dest, &CancellationToken::new(), &mut |p| reports.push(p)).await.unwrap();
    assert_eq!(std::fs::read(&dest).unwrap(), f.feed.dmg);
    assert!(!part_path(&dest).exists());
    assert_eq!(f.feed.ranges.lock().unwrap().as_slice(), [Some("bytes=100000-".to_owned())]);
    let last = reports.last().unwrap();
    assert_eq!((last.done, last.total), (300_000, 300_000));

    download_verified(&f.client, &request, &dest, &CancellationToken::new(), &mut |_| {}).await.unwrap();
    assert_eq!(f.feed.ranges.lock().unwrap().len(), 1, "a verified file is not fetched again");
}

/// The clock is paused once the bytes are on disk, so the read timeout passes at once.
#[tokio::test]
async fn a_download_that_goes_silent_fails_and_keeps_its_partial_file() {
    let f = Fixture::start().await;
    let url = format!("{}/silent.dmg", f.url);
    let dest = f.dir.path().join("Dito.dmg");
    let part = part_path(&dest);
    let sha = f.dmg_sha256();
    let request = DownloadRequest { url: &url, sha256: &sha, size: Some(f.feed.dmg.len() as u64) };
    let cancel = CancellationToken::new();
    let mut ignore = |_| {};
    let download = download_verified(&f.client, &request, &dest, &cancel, &mut ignore);
    let silence = async {
        while std::fs::metadata(&part).map_or(0, |m| m.len()) < 100_000 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tokio::time::pause();
    };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(300), async { tokio::join!(download, silence) })
        .await
        .expect("the download ends by itself");
    assert!(matches!(result, Err(UpdateError::Network(_))), "{result:?}");
    assert_eq!(std::fs::metadata(&part).unwrap().len(), 100_000);
}

#[tokio::test]
async fn a_checksum_mismatch_leaves_nothing_behind() {
    let f = Fixture::start().await;
    let url = format!("{}/Dito-v9.0.0-macos-arm64.dmg", f.url);
    let dest = f.dir.path().join("Dito.dmg");
    let wrong = "0".repeat(64);
    let request = DownloadRequest { url: &url, sha256: &wrong, size: None };
    let result = download_verified(&f.client, &request, &dest, &CancellationToken::new(), &mut |_| {}).await;
    assert!(matches!(result, Err(UpdateError::VerificationFailed(_))), "{result:?}");
    assert!(!dest.exists() && !part_path(&dest).exists());

    let cancel = CancellationToken::new();
    cancel.cancel();
    let sha = f.dmg_sha256();
    let request = DownloadRequest { url: &url, sha256: &sha, size: None };
    let cancelled = download_verified(&f.client, &request, &dest, &cancel, &mut |_| {}).await;
    assert_eq!(cancelled, Err(UpdateError::Cancelled));
}

#[tokio::test]
async fn zero_advertised_size_downloads_and_verifies_without_enoent() {
    let f = Fixture::start().await;
    let url = format!("{}/Dito-v9.0.0-macos-arm64.dmg", f.url);
    let dest = f.dir.path().join("downloads/Dito.dmg");
    let sha = f.dmg_sha256();
    let request = DownloadRequest { url: &url, sha256: &sha, size: Some(0) };
    let mut reports = Vec::new();
    download_verified(&f.client, &request, &dest, &CancellationToken::new(), &mut |p| reports.push(p)).await.unwrap();
    assert_eq!(std::fs::read(&dest).unwrap(), f.feed.dmg);
    assert!(!part_path(&dest).exists());
    let last = reports.last().unwrap();
    assert_eq!((last.done, last.total), (300_000, 300_000));
}

#[tokio::test]
async fn redirects_are_validated_by_the_policy_and_response_guard() {
    let f = Fixture::start().await;
    let sha = f.dmg_sha256();
    let cancel = CancellationToken::new();

    let ok_url = format!("{}/redirect-ok", f.url);
    let dest = f.dir.path().join("ok/Dito.dmg");
    let ok_req = DownloadRequest { url: &ok_url, sha256: &sha, size: None };
    download_verified(&f.client, &ok_req, &dest, &cancel, &mut |_| {}).await.unwrap();
    assert_eq!(std::fs::read(&dest).unwrap(), f.feed.dmg);

    let bad_url = format!("{}/redirect-disallowed", f.url);
    let bad_dest = f.dir.path().join("bad/Dito.dmg");
    let bad_req = DownloadRequest { url: &bad_url, sha256: &sha, size: None };
    let refused = download_verified(&f.client, &bad_req, &bad_dest, &cancel, &mut |_| {}).await;
    assert!(matches!(refused, Err(UpdateError::Network(_))), "{refused:?}");
    assert!(!bad_dest.exists() && !part_path(&bad_dest).exists());

    let feed_refused = fetch_manifest(&f.client, Some(&bad_url), &f.cache(), &cancel).await;
    assert!(matches!(feed_refused, Err(UpdateError::Network(_))), "{feed_refused:?}");

    let loop_url = format!("{}/redirect-loop", f.url);
    let loop_refused = fetch_manifest(&f.client, Some(&loop_url), &f.cache(), &cancel).await;
    assert!(matches!(loop_refused, Err(UpdateError::Network(_))), "{loop_refused:?}");

    let plain_client = reqwest::Client::new();
    let userinfo_url = format!("{}/redirect-userinfo", f.url);
    let userinfo_dest = f.dir.path().join("userinfo/Dito.dmg");
    let userinfo_req = DownloadRequest { url: &userinfo_url, sha256: &sha, size: None };
    let guarded = download_verified(&plain_client, &userinfo_req, &userinfo_dest, &cancel, &mut |_| {}).await;
    assert!(matches!(guarded, Err(UpdateError::Network(_))), "{guarded:?}");
    assert!(!userinfo_dest.exists() && !part_path(&userinfo_dest).exists());
}

#[tokio::test]
async fn verifying_phase_fires_before_sha256_check() {
    let f = Fixture::start().await;
    let url = format!("{}/Dito-v9.0.0-macos-arm64.dmg", f.url);
    let dest = f.dir.path().join("phase/Dito.dmg");
    let wrong = "0".repeat(64);
    let request = DownloadRequest { url: &url, sha256: &wrong, size: Some(f.feed.dmg.len() as u64) };
    let events = Mutex::new(Vec::new());
    let result = download_verified_with_phase(
        &f.client,
        &request,
        &dest,
        &CancellationToken::new(),
        &mut |_| events.lock().unwrap().push("progress"),
        &mut || events.lock().unwrap().push("verifying"),
    )
    .await;
    assert!(matches!(result, Err(UpdateError::VerificationFailed(_))));
    let events = events.into_inner().unwrap();
    assert_eq!(events.last().copied(), Some("verifying"), "verifying fires before SHA-256 fails");
    assert_eq!(events.iter().filter(|&&e| e == "verifying").count(), 1);
}

#[test]
fn the_launch_payload_survives_json() {
    let payload = UpdaterLaunchPayload {
        release: select_latest_update(
            &Version::parse("1.0.0").unwrap(),
            &serde_json::from_str::<ReleaseManifest>(&manifest_json("https://example.com")).unwrap(),
            UpdateChannel::Beta,
        )
        .unwrap(),
        target_app: "/Applications/Dito.app".into(),
        main_pid: 4242,
        busy_file: "/tmp/updater_busy.json".into(),
        language: DisplayLanguage::Ja,
        appearance: Appearance::Dark,
        feed_url: Some(DEFAULT_UPDATE_FEED_URL.into()),
    };
    assert_eq!(UpdaterLaunchPayload::from_json(&payload.to_json()).unwrap(), payload);
}

#[test]
fn the_current_offer_round_trips_and_a_missing_file_reads_as_unknown() {
    let dir = tempfile::tempdir().unwrap();
    let path = offer_path(&dir.path().join("updater"));
    assert_eq!(read_current_offer(&path), None);
    let release = select_latest_update(
        &Version::parse("1.0.0").unwrap(),
        &serde_json::from_str::<ReleaseManifest>(&manifest_json("https://example.com")).unwrap(),
        UpdateChannel::Beta,
    )
    .unwrap();
    for offer in
        [CurrentOffer { publisher_pid: 42, release: Some(release) }, CurrentOffer { publisher_pid: 7, release: None }]
    {
        write_current_offer(&path, &offer).unwrap();
        assert_eq!(read_current_offer(&path), Some(offer));
    }
    std::fs::write(&path, br#"{"release": null}"#).unwrap();
    assert_eq!(read_current_offer(&path), None, "an offer without its publisher is unreadable");
    std::fs::write(&path, b"{ torn").unwrap();
    assert_eq!(read_current_offer(&path), None);
}

#[test]
fn an_offer_from_a_build_before_markdown_notes_still_reads() {
    let dir = tempfile::tempdir().unwrap();
    let path = offer_path(dir.path());
    let legacy = r#"{"publisher_pid": 42, "release": {
        "version": "1.0.1", "tag": "v1.0.1", "channel": "stable",
        "html_url": "https://github.com/fang2hou/dito/releases/tag/v1.0.1", "published_at": null,
        "notes": ["Faster startup", "Fixed the HUD"],
        "asset_name": "Dito-v1.0.1-macos-arm64.dmg", "asset_url": "https://example.com/v1.0.1.dmg",
        "asset_size": 42, "sha256": null, "checksums_url": "https://example.com/SHA256SUMS.txt"}}"#;
    std::fs::write(&path, legacy).unwrap();
    let release = read_current_offer(&path).and_then(|offer| offer.release).expect("the legacy offer reads");
    assert_eq!((release.version.as_str(), release.notes_markdown.as_str()), ("1.0.1", ""));
}
