//! Background release checks, standalone helper launching, and the live busy marker that keeps `dito-updater` from
//! quitting Dito mid-recording (ADR-0008, ADR-0010, ADR-0014).

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dito_core::config::{ConfigStore, UpdateChannel};
use dito_core::controller::{DictationHandle, HudState};
use dito_core::transcription::{SessionState, TranscriptionHandle, TranscriptionStatus};
use dito_core::updater::{
    AvailableRelease, CurrentOffer, ReleaseManifest, UpdateError, UpdaterLaunchPayload, cache, cache_path,
    current_version, default_feed_url, fetch_manifest, just_updated_path, offer_path, select_latest_update,
    take_just_updated, updater_http_client, write_atomically, write_current_offer,
};
use dito_platform::updater::{
    HELPER_APP_NAME, HELPER_EXECUTABLE, HelperInstance, activate_app, busy_path, clear_busy_state,
    current_app_bundle_path, helper_language_args, helper_lock_path, remove_helper_copies, running_helper,
    spawn_detached_updater, write_busy_state,
};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

/// Refresh cadence while recording or transcribing, well below `BUSY_STALE_AFTER` (60 s).
const BUSY_HEARTBEAT: Duration = Duration::from_secs(20);
const DEV_BIN_DIR_ENV: &str = "DITO_DEV_BIN_DIR";

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum UpdateSnapshot {
    #[default]
    Idle,
    Checking,
    UpToDate,
    Available(Box<AvailableRelease>),
    Error(UpdateError),
}

impl UpdateSnapshot {
    pub fn available(&self) -> Option<&AvailableRelease> {
        match self {
            Self::Available(release) => Some(release),
            Self::Idle | Self::Checking | Self::UpToDate | Self::Error(_) => None,
        }
    }

    pub fn is_available(&self) -> bool {
        self.available().is_some()
    }
}

#[derive(Default)]
struct UpdaterInner {
    next_check_id: u64,
    in_flight: Option<(u64, CancellationToken)>,
    last_manifest: Option<ReleaseManifest>,
    /// The channel changed while a check was in flight; a silent failure of that check still applies it.
    channel_changed_in_flight: bool,
}

pub struct UpdaterService {
    data_dir: PathBuf,
    cfg: Arc<ConfigStore>,
    rt: tokio::runtime::Handle,
    tx: watch::Sender<UpdateSnapshot>,
    /// Single synchronization boundary shared by check starts, check commits, and preference refreshes so
    /// the update channel is always read and published atomically with `in_flight` and `last_manifest`.
    state: Mutex<UpdaterInner>,
    busy_stop: CancellationToken,
    /// Serializes busy-file writes with quit cleanup (`true` once stopped) so a late write can never recreate the file.
    busy_stopped: Arc<Mutex<bool>>,
    /// The helper finished an update to this build right before this launch; About confirms it until dismissed.
    just_updated: AtomicBool,
}

impl UpdaterService {
    pub fn new(data_dir: PathBuf, cfg: Arc<ConfigStore>, rt: tokio::runtime::Handle) -> Arc<Self> {
        // An offer recorded by an earlier run is no longer this run's choice: an unstarted helper it left closes on
        // its next activation, while one that already started keeps its release.
        let (tx, _) = watch::channel(UpdateSnapshot::Idle);
        let service = Arc::new(Self {
            data_dir,
            cfg,
            rt,
            tx,
            state: Mutex::new(UpdaterInner::default()),
            busy_stop: CancellationToken::new(),
            busy_stopped: Arc::new(Mutex::new(false)),
            just_updated: AtomicBool::new(false),
        });
        let _ = service.record_offer(None);
        service
    }

    pub fn subscribe(&self) -> watch::Receiver<UpdateSnapshot> {
        self.tx.subscribe()
    }

    pub fn snapshot(&self) -> UpdateSnapshot {
        self.tx.borrow().clone()
    }

    pub fn busy_path(&self) -> PathBuf {
        busy_path(&self.data_dir)
    }

