//! Rebuild the launch command for an exited agent session so muxdock can
//! relaunch it in place (Enter-to-restart). Resumes the original conversation
//! when a session id is known, else re-runs a fresh launch. Pure — it composes
//! the existing `command_for_*` builders; the impure respawn lives in the bin.

use std::time::SystemTime;

use muxdock_core::project_view::{AgentTool, Project, SessionEntry};

use crate::launch::{
    ResolvedLaunch, TerminalAppearance, command_for_new_project_session_with_terminal_appearance,
    command_for_project_session_with_terminal_appearance,
};
use crate::pty::SpawnConfig;

/// Everything needed to rebuild a session's command at relaunch time, captured
/// once at launch.
#[derive(Clone, Debug)]
pub struct RelaunchInfo {
    /// Which agent to relaunch.
    pub tool: AgentTool,
    /// Target wrapping (local cwd / WSL distro / SSH host+path). `None` is the
    /// no-project local fallback.
    pub project: Option<Project>,
    /// Set when the session was *launched as a resume* (sidebar): always resume
    /// this id. `None` for a fresh launch (then the captured id, if any, is
    /// used at relaunch).
    pub resume_id: Option<String>,
    /// Pre-launch preset argv/env for a fresh launch (N19). Ignored once a
    /// resume id is in play (a resume takes no preset argv).
    pub additions: Option<ResolvedLaunch>,
}

impl RelaunchInfo {
    /// Build the command to relaunch. `captured_id` is the id the agent wrote
    /// to its transcript while running (read from the adapter at relaunch).
    ///
    /// Resume precedence: an explicit `resume_id` (the session was a resume),
    /// else a non-empty `captured_id` (a fresh session that has since
    /// identified itself), else a fresh launch.
    #[must_use]
    pub fn build_command(
        &self,
        captured_id: Option<&str>,
        claude_classic_renderer: bool,
        codex_inline_renderer: bool,
        terminal_appearance: TerminalAppearance,
    ) -> SpawnConfig {
        let id = self
            .resume_id
            .clone()
            .or_else(|| captured_id.filter(|s| !s.is_empty()).map(str::to_string));
        #[allow(clippy::option_if_let_else)]
        match id {
            Some(id) => {
                let entry = SessionEntry {
                    id,
                    tool: self.tool.clone(),
                    title: String::new(),
                    started_at: SystemTime::UNIX_EPOCH,
                    updated_at: SystemTime::UNIX_EPOCH,
                    size_bytes: 0,
                };
                command_for_project_session_with_terminal_appearance(
                    &entry,
                    self.project.as_ref(),
                    claude_classic_renderer,
                    codex_inline_renderer,
                    terminal_appearance,
                )
            }
            None => command_for_new_project_session_with_terminal_appearance(
                &self.tool,
                self.project.as_ref(),
                claude_classic_renderer,
                codex_inline_renderer,
                self.additions.as_ref(),
                terminal_appearance,
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use muxdock_core::project_view::ProjectTarget;

    fn local_project() -> Project {
        Project {
            name: "p".to_string(),
            path: "/home/me/p".to_string(),
            target: ProjectTarget::Local,
        }
    }

    #[test]
    fn fresh_session_with_no_id_starts_fresh() {
        let info = RelaunchInfo {
            tool: AgentTool::ClaudeCode,
            project: Some(local_project()),
            resume_id: None,
            additions: None,
        };
        let cmd = info.build_command(None, false, true, TerminalAppearance::Dark);
        assert!(!cmd.args.iter().any(|a| a == "--resume"));
    }

    #[test]
    fn fresh_session_with_captured_id_resumes_it() {
        let info = RelaunchInfo {
            tool: AgentTool::ClaudeCode,
            project: Some(local_project()),
            resume_id: None,
            additions: None,
        };
        let cmd = info.build_command(Some("sess-123"), false, true, TerminalAppearance::Dark);
        assert!(cmd.args.windows(2).any(|w| w == ["--resume", "sess-123"]));
    }

    #[test]
    fn explicit_resume_id_wins_over_captured() {
        let info = RelaunchInfo {
            tool: AgentTool::ClaudeCode,
            project: Some(local_project()),
            resume_id: Some("original".to_string()),
            additions: None,
        };
        let cmd = info.build_command(Some("captured"), false, true, TerminalAppearance::Dark);
        assert!(cmd.args.windows(2).any(|w| w == ["--resume", "original"]));
        assert!(!cmd.args.iter().any(|a| a == "captured"));
    }

    #[test]
    fn ssh_fresh_with_captured_id_resumes_in_remote_command() {
        let info = RelaunchInfo {
            tool: AgentTool::ClaudeCode,
            project: Some(Project {
                name: "plan".to_string(),
                path: "/srv/plan".to_string(),
                target: ProjectTarget::Ssh {
                    host: "host".to_string(),
                    user: "me".to_string(),
                    port: None,
                },
            }),
            resume_id: None,
            additions: None,
        };
        let cmd = info.build_command(Some("abc"), false, true, TerminalAppearance::Light);
        let remote = cmd.args.last();
        assert!(
            remote.is_some_and(|r| r.contains("claude --resume abc")),
            "remote cmd should resume: {remote:?}"
        );
        assert!(
            remote.is_some_and(|r| r.contains("COLORFGBG=0;15")),
            "remote relaunch should advertise a light terminal: {remote:?}"
        );
    }

    #[test]
    fn codex_resume_uses_resume_subcommand() {
        let info = RelaunchInfo {
            tool: AgentTool::Codex,
            project: Some(local_project()),
            resume_id: None,
            additions: None,
        };
        let cmd = info.build_command(
            Some("11111111-2222-3333-4444-555555555555"),
            false,
            true,
            TerminalAppearance::Dark,
        );
        assert_eq!(
            cmd.args.get(1).map(String::as_str),
            Some("resume"),
            "codex resume follows global inline option: {:?}",
            cmd.args
        );
    }

    #[test]
    fn codex_fullscreen_relaunch_omits_inline_option() {
        let info = RelaunchInfo {
            tool: AgentTool::Codex,
            project: Some(local_project()),
            resume_id: None,
            additions: None,
        };
        let cmd = info.build_command(
            Some("11111111-2222-3333-4444-555555555555"),
            false,
            false,
            TerminalAppearance::Dark,
        );
        assert_eq!(cmd.args.first().map(String::as_str), Some("resume"));
        assert!(!cmd.args.iter().any(|arg| arg == "--no-alt-screen"));
    }
}
