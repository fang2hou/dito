//! Download manager against the mock file server.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use dito_core::config::{ConfigStore, HfEndpoint};
use dito_local::catalog::{FileSpec, ModelFormat, ModelKind, ModelSpec};
use dito_local::download::{DlError, Phase, Target, fetch};
use dito_local::{ModelManager, ModelState};
use dito_testkit::MockServer;
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

const HANG_GUARD: Duration = Duration::from_secs(60);

fn payload(n: usize) -> Vec<u8> {
    (0..n).map(|i| (i * 31 % 251) as u8).collect()
}

fn spec(id: &str, url: &str, data: &[u8], good_hash: bool) -> ModelSpec {
    let hash = if good_hash { hex::encode(Sha256::digest(data)) } else { "0".repeat(64) };
    ModelSpec {
        id: id.into(),
        name: id.into(),
        kind: ModelKind::Asr,
        text_capabilities: None,
        files: vec![FileSpec {
            name: "m.bin".into(),
            url: format!("{url}/files/{id}"),
            size: data.len() as u64,
            sha256: Some(hash),
        }],
        parameters_m: 1,
        quantization: dito_local::catalog::Quantization::Q8_0,
        memory_mb: 1,
        format: ModelFormat::SenseVoice { model: "f", tokens: "f" },
        language_focus: None,
        provenance: dito_local::catalog::ModelProvenance {
            publisher: "test",
            license: "MIT",
            source_url: "https://example.com/model",
            license_url: "https://example.com/license",
            notice: None,
        },
    }
}

struct Rig {
    srv: MockServer,
    mgr: ModelManager,
    cfg: Arc<ConfigStore>,
    dir: tempfile::TempDir,
}

async fn rig(models: &[(&str, usize, bool)]) -> Rig {
    let srv = MockServer::start().await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let cfg = Arc::new(ConfigStore::open(dir.path().join("config.toml")).unwrap());
    cfg.update(|c| c.models_dir = Some(dir.path().join("models"))).unwrap();
    let mut catalog = Vec::new();
    for (id, size, good) in models {
        let data = payload(*size);
        srv.add_file(id, data.clone());
        catalog.push(spec(id, &srv.url, &data, *good));
    }
    let mgr = ModelManager::with_catalog(catalog, cfg.clone());
    Rig { srv, mgr, cfg, dir }
}

