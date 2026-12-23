//! Replaces the installed app after it has quit. The new copy is staged next to the target first, so both renames
//! stay on one file system and each is atomic: at every moment `target_app` is either the old app or the new one,
//! except between the two renames, where a failure restores the old one.

use std::ffi::OsString;
use std::io;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use dito_core::i18n::Lang;
use objc2_app_kit::{NSApplicationActivationOptions, NSRunningApplication};
use objc2_foundation::NSString;

use super::preflight::bundle_identifier_at;
use super::staging::ditto;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SwapError {
    #[error("the app did not quit in time")]
    QuitTimeout,
    #[error("the previous app was restored: {0}")]
    RolledBack(String),
    #[error("{0}")]
    Failed(String),
}

impl From<SwapError> for dito_core::updater::UpdateError {
    fn from(error: SwapError) -> Self {
        match error {
            SwapError::QuitTimeout => Self::QuitTimeout,
            SwapError::RolledBack(detail) => Self::SwapRolledBack(detail),
            SwapError::Failed(detail) => Self::SwapFailed(detail),
        }
    }
}

/// The previous app, kept until the new one has launched.
#[derive(Debug, PartialEq, Eq)]
pub struct SwapBackup {
    pub backup_path: PathBuf,
}

impl SwapBackup {
    pub fn remove(self) -> io::Result<()> {
        std::fs::remove_dir_all(&self.backup_path)
    }

    /// Restores the backup onto `target_app` when post-swap relaunch fails, removing the failed replacement only once
    /// the original app is back in place.
    pub fn rollback(self, target_app: &Path) -> Result<(), SwapError> {
        let (Some(parent), Some(name)) = (target_app.parent(), target_app.file_name()) else {
            return Err(SwapError::Failed(format!("{} has no parent folder", target_app.display())));
        };
        let mut failed_name = OsString::from(".");
        failed_name.push(name);
        failed_name.push(format!(".failed.{}", unique_tag()));
        let failed_path = parent.join(failed_name);

        let moved_failed = if target_app.exists() {
            std::fs::rename(target_app, &failed_path)
                .map_err(|error| SwapError::Failed(format!("moving failed app aside: {error}")))?;
            true
        } else {
            false
        };

        if let Err(error) = std::fs::rename(&self.backup_path, target_app) {
            if moved_failed {
                let _ = std::fs::rename(&failed_path, target_app);
            }
            return Err(SwapError::Failed(format!(
                "restoring backup {} onto {}: {error}",
                self.backup_path.display(),
                target_app.display()
            )));
        }

        if moved_failed {
            let _ = std::fs::remove_dir_all(&failed_path);
        }
        Ok(())
    }
}

/// Lists process IDs currently running from `target_app`, matched by both bundle identifier and canonical bundle path.
pub fn running_pids_for_app(target_app: &Path) -> Vec<u32> {
    let Some(bundle_id) = bundle_identifier_at(target_app) else {
        return Vec::new();
    };
    let target_canonical = std::fs::canonicalize(target_app).unwrap_or_else(|_| target_app.to_path_buf());
    crate::with_autorelease_pool(|| {
        let apps = NSRunningApplication::runningApplicationsWithBundleIdentifier(&NSString::from_str(&bundle_id));
        let mut pids = Vec::new();
        for app in apps.iter() {
            let Some(bundle_path) = app.bundleURL().and_then(|url| url.path()).map(|p| PathBuf::from(p.to_string()))
            else {
                continue;
            };
            let candidate = std::fs::canonicalize(&bundle_path).unwrap_or(bundle_path);
            if candidate == target_canonical
                && let Ok(pid) = u32::try_from(app.processIdentifier())
                && pid > 0
            {
                pids.push(pid);
            }
        }
        pids
    })
}

