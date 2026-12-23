use std::path::{Path, PathBuf};
use std::time::Duration;

use dito_core::updater::{
    AvailableRelease, DownloadProgress, DownloadRequest, UpdateError, UpdaterLaunchPayload,
    download_verified_with_phase, just_updated_path, remove_just_updated, resolve_sha256, updater_http_client,
    write_just_updated,
};
use dito_platform::updater::{
    BUSY_STALE_AFTER, SwapError, is_main_app_busy, is_own_build, live_running_pids, relaunch_app, request_app_quit,
    stage_release, swap_app, wait_for_pid_exit,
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
        let event = install(&work_dir, &payload, staged_app, &|step| {
            let _ = tx.send(InstallEvent::Step(step));
        });
        let _ = tx.send(event);
    });
}

fn install(
    work_dir: &Path,
    payload: &UpdaterLaunchPayload,
    staged_app: PathBuf,
    enter: &dyn Fn(InstallStep),
) -> InstallEvent {
    let target = &payload.target_app;
    if !std::env::current_exe().is_ok_and(|own_exe| is_own_build(target, &own_exe)) {
        tracing::warn!(target = %target.display(), "refusing swap: another build was installed since this updater opened");
        let error = UpdateError::SwapFailed("another build of Dito was installed; open the update from Dito".into());
        return InstallEvent::Failed { error, retry_target: RetryTarget::Download };
    }
    let failed = |error: UpdateError, staged_app: PathBuf| {
        tracing::error!(target = %target.display(), "the install failed: {error}");
        InstallEvent::Failed { error, retry_target: RetryTarget::Install { staged_app } }
    };
    // Whichever Dito runs now is the one to quit: it may have been restarted since it opened this updater.
    let running = live_running_pids(target, None);
    if running.len() > 1 {
        let error = UpdateError::SwapFailed(format!("more than one Dito is running (pid {running:?})"));
        return failed(error, staged_app);
    }
    // Checked right before the quit request, so a recording that just started is never cut off.
    if is_main_app_busy(&payload.busy_file, BUSY_STALE_AFTER) {
        return InstallEvent::Busy;
    }

    enter(InstallStep::QuittingMainApp);
    let main_pid = running.first().copied();
    if let Some(pid) = main_pid {
        let _ = request_app_quit(pid);
        if let Err(error) = wait_for_pid_exit(pid, QUIT_TIMEOUT) {
            return failed(error.into(), staged_app);
        }
    }
    match replace_and_relaunch(work_dir, payload, &staged_app, main_pid, enter) {
        Ok(()) => InstallEvent::Completed,
        Err(error) => {
            if live_running_pids(target, main_pid).is_empty()
                && let Err(error) = relaunch_app(target)
            {
                tracing::error!(target = %target.display(), "could not open Dito again: {error}");
            }
            failed(error, staged_app)
        }
    }
}

/// Runs once Dito has quit. After an error the previous app is in place, unless the rollback failed too.
fn replace_and_relaunch(
    work_dir: &Path,
    payload: &UpdaterLaunchPayload,
    staged_app: &Path,
    main_pid: Option<u32>,
    enter: &dyn Fn(InstallStep),
) -> Result<(), UpdateError> {
    let target = &payload.target_app;
    enter(InstallStep::SwappingBundle);
    // The user can open Dito again at any time, and an app is never replaced while it runs.
    let backup = swap_app(staged_app, target, || {
        let running = live_running_pids(target, main_pid);
        if running.is_empty() {
            Ok(())
        } else {
            Err(SwapError::Failed(format!("Dito is running again (pid {running:?}); quit it and try again")))
        }
    })?;

    enter(InstallStep::Relaunching);
    // Written before the relaunch, which reads it at startup to confirm the update once.
    let marker = just_updated_path(work_dir);
    if let Err(error) = write_just_updated(&marker, &payload.release.version, std::time::SystemTime::now()) {
        tracing::warn!(path = %marker.display(), "could not record the finished update: {error}");
    }
    if let Err(error) = relaunch_app(target) {
        remove_just_updated(&marker);
        return Err(match backup.rollback(target) {
            Ok(()) => UpdateError::SwapRolledBack(error.to_string()),
            Err(rollback_error) => UpdateError::SwapFailed(format!("{error}; rollback failed: {rollback_error}")),
        });
    }

    if let Err(error) = backup.remove() {
        tracing::warn!("could not remove backup bundle after relaunch: {error}");
    }
    let _ = std::fs::remove_dir_all(staged_app);
    let _ = std::fs::remove_file(dmg_path_in(work_dir, &payload.release));
    tracing::info!(
        target = %target.display(),
        from = env!("CARGO_PKG_VERSION"),
        to = %payload.release.version,
        "swapped and relaunched Dito"
    );
    std::thread::sleep(POST_RELAUNCH_PAUSE);
    Ok(())
}