/// The timeout only turns a hang into a failure.
async fn until(mgr: &ModelManager, id: &str, pred: impl Fn(&ModelState) -> bool) -> ModelState {
    let mut rx = mgr.subscribe();
    tokio::time::timeout(HANG_GUARD, async {
        loop {
            let s = rx.borrow_and_update().get(id).cloned().unwrap_or(ModelState::NotInstalled);
            if pred(&s) {
                return s;
            }
            rx.changed().await.unwrap();
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out; state now {:?}", mgr.state(id)))
}

/// The UI calls `start_download` from a thread with no tokio runtime; the manager must spawn on the handle it
/// captured at construction.
#[test]
fn start_download_works_without_an_ambient_runtime() {
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    let r = rt.block_on(rig(&[("a", 10_000, true)]));
    r.mgr.start_download("a").unwrap();
    rt.block_on(until(&r.mgr, "a", |s| *s == ModelState::Installed));
}

#[tokio::test]
async fn downloads_verifies_and_marks_installed() {
    let r = rig(&[("a", 200_000, true)]).await;
    assert_eq!(r.mgr.state("a"), ModelState::NotInstalled);
    r.mgr.start_download("a").unwrap();
    until(&r.mgr, "a", |s| *s == ModelState::Installed).await;
    let file = r.mgr.model_dir("a").join("m.bin");
    assert_eq!(std::fs::read(&file).unwrap(), payload(200_000));
    assert!(!r.mgr.model_dir("a").join("m.bin.part").exists());
    assert_eq!(r.mgr.storage().used_bytes, 200_000);
}

#[tokio::test]
async fn managers_sharing_a_directory_download_each_file_only_once() {
    let r = rig(&[("shared", 200_000, true)]).await;
    let other = ModelManager::with_catalog(r.mgr.catalog().to_vec(), r.cfg.clone());
    r.mgr.start_download("shared").unwrap();
    other.start_download("shared").unwrap();
    until(&r.mgr, "shared", |s| *s == ModelState::Installed).await;
    until(&other, "shared", |s| *s == ModelState::Installed).await;
    assert_eq!(r.srv.requests().iter().filter(|request| request.path == "files/shared").count(), 1);
}

#[tokio::test]
async fn a_cut_connection_fails_then_resumes_from_the_partial_bytes() {
    let r = rig(&[("a", 300_000, true)]).await;
    r.srv.behavior(|b| b.cut_download_after = Some(100_000));
    r.mgr.start_download("a").unwrap();
    let failed = until(&r.mgr, "a", |s| matches!(s, ModelState::Failed { .. })).await;
    let ModelState::Failed { error, done, total } = failed else { unreachable!() };
    assert!(matches!(error, DlError::Network(_)), "{error}");
    assert_eq!(total, 300_000);
    assert!((100_000 - 16 * 1024..=100_000).contains(&done), "partial bytes kept: {done}");

    r.mgr.start_download("a").unwrap();
    let ModelState::Downloading { done: kept, .. } = r.mgr.state("a") else { panic!("a retry shows at once") };
    assert_eq!(kept, done);
    until(&r.mgr, "a", |s| *s == ModelState::Installed).await;
    let ranged = r
        .srv
        .requests()
        .iter()
        .filter(|q| q.path == "files/a")
        .any(|q| q.headers.iter().any(|(k, v)| k == "range" && v.starts_with("bytes=") && v != "bytes=0-"));
    assert!(ranged, "second attempt must send a Range header");
    assert_eq!(std::fs::read(r.mgr.model_dir("a").join("m.bin")).unwrap(), payload(300_000));
}

#[tokio::test]
async fn checksum_mismatch_discards_the_file_and_reports_failure() {
    let r = rig(&[("bad", 50_000, false)]).await;
    r.mgr.start_download("bad").unwrap();
    let s = until(&r.mgr, "bad", |s| matches!(s, ModelState::Failed { .. })).await;
    let ModelState::Failed { error, .. } = s else { unreachable!() };
    assert_eq!(error, DlError::ChecksumMismatch);
    assert!(!r.mgr.model_dir("bad").join("m.bin").exists());
    assert!(!r.mgr.model_dir("bad").join("m.bin.part").exists());
}

#[tokio::test]
async fn pause_keeps_partial_data_and_resume_finishes() {
    let r = rig(&[("a", 400_000, true)]).await;
    r.srv.behavior(|b| b.download_chunk_delay = Duration::from_millis(20));
    r.mgr.start_download("a").unwrap();
    until(&r.mgr, "a", |s| matches!(s, ModelState::Downloading { done, .. } if *done > 0)).await;
    r.mgr.pause("a");
    let s = until(&r.mgr, "a", |s| matches!(s, ModelState::Paused { .. })).await;
    let ModelState::Paused { done, total } = s else { unreachable!() };
    assert!(done > 0 && done < total, "{done}/{total}");
    assert!(r.mgr.model_dir("a").join("m.bin.part").exists());

    r.srv.behavior(|b| b.download_chunk_delay = Duration::ZERO);
    r.mgr.start_download("a").unwrap();
    until(&r.mgr, "a", |s| *s == ModelState::Installed).await;
}

#[tokio::test]
async fn cancel_removes_partial_data() {
    let r = rig(&[("a", 400_000, true)]).await;
    r.srv.behavior(|b| b.download_chunk_delay = Duration::from_millis(20));
    r.mgr.start_download("a").unwrap();
    until(&r.mgr, "a", |s| matches!(s, ModelState::Downloading { done, .. } if *done > 0)).await;
    r.mgr.cancel("a");
    until(&r.mgr, "a", |s| *s == ModelState::NotInstalled).await;
    assert!(!r.mgr.model_dir("a").join("m.bin.part").exists());
}

/// Pause then cancel must discard the bytes: `cancel` has to clear the `paused` flag, or the exit path keeps the file
/// as if the download were only paused.
#[tokio::test]
async fn cancel_after_pause_discards_the_partial_file() {
    let r = rig(&[("a", 400_000, true)]).await;
    r.srv.behavior(|b| b.download_chunk_delay = Duration::from_millis(20));
    r.mgr.start_download("a").unwrap();
    until(&r.mgr, "a", |s| matches!(s, ModelState::Downloading { done, .. } if *done > 0)).await;
    r.mgr.pause("a");
    until(&r.mgr, "a", |s| matches!(s, ModelState::Paused { .. })).await;
    r.mgr.cancel("a");
    until(&r.mgr, "a", |s| *s == ModelState::NotInstalled).await;
    assert!(!r.mgr.model_dir("a").join("m.bin.part").exists());
    r.srv.behavior(|b| b.download_chunk_delay = Duration::ZERO);
    r.mgr.start_download("a").unwrap();
    until(&r.mgr, "a", |s| *s == ModelState::Installed).await;
}

fn install_on_disk(mgr: &ModelManager, id: &str, size: usize) {
    std::fs::create_dir_all(mgr.model_dir(id)).unwrap();
    std::fs::write(mgr.model_dir(id).join("m.bin"), payload(size)).unwrap();
    mgr.refresh();
}

#[tokio::test]
async fn delete_removes_the_model_and_a_fresh_manager_sees_the_disk() {
    let r = rig(&[("a", 10_000, true)]).await;
    install_on_disk(&r.mgr, "a", 10_000);
    let again = ModelManager::with_catalog(r.mgr.catalog().to_vec(), r.cfg.clone());
    assert_eq!(again.state("a"), ModelState::Installed);
    r.mgr.delete("a").unwrap();
    assert_eq!(r.mgr.state("a"), ModelState::NotInstalled);
    assert!(!r.mgr.model_dir("a").exists());
}

/// A model of two files, of which the second takes long enough to be cancelled.
async fn rig_with_two_files() -> (Rig, ModelManager) {
    let r = rig(&[("a", 60_000, true), ("b", 400_000, true)]).await;
    let mut spec = r.mgr.catalog()[0].clone();
    spec.files.push(FileSpec { name: "n.bin".into(), ..r.mgr.catalog()[1].files[0].clone() });
    r.srv.behavior(|b| b.download_chunk_delay = Duration::from_millis(40));
    let mgr = ModelManager::with_catalog(vec![spec], r.cfg.clone());
    (r, mgr)
}

fn files_in(dir: &std::path::Path) -> Vec<String> {
    let mut names: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name != ".download.lock")
        .collect();
    names.sort();
    names
}

#[tokio::test]
async fn cancel_during_the_second_file_also_removes_the_finished_first_one() {
    let (_r, mgr) = rig_with_two_files().await;
    let in_second_file = |s: &ModelState| matches!(s, ModelState::Downloading { done, .. } if *done > 60_000);
    mgr.start_download("a").unwrap();
    until(&mgr, "a", in_second_file).await;
    assert_eq!(files_in(&mgr.model_dir("a")), ["m.bin", "n.bin.part"]);
    std::fs::write(mgr.model_dir("a").join("notes.txt"), "the user's file").unwrap();
    mgr.cancel("a");
    until(&mgr, "a", |s| !s.is_active()).await;
    assert_eq!(mgr.state("a"), ModelState::NotInstalled);
    assert_eq!(files_in(&mgr.model_dir("a")), ["notes.txt"]);
    assert_eq!(mgr.storage().used_bytes, 0);
}

#[tokio::test]
async fn cancel_of_a_paused_download_removes_its_finished_files_too() {
    let (r, mgr) = rig_with_two_files().await;
    mgr.start_download("a").unwrap();
    until(&mgr, "a", |s| matches!(s, ModelState::Downloading { done, .. } if *done > 60_000)).await;
    mgr.pause("a");
    until(&mgr, "a", |s| matches!(s, ModelState::Paused { .. })).await;
    // A fresh manager has no job, as after a restart of the app.
    let again = ModelManager::with_catalog(mgr.catalog().to_vec(), r.cfg.clone());
    assert!(matches!(again.state("a"), ModelState::Paused { done, .. } if done > 60_000));
    again.cancel("a");
    assert_eq!(again.state("a"), ModelState::NotInstalled);
    assert!(files_in(&again.model_dir("a")).is_empty());
}

#[tokio::test]
async fn cancel_in_another_instance_keeps_the_files_of_a_running_and_of_a_finished_download() {
    let (r, mgr) = rig_with_two_files().await;
    let waiting = ModelManager::with_catalog(mgr.catalog().to_vec(), r.cfg.clone());
    mgr.start_download("a").unwrap();
    until(&mgr, "a", |s| matches!(s, ModelState::Downloading { done, .. } if *done > 60_000)).await;
    waiting.start_download("a").unwrap();
    // An instance that waits for its turn does not know the bytes of the other one until the cancel reads the disk.
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(matches!(waiting.state("a"), ModelState::Downloading { done: 0, .. }));
    waiting.cancel("a");
    until(&waiting, "a", |s| matches!(s, ModelState::Paused { .. })).await;
    assert_eq!(files_in(&mgr.model_dir("a")), ["m.bin", "n.bin.part"]);

    waiting.cancel("a");
    assert_eq!(files_in(&mgr.model_dir("a")), ["m.bin", "n.bin.part"], "a paused row leaves a running download alone");

    r.srv.behavior(|b| b.download_chunk_delay = Duration::ZERO);
    until(&mgr, "a", |s| *s == ModelState::Installed).await;
    assert!(matches!(waiting.state("a"), ModelState::Paused { .. }));
    waiting.cancel("a");
    assert_eq!(waiting.state("a"), ModelState::Installed);
    assert_eq!(files_in(&mgr.model_dir("a")), ["m.bin", "n.bin"]);
}

#[tokio::test]
async fn changing_the_folder_moves_models_and_updates_config() {
    let r = rig(&[("a", 10_000, true)]).await;
    install_on_disk(&r.mgr, "a", 10_000);
    let new_dir = r.dir.path().join("elsewhere");
    r.mgr.change_dir(&new_dir).unwrap();
    assert_eq!(r.cfg.get().models_dir.as_deref(), Some(new_dir.as_path()));
    assert!(new_dir.join("a").join("m.bin").exists());
    assert_eq!(r.mgr.state("a"), ModelState::Installed);
}

#[tokio::test]
async fn missing_file_on_the_server_fails_with_http_404() {
    let r = rig(&[("a", 1_000, true)]).await;
    let mut cat = r.mgr.catalog().to_vec();
    cat[0].files[0].url = format!("{}/files/nope", r.srv.url);
    let mgr = ModelManager::with_catalog(cat, r.cfg.clone());
    mgr.start_download("a").unwrap();
    let s = until(&mgr, "a", |s| matches!(s, ModelState::Failed { .. })).await;
    let ModelState::Failed { error, .. } = s else { unreachable!() };
    assert_eq!(error, DlError::Http(404));
}

struct FetchFixture {
    _rig: Rig,
    url: String,
    sha: String,
    part: PathBuf,
    dest: PathBuf,
}

impl FetchFixture {
    async fn new() -> Self {
        let r = rig(&[("a", 100_000, true)]).await;
        let dir = r.mgr.model_dir("a");
        std::fs::create_dir_all(&dir).unwrap();
        let file = &r.mgr.catalog()[0].files[0];
        Self {
            url: file.url.clone(),
            sha: file.sha256.clone().unwrap(),
            part: dir.join("m.bin.part"),
            dest: dir.join("m.bin"),
            _rig: r,
        }
    }

    fn target(&self) -> Target<'_> {
        Target { url: &self.url, part: &self.part, dest: &self.dest, size: 100_000, sha256: Some(&self.sha) }
    }
}

#[tokio::test]
async fn fetch_announces_verifying_before_the_rename() {
    let fx = FetchFixture::new().await;
    let mut saw_verifying = false;
    let mut on_progress = |p: Phase| saw_verifying |= matches!(p, Phase::Verifying);
    fetch(&reqwest::Client::new(), &fx.target(), &CancellationToken::new(), &mut on_progress).await.unwrap();
    assert!(saw_verifying);
    assert_eq!(std::fs::metadata(&fx.dest).unwrap().len(), 100_000);
}

#[tokio::test]
async fn cancelling_during_verification_keeps_the_completed_bytes() {
    let fx = FetchFixture::new().await;
    std::fs::write(&fx.part, payload(100_000)).unwrap();
    let cancel = CancellationToken::new();
    cancel.cancel();
    let mut saw_verifying = false;
    let mut on_progress = |p: Phase| saw_verifying |= matches!(p, Phase::Verifying);
    let err = fetch(&reqwest::Client::new(), &fx.target(), &cancel, &mut on_progress).await.unwrap_err();
    assert!(matches!(err, DlError::Cancelled), "{err:?}");
    assert!(saw_verifying);
    assert_eq!(std::fs::metadata(&fx.part).unwrap().len(), 100_000);
    assert!(!fx.dest.exists());
}

#[tokio::test]
async fn remote_manifest_redirects_a_broken_bundled_url() {
    let r = rig(&[("a", 40_000, true)]).await;
    let manifest = serde_json::json!({
        "version": 1,
        "models": {
            "a": {
                "files": {
                    "m.bin": {
                        "urls": [format!("{}/files/a", r.srv.url)]
                    }
                }
            }
        }
    });
    r.srv.add_file("manifest.json", serde_json::to_vec(&manifest).unwrap());

    let mut cat = r.mgr.catalog().to_vec();
    cat[0].files[0].url = format!("{}/files/broken", r.srv.url);
    let mgr = ModelManager::with_manifest_url(cat, r.cfg.clone(), Some(format!("{}/files/manifest.json", r.srv.url)));

    mgr.start_download("a").unwrap();
    until(&mgr, "a", |s| *s == ModelState::Installed).await;
    assert_eq!(std::fs::read(mgr.model_dir("a").join("m.bin")).unwrap(), payload(40_000));
}

#[tokio::test]
async fn remote_manifest_falls_back_across_mirrors_and_recovers_from_size_mismatch() {
    let r = rig(&[("good", 50_000, true)]).await;
    r.srv.add_file("drifted", payload(50_288));
    let manifest = serde_json::json!({
        "version": 1,
        "models": {
            "good": {
                "files": {
                    "m.bin": {
                        "urls": [
                            format!("{}/files/missing", r.srv.url),
                            format!("{}/files/drifted", r.srv.url),
                            format!("{}/files/good", r.srv.url)
                        ]
                    }
                }
            }
        }
    });
    r.srv.add_file("manifest.json", serde_json::to_vec(&manifest).unwrap());

    let mut cat = r.mgr.catalog().to_vec();
    cat[0].files[0].url = format!("{}/files/also-missing", r.srv.url);
    let mgr = ModelManager::with_manifest_url(cat, r.cfg.clone(), Some(format!("{}/files/manifest.json", r.srv.url)));

    mgr.start_download("good").unwrap();
    until(&mgr, "good", |s| *s == ModelState::Installed).await;
    assert_eq!(std::fs::read(mgr.model_dir("good").join("m.bin")).unwrap(), payload(50_000));
}

#[tokio::test]
async fn unavailable_manifest_falls_back_to_the_bundled_url() {
    let r = rig(&[("a", 30_000, true)]).await;
    let mgr = ModelManager::with_manifest_url(
        r.mgr.catalog().to_vec(),
        r.cfg.clone(),
        Some(format!("{}/files/no-such-manifest", r.srv.url)),
    );

    mgr.start_download("a").unwrap();
    until(&mgr, "a", |s| *s == ModelState::Installed).await;
    assert_eq!(std::fs::read(mgr.model_dir("a").join("m.bin")).unwrap(), payload(30_000));
}

#[tokio::test]
async fn remote_manifest_cannot_bypass_compiled_checksum() {
    let r = rig(&[("a", 20_000, true)]).await;
    let tampered: Vec<u8> = payload(20_000).into_iter().map(|b| b ^ 0x55).collect();
    r.srv.add_file("tampered", tampered);
    let manifest = serde_json::json!({
        "version": 1,
        "models": {
            "a": {
                "files": {
                    "m.bin": {
                        "urls": [format!("{}/files/tampered", r.srv.url)]
                    }
                }
            }
        }
    });
    r.srv.add_file("manifest.json", serde_json::to_vec(&manifest).unwrap());

    let mut cat = r.mgr.catalog().to_vec();
    cat[0].files[0].url = format!("{}/files/tampered", r.srv.url);
    let mgr = ModelManager::with_manifest_url(cat, r.cfg.clone(), Some(format!("{}/files/manifest.json", r.srv.url)));

    mgr.start_download("a").unwrap();
    let state = until(&mgr, "a", |s| matches!(s, ModelState::Failed { .. })).await;
    let ModelState::Failed { error, .. } = state else { unreachable!() };
    assert_eq!(error, DlError::ChecksumMismatch);
    assert!(!mgr.model_dir("a").join("m.bin").exists());
}

struct Mirrored {
    hf: Rig,
    mirror: MockServer,
    mgr: ModelManager,
}

impl Mirrored {
    /// `hf` stands in for Hugging Face and `mirror` for the user's endpoint; both can serve `id`, and the mirror
    /// serves nothing until a test adds the file.
    async fn new(id: &str, size: usize) -> Self {
        let hf = rig(&[(id, size, true)]).await;
        let mirror = MockServer::start().await.unwrap();
        let mgr = ModelManager::with_hf_origin(hf.mgr.catalog().to_vec(), hf.cfg.clone(), None, hf.srv.url.clone());
        let this = Self { hf, mirror, mgr };
        this.use_endpoint();
        this
    }

    fn use_endpoint(&self) {
        let endpoint = HfEndpoint::loopback_http_for_tests(&self.mirror.url).unwrap();
        self.hf.cfg.update(|c| c.hf_endpoint = Some(endpoint)).unwrap();
    }

    fn served(server: &MockServer, id: &str) -> Vec<dito_testkit::Recorded> {
        server.requests().into_iter().filter(|q| q.path == format!("files/{id}")).collect()
    }

    fn resumed_from(request: &dito_testkit::Recorded) -> Option<u64> {
        let (_, range) = request.headers.iter().find(|(k, _)| k == "range")?;
        range.strip_prefix("bytes=")?.trim_end_matches('-').parse().ok()
    }

    /// Whether any state the download passes through says it fell back, until it is installed or fails.
    fn watch_fall_back(&self, id: &str) -> tokio::task::JoinHandle<bool> {
        let (mut rx, id) = (self.mgr.subscribe(), id.to_owned());
        tokio::spawn(async move {
            let mut fell_back = false;
            loop {
                match rx.borrow_and_update().get(&id) {
                    Some(ModelState::Downloading { fell_back: f, .. } | ModelState::Verifying { fell_back: f, .. }) => {
                        fell_back |= *f;
                    }
                    Some(ModelState::Installed | ModelState::Failed { .. }) => return fell_back,
                    _ => {}
                }
                if rx.changed().await.is_err() {
                    return fell_back;
                }
            }
        })
    }
}

#[tokio::test]
async fn the_endpoint_serves_the_file_and_hugging_face_is_not_asked() {
    let m = Mirrored::new("a", 200_000).await;
    m.mirror.add_file("a", payload(200_000));
    m.mirror.behavior(|b| b.download_chunk_delay = Duration::from_millis(5));
    let watch = m.watch_fall_back("a");
    m.mgr.start_download("a").unwrap();
    until(&m.mgr, "a", |s| *s == ModelState::Installed).await;
    assert!(!watch.await.unwrap(), "no fallback was needed");
    assert_eq!(std::fs::read(m.mgr.model_dir("a").join("m.bin")).unwrap(), payload(200_000));
    assert_eq!(Mirrored::served(&m.mirror, "a").len(), 1);
    assert!(Mirrored::served(&m.hf.srv, "a").is_empty());
}

#[tokio::test]
async fn the_host_of_a_transfer_in_flight_ignores_a_later_change_of_the_endpoint() {
    let m = Mirrored::new("a", 400_000).await;
    m.mirror.add_file("a", payload(400_000));
    m.mirror.behavior(|b| b.download_chunk_delay = Duration::from_millis(20));
    let host = m.mirror.url.trim_start_matches("http://").to_owned();
    m.mgr.start_download("a").unwrap();
    let first = until(&m.mgr, "a", |s| matches!(s, ModelState::Downloading { done, .. } if *done > 0)).await;
    let ModelState::Downloading { custom_host, done: before, .. } = first else { unreachable!() };
    assert_eq!(custom_host.as_deref(), Some(host.as_str()));

    m.hf.cfg.update(|c| c.hf_endpoint = None).unwrap();
    let later =
        until(&m.mgr, "a", |s| matches!(s, ModelState::Downloading { done, .. } if *done > before + 32 * 1024)).await;
    let ModelState::Downloading { custom_host, .. } = later else { unreachable!() };
    assert_eq!(custom_host.as_deref(), Some(host.as_str()), "the bytes still come from the endpoint");
    m.mirror.behavior(|b| b.download_chunk_delay = Duration::ZERO);
    until(&m.mgr, "a", |s| *s == ModelState::Installed).await;
    assert!(Mirrored::served(&m.hf.srv, "a").is_empty());
}

#[tokio::test]
async fn without_an_endpoint_only_hugging_face_is_asked() {
    let m = Mirrored::new("a", 50_000).await;
    m.hf.cfg.update(|c| c.hf_endpoint = None).unwrap();
    m.mirror.add_file("a", payload(50_000));
    m.mgr.start_download("a").unwrap();
    until(&m.mgr, "a", |s| *s == ModelState::Installed).await;
    assert!(m.mirror.requests().is_empty());
    assert_eq!(Mirrored::served(&m.hf.srv, "a").len(), 1);
}

#[tokio::test]
async fn a_failing_endpoint_falls_back_to_hugging_face_and_says_so() {
    let m = Mirrored::new("a", 300_000).await;
    m.mirror.add_file("a", payload(300_000));
    m.mirror.behavior(|b| b.cut_download_after = Some(0));
    m.hf.srv.behavior(|b| b.download_chunk_delay = Duration::from_millis(10));
    let watch = m.watch_fall_back("a");
    m.mgr.start_download("a").unwrap();
    let state =
        until(&m.mgr, "a", |s| matches!(s, ModelState::Downloading { fell_back: true, done, .. } if *done > 0)).await;
    assert!(matches!(state, ModelState::Downloading { fell_back: true, .. }));
    m.hf.srv.behavior(|b| b.download_chunk_delay = Duration::ZERO);
    until(&m.mgr, "a", |s| *s == ModelState::Installed).await;
    assert!(watch.await.unwrap());
    assert_eq!(std::fs::read(m.mgr.model_dir("a").join("m.bin")).unwrap(), payload(300_000));
    assert_eq!(Mirrored::served(&m.mirror, "a").len(), 1, "the endpoint is tried first");
    assert_eq!(Mirrored::served(&m.hf.srv, "a").len(), 1);
    assert_eq!(m.mgr.state("a"), ModelState::Installed, "the flag ends with the download");
}

#[tokio::test]
async fn a_partial_from_the_endpoint_is_resumed_from_hugging_face_and_passes_the_checksum() {
    let m = Mirrored::new("a", 300_000).await;
    m.mirror.add_file("a", payload(300_000));
    m.mirror.behavior(|b| b.cut_download_after = Some(100_000));
    m.mgr.start_download("a").unwrap();
    until(&m.mgr, "a", |s| *s == ModelState::Installed).await;
    assert_eq!(std::fs::read(m.mgr.model_dir("a").join("m.bin")).unwrap(), payload(300_000));
    let from_hf = Mirrored::served(&m.hf.srv, "a");
    let offset = from_hf.iter().find_map(Mirrored::resumed_from).expect("Hugging Face got a Range request");
    assert!((100_000 - 16 * 1024..=100_000).contains(&offset), "{offset}");
}

#[tokio::test]
async fn changing_the_endpoint_between_pause_and_resume_continues_the_same_partial_file() {
    let m = Mirrored::new("a", 400_000).await;
    m.hf.cfg.update(|c| c.hf_endpoint = None).unwrap();
    m.hf.srv.behavior(|b| b.download_chunk_delay = Duration::from_millis(20));
    m.mgr.start_download("a").unwrap();
    until(&m.mgr, "a", |s| matches!(s, ModelState::Downloading { done, .. } if *done > 0)).await;
    m.mgr.pause("a");
    let ModelState::Paused { done, .. } = until(&m.mgr, "a", |s| matches!(s, ModelState::Paused { .. })).await else {
        unreachable!()
    };
    assert!(m.mgr.model_dir("a").join("m.bin.part").exists());

    m.mirror.add_file("a", payload(400_000));
    m.use_endpoint();
    m.mgr.start_download("a").unwrap();
    until(&m.mgr, "a", |s| *s == ModelState::Installed).await;
    assert_eq!(std::fs::read(m.mgr.model_dir("a").join("m.bin")).unwrap(), payload(400_000));
    let offset = Mirrored::served(&m.mirror, "a").iter().find_map(Mirrored::resumed_from);
    assert_eq!(offset, Some(done), "the endpoint continues where Hugging Face stopped");
}

#[tokio::test]
async fn a_short_wrong_body_from_the_endpoint_does_not_poison_the_fallback() {
    let m = Mirrored::new("a", 300_000).await;
    m.mirror.add_file("a", b"<html>rate limited</html>".to_vec());
    m.mgr.start_download("a").unwrap();
    until(&m.mgr, "a", |s| *s == ModelState::Installed).await;
    assert_eq!(std::fs::read(m.mgr.model_dir("a").join("m.bin")).unwrap(), payload(300_000));
    let from_hf = Mirrored::served(&m.hf.srv, "a");
    assert_eq!(from_hf.len(), 1);
    assert_eq!(Mirrored::resumed_from(&from_hf[0]), None, "the wrong bytes are not a prefix to continue");
}

#[tokio::test]
async fn a_file_without_a_checksum_is_never_resumed_from_another_host() {
    let r = rig(&[("a", 100_000, true)]).await;
    let dir = r.mgr.model_dir("a");
    std::fs::create_dir_all(&dir).unwrap();
    let (part, dest) = (dir.join("m.bin.part"), dir.join("m.bin"));
    std::fs::write(&part, vec![0xEE; 30_000]).unwrap();
    let url = r.mgr.catalog()[0].files[0].url.clone();
    let target = Target { url: &url, part: &part, dest: &dest, size: 100_000, sha256: None };
    fetch(&reqwest::Client::new(), &target, &CancellationToken::new(), &mut |_| {}).await.unwrap();
    assert_eq!(std::fs::read(&dest).unwrap(), payload(100_000));
    let asked = r.srv.requests();
    assert!(asked.iter().all(|q| q.headers.iter().all(|(k, _)| k != "range")), "{asked:?}");
}

#[tokio::test]
async fn an_endpoint_that_failed_is_skipped_for_the_rest_of_the_model() {
    let m = Mirrored::new("a", 60_000).await;
    let mut spec = m.mgr.catalog()[0].clone();
    let second = payload(40_000);
    spec.files.push(FileSpec {
        name: "n.bin".into(),
        url: format!("{}/files/b", m.hf.srv.url),
        size: 40_000,
        sha256: Some(hex::encode(Sha256::digest(&second))),
    });
    for server in [&m.hf.srv, &m.mirror] {
        server.add_file("a", payload(60_000));
        server.add_file("b", second.clone());
    }
    m.mirror.behavior(|b| b.cut_download_after = Some(0));
    let mgr = ModelManager::with_hf_origin(vec![spec], m.hf.cfg.clone(), None, m.hf.srv.url.clone());
    mgr.start_download("a").unwrap();
    until(&mgr, "a", |s| *s == ModelState::Installed).await;
    assert_eq!(Mirrored::served(&m.mirror, "a").len(), 1);
    assert!(Mirrored::served(&m.mirror, "b").is_empty(), "the dead endpoint is not asked again");
    assert_eq!(Mirrored::served(&m.hf.srv, "b").len(), 1);
}
