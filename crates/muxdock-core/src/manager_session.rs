//! Independent, host-owned local Manager session facts. One Begin is a durable
//! launch attempt and directory claim, not an editor, scheduling or stop permit.
use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::manager::{Agent, Change, EventId, LedgerError, Run, RunId, SessionSnapshot};
use crate::manager_directory::LocalDirectoryIdentity;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ManagerSessionId(pub String);

/// Original immutable generation-zero identity. This release has no event for
/// replacement, automatic/manual handoff or resuming an old native process.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManagerSessionRef {
    pub session_id: ManagerSessionId,
    pub launch_id: String,
    pub native_session_id: String,
    pub control_generation: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManagerSessionLaunch {
    pub session: ManagerSessionRef,
    pub agent: Agent,
    /// Original Manager settings path; OS resolution is captured separately.
    pub workspace: PathBuf,
    pub directory: LocalDirectoryIdentity,
}

/// Derived solely from the committed session events, never directly restored
/// from caller-supplied observation or process state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ManagerSession {
    pub launch: ManagerSessionLaunch,
    pub attempt_source: EventId,
    pub child_pid: Option<u32>,
    pub binding_observed: bool,
    pub exit_observed: bool,
}
impl ManagerSession {
    pub(crate) fn conflicts_with_worker(&self, session: &SessionSnapshot) -> bool {
        self.launch.session.launch_id == session.launch_id
            || session
                .native_session_id
                .as_deref()
                .is_some_and(|id| id.eq_ignore_ascii_case(&self.launch.session.native_session_id))
    }
}

impl ManagerSessionLaunch {
    fn validate(&self) -> Result<(), LedgerError> {
        let reference = &self.session;
        for id in [&reference.session_id.0, &reference.launch_id] {
            require(
                !id.trim().is_empty() && id.len() <= 256 && !id.contains('\0'),
                "invalid Manager session identity",
            )?;
        }
        require(
            reference.control_generation == 0,
            "Manager session requires its initial generation",
        )?;
        require(
            self.agent == Agent::ClaudeCode && self.workspace.is_absolute(),
            "Manager session requires original local Claude workspace",
        )?;
        require(
            self.workspace
                .to_str()
                .is_some_and(|path| !path.contains('\0')),
            "invalid Manager session workspace",
        )?;
        require(
            uuid_v4(&reference.native_session_id),
            "Manager session requires a fresh explicit UUID",
        )?;
        self.directory.validate()
    }
}

pub(crate) fn apply(
    state: &mut Option<ManagerSession>,
    change: &Change,
    source: &EventId,
    runs: &BTreeMap<RunId, Run>,
) -> Result<(), LedgerError> {
    match change {
        Change::BeginManagerSession { launch } => {
            require(
                state.is_none(),
                "Manager session already has a launch attempt",
            )?;
            launch.validate()?;
            let session = ManagerSession {
                launch: launch.clone(),
                attempt_source: source.clone(),
                child_pid: None,
                binding_observed: false,
                exit_observed: false,
            };
            require(
                !runs
                    .values()
                    .any(|run| session.conflicts_with_worker(&run.session)),
                "Manager session identity already belongs to a Worker Run",
            )?;
            *state = Some(session);
        }
        Change::RecordManagerSessionChild { session, pid } => {
            let saved = original(state, session)?;
            require(
                *pid > 0 && saved.child_pid.is_none(),
                "Manager child receipt must record one owned PID",
            )?;
            saved.child_pid = Some(*pid);
        }
        Change::ObserveManagerSessionBinding { session, pid } => {
            let saved = original_child(state, session, *pid)?;
            require(
                !saved.binding_observed && !saved.exit_observed,
                "Manager binding observation is duplicate or after exit",
            )?;
            saved.binding_observed = true;
        }
        Change::ObserveManagerSessionExit { session, pid } => {
            let saved = original_child(state, session, *pid)?;
            require(!saved.exit_observed, "Manager child exit already observed")?;
            saved.exit_observed = true;
        }
        _ => return Err(LedgerError::Invalid("not a Manager session event")),
    }
    Ok(())
}
fn original<'a>(
    state: &'a mut Option<ManagerSession>,
    reference: &ManagerSessionRef,
) -> Result<&'a mut ManagerSession, LedgerError> {
    let saved = state.as_mut().ok_or(LedgerError::Invalid(
        "Manager session has no launch attempt",
    ))?;
    require(
        saved.launch.session == *reference,
        "Manager session does not match original identity and generation",
    )?;
    Ok(saved)
}
fn original_child<'a>(
    state: &'a mut Option<ManagerSession>,
    reference: &ManagerSessionRef,
    pid: u32,
) -> Result<&'a mut ManagerSession, LedgerError> {
    let saved = original(state, reference)?;
    require(
        pid > 0 && saved.child_pid == Some(pid),
        "Manager observation does not match owned child PID",
    )?;
    Ok(saved)
}
fn uuid_v4(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 36
        && bytes[14] == b'4'
        && matches!(bytes[19], b'8' | b'9' | b'a' | b'b')
        && bytes.iter().enumerate().all(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                *byte == b'-'
            } else {
                byte.is_ascii_digit() || matches!(byte, b'a'..=b'f')
            }
        })
}
fn require(condition: bool, reason: &'static str) -> Result<(), LedgerError> {
    if condition {
        Ok(())
    } else {
        Err(LedgerError::Invalid(reason))
    }
}

#[cfg(test)]
#[path = "manager_session_tests.rs"]
mod tests;
