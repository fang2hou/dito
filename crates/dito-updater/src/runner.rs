use std::path::{Path, PathBuf};
use std::time::Duration;

use dito_core::updater::{
    AvailableRelease, DownloadProgress, DownloadRequest, UpdateError, UpdaterLaunchPayload,
    download_verified_with_phase, just_updated_path, remove_just_updated, resolve_sha256, updater_http_client,
    write_just_updated,
};
use dito_platform::updater::{
    BUSY_STALE_AFTER, SwapError, atomic_swap_app_checked, is_main_app_busy, is_pid_alive, live_running_pids_besides,
    relaunch_app, request_app_quit, running_pids_for_app, stage_release, unexpected_running_pids, wait_for_pid_exit,
};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::state::{InstallStep, RetryTarget};

const QUIT_TIMEOUT: Duration = Duration::from_secs(15);
const POST_RELAUNCH_PAUSE: Duration = Duration::from_millis(300);

#[derive(Debug)]
pub enum DownloadEvent {
    Progress(DownloadProgress),
    Verifying,
    Ready(PathBuf),
    Cancelled,
    Failed(UpdateError),
}

#[derive(Debug)]
pub enum InstallEvent {
    Step(InstallStep),
    Busy,
    Completed,
    Failed { error: UpdateError, retry_target: RetryTarget },
}

pub fn dmg_path_in(work_dir: &Path, release: &AvailableRelease) -> PathBuf {
    let safe_name = Path::new(&release.asset_name)
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or("Dito-update.dmg");
    work_dir.join("downloads").join(safe_name)
}

pub fn staging_dir_in(work_dir: &Path) -> PathBuf {
    work_dir.join("staging")
}

pub fn spawn_download_and_verify(
    rt: &tokio::runtime::Handle,
    work_dir: PathBuf,
    release: AvailableRelease,
    cancel: CancellationToken,
    tx: mpsc::UnboundedSender<DownloadEvent>,
) {
    rt.spawn(async move {
        let client = match updater_http_client() {
            Ok(client) => client,
            Err(error) => {
                let _ = tx.send(DownloadEvent::Failed(UpdateError::Network(error.to_string())));
                return;
            }
        };

        let sha256 = match resolve_sha256(&client, &release, &cancel).await {
            Ok(sha) => sha,
            Err(UpdateError::Cancelled) => {
                let _ = tx.send(DownloadEvent::Cancelled);
                return;
            }
            Err(error) => {
                let _ = tx.send(DownloadEvent::Failed(error));
                return;
            }
        };

        let dmg_path = dmg_path_in(&work_dir, &release);
        let request = DownloadRequest {
            url: &release.asset_url,
            sha256: &sha256,
            size: (release.asset_size > 0).then_some(release.asset_size),
        };
        let progress_tx = tx.clone();
        let mut on_progress = move |progress: DownloadProgress| {
            let _ = progress_tx.send(DownloadEvent::Progress(progress));
        };
        let verify_tx = tx.clone();
        let mut on_verifying = move || {
            let _ = verify_tx.send(DownloadEvent::Verifying);
        };
        match download_verified_with_phase(&client, &request, &dmg_path, &cancel, &mut on_progress, &mut on_verifying)
            .await
        {
            Ok(()) => {}
            Err(UpdateError::Cancelled) => {
                let _ = tx.send(DownloadEvent::Cancelled);
                return;
            }
            Err(error) => {
                let _ = tx.send(DownloadEvent::Failed(error));
                return;
            }
        }
        if cancel.is_cancelled() {
            let _ = tx.send(DownloadEvent::Cancelled);
            return;
        }

        let _ = tx.send(DownloadEvent::Verifying);
        let staging_dir = staging_dir_in(&work_dir);
        let staged = tokio::task::spawn_blocking(move || stage_release(&dmg_path, &staging_dir)).await;
        match staged {
            Ok(Ok(app)) => {
                if cancel.is_cancelled() {
                    let _ = std::fs::remove_dir_all(&app);
                    let _ = tx.send(DownloadEvent::Cancelled);
                } else {
                    let _ = tx.send(DownloadEvent::Ready(app));
                }
            }
            Ok(Err(error)) => {
                if cancel.is_cancelled() {
                    let _ = tx.send(DownloadEvent::Cancelled);
                } else {
                    let _ = tx.send(DownloadEvent::Failed(error.into()));
                }
            }
            Err(join_error) => {
                let _ = tx.send(DownloadEvent::Failed(UpdateError::Io(join_error.to_string())));
            }
        }
    });
}

