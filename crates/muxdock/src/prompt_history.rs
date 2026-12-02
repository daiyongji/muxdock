//! Off-thread readers for the command palette's prompt-history category.
//!
//! Resolves a session's past user prompts using its tool + transport
//! (`DockTarget`). **Local Claude** reads the authoritative, complete
//! per-project input history from `~/.claude/history.jsonl`; **local Codex**
//! scans the project's rollouts (Codex's `history.jsonl` carries no project
//! tag) and reads each matching rollout in full. SSH mirrors both over one raw
//! `ssh` round-trip (no helper, no protocol bump).
//!
//! `collect_prompt_history` is the command-palette entry point; Agent Dock's
//! session menu uses `collect_agent_dock_common_prompt_history`.

use std::path::{Path, PathBuf};

use muxdock_core::command_palette::{PROMPT_CAP, PromptEntry, SlashCommandPolicy, dedup_and_cap};
use muxdock_core::project_view::claude_code;
use muxdock_core::project_view::codex;
use muxdock_core::tool::ToolKind;

use crate::session::DockTarget;

/// Newest Codex rollouts to scan for the current project's prompts. Keep this
/// aligned with `remote_codex_prompts_with_policy`'s raw-SSH scan window.
const NEWEST_FILES: usize = 40;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptHistoryUse {
    CommandPalette,
    AgentDockCommon,
}

impl PromptHistoryUse {
    fn slash_policy(self) -> SlashCommandPolicy {
        match self {
            Self::CommandPalette => SlashCommandPolicy::Exclude,
            Self::AgentDockCommon => SlashCommandPolicy::Include,
        }
    }
}

#[must_use]
pub fn command_palette_prompt_history_use() -> PromptHistoryUse {
    PromptHistoryUse::CommandPalette
}

#[must_use]
pub fn agent_dock_common_prompt_history_use() -> PromptHistoryUse {
    PromptHistoryUse::AgentDockCommon
}

#[must_use]
pub fn collect_prompt_history(
    tool: ToolKind,
    target: &DockTarget,
    project_path: &str,
) -> Vec<PromptEntry> {
    collect_prompt_history_for(
        command_palette_prompt_history_use(),
        tool,
        target,
        project_path,
    )
}

#[must_use]
pub fn collect_agent_dock_common_prompt_history(
    tool: ToolKind,
    target: &DockTarget,
    project_path: &str,
) -> Vec<PromptEntry> {
    collect_prompt_history_for(
        agent_dock_common_prompt_history_use(),
        tool,
        target,
        project_path,
    )
}

/// Read a session's prompt history, newest-first, post-processed for the use
/// case. Each entry carries its timestamp when the source records one.
#[must_use]
pub fn collect_prompt_history_for(
    use_case: PromptHistoryUse,
    tool: ToolKind,
    target: &DockTarget,
    project_path: &str,
) -> Vec<PromptEntry> {
    let slash_policy = use_case.slash_policy();
    let chronological = match (tool, target) {
        (ToolKind::ClaudeCode, DockTarget::Local) => {
            local_claude_prompts(project_path, slash_policy)
        }
        (
            ToolKind::ClaudeCode,
            DockTarget::Ssh {
                host_arg,
                port,
                project_path: rp,
            },
        ) => match use_case {
            PromptHistoryUse::CommandPalette => {
                crate::config::remote_claude_prompts(host_arg, *port, rp)
            }
            PromptHistoryUse::AgentDockCommon => {
                crate::config::remote_claude_prompts_with_policy(host_arg, *port, rp, slash_policy)
            }
        },
        (ToolKind::Codex, DockTarget::Local) => local_codex_prompts(project_path, slash_policy),
        (
            ToolKind::Codex,
            DockTarget::Ssh {
                host_arg,
                port,
                project_path: rp,
            },
        ) => match use_case {
            PromptHistoryUse::CommandPalette => {
                crate::config::remote_codex_prompts(host_arg, *port, rp)
            }
            PromptHistoryUse::AgentDockCommon => {
                crate::config::remote_codex_prompts_with_policy(host_arg, *port, rp, slash_policy)
            }
        },
        // Shell / Wsl / Unsupported have no transcript.
        _ => Vec::new(),
    };
    finalize_prompt_history(chronological, use_case)
}

fn finalize_prompt_history(
    prompts: Vec<PromptEntry>,
    use_case: PromptHistoryUse,
) -> Vec<PromptEntry> {
    let mut v = match use_case {
        PromptHistoryUse::CommandPalette => dedup_and_cap(prompts, PROMPT_CAP),
        PromptHistoryUse::AgentDockCommon => trim_and_cap(prompts, PROMPT_CAP),
    };
    v.reverse();
    v
}

fn trim_and_cap(prompts: Vec<PromptEntry>, cap: usize) -> Vec<PromptEntry> {
    let mut out = Vec::new();
    for p in prompts {
        let t = p.text.trim();
        if t.is_empty() {
            continue;
        }
        out.push(PromptEntry {
            ts_ms: p.ts_ms,
            text: t.to_string(),
            session_id: p.session_id,
        });
    }
    if out.len() > cap {
        out = out.split_off(out.len() - cap);
    }
    out
}

/// Complete local Claude prompt history for `project_path`, oldest→newest, read
/// from `~/.claude/history.jsonl` — the authoritative per-project input history
/// (so older days survive, unlike a transcript tail).
fn local_claude_prompts(project_path: &str, slash_policy: SlashCommandPolicy) -> Vec<PromptEntry> {
    let Some(home) = dirs::home_dir() else {
        return Vec::new();
    };
    let path = home.join(".claude").join("history.jsonl");
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    claude_code::parse_history_prompts_with_policy(&text, project_path, slash_policy)
}

