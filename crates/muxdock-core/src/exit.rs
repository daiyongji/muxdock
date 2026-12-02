//! Held-exit state for an agent session whose child process ended.
//!
//! When an agent (Claude Code / Codex / `OpenCode`) session's child exits — a
//! crash, an SSH disconnect, or a failed Codex self-upgrade — muxdock keeps the
//! pane open (instead of reaping the tab) so the user can read what happened
//! and press Enter to relaunch. This module holds the pure data and decisions
//! for that behavior; the impure wiring (reaper gate, footer render, in-place
//! relaunch) lives in the bin and `muxdock-ui`.

use crate::agent_dock::{AgentStatus, ErrorClass};
use crate::tool::ToolKind;

/// Why a held session's child ended.
///
/// Drives the footer text and the dock status. `RelaunchFailed` is set by the
/// relaunch path when a respawn errors; the other two are derived at reap time
/// by [`exit_reason`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExitReason {
    /// A local / WSL agent process ended (clean or error — the code says which).
    Exited,
    /// The session ran over SSH and the `ssh` transport ended. From muxdock's
    /// side a dropped connection and a remote agent exit look identical (the
    /// local `ssh` child exits either way), so both read as a disconnect the
    /// user reconnects from.
    SshDisconnect,
    /// A relaunch attempt failed to spawn; carries the error to show.
    RelaunchFailed(String),
}

/// The held state recorded on a session once its child exited and muxdock kept
/// the pane (agent sessions only). `code` is the process exit code when known
/// (`None` for a signal / unknown / SSH).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExitState {
    pub code: Option<i32>,
    pub reason: ExitReason,
}

/// Reason for a non-relaunch exit, from whether the session ran over SSH.
#[must_use]
pub fn exit_reason(is_ssh: bool) -> ExitReason {
    if is_ssh {
        ExitReason::SshDisconnect
    } else {
        ExitReason::Exited
    }
}

/// Whether an exited session's pane should be held open instead of reaped.
///
/// Only relaunchable agent sessions (Claude / Codex / `OpenCode` that carry a
/// relaunch plan) hold; a plain shell — or any session we can't relaunch —
/// reaps as before.
///
/// `keep_enabled` is the `[ui] keep_agent_pane_on_exit` config (default true).
/// `tool.wysiwyg_copy()` is the existing agent-vs-shell discriminator.
#[must_use]
pub fn should_hold_open(tool: ToolKind, keep_enabled: bool, has_relaunch: bool) -> bool {
    tool.wysiwyg_copy() && keep_enabled && has_relaunch
}

/// One-line footer text for a held session. Stable (no live countdown);
/// recomputed each render. Mirrors the existing `[muxdock]` chrome wording.
#[must_use]
pub fn footer_label(state: &ExitState) -> String {
    match &state.reason {
        ExitReason::Exited => state.code.map_or_else(
            || "\u{25cf} Exited \u{b7} Enter to restart \u{b7} Ctrl+W to close".to_string(),
            |code| {
                format!(
                    "\u{25cf} Exited (code {code}) \u{b7} Enter to restart \u{b7} Ctrl+W to close"
                )
            },
        ),
        ExitReason::SshDisconnect => {
            "\u{25cf} SSH disconnected \u{2014} Enter to reconnect \u{b7} Ctrl+W to close"
                .to_string()
        }
        ExitReason::RelaunchFailed(err) => {
            format!("\u{25cf} Restart failed: {err} \u{b7} Enter to retry")
        }
    }
}

/// The dock / window-title status for a held session — a terminal state, never the live Running/Idle.
///
/// A clean exit (code 0 / unknown) reads `Completed`; a non-zero exit, an SSH
/// disconnect, or a failed relaunch read `Error`.
#[must_use]
pub fn exit_status(state: &ExitState) -> AgentStatus {
    match &state.reason {
        ExitReason::Exited => match state.code {
            Some(0) | None => AgentStatus::Completed,
            Some(code) => AgentStatus::Error {
                class: ErrorClass::Other,
                code: u16::try_from(code).ok(),
            },
        },
        ExitReason::SshDisconnect => AgentStatus::Error {
            class: ErrorClass::Network,
            code: None,
        },
        ExitReason::RelaunchFailed(_) => AgentStatus::Error {
            class: ErrorClass::Other,
            code: None,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_reason_splits_on_ssh() {
        assert_eq!(exit_reason(true), ExitReason::SshDisconnect);
        assert_eq!(exit_reason(false), ExitReason::Exited);
    }

    #[test]
    fn only_relaunchable_agents_hold() {
        // Agent + enabled + has a relaunch plan → hold.
        assert!(should_hold_open(ToolKind::ClaudeCode, true, true));
        assert!(should_hold_open(ToolKind::Codex, true, true));
        assert!(should_hold_open(ToolKind::OpenCode, true, true));
        // Plain shell never holds.
        assert!(!should_hold_open(ToolKind::Shell, true, true));
        // Config off disables it for every tool.
        assert!(!should_hold_open(ToolKind::ClaudeCode, false, true));
        // No relaunch plan → reap as before.
        assert!(!should_hold_open(ToolKind::ClaudeCode, true, false));
    }

    #[test]
    fn footer_label_exited_with_and_without_code() {
        let with = ExitState {
            code: Some(1),
            reason: ExitReason::Exited,
        };
        assert!(footer_label(&with).contains("code 1"));
        assert!(footer_label(&with).contains("Enter to restart"));
        let without = ExitState {
            code: None,
            reason: ExitReason::Exited,
        };
        assert!(!footer_label(&without).contains("code"));
        assert!(footer_label(&without).contains("Enter to restart"));
    }

    #[test]
    fn footer_label_ssh_and_relaunch_failed() {
        let ssh = ExitState {
            code: None,
            reason: ExitReason::SshDisconnect,
        };
        assert!(footer_label(&ssh).contains("Enter to reconnect"));
        let failed = ExitState {
            code: None,
            reason: ExitReason::RelaunchFailed("boom".to_string()),
        };
        assert!(footer_label(&failed).contains("Restart failed: boom"));
        assert!(footer_label(&failed).contains("Enter to retry"));
    }

    #[test]
    fn exit_status_maps_terminal_states() {
        assert_eq!(
            exit_status(&ExitState {
                code: Some(0),
                reason: ExitReason::Exited
            }),
            AgentStatus::Completed
        );
        assert_eq!(
            exit_status(&ExitState {
                code: None,
                reason: ExitReason::Exited
            }),
            AgentStatus::Completed
        );
        assert_eq!(
            exit_status(&ExitState {
                code: Some(3),
                reason: ExitReason::Exited
            }),
            AgentStatus::Error {
                class: ErrorClass::Other,
                code: Some(3)
            }
        );
        assert_eq!(
            exit_status(&ExitState {
                code: None,
                reason: ExitReason::SshDisconnect
            }),
            AgentStatus::Error {
                class: ErrorClass::Network,
                code: None
            }
        );
        assert_eq!(
            exit_status(&ExitState {
                code: None,
                reason: ExitReason::RelaunchFailed("x".to_string())
            }),
            AgentStatus::Error {
                class: ErrorClass::Other,
                code: None
            }
        );
    }
}
