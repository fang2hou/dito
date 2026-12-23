//! Replaces the installed app after it has quit. The new app is first put next to the old one, then one `RENAME_SWAP`
//! exchanges the two, so `target_app` is the old app or the new one at every moment. Where macOS refuses the exchange,
//! two renames do it, and a failure between them restores the old app.

use std::ffi::{CString, OsString};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use dito_core::i18n::Lang;
use objc2_app_kit::{NSApplicationActivationOptions, NSRunningApplication};
use objc2_foundation::NSString;

use super::cleanup::remove_entries;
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
    staged_app: PathBuf,
}

impl SwapBackup {
    pub fn remove(self) -> io::Result<()> {
        std::fs::remove_dir_all(&self.backup_path)
    }

    /// Puts the previous app back when the new one does not launch, and stages the new one again.
    pub fn rollback(self, target_app: &Path) -> Result<(), SwapError> {
        let failed_app = replace(&self.backup_path, target_app, "failed", &exchange, &rename)?;
        stage_again(&failed_app, &self.staged_app);
        Ok(())
    }
}

/// Clears the place next to the target and leaves the new app staged for another try.
fn stage_again(new_app: &Path, staged_app: &Path) {
    let _ = if staged_app.exists() { std::fs::remove_dir_all(new_app) } else { std::fs::rename(new_app, staged_app) };
}

