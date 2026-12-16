use std::io;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::{Mutex, PoisonError};

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool};
use objc2::{class, msg_send};
use objc2_foundation::{NSBundle, NSString};

#[link(name = "ServiceManagement", kind = "framework")]
unsafe extern "C" {}

const RELEASE_BUNDLE_ID: &str = "com.fang2hou.dito";
const DEV_BUNDLE_ID: &str = "com.fang2hou.dito-dev";

const SM_STATUS_NOT_REGISTERED: isize = 0;
const SM_STATUS_ENABLED: isize = 1;

const SM_ERROR_JOB_NOT_FOUND: isize = 6;
const SM_ERROR_ALREADY_REGISTERED: isize = 12;

const SM_ERROR_DOMAINS: [&str; 4] =
    ["SMAppServiceErrorDomain", "kSMErrorDomainFramework", "kSMErrorDomainLaunchd", "kSMErrorDomainIPC"];

/// Serializes login-item OS operations so startup migration and user toggles in Settings cannot race.
static LOGIN_ITEM_LOCK: Mutex<()> = Mutex::new(());

fn legacy_agent_path_in(home: &Path, label: &str) -> PathBuf {
    home.join("Library/LaunchAgents").join(format!("{label}.plist"))
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

fn current_bundle() -> (String, Option<String>) {
    crate::with_autorelease_pool(|| {
        let bundle = NSBundle::mainBundle();
        let path = bundle.bundlePath().to_string();
        let id = bundle.bundleIdentifier().map(|s| s.to_string());
        (path, id)
    })
}

/// Only release `.app` bundles whose runtime `CFBundleIdentifier` is `com.fang2hou.dito` may register with
/// `SMAppService.mainApp` or delete the release LaunchAgent plist. This rejects debug builds, bare binaries, and
/// `cargo run --release` wrapped in `DitoDev.app` (`com.fang2hou.dito-dev`).
fn is_eligible_release_bundle(debug_assertions: bool, bundle_path: &str, bundle_id: Option<&str>) -> bool {
    !debug_assertions && bundle_path.ends_with(".app") && bundle_id == Some(RELEASE_BUNDLE_ID)
}

/// Which legacy LaunchAgent plist a non-release build may clean up on toggle: only `com.fang2hou.dito-dev`, never the
/// installed release app's `com.fang2hou.dito.plist`.
fn dev_legacy_plist_label(debug_assertions: bool, bundle_id: Option<&str>) -> Option<&'static str> {
    if debug_assertions || bundle_id == Some(DEV_BUNDLE_ID) { Some(DEV_BUNDLE_ID) } else { None }
}