pub fn spawn_install(
    rt: &tokio::runtime::Handle,
    work_dir: PathBuf,
    payload: UpdaterLaunchPayload,
    staged_app: PathBuf,
    tx: mpsc::UnboundedSender<InstallEvent>,
) {
    rt.spawn_blocking(move || {
        // Refuse immediately if another instance of the target bundle is running (for example, the user quit and
        // reopened Dito after this helper launched) so we never bypass its busy marker or swap under a live process.
        let unexpected = unexpected_running_pids(&running_pids_for_app(&payload.target_app), payload.main_pid);
        if !unexpected.is_empty() {
            tracing::warn!(
                expected_pid = payload.main_pid,
                ?unexpected,
                target = %payload.target_app.display(),
                "refusing swap: another Dito instance is running"
            );
            let _ = tx.send(InstallEvent::Failed {
                error: UpdateError::SwapFailed(format!(
                    "another Dito instance is running (pid {:?}); reopen the updater from Dito",
                    unexpected
                )),
                retry_target: RetryTarget::Install { staged_app },
            });
            return;
        }

        // Re-check immediately before requesting main-app quit so a recording that just started is never cut off.
        if is_main_app_busy(&payload.busy_file, payload.main_pid, BUSY_STALE_AFTER) {
            let _ = tx.send(InstallEvent::Busy);
            return;
        }

        let _ = tx.send(InstallEvent::Step(InstallStep::QuittingMainApp));
        if is_pid_alive(payload.main_pid) {
            let _ = request_app_quit(payload.main_pid);
            if let Err(error) = wait_for_pid_exit(payload.main_pid, QUIT_TIMEOUT) {
                tracing::warn!(pid = payload.main_pid, "waiting for main app quit failed: {error}");
                let _ = tx.send(InstallEvent::Failed {
                    error: error.into(),
                    retry_target: RetryTarget::Install { staged_app },
                });
                return;
            }
        }

        // Guard against a fresh Dito launch that started while the original process was exiting.
        let still_running = live_running_pids_besides(&payload.target_app, payload.main_pid);
        if !still_running.is_empty() {
            tracing::warn!(
                ?still_running,
                target = %payload.target_app.display(),
                "refusing swap: target app is still running after main pid exited"
            );
            let _ = tx.send(InstallEvent::Failed {
                error: UpdateError::SwapFailed(format!(
                    "Dito is still running (pid {:?}); quit Dito and try again",
                    still_running
                )),
                retry_target: RetryTarget::Install { staged_app },
            });
            return;
        }

        let _ = tx.send(InstallEvent::Step(InstallStep::SwappingBundle));
        let target_for_check = payload.target_app.clone();
        let main_pid = payload.main_pid;
        // Re-check running instances strictly after sibling ditto and immediately before the first rename so a launch
        // from Dock or Finder during staging never gets overwritten mid-flight.
        let backup = match atomic_swap_app_checked(&staged_app, &payload.target_app, move || {
            let running = live_running_pids_besides(&target_for_check, main_pid);
            if running.is_empty() {
                Ok(())
            } else {
                tracing::warn!(
                    ?running,
                    target = %target_for_check.display(),
                    "refusing swap: target app relaunched during sibling staging"
                );
                Err(SwapError::Failed(format!(
                    "Dito relaunched before swap (pid {:?}); quit Dito and try again",
                    running
                )))
            }
        }) {
            Ok(backup) => backup,
            Err(error) => {
                tracing::error!(target = %payload.target_app.display(), "atomic swap failed: {error}");
                let _ = tx.send(InstallEvent::Failed {
                    error: error.into(),
                    retry_target: RetryTarget::Install { staged_app },
                });
                return;
            }
        };

        let _ = tx.send(InstallEvent::Step(InstallStep::Relaunching));
        // Written before the relaunch, which reads it at startup to confirm the update once.
        let marker = just_updated_path(&work_dir);
        if let Err(error) = write_just_updated(&marker, &payload.release.version, std::time::SystemTime::now()) {
            tracing::warn!(path = %marker.display(), "could not record the finished update: {error}");
        }
        if let Err(error) = relaunch_app(&payload.target_app) {
            tracing::error!(target = %payload.target_app.display(), "relaunch failed: {error}");
            remove_just_updated(&marker);
            let reported = match backup.rollback(&payload.target_app) {
                Ok(()) => UpdateError::SwapRolledBack(error.to_string()),
                Err(rollback_error) => {
                    tracing::error!(
                        target = %payload.target_app.display(),
                        "rollback after relaunch failure also failed: {rollback_error}"
                    );
                    UpdateError::SwapFailed(format!("{error}; rollback failed: {rollback_error}"))
                }
            };
            let _ =
                tx.send(InstallEvent::Failed { error: reported, retry_target: RetryTarget::Install { staged_app } });
            return;
        }

        if let Err(error) = backup.remove() {
            tracing::warn!("could not remove backup bundle after relaunch: {error}");
        }
        let _ = std::fs::remove_dir_all(&staged_app);
        let dmg = dmg_path_in(&work_dir, &payload.release);
        let _ = std::fs::remove_file(&dmg);
        tracing::info!(
            target = %payload.target_app.display(),
            from = env!("CARGO_PKG_VERSION"),
            to = %payload.release.version,
            "swapped and relaunched Dito"
        );
        std::thread::sleep(POST_RELAUNCH_PAUSE);
        let _ = tx.send(InstallEvent::Completed);
    });
}
