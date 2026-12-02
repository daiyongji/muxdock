//! Retirement of an explicitly fresh, host-owned local planning intent.
//!
//! Empty legacy flags are not provenance. This never confirms stopped activity,
//! affects a process/controller, or authorizes automatic replacement work.

use std::collections::BTreeMap;

use crate::manager::{
    Agent, Change, ExecutionHost, LedgerError, ManagerLedger, Run, RunId, RunOrigin, RunRequest,
};
use crate::manager_messages::{MessageDirection, MessageKind, MessageLedger, MessageProcessing};

pub(crate) fn validate_owned_request(
    request: &RunRequest,
    runs: &BTreeMap<RunId, Run>,
) -> Result<(), LedgerError> {
    require(
        request.location.host == ExecutionHost::Local && request.session.agent == Agent::ClaudeCode,
        "owned intent requires fresh local Claude lifecycle",
    )?;
    let native_id = request
        .session
        .native_session_id
        .as_deref()
        .ok_or(LedgerError::Invalid(
            "owned intent requires an explicit fresh native UUID",
        ))?;
    require(
        fresh_uuid_shape(native_id),
        "owned intent requires a fresh UUID shape",
    )?;
    require(
        !runs.values().any(|run| {
            run.session.launch_id == request.session.launch_id
                || run.session.native_session_id.as_deref() == Some(native_id)
        }),
        "owned intent launch or native identity was already reserved",
    )
}

pub(crate) fn validate_command_request(
    request: &RunRequest,
    runs: &BTreeMap<RunId, Run>,
) -> Result<(), LedgerError> {
    require(
        request.location.host == ExecutionHost::Local,
        "command Run requires a local project",
    )?;
    if request.session.agent == Agent::ClaudeCode {
        validate_owned_request(request, runs)?;
    } else {
        require(
            request.session.native_session_id.is_none(),
            "fresh command cannot claim a native session",
        )?;
    }
    require(
        !runs
            .values()
            .any(|run| run.session.launch_id == request.session.launch_id),
        "command launch identity already reserved",
    )
}

fn fresh_uuid_shape(value: &str) -> bool {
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

/// Ignore only the retirement marker itself so this can also check the final
/// candidate after Retire followed by a conflicting signal in the same decision.
pub(crate) fn validate_unattempted(
    run: &Run,
    id: &RunId,
    messages: &MessageLedger,
) -> Result<(), LedgerError> {
    require(
        matches!(
            run.origin,
            RunOrigin::OwnedFreshLocalClaude | RunOrigin::OwnedFreshLocalCommand
        ),
        "legacy or existing-session intent cannot be retired as unattempted",
    )?;
    require(
        !run.native_launch_attempted
            && run.delivery == crate::manager::Delivery::Pending
            && run.native_input.is_none()
            && run.command.as_ref().is_none_or(|state| {
                state.phase == crate::manager_command::CommandInputPhase::Prepared
                    && state.pid.is_none()
                    && !state.exited
                    && state.native_session_id.is_none()
            })
            && run.claude_turn.is_none()
            && run.report.is_none()
            && run.stopped_evidence.is_none()
            && run.local_directory.is_none()
            && !run.started,
        "Run has an attempt, observation or directory binding; retirement cannot confirm cessation",
    )?;
    require(
        !messages.messages().values().any(|message| {
            message
                .draft
                .attribution
                .run
                .as_ref()
                .is_some_and(|reference| &reference.run_id == id)
                && (message.draft.direction == MessageDirection::Inbox
                    || message.received
                    || message.processing != MessageProcessing::Pending
                    || message.draft.kind == MessageKind::CancelRequest)
        }),
        "Run has cancellation or external message signals; reconcile instead of retiring",
    )
}

pub(crate) fn validate_retirement_batch(
    ledger: &ManagerLedger,
    changes: &[Change],
) -> Result<(), LedgerError> {
    for change in changes {
        if let Change::RetireUnattemptedRun { run } = change {
            let stored = ledger
                .runs()
                .get(&run.run_id)
                .ok_or(LedgerError::Invalid("retired Run missing"))?;
            validate_unattempted(stored, &run.run_id, ledger.messages())?;
        }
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
#[path = "manager_intent_tests.rs"]
mod tests;