    /// Stops the busy tracker and removes `updater_busy.json` under the write gate so no in-flight task recreates it.
    pub fn clear_busy_marker(&self) {
        self.busy_stop.cancel();
        let mut stopped = self.busy_stopped.lock().unwrap_or_else(|e| e.into_inner());
        *stopped = true;
        clear_busy_state(&self.busy_path());
    }

    /// Silent background check at launch (ADR-0014): never opens a window and keeps transient network failures quiet.
    pub fn check_on_launch(self: &Arc<Self>) {
        if default_feed_url().is_none() {
            return;
        }
        self.run_check(true);
    }

    /// Explicit user-triggered check from Settings.
    pub fn check_now(self: &Arc<Self>) {
        self.dismiss_just_updated();
        self.run_check(false);
    }

    /// Consumes the helper's marker (ADR-0014): `true` once, on the first launch after an in-app update to this build.
    pub fn take_just_updated_marker(&self) -> bool {
        let path = just_updated_path(&self.work_dir());
        let taken = take_just_updated(&path, env!("CARGO_PKG_VERSION"), std::time::SystemTime::now()).is_some();
        if taken {
            tracing::info!(version = env!("CARGO_PKG_VERSION"), "launched after an in-app update");
            self.just_updated.store(true, Ordering::Relaxed);
        }
        taken
    }

    pub fn just_updated(&self) -> bool {
        self.just_updated.load(Ordering::Relaxed)
    }

    pub fn dismiss_just_updated(&self) {
        self.just_updated.store(false, Ordering::Relaxed);
    }

    fn run_check(self: &Arc<Self>, silent: bool) {
        let cancel = CancellationToken::new();
        let check_id = {
            let mut inner = self.state.lock().unwrap_or_else(|e| e.into_inner());
            inner.next_check_id = inner.next_check_id.wrapping_add(1);
            let id = inner.next_check_id;
            if let Some((_, prev)) = inner.in_flight.replace((id, cancel.clone())) {
                prev.cancel();
            }
            if !silent {
                self.tx.send_replace(UpdateSnapshot::Checking);
            }
            id
        };

        let this = self.clone();
        let feed_url = default_feed_url();
        let cache_file = cache_path(&self.data_dir);

        self.rt.spawn(async move {
            let result = match updater_http_client() {
                Ok(client) => fetch_manifest(&client, feed_url.as_deref(), &cache_file, &cancel).await,
                Err(error) => Err(UpdateError::Network(error.to_string())),
            };
            this.commit_check_result(check_id, &cancel, result, silent);
        });
    }

    /// Commits a finished check under `self.state`, reading the live channel inside the lock so a channel change made
    /// while the check was in flight cannot be overwritten by a stale value.
    fn commit_check_result(
        &self,
        check_id: u64,
        cancel: &CancellationToken,
        result: Result<ReleaseManifest, UpdateError>,
        silent: bool,
    ) {
        let mut inner = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if cancel.is_cancelled() || inner.in_flight.as_ref().map(|(id, _)| *id) != Some(check_id) {
            return;
        }
        inner.in_flight = None;
        let channel_changed = std::mem::take(&mut inner.channel_changed_in_flight);

        match result {
            Ok(manifest) => {
                let next = match select_latest_update(&current_version(), &manifest, self.channel()) {
                    Some(release) => {
                        tracing::info!(version = %release.version, "update available");
                        UpdateSnapshot::Available(Box::new(release))
                    }
                    None => UpdateSnapshot::UpToDate,
                };
                inner.last_manifest = Some(manifest);
                self.publish(next, silent);
            }
            Err(UpdateError::Cancelled) => {}
            Err(error) => {
                if silent {
                    tracing::debug!("background update check skipped: {error}");
                    if channel_changed {
                        self.reevaluate(&inner, true);
                    }
                } else {
                    tracing::warn!("update check failed: {error}");
                    self.tx.send_replace(UpdateSnapshot::Error(error));
                }
            }
        }
    }

    fn channel(&self) -> UpdateChannel {
        self.cfg.get().general.effective_update_channel(&current_version())
    }

