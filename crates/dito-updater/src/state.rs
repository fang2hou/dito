use std::path::PathBuf;

use dito_core::i18n::Tr;
use dito_core::updater::UpdateError;
use dito_platform::updater::{Installability, UnsupportedReason};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallStep {
    QuittingMainApp,
    SwappingBundle,
    Relaunching,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RetryTarget {
    Download,
    Install { staged_app: PathBuf },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdaterState {
    Available,
    NonReplaceable { reason: UnsupportedReason },
    Downloading { done: u64, total: u64, cancelling: bool },
    Verifying,
    Ready { staged_app: PathBuf, recording: bool },
    Installing { step: InstallStep },
    Error { error: UpdateError, retry_target: RetryTarget },
}

impl UpdaterState {
    pub fn initial(installability: Installability) -> Self {
        match installability {
            Installability::Installable { .. } => Self::Available,
            Installability::Unsupported(reason) => Self::NonReplaceable { reason },
        }
    }

    pub fn can_close(&self) -> bool {
        !matches!(self, Self::Installing { .. })
    }
}

pub fn download_fraction(done: u64, total: u64) -> f32 {
    if total == 0 {
        return 0.0;
    }
    (done as f64 / total as f64).clamp(0.0, 1.0) as f32
}

pub fn download_percent(done: u64, total: u64) -> u8 {
    (download_fraction(done, total) * 100.0).round() as u8
}

pub fn format_mb(bytes: u64) -> String {
    let mb = bytes as f64 / (1024.0 * 1024.0);
    format!("{mb:.1} MB")
}

pub fn manual_reason_key(reason: UnsupportedReason) -> Tr {
    match reason {
        UnsupportedReason::DebugBuild | UnsupportedReason::NotBundled => Tr::UpdaterManualDevBody,
        UnsupportedReason::AppTranslocation | UnsupportedReason::ReadOnlyVolume | UnsupportedReason::NotWritable => {
            Tr::UpdaterManualLocationBody
        }
    }
}

pub fn error_message_key(error: &UpdateError) -> Tr {
    match error {
        UpdateError::Network(_) => Tr::UpdaterErrorNetwork,
        UpdateError::RateLimited => Tr::UpdaterErrorRateLimit,
        UpdateError::VerificationFailed(_) => Tr::UpdaterErrorVerification,
        UpdateError::QuitTimeout => Tr::UpdaterErrorQuitTimeout,
        UpdateError::SwapRolledBack(_) => Tr::UpdaterErrorRollback,
        UpdateError::Io(_) | UpdateError::SwapFailed(_) | UpdateError::Cancelled | UpdateError::Disabled => {
            Tr::UpdaterErrorGeneric
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initial_state_follows_preflight_installability() {
        assert_eq!(
            UpdaterState::initial(Installability::Installable { target_app: PathBuf::from("/Applications/Dito.app") }),
            UpdaterState::Available
        );
        assert_eq!(
            UpdaterState::initial(Installability::Unsupported(UnsupportedReason::DebugBuild)),
            UpdaterState::NonReplaceable { reason: UnsupportedReason::DebugBuild }
        );
    }

    #[test]
    fn close_is_blocked_only_while_installing() {
        assert!(UpdaterState::Available.can_close());
        assert!(UpdaterState::Downloading { done: 10, total: 100, cancelling: false }.can_close());
        assert!(UpdaterState::Downloading { done: 10, total: 100, cancelling: true }.can_close());
        assert!(UpdaterState::Verifying.can_close());
        assert!(UpdaterState::Ready { staged_app: PathBuf::from("/tmp/Dito.app"), recording: true }.can_close());
        assert!(!UpdaterState::Installing { step: InstallStep::QuittingMainApp }.can_close());
        assert!(!UpdaterState::Installing { step: InstallStep::SwappingBundle }.can_close());
        assert!(!UpdaterState::Installing { step: InstallStep::Relaunching }.can_close());
    }

    #[test]
    fn download_metrics_clamp_and_format_cleanly() {
        assert_eq!(download_fraction(0, 0), 0.0);
        assert_eq!(download_percent(0, 0), 0);
        assert_eq!(download_percent(39, 100), 39);
        assert_eq!(download_percent(200, 100), 100);
        assert_eq!(format_mb(48 * 1024 * 1024 + 209_715), "48.2 MB");
    }

    #[test]
    fn error_and_manual_reasons_map_to_expected_copy() {
        assert_eq!(manual_reason_key(UnsupportedReason::DebugBuild), Tr::UpdaterManualDevBody);
        assert_eq!(manual_reason_key(UnsupportedReason::NotBundled), Tr::UpdaterManualDevBody);
        assert_eq!(manual_reason_key(UnsupportedReason::AppTranslocation), Tr::UpdaterManualLocationBody);
        assert_eq!(manual_reason_key(UnsupportedReason::ReadOnlyVolume), Tr::UpdaterManualLocationBody);
        assert_eq!(manual_reason_key(UnsupportedReason::NotWritable), Tr::UpdaterManualLocationBody);

        assert_eq!(error_message_key(&UpdateError::Network("timeout".into())), Tr::UpdaterErrorNetwork);
        assert_eq!(error_message_key(&UpdateError::RateLimited), Tr::UpdaterErrorRateLimit);
        assert_eq!(error_message_key(&UpdateError::VerificationFailed("bad sig".into())), Tr::UpdaterErrorVerification);
        assert_eq!(error_message_key(&UpdateError::QuitTimeout), Tr::UpdaterErrorQuitTimeout);
        assert_eq!(error_message_key(&UpdateError::SwapRolledBack("rename".into())), Tr::UpdaterErrorRollback);
        assert_eq!(error_message_key(&UpdateError::SwapFailed("disk".into())), Tr::UpdaterErrorGeneric);
    }
}
