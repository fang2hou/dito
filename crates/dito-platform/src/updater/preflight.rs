//! Whether this copy of Dito can replace itself. Anything unusual about where it runs means a manual download instead.

use std::ffi::CString;
use std::mem::MaybeUninit;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use objc2_foundation::{NSBundle, NSString};

pub const DEV_BUNDLE_ID: &str = "com.fang2hou.dito-dev";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Installability {
    Installable { target_app: PathBuf },
    Unsupported(UnsupportedReason),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnsupportedReason {
    /// A debug build or the `DitoDev.app` wrapper: replacing it would lose the developer's build.
    DebugBuild,
    NotBundled,
    /// Gatekeeper runs a quarantined app from a randomized read-only copy until the user moves it.
    AppTranslocation,
    ReadOnlyVolume,
    NotWritable,
}

/// The running `.app`, or `None` for a bare binary such as `cargo run`.
pub fn current_app_bundle_path() -> Option<PathBuf> {
    crate::with_autorelease_pool(|| {
        let path = NSBundle::mainBundle().bundlePath().to_string();
        path.ends_with(".app").then(|| PathBuf::from(path))
    })
}

fn current_bundle_id() -> Option<String> {
    crate::with_autorelease_pool(|| NSBundle::mainBundle().bundleIdentifier().map(|id| id.to_string()))
}

/// Reads `CFBundleIdentifier` from an `.app` bundle on disk, so the standalone helper can check the target app rather
/// than its own helper binary.
pub fn bundle_identifier_at(app_path: &Path) -> Option<String> {
    let path = app_path.to_str()?;
    crate::with_autorelease_pool(|| {
        let bundle = NSBundle::bundleWithPath(&NSString::from_str(path))?;
        bundle.bundleIdentifier().map(|id| id.to_string())
    })
}

pub fn assess_current_app() -> Installability {
    assess_installability(cfg!(debug_assertions), current_bundle_id().as_deref(), current_app_bundle_path().as_deref())
}

pub fn assess_installability(is_debug: bool, bundle_id: Option<&str>, app_path: Option<&Path>) -> Installability {
    use UnsupportedReason::*;
    let unsupported = Installability::Unsupported;
    if is_debug || bundle_id == Some(DEV_BUNDLE_ID) {
        return unsupported(DebugBuild);
    }
    let Some(app) = app_path.filter(|path| path.extension().is_some_and(|ext| ext == "app") && path.is_dir()) else {
        return unsupported(NotBundled);
    };
    let text = app.to_string_lossy();
    if text.contains("/AppTranslocation/") {
        return unsupported(AppTranslocation);
    }
    if text.starts_with("/Volumes/") || is_read_only_volume(app) {
        return unsupported(ReadOnlyVolume);
    }
    match app.parent() {
        Some(parent) if is_writable(parent) => Installability::Installable { target_app: app.to_owned() },
        _ => unsupported(NotWritable),
    }
}

fn c_path(path: &Path) -> Option<CString> {
    CString::new(path.as_os_str().as_bytes()).ok()
}

fn is_read_only_volume(path: &Path) -> bool {
    let Some(path) = c_path(path) else { return false };
    let mut stat = MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: `path` is a NUL-terminated string and `stat` is valid for one `statfs` write.
    if unsafe { libc::statfs(path.as_ptr(), stat.as_mut_ptr()) } != 0 {
        return false;
    }
    // SAFETY: `statfs` returned 0, so it filled `stat`.
    let stat = unsafe { stat.assume_init() };
    stat.f_flags & libc::MNT_RDONLY as u32 != 0
}

/// The swap renames the bundle within its folder, which needs write access to the folder, not to the bundle.
fn is_writable(dir: &Path) -> bool {
    let Some(dir) = c_path(dir) else { return false };
    // SAFETY: `dir` is a NUL-terminated string that outlives the call.
    unsafe { libc::access(dir.as_ptr(), libc::W_OK) == 0 }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    fn app_in(dir: &Path) -> PathBuf {
        let app = dir.join("Dito.app");
        std::fs::create_dir_all(app.join("Contents")).unwrap();
        app
    }

    #[test]
    fn a_release_bundle_in_a_writable_folder_is_installable() {
        let dir = tempfile::tempdir().unwrap();
        let app = app_in(dir.path());
        let assessed = assess_installability(false, Some("com.fang2hou.dito"), Some(&app));
        assert_eq!(assessed, Installability::Installable { target_app: app });
    }

    #[test]
    fn development_and_unbundled_runs_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let app = app_in(dir.path());
        let refused = |reason| Installability::Unsupported(reason);
        assert_eq!(
            assess_installability(true, Some("com.fang2hou.dito"), Some(&app)),
            refused(UnsupportedReason::DebugBuild)
        );
        assert_eq!(
            assess_installability(false, Some(DEV_BUNDLE_ID), Some(&app)),
            refused(UnsupportedReason::DebugBuild)
        );
        assert_eq!(assess_installability(false, None, None), refused(UnsupportedReason::NotBundled));
        let binary = dir.path().join("dito");
        std::fs::write(&binary, b"").unwrap();
        assert_eq!(assess_installability(false, None, Some(&binary)), refused(UnsupportedReason::NotBundled));
        let missing = dir.path().join("Gone.app");
        assert_eq!(assess_installability(false, None, Some(&missing)), refused(UnsupportedReason::NotBundled));
    }

    #[test]
    fn translocated_mounted_and_locked_locations_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let translocated = app_in(&dir.path().join("AppTranslocation/0A1B/d"));
        assert_eq!(
            assess_installability(false, None, Some(&translocated)),
            Installability::Unsupported(UnsupportedReason::AppTranslocation)
        );
        assert!(!is_read_only_volume(dir.path()));
        assert!(is_read_only_volume(Path::new("/System")), "the sealed system volume is read-only");

        let locked = dir.path().join("locked");
        let app = app_in(&locked);
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
        let assessed = assess_installability(false, None, Some(&app));
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(assessed, Installability::Unsupported(UnsupportedReason::NotWritable));
    }
}