    /// Saves `channel` only once the offer it selects is recorded, so Settings and an open helper never disagree. When
    /// the offer or the setting cannot be written, the saved channel stays as it was and Settings shows the error. A
    /// check in flight reads the saved channel on commit, or applies it to the last manifest when it fails silently.
    pub fn select_channel(&self, channel: UpdateChannel) -> Result<(), UpdateError> {
        let mut inner = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let next = self.evaluate(&inner, channel);
        let offer = match &next {
            Some(next) => Some(next.available().cloned()),
            None if inner.in_flight.is_none() => Some(self.snapshot().available().cloned()),
            None => None,
        };
        if let Some(offer) = offer
            && let Err(error) = self.record_offer(offer.as_ref())
        {
            let error = UpdateError::from(error);
            self.tx.send_replace(UpdateSnapshot::Error(error.clone()));
            return Err(error);
        }
        if let Err(error) = self.cfg.update(|c| c.general.update_channel = Some(channel)) {
            tracing::warn!("could not save the update channel: {error:#}");
            let _ = self.record_offer(self.snapshot().available());
            let error = UpdateError::Io(format!("{error:#}"));
            self.tx.send_replace(UpdateSnapshot::Error(error.clone()));
            return Err(error);
        }
        if inner.in_flight.is_some() {
            inner.channel_changed_in_flight = true;
        } else if let Some(next) = next {
            self.tx.send_replace(next);
        }
        Ok(())
    }

    /// The saved channel applied to the last manifest of this feed.
    fn reevaluate(&self, inner: &UpdaterInner, silent: bool) {
        if let Some(next) = self.evaluate(inner, self.channel()) {
            self.publish(next, silent);
        }
    }

    /// What `channel` offers from the last manifest of this feed, from memory or the disk cache. Without a manifest an
    /// offer the channel does not accept is dropped; `None` keeps the snapshot as it is.
    fn evaluate(&self, inner: &UpdaterInner, channel: UpdateChannel) -> Option<UpdateSnapshot> {
        let disk_manifest = if inner.last_manifest.is_none() {
            default_feed_url().and_then(|feed_url| {
                cache::load(&cache_path(&self.data_dir)).filter(|c| c.feed_url == feed_url).map(|c| c.manifest)
            })
        } else {
            None
        };
        if let Some(manifest) = inner.last_manifest.as_ref().or(disk_manifest.as_ref()) {
            return Some(match select_latest_update(&current_version(), manifest, channel) {
                Some(release) => UpdateSnapshot::Available(Box::new(release)),
                None => UpdateSnapshot::UpToDate,
            });
        }
        let current = self.tx.borrow();
        current.available().is_some_and(|release| !channel.accepts(release.channel)).then_some(UpdateSnapshot::Idle)
    }

    /// Publishes a check result after recording its offer for an open helper to follow. When the record cannot be
    /// written, Settings and the helper would disagree, so the result counts as a failed check: an explicit one shows
    /// the error and a silent one leaves the snapshot as it was.
    fn publish(&self, next: UpdateSnapshot, silent: bool) {
        if let Err(error) = self.record_offer(next.available()) {
            if !silent {
                self.tx.send_replace(UpdateSnapshot::Error(error.into()));
            }
            return;
        }
        self.tx.send_replace(next);
    }

    /// Records this run as the publisher, so a helper another Dito run opened never acts on it. Called with `None` at
    /// startup: an unstarted helper left by an earlier run then closes on its next activation.
    fn record_offer(&self, release: Option<&AvailableRelease>) -> std::io::Result<()> {
        let path = offer_path(&self.work_dir());
        let offer = CurrentOffer { publisher_pid: std::process::id(), release: release.cloned() };
        write_current_offer(&path, &offer)
            .inspect_err(|error| tracing::warn!(path = %path.display(), "could not record the update offer: {error}"))
    }

    fn work_dir(&self) -> PathBuf {
        self.data_dir.join("updater")
    }

