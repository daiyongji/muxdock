//! Claude hook observations never grant input readiness or execution release.

use serde::{Deserialize, Serialize};

use crate::manager::{Agent, ExecutionHost, LedgerError, Run};
use crate::manager_dispatch::{ControlStamp, InputPhase};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClaudeTurnEvent {
    PromptSubmitted {
        control: ControlStamp,
        prompt: String,
    },
    StopHook {
        control: ControlStamp,
        stop_hook_active: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeTurnObservation {
    pub control: ControlStamp,
    /// Exact production paste text seen by `UserPromptSubmit`. Other hooks can
    /// still block processing; this is neither pre-submit consumption nor Started.
    pub prompt: String,
    /// Stop was invoked; other hooks and background activity may still continue.
    pub stop_hook_active: Option<bool>,
}

pub(crate) fn apply(run: &mut Run, event: &ClaudeTurnEvent) -> Result<(), LedgerError> {
    let invalid = LedgerError::Invalid("Claude observation does not match submitted native input");
    let input = run.native_input.as_ref().ok_or_else(|| invalid.clone())?;
    let control = match event {
        ClaudeTurnEvent::PromptSubmitted { control, .. }
        | ClaudeTurnEvent::StopHook { control, .. } => control,
    };
    if run.session.agent != Agent::ClaudeCode
        || run.location.host != ExecutionHost::Local
        || run.session.native_session_id.is_none()
        || !run.native_launch_attempted
        || input.phase != InputPhase::Submitted
        || &input.control != control
    {
        return Err(invalid);
    }
    match event {
        ClaudeTurnEvent::PromptSubmitted { control, prompt } => {
            if run.claude_turn.is_some()
                || *prompt != crate::vt::paste::normalize_text(&run.input, true)
            {
                return Err(LedgerError::Invalid(
                    "duplicate or mismatched Claude prompt",
                ));
            }
            run.claude_turn = Some(ClaudeTurnObservation {
                control: control.clone(),
                prompt: prompt.clone(),
                stop_hook_active: None,
            });
        }
        ClaudeTurnEvent::StopHook {
            stop_hook_active, ..
        } => {
            let turn = run.claude_turn.as_mut().ok_or(LedgerError::Invalid(
                "Claude Stop hook has no observed prompt",
            ))?;
            if turn.stop_hook_active.is_some() {
                return Err(LedgerError::Invalid("Claude Stop hook already observed"));
            }
            turn.stop_hook_active = Some(*stop_hook_active);
        }
    }
    Ok(())
}