/// Any PID running `target_app` other than the `expected_main_pid` that launched this updater indicates the user
/// restarted Dito or launched a second instance.
pub fn unexpected_running_pids(running_pids: &[u32], expected_main_pid: u32) -> Vec<u32> {
    running_pids.iter().copied().filter(|&pid| pid != expected_main_pid).collect()
}

/// Live PIDs running `target_app` other than `exited_main_pid`. Launch Services drops an exited process from its list
/// asynchronously, so right after the main app quits the list can still name it or another process that just died.
pub fn live_running_pids_besides(target_app: &Path, exited_main_pid: u32) -> Vec<u32> {
    live_pids_besides(&running_pids_for_app(target_app), exited_main_pid, super::is_pid_alive)
}

pub fn live_pids_besides(running_pids: &[u32], exited_main_pid: u32, is_alive: impl Fn(u32) -> bool) -> Vec<u32> {
    running_pids.iter().copied().filter(|&pid| pid != exited_main_pid && is_alive(pid)).collect()
}

/// Asks the app to quit as if the user chose Quit, so it restores the sound and keeps a dictation in progress in the
/// history. Returns whether the request was delivered; it is never a forced kill.
pub fn request_app_quit(pid: u32) -> bool {
    let Ok(pid) = i32::try_from(pid) else { return false };
    crate::with_autorelease_pool(|| {
        NSRunningApplication::runningApplicationWithProcessIdentifier(pid).is_some_and(|app| app.terminate())
    })
}

/// Brings an already-running helper or app process to the front when its window is still open.
pub fn activate_app(pid: u32) -> bool {
    let Ok(pid) = i32::try_from(pid) else { return false };
    #[allow(deprecated)]
    let options = NSApplicationActivationOptions::ActivateIgnoringOtherApps;
    crate::with_autorelease_pool(|| {
        NSRunningApplication::runningApplicationWithProcessIdentifier(pid)
            .is_some_and(|app| app.activateWithOptions(options))
    })
}

/// Waits on a kqueue for the process to exit; a process that is already gone counts as exited.
pub fn wait_for_pid_exit(pid: u32, timeout: Duration) -> Result<(), SwapError> {
    let failed = |what: &str| SwapError::Failed(format!("{what}: {}", io::Error::last_os_error()));
    // SAFETY: `kqueue` takes no arguments; a negative result is checked below.
    let kq = unsafe { libc::kqueue() };
    if kq < 0 {
        return Err(failed("kqueue"));
    }
    let deadline = Instant::now() + timeout;
    let result = loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let wait =
            libc::timespec { tv_sec: left.as_secs() as libc::time_t, tv_nsec: left.subsec_nanos() as libc::c_long };
        let change = libc::kevent {
            ident: pid as libc::uintptr_t,
            filter: libc::EVFILT_PROC,
            flags: libc::EV_ADD | libc::EV_ONESHOT,
            fflags: libc::NOTE_EXIT,
            data: 0,
            udata: std::ptr::null_mut(),
        };
        // SAFETY: an all-zero `kevent` is a valid value that the kernel overwrites.
        let mut event: libc::kevent = unsafe { std::mem::zeroed() };
        // SAFETY: `kq` is an open kqueue, `change` and `event` are valid for one entry each, and `wait` outlives the
        // call.
        let n = unsafe { libc::kevent(kq, &change, 1, &mut event, 1, &wait) };
        if n < 0 {
            match io::Error::last_os_error().raw_os_error() {
                Some(libc::ESRCH) => break Ok(()),
                Some(libc::EINTR) => continue,
                _ => break Err(failed("kevent")),
            }
        }
        if n == 0 {
            break Err(SwapError::QuitTimeout);
        }
        if event.flags & libc::EV_ERROR != 0 && event.data != 0 {
            break if event.data == libc::ESRCH as isize {
                Ok(())
            } else {
                Err(SwapError::Failed(format!("kevent: {}", io::Error::from_raw_os_error(event.data as i32))))
            };
        }
        break Ok(());
    };
    // SAFETY: `kq` is a descriptor this function opened and closes once.
    unsafe { libc::close(kq) };
    result
}