    /// Launches `Contents/Helpers/Dito Updater.app` detached from the app bundle, or focuses an already-open helper window.
    pub fn open_updater(&self) {
        let Some(release) = self.snapshot().available().cloned() else {
            return;
        };
        let work_dir = self.work_dir();
        // An open helper re-reads the current offer when it becomes active, so focusing it is enough.
        match running_helper(&helper_lock_path(&work_dir)) {
            Ok(HelperInstance::NotRunning) => {}
            Ok(HelperInstance::Running(pid)) => {
                if !activate_app(pid) {
                    tracing::warn!(pid, "could not bring the open updater to the front");
                }
                return;
            }
            Err(error) => {
                tracing::warn!("could not check for an open updater: {error}");
                return;
            }
        }

        if let Err(error) = remove_helper_copies(&work_dir) {
            tracing::warn!("could not remove earlier updater copies: {error}");
        }

        let bundle = current_app_bundle_path();
        let exe = std::env::current_exe().ok();
        let dev_bin_dir =
            cfg!(debug_assertions).then(|| std::env::var_os(DEV_BIN_DIR_ENV).map(PathBuf::from)).flatten();
        let Some(helper_src) = locate_helper(bundle.as_deref(), exe.as_deref(), dev_bin_dir.as_deref()) else {
            tracing::warn!("could not locate standalone updater helper ({HELPER_APP_NAME})");
            return;
        };

        let target_app = bundle.or(exe).unwrap_or_default();
        let cfg = self.cfg.get();
        let payload = UpdaterLaunchPayload {
            release,
            target_app,
            main_pid: std::process::id(),
            busy_file: self.busy_path(),
            language: cfg.general.display_language,
            appearance: cfg.general.appearance,
            feed_url: default_feed_url(),
        };
        let payload_path = next_payload_path(&work_dir);
        if let Err(error) = write_atomically(&payload_path, payload.to_json().as_bytes()) {
            tracing::warn!(path = %payload_path.display(), "could not write updater launch payload: {error}");
            return;
        }

        let mut args = vec![OsString::from("--payload"), payload_path.as_os_str().to_os_string()];
        args.extend(helper_language_args(cfg.general.display_language.resolve()));
        let log_path = work_dir.join("updater.log");
        match spawn_detached_updater(&helper_src, &work_dir, &args, &log_path) {
            Ok(pid) => {
                tracing::info!(pid, helper = %helper_src.display(), "launched standalone updater");
            }
            Err(error) => {
                let _ = std::fs::remove_file(&payload_path);
                tracing::warn!(helper = %helper_src.display(), "could not launch standalone updater: {error}");
            }
        }
    }

    /// Mirrors dictation and meeting transcription recording state into `updater_busy.json` with a persistent periodic
    /// heartbeat while busy so long meetings with frequent state updates never appear stale to the standalone updater.
    pub fn start_busy_tracker(&self, dictation: &DictationHandle, transcription: &TranscriptionHandle) {
        let hud_rx = dictation.hud();
        let session_rx = transcription.subscribe();
        let path = self.busy_path();
        let pid = std::process::id();
        let stop = self.busy_stop.clone();
        let stopped = self.busy_stopped.clone();

        self.rt.spawn(run_busy_tracker_loop(path, pid, BUSY_HEARTBEAT, hud_rx, session_rx, stop, stopped));
    }
}

fn write_busy_if_active(stopped: &Mutex<bool>, path: &Path, pid: u32, busy: bool) {
    let guard = stopped.lock().unwrap_or_else(|e| e.into_inner());
    if *guard {
        return;
    }
    if let Err(error) = write_busy_state(path, pid, busy) {
        tracing::debug!(path = %path.display(), "could not update busy marker: {error}");
    }
}

async fn run_busy_tracker_loop(
    path: PathBuf,
    pid: u32,
    heartbeat_period: Duration,
    mut hud_rx: watch::Receiver<HudState>,
    mut session_rx: watch::Receiver<TranscriptionStatus>,
    stop: CancellationToken,
    stopped: Arc<Mutex<bool>>,
) {
    let mut heartbeat = tokio::time::interval(heartbeat_period);
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    heartbeat.tick().await;

    let mut last_written: Option<bool> = None;
    loop {
        if stop.is_cancelled() {
            break;
        }
        let busy = is_busy(&hud_rx.borrow(), &session_rx.borrow().state);
        if last_written != Some(busy) {
            write_busy_if_active(&stopped, &path, pid, busy);
            if busy {
                heartbeat.reset();
            }
            last_written = Some(busy);
        }

        // Put shutdown and the persistent heartbeat ahead of state channels so continuous meeting updates cannot starve
        // the heartbeat refresh.
        tokio::select! {
            biased;
            _ = stop.cancelled() => break,
            _ = heartbeat.tick(), if busy => {
                write_busy_if_active(&stopped, &path, pid, true);
            }
            changed = hud_rx.changed() => {
                if changed.is_err() {
                    break;
                }
            }
            changed = session_rx.changed() => {
                if changed.is_err() {
                    break;
                }
            }
        }
    }
}

