//! App-side state for pane-scoped SSH upload feedback.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::SystemTime;

use crate::ingest::{LocalSource, RefAction, RefPlan};
use crate::ingest_exec::UploadProgress;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UploadBatchSummary {
    pub file_label: String,
    pub file_count: usize,
    pub total_bytes: Option<u64>,
}

/// Initial pane feedback while a Live Share batch is prepared off-thread.
/// Relay acknowledgements take over once the attachment is queued.
#[must_use]
pub fn live_share_preparation(
    items: &[crate::ingest::IngestItem],
) -> Option<muxdock_ui::UploadOverlayInput> {
    use crate::ingest::IngestItem;

    let first = items.first()?;
    let file_label = match first {
        IngestItem::Path(path) => path.file_name().map_or_else(
            || path.display().to_string(),
            |name| name.to_string_lossy().into_owned(),
        ),
        IngestItem::Bytes { suggested_name, .. } => suggested_name.clone(),
    };
    let mut total_bytes = Some(0_u64);
    for item in items {
        let bytes = match item {
            IngestItem::Path(path) => std::fs::metadata(path).ok().map(|meta| meta.len()),
            IngestItem::Bytes { data, .. } => u64::try_from(data.len()).ok(),
        };
        total_bytes = total_bytes
            .zip(bytes)
            .and_then(|(total, bytes)| total.checked_add(bytes));
    }

    Some(muxdock_ui::UploadOverlayInput {
        file_label,
        file_count: items.len(),
        accepted_bytes: 0,
        total_bytes,
        detail: Some("Preparing secure upload…".to_owned()),
    })
}

#[derive(Debug)]
pub struct ActiveUpload {
    pub session_idx: usize,
    pub session_started_at: SystemTime,
    pub summary: UploadBatchSummary,
    pub progress: Arc<UploadProgress>,
}

/// Summarize the actual SSH actions in one ingest batch. A missing local file
/// size makes the aggregate indeterminate without preventing the upload.
#[must_use]
pub fn summarize_ssh_batch(plans: &[RefPlan]) -> Option<UploadBatchSummary> {
    let mut file_label = String::new();
    let mut file_count = 0usize;
    let mut total_bytes = Some(0u64);

    for plan in plans {
        let RefAction::UploadSsh { local, .. } = &plan.action else {
            continue;
        };
        if file_count == 0 {
            file_label = source_label(local, &plan.reference);
        }
        file_count = file_count.saturating_add(1);
        let source_bytes = match local {
            LocalSource::Existing(path) => std::fs::metadata(path).ok().map(|meta| meta.len()),
            LocalSource::Bytes { data, .. } => u64::try_from(data.len()).ok(),
        };
        total_bytes = total_bytes
            .zip(source_bytes)
            .and_then(|(total, bytes)| total.checked_add(bytes));
    }

    (file_count > 0).then_some(UploadBatchSummary {
        file_label,
        file_count,
        total_bytes,
    })
}

/// Aggregate concurrent drops/pastes for the same still-live session into one
/// compact card. The launch timestamp is part of the identity because arena
/// slots are reused after close.
#[must_use]
pub fn overlay_snapshot(
    uploads: &HashMap<u64, ActiveUpload>,
    session_idx: usize,
    session_started_at: SystemTime,
) -> Option<muxdock_ui::UploadOverlayInput> {
    let mut file_label = String::new();
    let mut file_count = 0usize;
    let mut accepted_bytes = 0u64;
    let mut total_bytes = Some(0u64);

    for upload in uploads.values().filter(|upload| {
        upload.session_idx == session_idx && upload.session_started_at == session_started_at
    }) {
        if file_count == 0 {
            file_label.clone_from(&upload.summary.file_label);
        }
        file_count = file_count.saturating_add(upload.summary.file_count);
        accepted_bytes = accepted_bytes.saturating_add(upload.progress.accepted_bytes());
        total_bytes = total_bytes
            .zip(upload.summary.total_bytes)
            .and_then(|(total, bytes)| total.checked_add(bytes));
    }

    (file_count > 0).then_some(muxdock_ui::UploadOverlayInput {
        file_label,
        file_count,
        accepted_bytes,
        total_bytes,
        detail: None,
    })
}

/// Turn the current Live Share transfer into the same pane-scoped progress
/// card used by SSH uploads. The relay status carries acknowledged bytes, so
/// the meter reflects bytes accepted by the peer rather than local enqueue.
#[must_use]
pub fn live_share_overlay(
    attachment: &crate::live_share::LiveShareAttachmentDisplay,
    last_error: Option<&str>,
) -> Option<muxdock_ui::UploadOverlayInput> {
    use crate::live_share::LiveShareAttachmentPhase as Phase;

    let detail = match &attachment.phase {
        Phase::Queued => "Queued for relay…".to_owned(),
        Phase::WaitingForHost => "Waiting for Host credit…".to_owned(),
        Phase::Sending => {
            if attachment.completed_bytes == 0 {
                "Waiting for Host credit…".to_owned()
            } else {
                format!(
                    "{} / {}",
                    format_overlay_bytes(attachment.completed_bytes),
                    format_overlay_bytes(attachment.total_bytes)
                )
            }
        }
        Phase::Processing => "Verifying and staging on Host…".to_owned(),
        Phase::Failed(reason) => format!("Upload failed: {reason}"),
        Phase::Completed => return None,
    };

    let detail = match last_error {
        Some(error) if !matches!(&attachment.phase, Phase::Failed(_)) => {
            format!("{detail} · previous failure: {error}")
        }
        _ => detail,
    };

    Some(muxdock_ui::UploadOverlayInput {
        file_label: attachment.name.clone(),
        file_count: 1,
        accepted_bytes: attachment.completed_bytes,
        total_bytes: Some(attachment.total_bytes),
        detail: Some(muxdock_ui::i18n::tr_owned(detail)),
    })
}