pub fn atomic_swap_app(staged_app: &Path, target_app: &Path) -> Result<SwapBackup, SwapError> {
    atomic_swap_app_checked(staged_app, target_app, || Ok(()))
}

/// Same as [`atomic_swap_app`], running `pre_rename_check` strictly after staging the sibling copy via `ditto` and
/// immediately before moving `target_app` aside. A failing check removes the sibling copy and leaves `target_app`
/// untouched.
pub fn atomic_swap_app_checked(
    staged_app: &Path,
    target_app: &Path,
    pre_rename_check: impl FnOnce() -> Result<(), SwapError>,
) -> Result<SwapBackup, SwapError> {
    swap_with(staged_app, target_app, pre_rename_check, |from, to| std::fs::rename(from, to))
}

fn swap_with(
    staged_app: &Path,
    target_app: &Path,
    pre_rename_check: impl FnOnce() -> Result<(), SwapError>,
    mut rename: impl FnMut(&Path, &Path) -> io::Result<()>,
) -> Result<SwapBackup, SwapError> {
    let (Some(parent), Some(name)) = (target_app.parent(), target_app.file_name()) else {
        return Err(SwapError::Failed(format!("{} has no parent folder", target_app.display())));
    };
    let tag = unique_tag();
    let sibling = |kind: &str| {
        let mut file = OsString::from(".");
        file.push(name);
        file.push(format!(".{kind}.{tag}"));
        parent.join(file)
    };
    let (new_app, backup) = (sibling("new"), sibling("backup"));
    if let Err(error) = ditto(staged_app, &new_app) {
        let _ = std::fs::remove_dir_all(&new_app);
        return Err(SwapError::Failed(format!("staging next to the app: {error}")));
    }
    if let Err(error) = pre_rename_check() {
        let _ = std::fs::remove_dir_all(&new_app);
        return Err(error);
    }
    if let Err(error) = rename(target_app, &backup) {
        let _ = std::fs::remove_dir_all(&new_app);
        return Err(SwapError::Failed(format!("moving the previous app aside: {error}")));
    }
    if let Err(error) = rename(&new_app, target_app) {
        let restored = rename(&backup, target_app);
        let _ = std::fs::remove_dir_all(&new_app);
        return Err(match restored {
            Ok(()) => SwapError::RolledBack(format!("installing the new app: {error}")),
            Err(restore) => SwapError::Failed(format!(
                "installing the new app: {error}; restoring the previous app also failed ({restore}), it is at {}",
                backup.display()
            )),
        });
    }
    Ok(SwapBackup { backup_path: backup })
}

/// `-n` opens a new instance even while Launch Services still lists the old one as running.
pub fn relaunch_app(target_app: &Path) -> Result<(), SwapError> {
    let status = Command::new("/usr/bin/open")
        .arg("-n")
        .arg(target_app)
        .status()
        .map_err(|error| SwapError::Failed(format!("open: {error}")))?;
    if !status.success() {
        return Err(SwapError::Failed(format!("open: {status}")));
    }
    Ok(())
}

/// The helper app inside the main app's `Contents/Helpers`, and its executable (both written by
/// `scripts/updater-app.sh`).
pub const HELPER_APP_NAME: &str = "Dito Updater.app";
pub const HELPER_EXECUTABLE: &str = "dito-updater";
const HELPER_COPY_PREFIX: &str = "helper-";

/// `-AppleLanguages (<lproj>)` for the helper, so the name the Dock and the menu bar show follows Dito's language
/// setting rather than the system's. The tag must match the helper's `<lproj>.lproj` folder names.
pub fn helper_language_args(lang: Lang) -> [OsString; 2] {
    let tag = match lang {
        Lang::Ja => "ja",
        Lang::En => "en",
        Lang::Zh => "zh-Hans",
        Lang::ZhHant => "zh-Hant",
        Lang::Ko => "ko",
        Lang::Mn => "mn",
        Lang::Fr => "fr",
    };
    ["-AppleLanguages".into(), format!("({tag})").into()]
}

