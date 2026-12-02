//! Saved Worker reporting instructions. These are a planned input protocol,
//! not receipt-directory creation, native permissions or editor evidence.

use crate::manager::{LedgerError, RunRequest, TaskSpec};
use crate::manager_workspace::ManagerId;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerReceiptProtocol {
    pub version: u32,
    pub manager_id: ManagerId,
    pub manager_record_path: String,
    pub receipt_root: String,
    pub receipt_leaf: String,
    pub task_spec: TaskSpec,
    pub user_input: String,
}

impl WorkerReceiptProtocol {
    pub(crate) fn validate(
        &self,
        request: &RunRequest,
        original_spec: &TaskSpec,
    ) -> Result<(), LedgerError> {
        if !matches!(self.version, 1..=4)
            || self.task_spec != *original_spec
            || self.user_input.trim().is_empty()
        {
            return Err(LedgerError::Invalid(
                "invalid original Worker protocol version, Task or input",
            ));
        }
        for path in [&self.manager_record_path, &self.receipt_root] {
            if !absolute_name(path)
                || path.contains('\0')
                || path
                    .split(['/', '\\'])
                    .any(|part| matches!(part, "." | ".."))
            {
                return Err(LedgerError::Invalid(
                    "Worker protocol requires original absolute paths",
                ));
            }
        }
        if self.receipt_leaf.len() != 68
            || !self.receipt_leaf.starts_with("run-")
            || !self.receipt_leaf[4..]
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            || request.input.trim().is_empty()
        {
            return Err(LedgerError::Invalid(
                "invalid Worker input protocol leaf or packet",
            ));
        }
        Ok(())
    }
}

fn absolute_name(value: &str) -> bool {
    value.starts_with('/')
        || value.starts_with(r"\\")
        || (value
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphabetic)
            && value.as_bytes().get(1) == Some(&b':')
            && value
                .as_bytes()
                .get(2)
                .is_some_and(|b| matches!(b, b'/' | b'\\')))
}

#[cfg(test)]
#[path = "manager_worker_protocol_tests.rs"]
mod tests;