fn next_payload_path(work_dir: &Path) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let seq = NEXT.fetch_add(1, Ordering::Relaxed);
    work_dir.join(format!("payload-{}-{seq}.json", std::process::id()))
}

/// The helper app in the bundle, else a bare `dito-updater` beside the executable or in `DITO_DEV_BIN_DIR`
/// (unbundled debug runs).
fn locate_helper(app_bundle: Option<&Path>, current_exe: Option<&Path>, dev_bin_dir: Option<&Path>) -> Option<PathBuf> {
    if let Some(bundle) = app_bundle {
        let bundled = bundle.join("Contents/Helpers").join(HELPER_APP_NAME);
        if bundled.join("Contents/MacOS").join(HELPER_EXECUTABLE).is_file() {
            return Some(bundled);
        }
    }
    if let Some(sibling) = current_exe.and_then(|exe| exe.parent()).map(|dir| dir.join(HELPER_EXECUTABLE))
        && sibling.is_file()
    {
        return Some(sibling);
    }
    let dev_helper = dev_bin_dir?.join(HELPER_EXECUTABLE);
    dev_helper.is_file().then_some(dev_helper)
}

fn is_dictation_busy(state: &HudState) -> bool {
    matches!(
        state,
        HudState::Listening { .. }
            | HudState::Transcribing
            | HudState::Polishing
            | HudState::Thinking
            | HudState::Working
    )
}

fn is_transcription_busy(state: &SessionState) -> bool {
    matches!(state, SessionState::Starting | SessionState::Recording { .. } | SessionState::Finishing { .. })
}

fn is_busy(hud: &HudState, session: &SessionState) -> bool {
    is_dictation_busy(hud) || is_transcription_busy(session)
}

#[cfg(test)]
mod tests {
    use dito_core::config::RecordMode;
    use dito_core::store::Sources;
    use dito_core::updater::{MANIFEST_SCHEMA, ManifestAsset, ManifestChannels, ManifestRelease, read_current_offer};
    use dito_platform::updater::read_busy_state;

    use super::*;

    fn alpha_manifest(version: &str) -> ReleaseManifest {
        let tag = format!("v{version}");
        let alpha = ManifestRelease {
            version: version.to_owned(),
            tag: tag.clone(),
            published_at: None,
            html_url: format!("https://github.com/fang2hou/dito/releases/tag/{tag}"),
            notes: "- Item".into(),
            asset: ManifestAsset {
                name: format!("Dito-{tag}-macos-arm64.dmg"),
                url: format!("https://github.com/fang2hou/dito/releases/download/{tag}/Dito-{tag}-macos-arm64.dmg"),
                size: 1024,
                sha256: Some("a".repeat(64)),
            },
            checksums_url: None,
        };
        ReleaseManifest {
            schema: MANIFEST_SCHEMA,
            generated_at: None,
            channels: ManifestChannels { alpha: Some(alpha), ..ManifestChannels::default() },
        }
    }

    #[test]
    fn busy_state_tracks_active_dictation_and_transcription() {
        assert!(!is_busy(&HudState::Hidden, &SessionState::Idle));
        assert!(!is_busy(&HudState::Inserted, &SessionState::Idle));
        assert!(is_busy(&HudState::Listening { mode: RecordMode::Toggle }, &SessionState::Idle));
        assert!(is_busy(&HudState::Transcribing, &SessionState::Idle));
        assert!(is_busy(&HudState::Polishing, &SessionState::Idle));
        assert!(is_busy(&HudState::Hidden, &SessionState::Starting));
        assert!(is_busy(
            &HudState::Hidden,
            &SessionState::Recording {
                id: 1,
                started_ts: 1,
                sources: Sources::default(),
                recorded_ms: 0,
                segment_start: Some(1),
            }
        ));
        assert!(is_busy(&HudState::Hidden, &SessionState::Finishing { id: 1 }));
    }