/// Lists process IDs currently running from `target_app`, matched by both bundle identifier and canonical bundle path.
fn running_pids_for_app(target_app: &Path) -> Vec<u32> {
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

/// Live PIDs running `target_app` other than `exited`, the one that just quit. Launch Services drops an exited process
/// from its list asynchronously, so the list can still name it or another process that just died.
pub fn live_running_pids(target_app: &Path, exited: Option<u32>) -> Vec<u32> {
    live_pids(&running_pids_for_app(target_app), exited, super::is_pid_alive)
}

fn live_pids(running_pids: &[u32], exited: Option<u32>, is_alive: impl Fn(u32) -> bool) -> Vec<u32> {
    running_pids.iter().copied().filter(|&pid| Some(pid) != exited && is_alive(pid)).collect()
}

/// Whether `target_app` is still the build the helper at `own_exe` was copied from. The release on offer is newer than
/// that build, and may be older than one installed since. `Info.plist` has only the numeric version, which two Alphas
/// share, so the helper inside the app is compared.
pub fn is_own_build(target_app: &Path, own_exe: &Path) -> bool {
    let bundled = helper_executable(&target_app.join("Contents/Helpers").join(HELPER_APP_NAME));
    matches!((std::fs::read(bundled), std::fs::read(own_exe)), (Ok(bundled), Ok(own)) if bundled == own)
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

/// Puts the staged app in place of `target_app`. `before_swap` runs once the new app is next to the target, right before
/// it is replaced. When anything fails, `target_app` is the old app and the new one is staged again.
pub fn swap_app(
    staged_app: &Path,
    target_app: &Path,
    before_swap: impl FnOnce() -> Result<(), SwapError>,
) -> Result<SwapBackup, SwapError> {
    swap_with(staged_app, target_app, before_swap, &exchange, &rename)
}

type Move<'a> = &'a dyn Fn(&Path, &Path) -> io::Result<()>;

fn swap_with(
    staged_app: &Path,
    target_app: &Path,
    before_swap: impl FnOnce() -> Result<(), SwapError>,
    exchange: Move,
    rename: Move,
) -> Result<SwapBackup, SwapError> {
    let new_app = sibling(target_app, "new")?;
    let placed = match rename(staged_app, &new_app) {
        Err(error) if error.kind() == io::ErrorKind::CrossesDevices => {
            ditto(staged_app, &new_app).map_err(|error| error.to_string())
        }
        renamed => renamed.map_err(|error| error.to_string()),
    };
    let backup_path = placed
        .map_err(|error| SwapError::Failed(format!("staging next to the app: {error}")))
        .and_then(|()| before_swap())
        .and_then(|()| replace(&new_app, target_app, "backup", exchange, rename))
        .inspect_err(|_| stage_again(&new_app, staged_app))?;
    Ok(SwapBackup { backup_path, staged_app: staged_app.to_owned() })
}

/// Puts `incoming` in place of `target_app` and returns where the replaced app is now: at `incoming` after the exchange,
/// or under the `aside` name when macOS refused it and two renames did the work.
fn replace(
    incoming: &Path,
    target_app: &Path,
    aside: &str,
    exchange: Move,
    rename: Move,
) -> Result<PathBuf, SwapError> {
    let Err(refused) = exchange(incoming, target_app) else { return Ok(incoming.to_owned()) };
    tracing::warn!(target = %target_app.display(), "could not exchange the apps, renaming them instead: {refused}");
    let aside = sibling(target_app, aside)?;
    rename(target_app, &aside)
        .map_err(|error| SwapError::Failed(format!("moving the installed app aside: {error}")))?;
    let Err(error) = rename(incoming, target_app) else { return Ok(aside) };
    Err(match rename(&aside, target_app) {
        Ok(()) => SwapError::RolledBack(format!("moving the other app into place: {error}")),
        Err(restore) => SwapError::Failed(format!(
            "moving the other app into place: {error}; restoring the installed app also failed ({restore}), it is at {}",
            aside.display()
        )),
    })
}

/// A hidden name next to `target_app`; `cleanup` knows the kinds.
fn sibling(target_app: &Path, kind: &str) -> Result<PathBuf, SwapError> {
    let (Some(parent), Some(name)) = (target_app.parent(), target_app.file_name()) else {
        return Err(SwapError::Failed(format!("{} has no parent folder", target_app.display())));
    };
    let mut file = OsString::from(".");
    file.push(name);
    file.push(format!(".{kind}.{}", unique_tag()));
    Ok(parent.join(file))
}

fn rename(from: &Path, to: &Path) -> io::Result<()> {
    std::fs::rename(from, to)
}

fn exchange(a: &Path, b: &Path) -> io::Result<()> {
    let (a, b) = (CString::new(a.as_os_str().as_bytes())?, CString::new(b.as_os_str().as_bytes())?);
    // SAFETY: both paths are NUL-terminated strings that outlive the call.
    if unsafe { libc::renamex_np(a.as_ptr(), b.as_ptr(), libc::RENAME_SWAP) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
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
    if !work_dir.exists() {
        return Ok(());
    }
    let own_exe = std::fs::canonicalize(own_exe)?;
    remove_entries(work_dir, |name, is_dir| {
        is_dir
            && name.starts_with(HELPER_COPY_PREFIX)
            && !std::fs::canonicalize(work_dir.join(name)).is_ok_and(|copy| own_exe.starts_with(copy))
    })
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

    fn names(dir: &Path) -> Vec<String> {
        std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect()
    }

    fn staged_and_target(dir: &Path) -> (PathBuf, PathBuf) {
        (bundle(&dir.join("staging"), "Dito.app", "new"), bundle(&dir.join("Applications"), "Dito.app", "old"))
    }

    #[test]
    fn a_swap_installs_the_new_app_and_keeps_the_old_one_as_backup() {
        let dir = tempfile::tempdir().unwrap();
        let (staged, target) = staged_and_target(dir.path());
        let backup = swap_app(&staged, &target, || Ok(())).unwrap();
        assert_eq!((marker(&target), marker(&backup.backup_path)), ("new".into(), "old".into()));
        let name = backup.backup_path.file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.starts_with(".Dito.app.new."), "the old app has the place of the new one: {name}");
        assert_eq!(backup.backup_path.parent(), target.parent());
        assert!(!staged.exists(), "on one volume the staged app is moved, not copied");
        backup.remove().unwrap();
        assert_eq!(names(target.parent().unwrap()), ["Dito.app"]);
    }

    #[test]
    fn a_staged_app_on_another_volume_is_copied() {
        let dir = tempfile::tempdir().unwrap();
        let (staged, target) = staged_and_target(dir.path());
        let other_volume = |_: &Path, _: &Path| Err(io::Error::from_raw_os_error(libc::EXDEV));
        let backup = swap_with(&staged, &target, || Ok(()), &exchange, &other_volume).unwrap();
        assert_eq!((marker(&target), marker(&staged)), ("new".into(), "new".into()));
        backup.rollback(&target).unwrap();
        assert_eq!((marker(&target), marker(&staged)), ("old".into(), "new".into()));
        assert_eq!(names(target.parent().unwrap()), ["Dito.app"]);
    }

    #[test]
    fn a_missing_target_leaves_its_folder_empty_and_the_new_app_staged() {
        let dir = tempfile::tempdir().unwrap();
        let (staged, target) = staged_and_target(dir.path());
        std::fs::remove_dir_all(&target).unwrap();
        assert!(matches!(swap_app(&staged, &target, || Ok(())), Err(SwapError::Failed(_))));
        assert!(names(target.parent().unwrap()).is_empty());
        assert_eq!(marker(&staged), "new");
    }

    fn refused(_: &Path, _: &Path) -> io::Result<()> {
        Err(io::Error::from_raw_os_error(libc::EPERM))
    }

    #[test]
    fn a_refused_exchange_falls_back_to_renames() {
        let dir = tempfile::tempdir().unwrap();
        let (staged, target) = staged_and_target(dir.path());
        let backup = swap_with(&staged, &target, || Ok(()), &refused, &rename).unwrap();
        assert_eq!((marker(&target), marker(&backup.backup_path)), ("new".into(), "old".into()));
        assert_eq!(names(target.parent().unwrap()).len(), 2, "only the app and its backup");
        backup.remove().unwrap();
        assert_eq!(names(target.parent().unwrap()), ["Dito.app"]);
    }

    #[test]
    fn the_old_app_comes_back_when_the_second_rename_fails() {
        let dir = tempfile::tempdir().unwrap();
        let (staged, target) = staged_and_target(dir.path());
        let new_app_refused = |from: &Path, to: &Path| {
            let is_new = from.file_name().unwrap().to_string_lossy().starts_with(".Dito.app.new.");
            if is_new && to == target { refused(from, to) } else { rename(from, to) }
        };
        let result = swap_with(&staged, &target, || Ok(()), &refused, &new_app_refused);
        assert!(matches!(result, Err(SwapError::RolledBack(_))), "{result:?}");
        assert_eq!((marker(&target), marker(&staged)), ("old".into(), "new".into()));
        assert_eq!(names(target.parent().unwrap()), ["Dito.app"]);
    }

    #[test]
    fn only_the_build_the_helper_came_from_counts_as_its_own() {
        let dir = tempfile::tempdir().unwrap();
        let own = dir.path().join("work/helper-1-0").join(HELPER_EXECUTABLE);
        write_script(&own, "alpha 5");
        let target = dir.path().join("Dito.app");
        assert!(!is_own_build(&target, &own), "no app");
        let bundled = helper_executable(&target.join("Contents/Helpers").join(HELPER_APP_NAME));
        write_script(&bundled, "alpha 5");
        assert!(is_own_build(&target, &own));
        write_script(&bundled, "alpha 6");
        assert!(!is_own_build(&target, &own), "another build was installed since");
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
    fn rollback_restores_the_previous_app_and_stages_the_new_one_again() {
        let dir = tempfile::tempdir().unwrap();
        let (staged, target) = staged_and_target(dir.path());
        swap_app(&staged, &target, || Ok(())).unwrap().rollback(&target).unwrap();
        assert_eq!((marker(&target), marker(&staged)), ("old".into(), "new".into()));
        assert_eq!(names(target.parent().unwrap()), ["Dito.app"]);
    }

    #[test]
    fn a_failed_check_before_the_swap_leaves_the_target_untouched_and_the_new_app_staged() {
        let dir = tempfile::tempdir().unwrap();
        let (staged, target) = staged_and_target(dir.path());
        let result = swap_app(&staged, &target, || {
            let entries = names(target.parent().unwrap());
            assert!(entries.iter().any(|name| name.starts_with(".Dito.app.new.")), "{entries:?}");
            Err(SwapError::Failed("relaunch detected".into()))
        });
        assert_eq!(result, Err(SwapError::Failed("relaunch detected".into())));
        assert_eq!((marker(&target), marker(&staged)), ("old".into(), "new".into()));
        assert_eq!(names(target.parent().unwrap()), ["Dito.app"]);
    }

    #[test]
    fn live_pids_leave_out_the_exited_app_and_dead_pids() {
        let alive = |pid| pid != 300;
        assert!(live_pids(&[], None, alive).is_empty());
        assert!(live_pids(&[100, 300], Some(100), alive).is_empty());
        assert_eq!(live_pids(&[100, 200, 300], Some(100), alive), [200]);
        assert_eq!(live_pids(&[100, 200, 300], None, alive), [100, 200]);
    }
}