/// Removes the copies earlier helpers ran from, except the one `own_exe` runs from. Only the helper that holds the
/// helper lock may call it: Dito's own lock probe holds nothing, so a helper it just started may not have locked yet,
/// and every other copy belongs to a helper that will fail to lock and quit. Best effort: it visits every copy and
/// returns the first error.
pub fn remove_helper_copies(work_dir: &Path, own_exe: &Path) -> io::Result<()> {
    let entries = match std::fs::read_dir(work_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    let own_exe = std::fs::canonicalize(own_exe)?;
    let mut first_error = None;
    for entry in entries {
        let result = entry.and_then(|entry| {
            let path = entry.path();
            if !entry.file_name().to_string_lossy().starts_with(HELPER_COPY_PREFIX) || !entry.file_type()?.is_dir() {
                return Ok(());
            }
            if std::fs::canonicalize(&path).is_ok_and(|copy| own_exe.starts_with(copy)) {
                return Ok(());
            }
            std::fs::remove_dir_all(path)
        });
        match result {
            Err(error) if error.kind() != io::ErrorKind::NotFound => {
                first_error.get_or_insert(error);
            }
            _ => {}
        }
    }
    first_error.map_or(Ok(()), Err)
}

/// Bundled, the helper is an app whose executable runs directly (not through LaunchServices), which keeps its pid,
/// stdio and arguments; it still takes its name and icon from the app around it. Unbundled dev builds pass the bare
/// binary.
fn helper_executable(copy: &Path) -> PathBuf {
    if copy.extension().is_some_and(|ext| ext == "app") {
        copy.join("Contents/MacOS").join(HELPER_EXECUTABLE)
    } else {
        copy.to_path_buf()
    }
}

/// Starts the helper from a copy outside the app bundle, so the swap can replace the bundle the helper came from. The
/// copy keeps its code signature, runs in a session of its own, and survives Dito quitting. Returns its process id.
/// `helper_src` is the helper app, or a bare helper binary in unbundled dev builds.
pub fn spawn_detached_updater(
    helper_src: &Path,
    work_dir: &Path,
    args: &[OsString],
    log_path: &Path,
) -> io::Result<u32> {
    // The outermost app: the helper app itself sits inside Dito's bundle.
    if let Some(bundle) = helper_src.ancestors().filter(|dir| dir.extension().is_some_and(|ext| ext == "app")).last()
        && work_dir.starts_with(bundle)
    {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "the helper must run from outside the app bundle"));
    }
    let name = helper_src.file_name().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no helper name"))?;
    let copy_dir = work_dir.join(format!("{HELPER_COPY_PREFIX}{}", unique_tag()));
    std::fs::create_dir_all(&copy_dir)?;
    let spawn = || -> io::Result<u32> {
        let copy = copy_dir.join(name);
        ditto(helper_src, &copy).map_err(io::Error::other)?;
        if let Some(parent) = log_path.parent().filter(|parent| !parent.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        let log = std::fs::OpenOptions::new().create(true).append(true).open(log_path)?;
        let mut command = Command::new(helper_executable(&copy));
        command.args(args).current_dir(work_dir).stdin(Stdio::null()).stdout(log.try_clone()?).stderr(log);
        // SAFETY: `setsid` is async-signal-safe and touches no memory of the parent.
        unsafe {
            command.pre_exec(|| if libc::setsid() < 0 { Err(io::Error::last_os_error()) } else { Ok(()) });
        }
        let mut child = command.spawn()?;
        let pid = child.id();
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        Ok(pid)
    };
    spawn().inspect_err(|_| {
        let _ = std::fs::remove_dir_all(&copy_dir);
    })
}

