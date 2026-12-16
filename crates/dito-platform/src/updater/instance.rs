//! One `dito-updater` helper at a time. The helper holds an exclusive `flock` on a file in the updater work directory
//! for its whole life and writes its pid there; the kernel releases the lock when the process exits or crashes, so it
//! never goes stale, and a pid read from a held lock cannot have been reused.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, Write};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};

pub const HELPER_LOCK_FILE_NAME: &str = "helper.lock";

pub fn helper_lock_path(work_dir: &Path) -> PathBuf {
    work_dir.join(HELPER_LOCK_FILE_NAME)
}

/// Keeps the helper's lock while it lives.
#[derive(Debug)]
pub struct HelperLock {
    _file: File,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HelperInstance {
    NotRunning,
    /// `None` while the helper has taken the lock but not yet written its pid.
    Running(Option<u32>),
}

/// `Ok(None)` when another helper holds the lock.
pub fn acquire_helper_lock(path: &Path) -> io::Result<Option<HelperLock>> {
    let mut file = open(path)?;
    if !try_lock(&file)? {
        return Ok(None);
    }
    file.set_len(0)?;
    file.rewind()?;
    write!(file, "{}", std::process::id())?;
    file.flush()?;
    Ok(Some(HelperLock { _file: file }))
}

/// Probes with the same lock: a free lock is released again at once.
pub fn running_helper(path: &Path) -> io::Result<HelperInstance> {
    let mut file = open(path)?;
    if try_lock(&file)? {
        return Ok(HelperInstance::NotRunning);
    }
    let mut text = String::new();
    file.read_to_string(&mut text)?;
    Ok(HelperInstance::Running(text.trim().parse().ok()))
}

fn open(path: &Path) -> io::Result<File> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path)
}

fn try_lock(file: &File) -> io::Result<bool> {
    // SAFETY: `flock` on a descriptor this `File` owns; the lock goes away with the descriptor.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        return Ok(true);
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(libc::EWOULDBLOCK) { Ok(false) } else { Err(error) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_helper_holds_the_lock_and_its_pid_until_it_exits() {
        let dir = tempfile::tempdir().unwrap();
        let path = helper_lock_path(&dir.path().join("updater"));
        assert_eq!(running_helper(&path).unwrap(), HelperInstance::NotRunning);
        assert_eq!(running_helper(&path).unwrap(), HelperInstance::NotRunning, "the probe releases the lock");

        let held = acquire_helper_lock(&path).unwrap().expect("the first helper gets the lock");
        assert!(acquire_helper_lock(&path).unwrap().is_none(), "a second helper is refused");
        assert_eq!(running_helper(&path).unwrap(), HelperInstance::Running(Some(std::process::id())));

        drop(held);
        assert_eq!(running_helper(&path).unwrap(), HelperInstance::NotRunning);
        assert!(acquire_helper_lock(&path).unwrap().is_some(), "a later helper starts after the first one exits");
    }

    #[test]
    fn a_lock_held_by_another_process_is_seen_until_that_process_dies() {
        let dir = tempfile::tempdir().unwrap();
        let path = helper_lock_path(dir.path());
        // `perl` ships with macOS and can take the same `flock` and then wait.
        let script = "use Fcntl ':flock'; open(my $f, '+>', $ARGV[0]) or die; flock($f, LOCK_EX) or die; \
                      print $f $$; $f->flush; print STDOUT \"locked\\n\"; STDOUT->flush; sleep 30";
        let mut child = std::process::Command::new("/usr/bin/perl")
            .args(["-e", script])
            .arg(&path)
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut ready = String::new();
        io::BufRead::read_line(&mut io::BufReader::new(child.stdout.take().unwrap()), &mut ready).unwrap();
        assert_eq!(ready.trim(), "locked");
        assert_eq!(running_helper(&path).unwrap(), HelperInstance::Running(Some(child.id())));
        assert!(acquire_helper_lock(&path).unwrap().is_none());

        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(running_helper(&path).unwrap(), HelperInstance::NotRunning, "the kernel releases a dead holder");
    }
}
