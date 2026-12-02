//! Host-captured local directory identity persisted with the first native start.
//!
//! These types validate record shape only: OS capture and cross-Manager exclusion
//! belong to platform ports. A directory identity is not native source attestation,
//! an editor permit, OS write containment, or evidence that execution stopped.

use serde::{Deserialize, Serialize};

use crate::manager::{Change, LedgerError};
use crate::manager_dispatch::NativeInputEvent;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalDirectoryIdentity {
    /// Original canonical name at host capture, never rewritten from a later alias.
    pub canonical_at_claim: String,
    pub object: LocalDirectoryObject,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum LocalDirectoryObject {
    Windows {
        volume_serial_number: u64,
        file_id: [u8; 16],
    },
    Unix {
        device: u64,
        inode: u64,
    },
}

impl LocalDirectoryIdentity {
    /// Compare the recorded object key, not path spelling. The host must first
    /// establish that the records belong to its supported local filesystem scope.
    #[must_use]
    pub fn same_object(&self, other: &Self) -> bool {
        self.object == other.object
    }

    pub(crate) fn validate(&self) -> Result<(), LedgerError> {
        let path = &self.canonical_at_claim;
        let absolute = match self.object {
            LocalDirectoryObject::Windows { .. } => {
                path.starts_with(r"\\")
                    || (path.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
                        && path.as_bytes().get(1) == Some(&b':')
                        && path
                            .as_bytes()
                            .get(2)
                            .is_some_and(|ch| matches!(ch, b'\\' | b'/')))
            }
            LocalDirectoryObject::Unix { .. } => path.starts_with('/'),
        };
        require(
            absolute && !path.trim().is_empty() && !path.contains('\0'),
            "invalid recorded local directory path",
        )
    }
}

/// Binding has no standalone reservation operation: it must precede exactly one
/// first launch or first Writing event for this original Run in the same decision.
pub(crate) fn validate_binding_batch(changes: &[Change]) -> Result<(), LedgerError> {
    for (binding_index, change) in changes.iter().enumerate() {
        let Change::BindLocalDirectory { run, .. } = change else {
            continue;
        };
        let mut first_starts = changes.iter().enumerate().filter_map(|(index, change)| {
            let reference = match change {
                Change::BeginNativeLaunch { run }
                | Change::NativeInput {
                    run,
                    event: NativeInputEvent::Begin { .. },
                } => Some(run),
                _ => None,
            };
            (reference == Some(run)).then_some(index)
        });
        let first = first_starts.next().ok_or(LedgerError::Invalid(
            "local directory binding requires its first native start",
        ))?;
        require(
            binding_index < first && first_starts.next().is_none(),
            "local directory binding must precede one first native start",
        )?;
    }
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
#[path = "manager_directory_tests.rs"]
mod tests;