    #[test]
    fn helper_lookup_prefers_the_bundled_app_and_falls_back_to_sibling_or_dev_dir() {
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("Dito.app");
        let bundled = app.join("Contents/Helpers/Dito Updater.app");
        let dev_dir = dir.path().join("target/debug");
        let dev_exe = dev_dir.join("dito");
        let dev_helper = dev_dir.join("dito-updater");
        std::fs::create_dir_all(&dev_dir).unwrap();
        std::fs::write(&dev_exe, b"").unwrap();
        std::fs::write(&dev_helper, b"").unwrap();

        assert_eq!(locate_helper(Some(&app), Some(&dev_exe), None), Some(dev_helper.clone()));
        assert_eq!(locate_helper(Some(&app), None, Some(&dev_dir)), Some(dev_helper.clone()));

        std::fs::create_dir_all(bundled.join("Contents/MacOS")).unwrap();
        assert_eq!(
            locate_helper(Some(&app), Some(&dev_exe), None),
            Some(dev_helper.clone()),
            "an app without its executable is skipped"
        );
        std::fs::write(bundled.join("Contents/MacOS/dito-updater"), b"").unwrap();
        assert_eq!(locate_helper(Some(&app), Some(&dev_exe), Some(&dev_dir)), Some(bundled));
        assert_eq!(locate_helper(None, Some(&dev_exe), None), Some(dev_helper));
        assert_eq!(locate_helper(None, None, None), None);
    }

    #[tokio::test]
    async fn busy_tracker_refreshes_heartbeat_under_rapid_updates_and_stops_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let path = busy_path(dir.path());
        let pid = std::process::id();
        let (hud_tx, hud_rx) = watch::channel(HudState::Hidden);
        let (session_tx, session_rx) = watch::channel(TranscriptionStatus::default());
        let stop = CancellationToken::new();
        let stopped = Arc::new(Mutex::new(false));

        let task = tokio::spawn(run_busy_tracker_loop(
            path.clone(),
            pid,
            Duration::from_millis(40),
            hud_rx,
            session_rx,
            stop.clone(),
            stopped.clone(),
        ));

        let mut rev = 1u64;
        session_tx
            .send(TranscriptionStatus {
                state: SessionState::Recording {
                    id: 1,
                    started_ts: 1,
                    sources: Sources::default(),
                    recorded_ms: 0,
                    segment_start: Some(1),
                },
                revision: rev,
                ..Default::default()
            })
            .unwrap();
        tokio::time::sleep(Duration::from_millis(15)).await;
        let first = read_busy_state(&path, pid).expect("busy marker written on recording start");
        assert!(first.recording);

        // Continuously push transcription revisions faster than the 40 ms heartbeat period.
        for _ in 0..12 {
            rev += 1;
            session_tx
                .send(TranscriptionStatus {
                    state: SessionState::Recording {
                        id: 1,
                        started_ts: 1,
                        sources: Sources::default(),
                        recorded_ms: rev * 10,
                        segment_start: Some(1),
                    },
                    revision: rev,
                    ..Default::default()
                })
                .unwrap();
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        let refreshed = read_busy_state(&path, pid).expect("busy marker stays present");
        assert!(
            refreshed.updated_at_ms > first.updated_at_ms,
            "persistent heartbeat must advance timestamp despite rapid state updates ({} vs {})",
            refreshed.updated_at_ms,
            first.updated_at_ms
        );

        // Shut down and clear under the write gate; subsequent notifications must not recreate the file.
        stop.cancel();
        {
            let mut guard = stopped.lock().unwrap();
            *guard = true;
            clear_busy_state(&path);
        }
        let _ = hud_tx.send(HudState::Transcribing);
        task.await.unwrap();
        assert!(!path.exists(), "busy marker stays removed after shutdown");
    }

