//! macOS half of the auto-updater: whether this copy can update itself, staging and verifying the downloaded disk
//! image, and the swap once Dito has quit. The release check and download are in `dito-core::updater`.

pub mod busy;
pub mod cleanup;
pub mod instance;
pub mod preflight;
pub mod staging;
pub mod swap;

pub use busy::{
    BUSY_FILE_NAME, BUSY_STALE_AFTER, BusyState, busy_path, clear_busy_state, is_main_app_busy, is_pid_alive,
    read_busy_state, write_busy_state,
};
pub use cleanup::remove_update_leftovers;
pub use instance::{
    HELPER_LOCK_FILE_NAME, HelperInstance, HelperLock, acquire_helper_lock, helper_lock_path, running_helper,
};
pub use preflight::{
    Installability, UnsupportedReason, assess_current_app, assess_installability, bundle_identifier_at,
    current_app_bundle_path,
};
pub use staging::{
    MountedDmg, RELEASE_BUNDLE_ID, RELEASE_TEAM_ID, StagingError, copy_app_from_mount, mount_dmg_readonly,
    stage_release, verify_staged_app,
};
pub use swap::{
    HELPER_APP_NAME, HELPER_EXECUTABLE, SwapBackup, SwapError, activate_app, helper_language_args, is_own_build,
    live_running_pids, relaunch_app, remove_helper_copies, request_app_quit, spawn_detached_updater, swap_app,
    wait_for_pid_exit,
};