fn format_overlay_bytes(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = KIB * 1024;
    if bytes >= MIB {
        format_overlay_scaled(bytes, MIB, "MiB")
    } else if bytes >= KIB {
        format_overlay_scaled(bytes, KIB, "KiB")
    } else {
        format!("{bytes} B")
    }
}

fn format_overlay_scaled(bytes: u64, unit: u64, suffix: &str) -> String {
    let tenths = (u128::from(bytes) * 10 + u128::from(unit / 2)) / u128::from(unit);
    format!("{}.{:01} {suffix}", tenths / 10, tenths % 10)
}

fn source_label(local: &LocalSource, reference: &str) -> String {
    let label = match local {
        LocalSource::Existing(path) => path.file_name().map_or_else(
            || path.display().to_string(),
            |name| name.to_string_lossy().into_owned(),
        ),
        LocalSource::Bytes { name, .. } => name.clone(),
    };
    let label = label.trim();
    if label.is_empty() {
        Path::new(reference).file_name().map_or_else(
            || reference.to_string(),
            |name| name.to_string_lossy().into_owned(),
        )
    } else {
        label.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn bytes_plan(name: &str, bytes: usize) -> RefPlan {
        RefPlan {
            action: RefAction::UploadSsh {
                local: LocalSource::Bytes {
                    name: name.to_string(),
                    data: vec![0; bytes],
                },
                remote_path: format!("/project/.muxdock/upload/{name}"),
            },
            reference: format!(".muxdock/upload/{name}"),
        }
    }

    #[test]
    fn ssh_batch_summary_counts_files_and_bytes() {
        let summary = summarize_ssh_batch(&[bytes_plan("report.docx", 3), bytes_plan("a.txt", 5)])
            .expect("SSH plans should produce a summary");
        assert_eq!(summary.file_label, "report.docx");
        assert_eq!(summary.file_count, 2);
        assert_eq!(summary.total_bytes, Some(8));
    }

    #[test]
    fn live_share_preparation_describes_batch_before_relay_ack() {
        let items = vec![
            crate::ingest::IngestItem::Bytes {
                data: vec![0; 3],
                suggested_name: "report.txt".into(),
            },
            crate::ingest::IngestItem::Bytes {
                data: vec![0; 5],
                suggested_name: "notes.txt".into(),
            },
        ];
        let snapshot = live_share_preparation(&items).expect("non-empty batch");
        assert_eq!(snapshot.file_label, "report.txt");
        assert_eq!(snapshot.file_count, 2);
        assert_eq!(snapshot.total_bytes, Some(8));
        assert_eq!(snapshot.detail.as_deref(), Some("Preparing secure upload…"));
    }

    #[test]
    fn overlay_aggregates_only_the_current_session_generation() {
        let started_at = SystemTime::UNIX_EPOCH + Duration::from_secs(10);
        let stale_started_at = started_at - Duration::from_secs(1);
        let current_progress = Arc::new(UploadProgress::default());
        current_progress.advance(4);
        let stale_progress = Arc::new(UploadProgress::default());
        stale_progress.advance(99);

        let uploads = HashMap::from([
            (
                1,
                ActiveUpload {
                    session_idx: 7,
                    session_started_at: started_at,
                    summary: UploadBatchSummary {
                        file_label: "report.docx".into(),
                        file_count: 1,
                        total_bytes: Some(8),
                    },
                    progress: current_progress,
                },
            ),
            (
                2,
                ActiveUpload {
                    session_idx: 7,
                    session_started_at: stale_started_at,
                    summary: UploadBatchSummary {
                        file_label: "stale.bin".into(),
                        file_count: 1,
                        total_bytes: Some(99),
                    },
                    progress: stale_progress,
                },
            ),
        ]);

        let snapshot = overlay_snapshot(&uploads, 7, started_at).expect("current upload");
        assert_eq!(snapshot.file_label, "report.docx");
        assert_eq!(snapshot.file_count, 1);
        assert_eq!(snapshot.accepted_bytes, 4);
        assert_eq!(snapshot.total_bytes, Some(8));
    }

    #[test]
    fn live_share_overlay_exposes_relay_progress_and_failure() {
        let display = crate::live_share::LiveShareAttachmentDisplay {
            name: "report.txt".into(),
            phase: crate::live_share::LiveShareAttachmentPhase::Sending,
            completed_bytes: 512,
            total_bytes: 1024,
        };
        let snapshot = live_share_overlay(&display, None).expect("active relay upload");
        assert_eq!(snapshot.file_label, "report.txt");
        assert_eq!(snapshot.accepted_bytes, 512);
        assert_eq!(snapshot.total_bytes, Some(1024));
        assert_eq!(snapshot.detail.as_deref(), Some("512 B / 1.0 KiB"));

        let failed = crate::live_share::LiveShareAttachmentDisplay {
            phase: crate::live_share::LiveShareAttachmentPhase::Failed("host rejected".into()),
            ..display
        };
        assert_eq!(
            live_share_overlay(&failed, None)
                .and_then(|snapshot| snapshot.detail)
                .as_deref(),
            Some("Upload failed: host rejected")
        );
    }
}