    #[tokio::test]
    async fn channel_change_during_and_after_check_uses_live_saved_channel() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Arc::new(ConfigStore::open(dir.path().join("config.toml")).unwrap());
        cfg.update(|c| c.general.update_channel = Some(UpdateChannel::Stable)).unwrap();
        let svc = UpdaterService::new(dir.path().to_path_buf(), cfg.clone(), tokio::runtime::Handle::current());

        // Simulate a check in flight when the user switches to Alpha.
        let token = CancellationToken::new();
        {
            let mut inner = svc.state.lock().unwrap();
            inner.next_check_id = 1;
            inner.in_flight = Some((1, token.clone()));
            svc.tx.send_replace(UpdateSnapshot::Checking);
        }
        svc.select_channel(UpdateChannel::Alpha).unwrap();
        assert_eq!(svc.snapshot(), UpdateSnapshot::Checking);

        // A stale check id cannot commit over the active check.
        svc.commit_check_result(99, &CancellationToken::new(), Ok(alpha_manifest("9.0.0-alpha.2")), false);
        assert_eq!(svc.snapshot(), UpdateSnapshot::Checking);

        // Committing the active check evaluates atomically against the latest saved channel (Alpha).
        svc.commit_check_result(1, &token, Ok(alpha_manifest("9.0.0-alpha.1")), false);
        let offered = svc.snapshot().available().map(|r| (r.version.clone(), r.channel));
        assert_eq!(offered, Some(("9.0.0-alpha.1".into(), UpdateChannel::Alpha)));

        // Switching to a channel that does not accept it re-evaluates the stored manifest.
        for channel in [UpdateChannel::Beta, UpdateChannel::Stable] {
            svc.select_channel(channel).unwrap();
            assert_eq!(svc.snapshot(), UpdateSnapshot::UpToDate, "{channel:?}");
        }

