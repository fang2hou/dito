//! One `dito-updater` helper at a time. The helper holds an exclusive `fcntl` record lock on a file in the updater
//! work directory for its whole life; the kernel releases it when the process exits or crashes, so it never goes stale,
//! and the kernel itself reports the holder's pid, so there is no pid text to fall out of date.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};

pub const HELPER_LOCK_FILE_NAME: &str = "helper.lock";

pub fn helper_lock_path(work_dir: &Path) -> PathBuf {
    work_dir.join(HELPER_LOCK_FILE_NAME)
}

/// Keeps the helper's lock while it lives. A process loses its `fcntl` locks on a file when it closes any descriptor
/// of it, so the helper never opens the lock file a second time.
#[derive(Debug)]
pub struct HelperLock {
    _file: File,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HelperInstance {
    NotRunning,
    Running(u32),
}

/// `Ok(None)` when another helper holds the lock.
pub fn acquire_helper_lock(path: &Path) -> io::Result<Option<HelperLock>> {
    let file = open(path)?;
    let record = whole_file(libc::F_WRLCK);
    // SAFETY: `fcntl` with `F_SETLK` reads a valid `flock` record for a descriptor this `File` owns.
    if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETLK, &record) } == 0 {
        return Ok(Some(HelperLock { _file: file }));
    }
    let error = io::Error::last_os_error();
    match error.raw_os_error() {
        Some(libc::EAGAIN | libc::EACCES) => Ok(None),
        _ => Err(error),
    }
}

/// Asks the kernel who holds the lock. A process never sees its own lock this way, so only Dito asks.
pub fn running_helper(path: &Path) -> io::Result<HelperInstance> {
    let file = open(path)?;
    let mut record = whole_file(libc::F_WRLCK);
    // SAFETY: `fcntl` with `F_GETLK` writes into a valid `flock` record for a descriptor this `File` owns.
    if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETLK, &mut record) } != 0 {
        return Err(io::Error::last_os_error());
    }
    if record.l_type == libc::F_UNLCK {
        return Ok(HelperInstance::NotRunning);
    }
    let pid = u32::try_from(record.l_pid).map_err(|_| io::Error::other("the lock reports no holder"))?;
    Ok(HelperInstance::Running(pid))
}

fn whole_file(kind: libc::c_short) -> libc::flock {
    // SAFETY: `flock` is a plain C struct for which all zero bytes are valid; zero start and length cover the file.
    let mut record: libc::flock = unsafe { std::mem::zeroed() };
    record.l_type = kind;
    record.l_whence = libc::SEEK_SET as libc::c_short;
    record
}

fn open(path: &Path) -> io::Result<File> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path)
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};

    use super::*;

    const HOLDER_ENV: &str = "DITO_TEST_HELPER_LOCK_PATH";

    /// Run by `the_lock_probe_reports_the_pid_of_the_holding_process` as its child; does nothing on its own.
    #[test]
    #[ignore = "run as a child process by the lock probe test"]
    fn hold_the_helper_lock_as_a_child() {
        let Some(path) = std::env::var_os(HOLDER_ENV) else { return };
        let _lock = acquire_helper_lock(Path::new(&path)).unwrap().expect("the child gets the lock");
        println!("locked");
        std::thread::sleep(std::time::Duration::from_secs(30));
    }

    #[test]
    fn the_lock_probe_reports_the_pid_of_the_holding_process() {
        let dir = tempfile::tempdir().unwrap();
        let path = helper_lock_path(&dir.path().join("updater"));
        assert_eq!(running_helper(&path).unwrap(), HelperInstance::NotRunning);

        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "--nocapture", "updater::instance::tests::hold_the_helper_lock_as_a_child"])
            .env(HOLDER_ENV, &path)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        assert!(stdout.lines().map_while(Result::ok).any(|line| line == "locked"), "the child never took the lock");

        assert_eq!(running_helper(&path).unwrap(), HelperInstance::Running(child.id()));
        assert!(acquire_helper_lock(&path).unwrap().is_none(), "a second helper is refused");

        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(running_helper(&path).unwrap(), HelperInstance::NotRunning, "the kernel releases a dead holder");
        assert!(acquire_helper_lock(&path).unwrap().is_some(), "a later helper starts");
    }
}