fn unique_tag() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    format!("{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed))
}

#[cfg(test)]
mod tests {
    use std::process::Child;

    use super::*;

    fn bundle(dir: &Path, name: &str, marker: &str) -> PathBuf {
        let app = dir.join(name);
        std::fs::create_dir_all(app.join("Contents")).unwrap();
        std::fs::write(app.join("Contents/marker"), marker).unwrap();
        app
    }

    fn marker(app: &Path) -> String {
        std::fs::read_to_string(app.join("Contents/marker")).unwrap()
    }

    fn sleeper(secs: &str) -> Child {
        Command::new("/bin/sleep").arg(secs).spawn().unwrap()
    }

    #[test]
    fn the_wait_ends_when_the_process_exits_and_not_before() {
        let mut quick = sleeper("0.2");
        let started = Instant::now();
        wait_for_pid_exit(quick.id(), Duration::from_secs(10)).unwrap();
        assert!(started.elapsed() < Duration::from_secs(5));
        quick.wait().unwrap();

        let mut slow = sleeper("30");
        assert_eq!(wait_for_pid_exit(slow.id(), Duration::from_millis(150)), Err(SwapError::QuitTimeout));
        slow.kill().unwrap();
        slow.wait().unwrap();
    }

    #[test]
    fn a_process_that_is_already_gone_counts_as_exited() {
        let mut gone = Command::new("/usr/bin/true").spawn().unwrap();
        let pid = gone.id();
        gone.wait().unwrap();
        assert_eq!(wait_for_pid_exit(pid, Duration::from_millis(500)), Ok(()));
    }