        // Switching back restores the available release without hitting the network.
        svc.select_channel(UpdateChannel::Alpha).unwrap();
        assert_eq!(svc.snapshot().available().map(|r| r.version.as_str()), Some("9.0.0-alpha.1"));
    }

    #[tokio::test]
    async fn a_channel_change_during_a_silently_failing_check_still_applies() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Arc::new(ConfigStore::open(dir.path().join("config.toml")).unwrap());
        cfg.update(|c| c.general.update_channel = Some(UpdateChannel::Stable)).unwrap();
        let svc = UpdaterService::new(dir.path().to_path_buf(), cfg.clone(), tokio::runtime::Handle::current());
        svc.state.lock().unwrap().last_manifest = Some(alpha_manifest("9.0.0-alpha.1"));
        let start = |svc: &UpdaterService, id| {
            let token = CancellationToken::new();
            svc.state.lock().unwrap().in_flight = Some((id, token.clone()));
            token
        };

        let token = start(&svc, 1);
        svc.select_channel(UpdateChannel::Alpha).unwrap();
        svc.commit_check_result(1, &token, Err(UpdateError::Network("timeout".into())), true);
        assert_eq!(svc.snapshot().available().map(|r| r.version.as_str()), Some("9.0.0-alpha.1"));

        let token = start(&svc, 2);
        svc.select_channel(UpdateChannel::Stable).unwrap();
        svc.commit_check_result(2, &token, Err(UpdateError::Network("timeout".into())), false);
        assert_eq!(
            svc.snapshot(),
            UpdateSnapshot::Error(UpdateError::Network("timeout".into())),
            "a manual check reports"
        );
    }

    #[tokio::test]
    async fn every_published_result_records_the_offer_for_the_helper() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Arc::new(ConfigStore::open(dir.path().join("config.toml")).unwrap());
        cfg.update(|c| c.general.update_channel = Some(UpdateChannel::Alpha)).unwrap();
        let svc = UpdaterService::new(dir.path().to_path_buf(), cfg.clone(), tokio::runtime::Handle::current());
        let path = offer_path(&svc.work_dir());
        let current = || read_current_offer(&path).map(|offer| (offer.publisher_pid, offer.release));

        let token = CancellationToken::new();
        svc.state.lock().unwrap().in_flight = Some((1, token.clone()));
        svc.commit_check_result(1, &token, Ok(alpha_manifest("9.0.0-alpha.1")), false);
        let offered = svc.snapshot().available().cloned();
        assert!(offered.is_some());
        assert_eq!(current(), Some((std::process::id(), offered)));

        let token = CancellationToken::new();
        svc.state.lock().unwrap().in_flight = Some((2, token.clone()));
        svc.commit_check_result(2, &token, Err(UpdateError::Network("timeout".into())), false);
        assert!(current().unwrap().1.is_some(), "a failed check keeps the offer");

        svc.select_channel(UpdateChannel::Stable).unwrap();
        assert_eq!(current(), Some((std::process::id(), None)), "a channel that excludes it withdraws it");
    }

    #[tokio::test]
    async fn a_new_run_withdraws_the_offer_an_earlier_run_recorded() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Arc::new(ConfigStore::open(dir.path().join("config.toml")).unwrap());
        let path = offer_path(&dir.path().join("updater"));
        let earlier = select_latest_update(&current_version(), &alpha_manifest("9.0.0-alpha.1"), UpdateChannel::Alpha);
        write_current_offer(&path, &CurrentOffer { publisher_pid: 1, release: earlier }).unwrap();
        let _svc = UpdaterService::new(dir.path().to_path_buf(), cfg, tokio::runtime::Handle::current());
        let reset = read_current_offer(&path).unwrap();
        assert_eq!((reset.publisher_pid, reset.release), (std::process::id(), None));
    }

    #[tokio::test]
    async fn an_offer_that_cannot_be_recorded_counts_as_a_failed_check() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("updater"), b"not a directory").unwrap();
        let cfg = Arc::new(ConfigStore::open(dir.path().join("config.toml")).unwrap());
        cfg.update(|c| c.general.update_channel = Some(UpdateChannel::Alpha)).unwrap();
        let svc = UpdaterService::new(dir.path().to_path_buf(), cfg.clone(), tokio::runtime::Handle::current());
        let commit = |id, silent| {
            let token = CancellationToken::new();
            svc.state.lock().unwrap().in_flight = Some((id, token.clone()));
            svc.commit_check_result(id, &token, Ok(alpha_manifest("9.0.0-alpha.1")), silent);
        };

        commit(1, true);
        assert_eq!(svc.snapshot(), UpdateSnapshot::Idle, "a silent check stays quiet");
        commit(2, false);
        assert!(matches!(svc.snapshot(), UpdateSnapshot::Error(UpdateError::Io(_))), "{:?}", svc.snapshot());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_channel_change_whose_offer_cannot_be_recorded_keeps_the_saved_channel() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let cfg = Arc::new(ConfigStore::open(dir.path().join("config.toml")).unwrap());
        cfg.update(|c| c.general.update_channel = Some(UpdateChannel::Alpha)).unwrap();
        let svc = UpdaterService::new(dir.path().to_path_buf(), cfg.clone(), tokio::runtime::Handle::current());
        let token = CancellationToken::new();
        svc.state.lock().unwrap().in_flight = Some((1, token.clone()));
        svc.commit_check_result(1, &token, Ok(alpha_manifest("9.0.0-alpha.1")), false);
        let path = offer_path(&svc.work_dir());
        let alpha_offer = read_current_offer(&path).unwrap();
        assert!(alpha_offer.release.is_some());

        let updater_dir = svc.work_dir();
        std::fs::set_permissions(&updater_dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        let result = svc.select_channel(UpdateChannel::Stable);
        std::fs::set_permissions(&updater_dir, std::fs::Permissions::from_mode(0o755)).unwrap();

        assert!(matches!(result, Err(UpdateError::Io(_))), "{result:?}");
        assert_eq!(cfg.get().general.update_channel, Some(UpdateChannel::Alpha), "the saved channel is unchanged");
        assert_eq!(read_current_offer(&path), Some(alpha_offer), "the older offer is still the recorded one");
        assert!(matches!(svc.snapshot(), UpdateSnapshot::Error(UpdateError::Io(_))));

        svc.select_channel(UpdateChannel::Stable).unwrap();
        assert_eq!(cfg.get().general.update_channel, Some(UpdateChannel::Stable));
        assert_eq!(read_current_offer(&path).unwrap().release, None);
        assert_eq!(svc.snapshot(), UpdateSnapshot::UpToDate);
    }
}