fn remove_legacy_plist_in(home: &Path, label: &str) -> io::Result<bool> {
    let path = legacy_agent_path_in(home, label);
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

fn is_sm_error_domain(domain: Option<&str>) -> bool {
    domain.is_some_and(|d| SM_ERROR_DOMAINS.contains(&d))
}

fn is_already_in_desired_state(
    enabled: bool,
    status_after: isize,
    error_domain: Option<&str>,
    error_code: isize,
) -> bool {
    let sm_domain = is_sm_error_domain(error_domain);
    if enabled {
        (sm_domain && error_code == SM_ERROR_ALREADY_REGISTERED) || status_after == SM_STATUS_ENABLED
    } else {
        (sm_domain && error_code == SM_ERROR_JOB_NOT_FOUND) || status_after == SM_STATUS_NOT_REGISTERED
    }
}

fn main_app_service_status() -> isize {
    crate::with_autorelease_pool(|| {
        // SAFETY: `SMAppService` is a macOS 13+ class in `ServiceManagement.framework`; `mainAppService` returns a
        // valid autoreleased singleton instance and `status` returns an `NSInteger` (`SMAppServiceStatus`).
        unsafe {
            let service: *const AnyObject = msg_send![class!(SMAppService), mainAppService];
            if service.is_null() {
                return SM_STATUS_NOT_REGISTERED;
            }
            msg_send![service, status]
        }
    })
}

fn apply_sm_app_service(enabled: bool) -> io::Result<()> {
    crate::with_autorelease_pool(|| {
        // SAFETY: `SMAppService.mainAppService` is a macOS 13+ class property in `ServiceManagement.framework`.
        // `registerAndReturnError:` and `unregisterAndReturnError:` take an autoreleasing `NSError**` out-parameter,
        // safe inside `with_autorelease_pool`.
        unsafe {
            let service: *const AnyObject = msg_send![class!(SMAppService), mainAppService];
            if service.is_null() {
                return Err(io::Error::other("SMAppService.mainAppService returned nil"));
            }
            let mut error: *mut AnyObject = ptr::null_mut();
            let ok: Bool = if enabled {
                msg_send![service, registerAndReturnError: &mut error]
            } else {
                msg_send![service, unregisterAndReturnError: &mut error]
            };
            if ok.as_bool() {
                return Ok(());
            }
            let status_after: isize = msg_send![service, status];
            let (domain, code, message) = if error.is_null() {
                (None, 0isize, "unknown SMAppService error".to_owned())
            } else {
                let domain: Option<Retained<NSString>> = msg_send![error, domain];
                let code: isize = msg_send![error, code];
                let desc: Option<Retained<NSString>> = msg_send![error, localizedDescription];
                let text = desc.map(|s| s.to_string()).unwrap_or_else(|| format!("SMAppService error {code}"));
                (domain.map(|s| s.to_string()), code, text)
            };
            if is_already_in_desired_state(enabled, status_after, domain.as_deref(), code) {
                return Ok(());
            }
            Err(io::Error::other(message))
        }
    })
}

fn set_launch_at_login_with(
    lock: &Mutex<()>,
    enabled: bool,
    home: Option<&Path>,
    debug_assertions: bool,
    bundle_path: &str,
    bundle_id: Option<&str>,
    apply_service: impl FnOnce(bool) -> io::Result<()>,
) -> io::Result<()> {
    let _guard = lock.lock().unwrap_or_else(PoisonError::into_inner);
    if !is_eligible_release_bundle(debug_assertions, bundle_path, bundle_id) {
        if let (Some(home), Some(label)) = (home, dev_legacy_plist_label(debug_assertions, bundle_id))
            && remove_legacy_plist_in(home, label)?
        {
            tracing::info!("removed legacy LaunchAgent plist for {label}");
        }
        tracing::debug!(enabled, "skipping SMAppService login item in non-release or unbundled build");
        return Ok(());
    }
    if enabled {
        // Apply SMAppService first so a failed enable keeps the legacy plist as the startup retry marker.
        apply_service(true)?;
        if let Some(home) = home
            && remove_legacy_plist_in(home, RELEASE_BUNDLE_ID)?
        {
            tracing::info!("removed legacy LaunchAgent plist for {RELEASE_BUNDLE_ID}");
        }
        Ok(())
    } else {
        let unregister = apply_service(false);
        if let Some(home) = home
            && remove_legacy_plist_in(home, RELEASE_BUNDLE_ID)?
        {
            tracing::info!("removed legacy LaunchAgent plist for {RELEASE_BUNDLE_ID}");
        }
        unregister
    }
}

fn migrate_legacy_launch_agent_with(
    lock: &Mutex<()>,
    launch_at_login_configured: impl FnOnce() -> bool,
    home: Option<&Path>,
    debug_assertions: bool,
    bundle_path: &str,
    bundle_id: Option<&str>,
    register_service: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    let _guard = lock.lock().unwrap_or_else(PoisonError::into_inner);
    if !is_eligible_release_bundle(debug_assertions, bundle_path, bundle_id) {
        return Ok(());
    }
    let Some(home) = home else { return Ok(()) };
    let path = legacy_agent_path_in(home, RELEASE_BUNDLE_ID);
    if !path.exists() {
        return Ok(());
    }
    let configured = launch_at_login_configured();
    if configured {
        // Register before deleting the legacy plist so a transient failure retries on the next startup.
        register_service()?;
    }
    if remove_legacy_plist_in(home, RELEASE_BUNDLE_ID)? {
        tracing::info!(launch_at_login_configured = configured, "removed legacy LaunchAgent plist on startup");
    }
    Ok(())
}

pub fn set_launch_at_login(enabled: bool) -> io::Result<()> {
    let home = home_dir();
    let (bundle_path, bundle_id) = current_bundle();
    set_launch_at_login_with(
        &LOGIN_ITEM_LOCK,
        enabled,
        home.as_deref(),
        cfg!(debug_assertions),
        &bundle_path,
        bundle_id.as_deref(),
        apply_sm_app_service,
    )
}

pub fn launch_at_login_enabled() -> bool {
    let (bundle_path, bundle_id) = current_bundle();
    if !is_eligible_release_bundle(cfg!(debug_assertions), &bundle_path, bundle_id.as_deref()) {
        return false;
    }
    main_app_service_status() == SM_STATUS_ENABLED
}

/// Removes a legacy `~/Library/LaunchAgents/com.fang2hou.dito.plist` left by earlier releases and registers
/// `SMAppService.mainApp` when launch at login is configured. Runs only in release `.app` bundles with
/// `CFBundleIdentifier == com.fang2hou.dito`, reading `launch_at_login_configured` inside the login-item lock so it
/// cannot race with a user toggle in Settings.
pub fn migrate_legacy_launch_agent(launch_at_login_configured: impl FnOnce() -> bool) -> io::Result<()> {
    let home = home_dir();
    let (bundle_path, bundle_id) = current_bundle();
    migrate_legacy_launch_agent_with(
        &LOGIN_ITEM_LOCK,
        launch_at_login_configured,
        home.as_deref(),
        cfg!(debug_assertions),
        &bundle_path,
        bundle_id.as_deref(),
        || apply_sm_app_service(true),
    )
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use super::*;

    struct TempHome(PathBuf);

    impl TempHome {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!("dito-login-item-test-{}-{n}", std::process::id()));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempHome {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn write_legacy_plist(home: &Path, label: &str) -> PathBuf {
        let path = legacy_agent_path_in(home, label);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "<plist/>").unwrap();
        path
    }

    #[test]
    fn bundle_eligibility_requires_release_app_bundle_with_release_identifier() {
        assert!(is_eligible_release_bundle(false, "/Applications/Dito.app", Some(RELEASE_BUNDLE_ID)));
        assert!(!is_eligible_release_bundle(true, "/Applications/Dito.app", Some(RELEASE_BUNDLE_ID)));
        assert!(!is_eligible_release_bundle(false, "/tmp/dev-123/DitoDev.app", Some(DEV_BUNDLE_ID)));
        assert!(!is_eligible_release_bundle(false, "/Users/me/target/release", Some(RELEASE_BUNDLE_ID)));
        assert!(!is_eligible_release_bundle(false, "/Applications/Dito.app", None));
        assert!(!is_eligible_release_bundle(false, "/Applications/Other.app", Some("com.example.other")));
    }

    #[test]
    fn release_binary_in_dev_wrapper_never_calls_service_or_deletes_release_plist() {
        let lock = Mutex::new(());
        let home = TempHome::new();
        let release_plist = write_legacy_plist(home.path(), RELEASE_BUNDLE_ID);
        let dev_plist = write_legacy_plist(home.path(), DEV_BUNDLE_ID);
        let called = Cell::new(false);

        set_launch_at_login_with(
            &lock,
            true,
            Some(home.path()),
            false,
            "/tmp/dev-123/DitoDev.app",
            Some(DEV_BUNDLE_ID),
            |_| {
                called.set(true);
                Ok(())
            },
        )
        .unwrap();

        assert!(release_plist.exists(), "DitoDev.app must never delete the installed release plist");
        assert!(!dev_plist.exists(), "DitoDev.app cleans up only its own dev plist");
        assert!(!called.get(), "SMAppService is never called from DitoDev.app");
        assert!(!launch_at_login_enabled(), "debug or unbundled builds always report false");
    }

    #[test]
    fn failed_registration_keeps_legacy_plist_as_retry_marker() {
        let lock = Mutex::new(());
        let home = TempHome::new();
        let plist = write_legacy_plist(home.path(), RELEASE_BUNDLE_ID);

        let err = set_launch_at_login_with(
            &lock,
            true,
            Some(home.path()),
            false,
            "/Applications/Dito.app",
            Some(RELEASE_BUNDLE_ID),
            |_| Err(io::Error::other("transient failure")),
        );
        assert!(err.is_err());
        assert!(plist.exists(), "legacy plist must stay on disk when registration fails");

        let err = migrate_legacy_launch_agent_with(
            &lock,
            || true,
            Some(home.path()),
            false,
            "/Applications/Dito.app",
            Some(RELEASE_BUNDLE_ID),
            || Err(io::Error::other("transient failure")),
        );
        assert!(err.is_err());
        assert!(plist.exists(), "startup migration must keep the legacy plist when registration fails");

        migrate_legacy_launch_agent_with(
            &lock,
            || true,
            Some(home.path()),
            false,
            "/Applications/Dito.app",
            Some(RELEASE_BUNDLE_ID),
            || Ok(()),
        )
        .unwrap();
        assert!(!plist.exists(), "legacy plist is removed once registration succeeds");
    }

    #[test]
    fn release_bundle_applies_service_state_then_removes_legacy_plist() {
        let lock = Mutex::new(());
        let home = TempHome::new();
        let plist = write_legacy_plist(home.path(), RELEASE_BUNDLE_ID);
        let applied = Cell::new(None);
        let plist_existed_during_register = Cell::new(false);

        set_launch_at_login_with(
            &lock,
            true,
            Some(home.path()),
            false,
            "/Applications/Dito.app",
            Some(RELEASE_BUNDLE_ID),
            |enabled| {
                plist_existed_during_register.set(plist.exists());
                applied.set(Some(enabled));
                Ok(())
            },
        )
        .unwrap();
        assert!(plist_existed_during_register.get(), "plist is deleted only after register succeeds");
        assert!(!plist.exists());
        assert_eq!(applied.get(), Some(true));

        let plist = write_legacy_plist(home.path(), RELEASE_BUNDLE_ID);
        set_launch_at_login_with(
            &lock,
            false,
            Some(home.path()),
            false,
            "/Applications/Dito.app",
            Some(RELEASE_BUNDLE_ID),
            |enabled| {
                applied.set(Some(enabled));
                Ok(())
            },
        )
        .unwrap();
        assert!(!plist.exists());
        assert_eq!(applied.get(), Some(false));
    }

    #[test]
    fn startup_migration_reads_live_setting_and_serializes_with_toggles() {
        let lock = Arc::new(Mutex::new(()));
        let home = TempHome::new();
        let plist = write_legacy_plist(home.path(), RELEASE_BUNDLE_ID);
        let configured = Arc::new(AtomicBool::new(false));
        let registered = Cell::new(0);

        // User already toggled launch_at_login off before migration ran: remove plist without registering.
        migrate_legacy_launch_agent_with(
            &lock,
            || configured.load(Ordering::SeqCst),
            Some(home.path()),
            false,
            "/Applications/Dito.app",
            Some(RELEASE_BUNDLE_ID),
            || {
                registered.set(registered.get() + 1);
                Ok(())
            },
        )
        .unwrap();
        assert!(!plist.exists());
        assert_eq!(registered.get(), 0);

        // Concurrent toggle off while migration holds the lock finishes strictly after migration, leaving it disabled.
        let _plist = write_legacy_plist(home.path(), RELEASE_BUNDLE_ID);
        configured.store(true, Ordering::SeqCst);
        let events = Arc::new(Mutex::new(Vec::<&'static str>::new()));
        let entered_migration = Arc::new(AtomicBool::new(false));
        let release_migration = Arc::new(AtomicBool::new(false));

        let lock_m = lock.clone();
        let home_m = home.path().to_path_buf();
        let cfg_m = configured.clone();
        let events_m = events.clone();
        let entered_m = entered_migration.clone();
        let release_m = release_migration.clone();
        let migration_thread = std::thread::spawn(move || {
            migrate_legacy_launch_agent_with(
                &lock_m,
                || cfg_m.load(Ordering::SeqCst),
                Some(&home_m),
                false,
                "/Applications/Dito.app",
                Some(RELEASE_BUNDLE_ID),
                || {
                    events_m.lock().unwrap().push("migrate_register");
                    entered_m.store(true, Ordering::SeqCst);
                    while !release_m.load(Ordering::SeqCst) {
                        std::thread::yield_now();
                    }
                    Ok(())
                },
            )
            .unwrap();
        });

        while !entered_migration.load(Ordering::SeqCst) {
            std::thread::yield_now();
        }
        let lock_t = lock.clone();
        let home_t = home.path().to_path_buf();
        let events_t = events.clone();
        let toggle_thread = std::thread::spawn(move || {
            set_launch_at_login_with(
                &lock_t,
                false,
                Some(&home_t),
                false,
                "/Applications/Dito.app",
                Some(RELEASE_BUNDLE_ID),
                |enabled| {
                    assert!(!enabled);
                    events_t.lock().unwrap().push("toggle_unregister");
                    Ok(())
                },
            )
            .unwrap();
        });

        release_migration.store(true, Ordering::SeqCst);
        migration_thread.join().unwrap();
        toggle_thread.join().unwrap();
        assert_eq!(*events.lock().unwrap(), vec!["migrate_register", "toggle_unregister"]);
    }

    #[test]
    fn idempotent_sm_errors_require_service_management_domain() {
        const REQUIRES_APPROVAL: isize = 2;
        const INVALID_SIGNATURE: isize = 3;
        const INTERNAL_FAILURE: isize = 2;
        const LAUNCH_DENIED: isize = 11;

        assert!(is_already_in_desired_state(
            true,
            SM_STATUS_NOT_REGISTERED,
            Some("SMAppServiceErrorDomain"),
            SM_ERROR_ALREADY_REGISTERED
        ));
        assert!(is_already_in_desired_state(
            true,
            SM_STATUS_ENABLED,
            Some("SMAppServiceErrorDomain"),
            INTERNAL_FAILURE
        ));
        // NSPOSIXErrorDomain code 12 is ENOMEM, not kSMErrorAlreadyRegistered.
        assert!(!is_already_in_desired_state(
            true,
            SM_STATUS_NOT_REGISTERED,
            Some("NSPOSIXErrorDomain"),
            SM_ERROR_ALREADY_REGISTERED
        ));
        assert!(!is_already_in_desired_state(true, REQUIRES_APPROVAL, Some("SMAppServiceErrorDomain"), LAUNCH_DENIED));
        assert!(!is_already_in_desired_state(
            true,
            SM_STATUS_NOT_REGISTERED,
            Some("SMAppServiceErrorDomain"),
            INVALID_SIGNATURE
        ));

        assert!(is_already_in_desired_state(
            false,
            SM_STATUS_ENABLED,
            Some("kSMErrorDomainLaunchd"),
            SM_ERROR_JOB_NOT_FOUND
        ));
        assert!(is_already_in_desired_state(
            false,
            SM_STATUS_NOT_REGISTERED,
            Some("SMAppServiceErrorDomain"),
            INTERNAL_FAILURE
        ));
        // NSPOSIXErrorDomain code 6 is ENXIO, not kSMErrorJobNotFound.
        assert!(!is_already_in_desired_state(
            false,
            SM_STATUS_ENABLED,
            Some("NSPOSIXErrorDomain"),
            SM_ERROR_JOB_NOT_FOUND
        ));
        assert!(!is_already_in_desired_state(
            false,
            REQUIRES_APPROVAL,
            Some("SMAppServiceErrorDomain"),
            INTERNAL_FAILURE
        ));
    }
}