    #[test]
    fn a_swap_installs_the_new_app_and_keeps_the_old_one_as_backup() {
        let dir = tempfile::tempdir().unwrap();
        let staged = bundle(&dir.path().join("staging"), "Dito.app", "new");
        let target = bundle(&dir.path().join("Applications"), "Dito.app", "old");
        let backup = atomic_swap_app(&staged, &target).unwrap();
        assert_eq!(marker(&target), "new");
        assert_eq!(marker(&backup.backup_path), "old");
        let name = backup.backup_path.file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.starts_with(".Dito.app.backup."), "{name}");
        assert_eq!(backup.backup_path.parent(), target.parent());
        backup.remove().unwrap();
        let left: Vec<_> =
            std::fs::read_dir(target.parent().unwrap()).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(left, ["Dito.app"]);
        assert_eq!(marker(&staged), "new", "the staged copy is left for the caller");
    }

    #[test]
    fn a_failed_install_rename_restores_the_previous_app() {
        let dir = tempfile::tempdir().unwrap();
        let staged = bundle(&dir.path().join("staging"), "Dito.app", "new");
        let target = bundle(&dir.path().join("Applications"), "Dito.app", "old");
        let mut calls = 0;
        let result = swap_with(
            &staged,
            &target,
            || Ok(()),
            |from, to| {
                calls += 1;
                if calls == 2 { Err(io::Error::from_raw_os_error(libc::EXDEV)) } else { std::fs::rename(from, to) }
            },
        );
        assert!(matches!(result, Err(SwapError::RolledBack(_))), "{result:?}");
        assert_eq!(marker(&target), "old");
        let left: Vec<_> =
            std::fs::read_dir(target.parent().unwrap()).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(left, ["Dito.app"], "neither the new copy nor the backup is left behind");
    }

    #[test]
    fn a_missing_target_fails_without_touching_anything() {
        let dir = tempfile::tempdir().unwrap();
        let staged = bundle(&dir.path().join("staging"), "Dito.app", "new");
        let target = dir.path().join("Applications/Dito.app");
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        assert!(matches!(atomic_swap_app(&staged, &target), Err(SwapError::Failed(_))));
        assert_eq!(std::fs::read_dir(target.parent().unwrap()).unwrap().count(), 0);
    }

    fn write_script(path: &Path, body: &str) {
        use std::os::unix::fs::PermissionsExt;

        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn wait_for_line(log: &Path) -> String {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let text = std::fs::read_to_string(log).unwrap_or_default();
            if text.ends_with('\n') {
                return text;
            }
            assert!(Instant::now() < deadline, "the helper wrote nothing");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn the_helper_runs_detached_from_a_copy_outside_the_bundle() {
        let dir = tempfile::tempdir().unwrap();
        let helper = dir.path().join("Dito.app/Contents/Helpers").join(HELPER_APP_NAME);
        let executable = helper.join("Contents/MacOS").join(HELPER_EXECUTABLE);
        write_script(&executable, "#!/bin/sh\necho \"$0 $1 $$ $(ps -o pgid= -p $$)\"\n");
        let log = dir.path().join("logs/nested/updater.log");
        let inside = dir.path().join("Dito.app/Contents/work");
        let refused = spawn_detached_updater(&helper, &inside, &[], &log);
        assert_eq!(refused.unwrap_err().kind(), io::ErrorKind::InvalidInput);

        let work = dir.path().join("work");
        spawn_detached_updater(&helper, &work, &["--payload".into()], &log).unwrap();
        let line = wait_for_line(&log);
        let fields: Vec<&str> = line.split_whitespace().collect();
        let copy_prefix = work.join(HELPER_COPY_PREFIX);
        assert!(fields[0].starts_with(copy_prefix.to_str().unwrap()), "{line}");
        assert!(line.contains(&format!("/{HELPER_APP_NAME}/Contents/MacOS/{HELPER_EXECUTABLE} ")), "{line}");
        assert_eq!(fields[fields.len() - 3], "--payload");
        assert_eq!(
            fields[fields.len() - 2],
            fields[fields.len() - 1],
            "a new session makes the helper its own process group leader"
        );
        assert!(executable.exists(), "the source helper stays in place");
    }

    #[test]
    fn a_bare_helper_binary_runs_as_is() {
        let dir = tempfile::tempdir().unwrap();
        let helper = dir.path().join("target/debug").join(HELPER_EXECUTABLE);
        write_script(&helper, "#!/bin/sh\necho \"$0\"\n");
        let log = dir.path().join("updater.log");
        let work = dir.path().join("work");
        spawn_detached_updater(&helper, &work, &[], &log).unwrap();
        let line = wait_for_line(&log);
        assert!(line.trim_end().ends_with(&format!("/{HELPER_EXECUTABLE}")), "{line}");
        assert!(line.starts_with(work.to_str().unwrap()), "{line}");
    }

    #[test]
    fn stale_helper_copies_are_removed_but_the_running_copy_and_other_files_kept() {
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path().join("work");
        let own_exe = work.join("helper-9-1").join(HELPER_APP_NAME).join("Contents/MacOS").join(HELPER_EXECUTABLE);
        assert!(remove_helper_copies(&work, &own_exe).is_ok(), "a missing work dir is nothing to clean");
        write_script(&own_exe, "#!/bin/sh\n");
        std::fs::create_dir_all(work.join("helper-1-0").join(HELPER_APP_NAME).join("Contents")).unwrap();
        std::fs::create_dir_all(work.join("helper-2-3")).unwrap();
        std::fs::write(work.join("helper.lock"), b"").unwrap();
        std::fs::write(work.join("updater.log"), b"").unwrap();
        std::fs::create_dir_all(work.join("staging")).unwrap();
        remove_helper_copies(&work, &own_exe).unwrap();
        let mut left: Vec<_> =
            std::fs::read_dir(&work).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        left.sort();
        assert_eq!(left, ["helper-9-1", "helper.lock", "staging", "updater.log"]);
        assert!(own_exe.is_file(), "the lock holder never deletes the copy it runs from");
    }

    #[test]
    fn helper_language_args_name_the_helper_lproj_folders() {
        let tags: Vec<_> =
            Lang::ALL.iter().map(|lang| helper_language_args(*lang)[1].to_string_lossy().into_owned()).collect();
        assert_eq!(tags, ["(ja)", "(en)", "(zh-Hans)", "(zh-Hant)", "(ko)", "(mn)", "(fr)"]);
        assert_eq!(helper_language_args(Lang::Ja)[0], "-AppleLanguages");
    }

    #[test]
    fn failed_helper_spawn_cleans_up_its_copy_dir_and_tags_are_monotonic() {
        assert_ne!(unique_tag(), unique_tag());
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path().join("work");
        let missing = dir.path().join("no-such-helper");
        let log = dir.path().join("updater.log");
        assert!(spawn_detached_updater(&missing, &work, &[], &log).is_err());
        assert_eq!(std::fs::read_dir(&work).unwrap().count(), 0, "failed ditto leaves no copy dir");

        let helper = dir.path().join("helper");
        std::fs::write(&helper, "#!/bin/sh\n").unwrap();
        let log_is_dir = dir.path().join("log-dir");
        std::fs::create_dir_all(&log_is_dir).unwrap();
        assert!(spawn_detached_updater(&helper, &work, &[], &log_is_dir).is_err());
        assert_eq!(std::fs::read_dir(&work).unwrap().count(), 0, "failed log open leaves no copy dir");
    }

    #[test]
    fn rollback_restores_the_previous_app_and_removes_the_failed_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let staged = bundle(&dir.path().join("staging"), "Dito.app", "new-broken");
        let target = bundle(&dir.path().join("Applications"), "Dito.app", "old-good");
        let backup = atomic_swap_app(&staged, &target).unwrap();
        assert_eq!(marker(&target), "new-broken");

        backup.rollback(&target).unwrap();
        assert_eq!(marker(&target), "old-good");
        let left: Vec<_> =
            std::fs::read_dir(target.parent().unwrap()).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(left, ["Dito.app"], "failed replacement and backup are both cleaned up");
    }

    #[test]
    fn a_failed_pre_rename_check_cleans_up_staged_sibling_and_leaves_target_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let staged = bundle(&dir.path().join("staging"), "Dito.app", "new");
        let target = bundle(&dir.path().join("Applications"), "Dito.app", "old");
        let result = atomic_swap_app_checked(&staged, &target, || {
            let entries: Vec<_> = std::fs::read_dir(target.parent().unwrap())
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            assert!(
                entries.iter().any(|name| name.starts_with(".Dito.app.new.")),
                "pre_rename_check runs strictly after sibling ditto completes: {entries:?}"
            );
            Err(SwapError::Failed("relaunch detected".into()))
        });
        assert_eq!(result, Err(SwapError::Failed("relaunch detected".into())));
        assert_eq!(marker(&target), "old");
        let left: Vec<_> =
            std::fs::read_dir(target.parent().unwrap()).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(left, ["Dito.app"], "staged sibling is removed and target stays untouched");
    }

    #[test]
    fn unexpected_running_pids_detects_restarted_or_extra_instances() {
        assert!(unexpected_running_pids(&[], 100).is_empty());
        assert!(unexpected_running_pids(&[100], 100).is_empty());
        assert_eq!(unexpected_running_pids(&[200], 100), vec![200]);
        assert_eq!(unexpected_running_pids(&[100, 200], 100), vec![200]);
    }

    #[test]
    fn live_pids_besides_ignores_the_exited_main_pid_and_dead_pids() {
        let alive = |pid| pid != 300;
        assert!(live_pids_besides(&[], 100, alive).is_empty());
        assert!(live_pids_besides(&[100], 100, alive).is_empty());
        assert!(live_pids_besides(&[300], 100, alive).is_empty());
        assert_eq!(live_pids_besides(&[100, 200, 300], 100, alive), vec![200]);
    }
}
