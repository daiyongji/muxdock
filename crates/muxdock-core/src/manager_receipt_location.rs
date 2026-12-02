//! Original local receipt routing facts, not runtime or editor capabilities.
//! OS capture, deterministic leaf derivation and host admission belong to platform.

use serde::{Deserialize, Serialize};

use crate::manager::{Change, Delivery, ExecutionHost, LedgerError, Run};
use crate::manager_directory::{LocalDirectoryIdentity, LocalDirectoryObject};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReceiptLocationIntent {
    pub manager_record_path: String,
    pub root: LocalDirectoryIdentity,
    pub leaf_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReceiptLocation {
    pub intent: ReceiptLocationIntent,
    /// Absent after a saved intent alone. Recovery cannot manufacture this fact.
    pub created: Option<LocalDirectoryIdentity>,
}

impl ReceiptLocationIntent {
    fn validate(&self) -> Result<(), LedgerError> {
        self.root.validate()?;
        LocalDirectoryIdentity {
            canonical_at_claim: self.manager_record_path.clone(),
            object: self.root.object.clone(),
        }
        .validate()?;
        require(
            self.leaf_name.len() == 68
                && self.leaf_name.starts_with("run-")
                && self.leaf_name[4..]
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "invalid receipt leaf name",
        )?;
        require(
            !self
                .manager_record_path
                .split(['/', '\\'])
                .any(|p| matches!(p, "." | "..")),
            "receipt record path must retain its original canonical scope",
        )
    }

    fn validate_created(&self, identity: &LocalDirectoryIdentity) -> Result<(), LedgerError> {
        identity.validate()?;
        let separator = match self.root.object {
            LocalDirectoryObject::Windows { .. } => '\\',
            LocalDirectoryObject::Unix { .. } => '/',
        };
        let parent = self.root.canonical_at_claim.trim_end_matches(separator);
        require(
            identity.canonical_at_claim == format!("{parent}{separator}{}", self.leaf_name),
            "receipt directory is not the registered original leaf",
        )?;
        let same_volume = match (&self.root.object, &identity.object) {
            (
                LocalDirectoryObject::Windows {
                    volume_serial_number: left,
                    ..
                },
                LocalDirectoryObject::Windows {
                    volume_serial_number: right,
                    ..
                },
            )
            | (
                LocalDirectoryObject::Unix { device: left, .. },
                LocalDirectoryObject::Unix { device: right, .. },
            ) => left == right,
            _ => false,
        };
        require(
            same_volume && !self.root.same_object(identity),
            "receipt leaf requires a distinct directory on the original filesystem",
        )
    }
}

pub(crate) fn validate_batch(changes: &[Change]) -> Result<(), LedgerError> {
    for (position, change) in changes.iter().enumerate() {
        match change {
            Change::RegisterReceiptLocation { run, .. } => {
                let mut matching = changes.iter().enumerate().filter_map(|(i, change)| {
                    matches!(change, Change::BeginNativeLaunch { run: started } if started == run).then_some(i)
                });
                require(
                    matching.next().is_some_and(|start| start > position)
                        && matching.next().is_none(),
                    "receipt registration must precede its unique original BeginNativeLaunch",
                )?;
            }
            Change::ConfirmReceiptLocation { .. } => require(
                changes.len() == 1,
                "receipt creation must be saved separately from its intent and launch",
            )?,
            _ => {}
        }
    }
    Ok(())
}

pub(crate) fn register(run: &mut Run, intent: &ReceiptLocationIntent) -> Result<(), LedgerError> {
    intent.validate()?;
    require(
        run.location.host == ExecutionHost::Local
            && run.receipt_location.is_none()
            && !run.native_launch_attempted
            && run.retired_by.is_none()
            && run.delivery == Delivery::Pending
            && run.native_input.is_none()
            && !run.started
            && run.report.is_none()
            && run.stopped_evidence.is_none(),
        "receipt location cannot be rebound or backfilled after launch",
    )?;
    if let Some(protocol) = &run.worker_protocol {
        require(
            intent.manager_record_path == protocol.manager_record_path
                && intent.root.canonical_at_claim == protocol.receipt_root
                && intent.leaf_name == protocol.receipt_leaf,
            "receipt registration differs from the saved Worker input contract",
        )?;
    }
    run.receipt_location = Some(ReceiptLocation {
        intent: intent.clone(),
        created: None,
    });
    Ok(())
}

pub(crate) fn confirm(run: &mut Run, identity: &LocalDirectoryIdentity) -> Result<(), LedgerError> {
    require(
        run.native_launch_attempted,
        "receipt creation requires the committed launch attempt",
    )?;
    let location = run
        .receipt_location
        .as_mut()
        .ok_or(LedgerError::Invalid("missing receipt location intent"))?;
    require(
        location.created.is_none(),
        "receipt directory creation already recorded",
    )?;
    location.intent.validate_created(identity)?;
    location.created = Some(identity.clone());
    Ok(())
}

fn require(condition: bool, reason: &'static str) -> Result<(), LedgerError> {
    if condition {
        Ok(())
    } else {
        Err(LedgerError::Invalid(reason))
    }
}

#[cfg(test)]
#[path = "manager_receipt_location_tests.rs"]
mod tests;
