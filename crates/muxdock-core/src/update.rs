//! Pure online-update state shared by the app, platform service, and Settings.
//!
//! Network access, signature verification, installation, and relaunch live in
//! `muxdock-platform`; this module only models user-visible state and policy.

/// Release channel selected by the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UpdateChannel {
    #[default]
    Stable,
    Beta,
}

impl UpdateChannel {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Beta => "beta",
        }
    }
}

/// Metadata shown before a user explicitly agrees to install an update.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateInfo {
    pub version: String,
    pub notes: Option<String>,
    pub published_at: Option<String>,
}

/// Bytes of the signed update artifact received so far.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DownloadProgress {
    pub received: u64,
    /// `None` when the server sent no `Content-Length`.
    pub total: Option<u64>,
}

impl DownloadProgress {
    /// Coarse position used to rate-limit progress reports: the whole percent
    /// when the size is known, otherwise whole MiB received. Reporting only
    /// when this changes keeps a large download to about a hundred UI
    /// updates instead of one per network read.
    #[must_use]
    pub fn report_step(&self) -> u64 {
        match self.total {
            Some(total) if total > 0 => {
                let percent = u128::from(self.received.min(total)) * 100 / u128::from(total);
                u64::try_from(percent).unwrap_or(100)
            }
            _ => self.received / (1024 * 1024),
        }
    }

    /// Whether every expected byte has arrived (signature verification and
    /// staging still follow).
    #[must_use]
    pub fn is_complete(&self) -> bool {
        self.total.is_some_and(|total| self.received >= total)
    }
}

/// User-visible update lifecycle.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum UpdateState {
    /// This binary was not compiled with an endpoint and verification key.
    Unavailable,
    /// Installation and updates are supplied by Microsoft Store rather than
    /// the direct-download updater embedded in installed MSI builds.
    MicrosoftStoreManaged,
    #[default]
    Idle,
    Checking,
    UpToDate,
    Available(UpdateInfo),
    /// A reviewed candidate is being downloaded and signature-verified while
    /// the user's sessions remain live.
    Downloading(UpdateInfo, DownloadProgress),
    /// The signed artifact is local and can be installed after a final channel
    /// re-check plus the normal graceful shutdown.
    Ready(UpdateInfo),
    /// The user requested restart and the promoted channel is being re-checked
    /// before any live session is closed.
    Verifying(UpdateInfo),
    Installing(UpdateInfo),
    Failed(String),
}

impl UpdateState {
    #[must_use]
    pub const fn can_check(&self) -> bool {
        matches!(
            self,
            Self::Idle | Self::UpToDate | Self::Available(_) | Self::Failed(_)
        )
    }

    /// Whether the quiet hourly check runs in this state: every state a check
    /// may start from, plus `Ready`, whose prepared release the channel may
    /// since have replaced (ADR-0297).
    #[must_use]
    pub const fn checks_hourly(&self) -> bool {
        self.can_check() || matches!(self, Self::Ready(_))
    }

    #[must_use]
    pub const fn can_download(&self) -> bool {
        matches!(self, Self::Available(_))
    }

    #[must_use]
    pub const fn can_install(&self) -> bool {
        matches!(self, Self::Ready(_))
    }

    #[must_use]
    pub fn available(&self) -> Option<&UpdateInfo> {
        match self {
            Self::Available(info)
            | Self::Downloading(info, _)
            | Self::Ready(info)
            | Self::Verifying(info)
            | Self::Installing(info) => Some(info),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn update() -> UpdateInfo {
        UpdateInfo {
            version: "0.2.0".to_owned(),
            notes: Some("Signed update".to_owned()),
            published_at: None,
        }
    }

    #[test]
    fn channels_have_stable_endpoint_names() {
        assert_eq!(UpdateChannel::Stable.as_str(), "stable");
        assert_eq!(UpdateChannel::Beta.as_str(), "beta");
    }

    #[test]
    fn available_update_can_download_but_only_ready_update_can_install() {
        assert!(!UpdateState::Idle.can_install());
        assert!(UpdateState::Available(update()).can_download());
        assert!(!UpdateState::Available(update()).can_install());
        assert!(UpdateState::Ready(update()).can_install());
        assert!(!UpdateState::Ready(update()).can_download());
        assert!(!UpdateState::Installing(update()).can_install());
    }

    #[test]
    fn check_is_blocked_only_while_busy_or_unavailable() {
        assert!(UpdateState::Idle.can_check());
        assert!(UpdateState::UpToDate.can_check());
        assert!(UpdateState::Failed("offline".to_owned()).can_check());
        assert!(!UpdateState::Unavailable.can_check());
        assert!(!UpdateState::MicrosoftStoreManaged.can_check());
        assert!(!UpdateState::Checking.can_check());
        assert!(!UpdateState::Downloading(update(), DownloadProgress::default()).can_check());
        assert!(!UpdateState::Ready(update()).can_check());
        assert!(!UpdateState::Verifying(update()).can_check());
        assert!(!UpdateState::Installing(update()).can_check());
    }

    #[test]
    fn hourly_check_also_runs_while_an_update_is_ready() {
        assert!(UpdateState::Idle.checks_hourly());
        assert!(UpdateState::Available(update()).checks_hourly());
        assert!(UpdateState::Failed("offline".to_owned()).checks_hourly());
        assert!(UpdateState::Ready(update()).checks_hourly());
        assert!(!UpdateState::Unavailable.checks_hourly());
        assert!(!UpdateState::MicrosoftStoreManaged.checks_hourly());
        assert!(!UpdateState::Checking.checks_hourly());
        assert!(!UpdateState::Downloading(update(), DownloadProgress::default()).checks_hourly());
        assert!(!UpdateState::Verifying(update()).checks_hourly());
        assert!(!UpdateState::Installing(update()).checks_hourly());
    }

    #[test]
    fn active_update_phases_keep_reviewed_metadata_visible() {
        let info = update();
        for state in [
            UpdateState::Downloading(info.clone(), DownloadProgress::default()),
            UpdateState::Ready(info.clone()),
            UpdateState::Verifying(info.clone()),
            UpdateState::Installing(info.clone()),
        ] {
            assert_eq!(state.available(), Some(&info));
        }
    }

    #[test]
    fn progress_reports_whole_percent_steps_when_size_is_known() {
        let at = |received| DownloadProgress {
            received,
            total: Some(1000),
        };
        assert_eq!(at(0).report_step(), 0);
        assert_eq!(at(9).report_step(), 0);
        assert_eq!(at(10).report_step(), 1);
        assert_eq!(at(999).report_step(), 99);
        assert_eq!(at(1000).report_step(), 100);
        assert_eq!(at(5000).report_step(), 100);
        assert!(!at(999).is_complete());
        assert!(at(1000).is_complete());
    }

    #[test]
    fn progress_without_content_length_steps_per_mebibyte() {
        let progress = DownloadProgress {
            received: 3 * 1024 * 1024 + 7,
            total: None,
        };
        assert_eq!(progress.report_step(), 3);
        assert!(!progress.is_complete());
        let empty = DownloadProgress {
            received: 0,
            total: Some(0),
        };
        assert_eq!(empty.report_step(), 0);
        assert!(empty.is_complete());
    }
}