/// All local Codex user prompts for `cwd`, oldest→newest.
///
/// Scans the newest rollouts under `$CODEX_HOME`/`~/.codex/sessions`, keeping
/// those whose first-line `"cwd"` equals the project path, and reads each
/// matching rollout in FULL (Codex's `history.jsonl` has no project tag, so the
/// rollouts are the only project-scoped source). Mirrors the dock's cwd-scan.
fn local_codex_prompts(cwd: &str, slash_policy: SlashCommandPolicy) -> Vec<PromptEntry> {
    let mut out = Vec::new();
    for path in newest_codex_rollouts(NEWEST_FILES) {
        if !codex_rollout_cwd_matches(&path, cwd) {
            continue;
        }
        // The rollout file *is* one session; tag each prompt with its id so the
        // palette can open that session. Derived from the filename (no extra read).
        let sid = path
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(codex::codex_rollout_id);
        let mut prompts = codex::parse_user_prompts_with_policy(&read_full(&path), slash_policy);
        for p in &mut prompts {
            p.session_id.clone_from(&sid);
        }
        out.extend(prompts);
    }
    out
}

/// Read a file's full contents as a lossy UTF-8 string (`""` on error).
fn read_full(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

/// Resolve the Codex sessions directory, honouring `$CODEX_HOME`.
fn codex_sessions_dir() -> Option<PathBuf> {
    if let Ok(h) = std::env::var("CODEX_HOME") {
        return Some(PathBuf::from(h).join("sessions"));
    }
    Some(dirs::home_dir()?.join(".codex").join("sessions"))
}

/// Newest `n` `*.jsonl` rollouts anywhere under the Codex sessions tree,
/// sorted oldest-first so concatenated prompts stay roughly chronological.
fn newest_codex_rollouts(n: usize) -> Vec<PathBuf> {
    let Some(root) = codex_sessions_dir() else {
        return Vec::new();
    };
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    let mut stack = vec![root];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in rd.filter_map(Result::ok) {
            let p = e.path();
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir() {
                stack.push(p);
            } else if p.extension().is_some_and(|x| x == "jsonl")
                && let Ok(m) = e.metadata().and_then(|m| m.modified())
            {
                files.push((m, p));
            }
        }
    }
    files.sort_by_key(|(t, _)| *t); // oldest→newest
    if files.len() > n {
        files = files.split_off(files.len() - n);
    }
    files.into_iter().map(|(_, p)| p).collect()
}

/// True if a rollout's recorded cwd equals `cwd`.
///
/// Read the complete metadata line through the core Codex reader. Modern
/// rollouts embed `base_instructions` in that first JSONL record, so slicing a
/// fixed byte prefix can leave invalid JSON even though `payload.cwd` appears
/// near the front of the line.
fn codex_rollout_cwd_matches(path: &Path, cwd: &str) -> bool {
    codex::session_cwd(path).is_some_and(|recorded| prompt_history_path_matches(&recorded, cwd))
}

fn prompt_history_path_matches(recorded: &str, requested: &str) -> bool {
    fn norm(path: &str) -> String {
        path.replace('\\', "/").trim_end_matches('/').to_lowercase()
    }

    norm(recorded) == norm(requested)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pe(text: &str, ts_ms: i64) -> PromptEntry {
        PromptEntry {
            ts_ms: Some(ts_ms),
            text: text.to_string(),
            session_id: None,
        }
    }

    #[test]
    fn prompt_history_entry_points_use_separate_policies() {
        assert_eq!(
            command_palette_prompt_history_use(),
            PromptHistoryUse::CommandPalette
        );
        assert_eq!(
            agent_dock_common_prompt_history_use(),
            PromptHistoryUse::AgentDockCommon
        );
    }

    #[test]
    fn command_palette_history_dedups_consecutive_entries() {
        let got = finalize_prompt_history(
            vec![pe("build", 1), pe("build", 2), pe("test", 3)],
            PromptHistoryUse::CommandPalette,
        );

        assert_eq!(
            got.iter().map(|p| p.text.as_str()).collect::<Vec<_>>(),
            vec!["test", "build"]
        );
    }

    #[test]
    fn agent_dock_common_history_keeps_duplicate_occurrences_for_counting() {
        let got = finalize_prompt_history(
            vec![pe("/context", 1), pe("/context", 2), pe("build", 3)],
            PromptHistoryUse::AgentDockCommon,
        );

        assert_eq!(
            got.iter().map(|p| p.text.as_str()).collect::<Vec<_>>(),
            vec!["build", "/context", "/context"]
        );
    }

    #[test]
    fn local_codex_prompt_scan_window_matches_ssh_codex_prompt_scan() {
        assert_eq!(NEWEST_FILES, 40);
    }

    #[test]
    fn codex_rollout_cwd_match_reads_a_complete_long_metadata_line() {
        let dir = std::env::temp_dir().join(format!(
            "muxdock_prompt_history_long_meta_{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("rollout.jsonl");
        let padding = "x".repeat(8_192);
        std::fs::write(
            &path,
            format!(
                "{{\"type\":\"session_meta\",\"payload\":{{\"cwd\":\"D:\\\\git\\\\muxdock\",\"base_instructions\":{{\"text\":\"{padding}\"}}}}}}\n"
            ),
        )
        .expect("write long Codex metadata fixture");

        assert!(codex_rollout_cwd_matches(&path, r"d:/git/muxdock/"));
        let _ = std::fs::remove_dir_all(dir);
    }
}
