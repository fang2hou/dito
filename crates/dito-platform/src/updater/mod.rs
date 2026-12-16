//! macOS half of the auto-updater: whether this copy can update itself, staging and verifying the downloaded disk
//! image, and the swap once Dito has quit. The release check and download are in `dito-core::updater`.

pub mod busy;
pub mod preflight;
pub mod staging;
pub mod swap;

pub use busy::{BUSY_FILE_NAME, BusyState, busy_path, read_busy_state, write_busy_state};
pub use preflight::{
    Installability, UnsupportedReason, assess_current_app, assess_installability, current_app_bundle_path,
};
pub use staging::{
    MountedDmg, RELEASE_BUNDLE_ID, RELEASE_TEAM_ID, StagingError, copy_app_from_mount, mount_dmg_readonly,
    stage_release, verify_staged_app,
};
pub use swap::{
    SwapBackup, SwapError, atomic_swap_app, relaunch_app, request_app_quit, spawn_detached_updater, wait_for_pid_exit,
};
