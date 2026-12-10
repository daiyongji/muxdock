//! Compute Agent Dock stats on the remote host: git status, session
//! token usage from the local JSONL, and Claude subscription usage via
//! the OAuth usage API. The OAuth token never leaves the remote machine.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

use muxdock_core::agent_dock::SessionUsage;
use muxdock_core::git::{parse_porcelain_v2, parse_shortstat, parse_worktree};
use muxdock_core::project_view::OpenCodeReader;
use muxdock_core::project_view::claude_code::{
    fetch_subscription_usage_resolved, model_context_limit, read_configured_model,
    read_project_model, read_session_model, read_session_usage, resolve_context_model,
};
use muxdock_core::project_view::codex::{
    codex_usage_for_resolved_rollout, fetch_codex_usage_resolved, read_codex_default_config,
    read_codex_session_activity, read_codex_session_config, read_codex_session_usage,
    resolve_session_rollout,
};
use muxdock_core::project_view::encode_project_path;
use muxdock_helper_proto::{
    AgentToolWire, DOCK_EXTRA_CODEX_ACTION, DOCK_EXTRA_CODEX_EFFORT, DOCK_EXTRA_CODEX_MODEL,
    DOCK_EXTRA_CODEX_ROLLOUT_SIZE, DOCK_EXTRA_CODEX_SESSION_ID, DOCK_EXTRA_CODEX_TASK,
    DOCK_EXTRA_CODEX_THREAD_NAME, DOCK_EXTRA_OPENCODE_ACTION, DOCK_EXTRA_OPENCODE_EFFORT,
    DOCK_EXTRA_OPENCODE_MODEL, DOCK_EXTRA_OPENCODE_SESSION_ID, DOCK_EXTRA_OPENCODE_SUMMARY,
    DOCK_EXTRA_OPENCODE_TASK, DOCK_EXTRA_OPENCODE_UPDATED_AT_MS, DOCK_EXTRA_RESET_5H,
    DOCK_EXTRA_RESET_WEEK, DOCK_PARAM_CODEX_BASELINE_IDS, DOCK_PARAM_CODEX_NOT_BEFORE_MS,
    DOCK_PARAM_OPENCODE_NOT_BEFORE_MS, DOCK_PARAM_OPENCODE_TERMINAL_TITLE,
    DOCK_PARAM_SKIP_SUBSCRIPTION, DOCK_PARAM_TOOL, DockStatsWire, GitInfoWire, WorktreeInfoWire,
};

#[must_use]
pub fn compute(
    project_path: &str,
    session_id: &str,
    model: &str,
    params: &BTreeMap<String, String>,
) -> DockStatsWire {
    let git = read_git(Path::new(project_path)).map(|g| GitInfoWire {
        branch: g.branch,
        dirty: g.dirty,
        changed: g.changed,
        staged: g.staged,
        insertions: g.insertions,
        deletions: g.deletions,
        ahead: g.ahead,
        behind: g.behind,
        worktree: g.worktree.map(|w| WorktreeInfoWire {
            name: w.name,
            repo: w.repo,
        }),
    });
    let tool = AgentToolWire::from_param(params.get(DOCK_PARAM_TOOL).map_or("", String::as_str));
    let claude_jsonl = session_jsonl_path(project_path, session_id);
    // The context-window limit must track the *live* session's model. Source of
    // truth is the remote session transcript (read_session_model); the model
    // passed from the client (profile) is next; the remote ~/.claude.json
    // `lastModelUsage` (read_project_model) is a cross-session lifetime
    // aggregate and only a last resort — see resolve_context_model. (Preferring
    // lastModelUsage made a 200k session report the project's
    // historically-dominant model's 1M window — the SSH kestrelgen bug.)
    // Before the first prompt there is no transcript; the model the remote
    // settings name then sets the window, after the client's (ADR-0285).
    let launch_model = (!model.is_empty()).then(|| model.to_string()).or_else(|| {
        claude_jsonl
            .is_none()
            .then(|| read_configured_model(Path::new(project_path)))
            .flatten()
    });
    let resolved_model = resolve_context_model(
        claude_jsonl.as_deref().and_then(read_session_model),
        launch_model,
        read_project_model(project_path),
    );
    // Context-window usage follows each tool's own semantics: Claude reads its
    // per-request `usage`, Codex reads `token_count`, and OpenCode sums the last
    // output-bearing assistant message's input/output/reasoning/cache tokens.
    let (usage, mut extra) = match tool {
        AgentToolWire::Codex => resolved_codex_dir()
            .as_deref()
            .and_then(|codex_dir| {
                resolve_codex_context(codex_dir, project_path, session_id, params)
            })
            .unwrap_or_default(),
        AgentToolWire::ClaudeCode => (
            claude_jsonl
                .as_deref()
                .and_then(|p| read_session_usage(p, &resolved_model))
                .or_else(|| {
                    (!session_id.is_empty() && claude_jsonl.is_none()).then_some(SessionUsage {
                        used_tokens: 0,
                        limit_tokens: model_context_limit(&resolved_model),
                    })
                }),
            BTreeMap::new(),
        ),
        AgentToolWire::OpenCode => {
            resolve_opencode_context(project_path, session_id, params).unwrap_or_default()
        }
    };
    // Subscription quota is per-tool: Claude via its OAuth/gateway endpoint,
    // Codex via the remote ~/.codex/auth.json. Computed on the remote host so
    // no token leaves it. OpenCode has no local-token path → no quota. The
    // tool is an open-ended `params` knob (unknown/absent → Claude Code).
    //
    // The oauth/usage endpoint is rate-limited (~5 req / 185s per token), so
    // the client shares one fetched value across all its sessions to a host
    // via a TTL cache and sets DOCK_PARAM_SKIP_SUBSCRIPTION when that cache is
    // still fresh — then we skip the call entirely and report no quota (the
    // client fills the card from its cache).
    let skip_subscription = params
        .get(DOCK_PARAM_SKIP_SUBSCRIPTION)
        .is_some_and(|v| v == "1");
    let subscription = if skip_subscription {
        None
    } else {
        match tool {
            AgentToolWire::Codex => fetch_codex_usage_resolved(),
            AgentToolWire::ClaudeCode => fetch_subscription_usage_resolved(),
            AgentToolWire::OpenCode => None,
        }
    };
    // Carry quota reset epochs through the open-ended `extra` bag (ADR-0013,
    // no protocol bump). `SubscriptionUsage` is `Copy` so subscription is
    // still usable for the pct reads below.
    if let Some(s) = subscription {
        if let Some(t) = s.five_hour_resets_at {
            extra.insert(DOCK_EXTRA_RESET_5H.to_string(), t.to_string());
        }
        if let Some(t) = s.week_resets_at {
            extra.insert(DOCK_EXTRA_RESET_WEEK.to_string(), t.to_string());
        }
    }
    DockStatsWire {
        git,
        used_tokens: usage.map(|u| u.used_tokens),
        limit_tokens: usage.map(|u| u.limit_tokens),
        five_hour_pct: subscription.and_then(|s| s.five_hour_pct),
        week_pct: subscription.and_then(|s| s.week_pct),
        extra,
    }
}

fn resolve_opencode_context(
    project_path: &str,
    session_id: &str,
    params: &BTreeMap<String, String>,
) -> Option<(Option<SessionUsage>, BTreeMap<String, String>)> {
    let not_before_ms = params
        .get(DOCK_PARAM_OPENCODE_NOT_BEFORE_MS)
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(0);
    let terminal_title = params
        .get(DOCK_PARAM_OPENCODE_TERMINAL_TITLE)
        .map_or("", String::as_str);
    let telemetry = OpenCodeReader::new().session_telemetry(
        project_path,
        session_id,
        terminal_title,
        not_before_ms,
    )?;
    let mut extra = BTreeMap::new();
    extra.insert(
        DOCK_EXTRA_OPENCODE_SESSION_ID.to_string(),
        telemetry.session_id,
    );
    extra.insert(
        DOCK_EXTRA_OPENCODE_UPDATED_AT_MS.to_string(),
        telemetry.updated_at_ms.to_string(),
    );
    if let Some(model) = telemetry.model {
        extra.insert(DOCK_EXTRA_OPENCODE_MODEL.to_string(), model);
    }
    if let Some(effort) = telemetry.effort {
        extra.insert(DOCK_EXTRA_OPENCODE_EFFORT.to_string(), effort);
    }
    if let Some(activity) = telemetry.activity {
        if let Some(summary) = activity.summary {
            extra.insert(DOCK_EXTRA_OPENCODE_SUMMARY.to_string(), summary);
        }
        if let Some(task) = activity.task {
            extra.insert(DOCK_EXTRA_OPENCODE_TASK.to_string(), task);
        }
        if let Some(action) = activity.action {
            extra.insert(DOCK_EXTRA_OPENCODE_ACTION.to_string(), action);
        }
    }
    Some((telemetry.usage, extra))
}

fn resolved_codex_dir() -> Option<PathBuf> {
    std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|home| home.join(".codex")))
}

fn resolve_codex_context(
    codex_dir: &Path,
    project_path: &str,
    session_id: &str,
    params: &BTreeMap<String, String>,
) -> Option<(Option<SessionUsage>, BTreeMap<String, String>)> {
    let not_before = if session_id.is_empty() {
        let millis = params.get(DOCK_PARAM_CODEX_NOT_BEFORE_MS)?.parse().ok()?;
        SystemTime::UNIX_EPOCH.checked_add(Duration::from_millis(millis))?
    } else {
        SystemTime::UNIX_EPOCH
    };
    let baseline_ids = params.get(DOCK_PARAM_CODEX_BASELINE_IDS).map_or_else(
        std::collections::BTreeSet::new,
        |ids| {
            ids.split(',')
                .filter(|id| !id.is_empty())
                .map(str::to_owned)
                .collect()
        },
    );
    let candidate = resolve_session_rollout(
        codex_dir,
        session_id,
        project_path,
        not_before,
        &baseline_ids,
    );
    let mut extra = BTreeMap::new();
    let defaults = read_codex_default_config(codex_dir);
    let session_config = candidate
        .as_ref()
        .and_then(|candidate| read_codex_session_config(&candidate.path));
    if let Some(model) = session_config
        .as_ref()
        .and_then(|config| config.model.clone())
        .or(defaults.model)
    {
        extra.insert(DOCK_EXTRA_CODEX_MODEL.to_string(), model);
    }
    if let Some(effort) = session_config
        .and_then(|config| config.effort)
        .or(defaults.effort)
    {
        extra.insert(DOCK_EXTRA_CODEX_EFFORT.to_string(), effort);
    }
    let usage = candidate.as_ref().map_or_else(
        || {
            defaults
                .effective_context_window
                .map(|limit_tokens| SessionUsage {
                    used_tokens: 0,
                    limit_tokens,
                })
        },
        |candidate| {
            Some(codex_usage_for_resolved_rollout(
                read_codex_session_usage(&candidate.path),
                defaults.effective_context_window,
            ))
        },
    );
    let Some(candidate) = candidate else {
        return Some((usage, extra));
    };
    extra.insert(
        DOCK_EXTRA_CODEX_SESSION_ID.to_string(),
        candidate.session_id,
    );
    extra.insert(
        DOCK_EXTRA_CODEX_ROLLOUT_SIZE.to_string(),
        candidate.size_bytes.to_string(),
    );
    // Card footer (task + last tool call), read from the same resolved rollout.
    // SSH Codex has no other path to these — the fast live-status tick reads
    // ~/.claude only — so they ride this helper response's open-ended `extra`
    // bag (ADR-0013, no protocol bump).
    if let Some(activity) = read_codex_session_activity(&candidate.path) {
        if let Some(summary) = activity.summary {
            extra.insert(DOCK_EXTRA_CODEX_THREAD_NAME.to_string(), summary);
        }
        if let Some(task) = activity.task {
            extra.insert(DOCK_EXTRA_CODEX_TASK.to_string(), task);
        }
        if let Some(action) = activity.action {
            extra.insert(DOCK_EXTRA_CODEX_ACTION.to_string(), action);
        }
    }
    Some((usage, extra))
}

fn read_git(cwd: &Path) -> Option<muxdock_core::agent_dock::GitInfo> {
    let out = Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(["status", "--porcelain=v2", "--branch"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let mut info = parse_porcelain_v2(&String::from_utf8_lossy(&out.stdout));
    let (wi, wd) = shortstat(cwd, false);
    let (si, sd) = shortstat(cwd, true);
    info.insertions = wi + si;
    info.deletions = wd + sd;
    info.worktree = read_worktree(cwd);
    Some(info)
}

fn shortstat(cwd: &Path, cached: bool) -> (u32, u32) {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(cwd).arg("diff");
    if cached {
        cmd.arg("--cached");
    }
    cmd.arg("--shortstat");
    match cmd.output() {
        Ok(o) if o.status.success() => parse_shortstat(&String::from_utf8_lossy(&o.stdout)),
        _ => (0, 0),
    }
}

/// Run `git -C <cwd> rev-parse --show-toplevel --git-dir --git-common-dir`
/// and resolve a linked-worktree identity, or `None`. Runs on the remote host.
fn read_worktree(cwd: &Path) -> Option<muxdock_core::agent_dock::WorktreeInfo> {
    let out = Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args([
            "rev-parse",
            "--show-toplevel",
            "--git-dir",
            "--git-common-dir",
        ])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut lines = text.lines();
    let toplevel = lines.next()?.trim();
    let git_dir = lines.next()?.trim();
    let common = lines.next()?.trim();
    if toplevel.is_empty() || git_dir.is_empty() || common.is_empty() {
        return None;
    }
    parse_worktree(toplevel, &abs(cwd, git_dir), &abs(cwd, common))
}

/// Resolve a possibly-relative git path to an absolute string (no symlink
/// canonicalization — git's output is already clean).
fn abs(cwd: &Path, p: &str) -> String {
    let pp = Path::new(p);
    if pp.is_absolute() {
        p.to_string()
    } else {
        cwd.join(pp).to_string_lossy().into_owned()
    }
}

fn session_jsonl_path(project_path: &str, session_id: &str) -> Option<PathBuf> {
    if session_id.is_empty() {
        return None;
    }
    let encoded = encode_project_path(project_path);
    let p = dirs::home_dir()?
        .join(".claude")
        .join("projects")
        .join(encoded)
        .join(format!("{session_id}.jsonl"));
    p.exists().then_some(p)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn write_codex_rollout(base: &Path, id: &str, cwd: &str) {
        let day = base.join("sessions").join("2026").join("06").join("14");
        std::fs::create_dir_all(&day).unwrap();
        let path = day.join(format!("rollout-2026-06-14T00-00-00-{id}.jsonl"));
        let body = format!(
            "{{\"timestamp\":\"2026-06-14T00:00:00Z\",\"type\":\"session_meta\",\"payload\":{{\"id\":\"{id}\",\"timestamp\":\"2026-06-14T00:00:00Z\",\"cwd\":\"{cwd}\"}}}}\n\
             {{\"type\":\"event_msg\",\"payload\":{{\"type\":\"token_count\",\"info\":{{\"last_token_usage\":{{\"total_tokens\":45200}},\"model_context_window\":258400}}}}}}\n"
        );
        std::fs::write(path, body).unwrap();
    }

    #[test]
    fn empty_session_and_no_repo_is_safe() {
        let w = compute(
            "/nonexistent-muxdock-path",
            "",
            "claude-opus-4-8",
            &BTreeMap::new(),
        );
        assert!(w.git.is_none());
        assert!(w.used_tokens.is_none());
    }

    #[test]
    fn fresh_claude_without_transcript_reports_empty_context() {
        let w = compute(
            "/nonexistent-muxdock-path",
            "fresh-id",
            "claude-opus-4-8",
            &BTreeMap::new(),
        );
        assert!(w.git.is_none());
        assert_eq!(w.used_tokens, Some(0));
        assert_eq!(w.limit_tokens, Some(1_000_000));
    }

    #[test]
    fn fresh_codex_context_returns_candidate_metadata() {
        use muxdock_helper_proto::{
            DOCK_EXTRA_CODEX_ROLLOUT_SIZE, DOCK_EXTRA_CODEX_SESSION_ID,
            DOCK_PARAM_CODEX_BASELINE_IDS, DOCK_PARAM_CODEX_NOT_BEFORE_MS,
        };

        let base =
            std::env::temp_dir().join(format!("muxdock_helper_codex_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        write_codex_rollout(&base, "fresh-id", "/home/u/proj");
        std::fs::write(
            base.join("session_index.jsonl"),
            r#"{"id":"fresh-id","thread_name":"Current thread name","updated_at":"2026-06-14T00:01:00Z"}
"#,
        )
        .unwrap();
        let mut params = BTreeMap::new();
        params.insert(DOCK_PARAM_CODEX_NOT_BEFORE_MS.to_string(), "0".to_string());
        params.insert(
            DOCK_PARAM_CODEX_BASELINE_IDS.to_string(),
            "old-id".to_string(),
        );

        let (usage, extra) = resolve_codex_context(&base, "/home/u/proj", "", &params).unwrap();

        assert_eq!(usage.unwrap().used_tokens, 45_200);
        assert_eq!(
            extra.get(DOCK_EXTRA_CODEX_SESSION_ID).map(String::as_str),
            Some("fresh-id")
        );
        assert_eq!(
            extra
                .get(muxdock_helper_proto::DOCK_EXTRA_CODEX_THREAD_NAME)
                .map(String::as_str),
            Some("Current thread name")
        );
        assert!(
            extra
                .get(DOCK_EXTRA_CODEX_ROLLOUT_SIZE)
                .and_then(|size| size.parse::<u64>().ok())
                .is_some_and(|size| size > 0)
        );
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn fresh_codex_without_rollout_uses_remote_defaults() {
        use muxdock_helper_proto::{
            DOCK_EXTRA_CODEX_EFFORT, DOCK_EXTRA_CODEX_MODEL, DOCK_PARAM_CODEX_NOT_BEFORE_MS,
        };

        let base = std::env::temp_dir().join(format!(
            "muxdock_helper_codex_defaults_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        std::fs::write(
            base.join("config.toml"),
            "model = \"gpt-5.6-sol\"\nmodel_reasoning_effort = \"medium\"\n",
        )
        .unwrap();
        std::fs::write(
            base.join("models_cache.json"),
            r#"{"models":[{"slug":"gpt-5.6-sol","context_window":372000,"effective_context_window_percent":95}]}"#,
        )
        .unwrap();
        let mut params = BTreeMap::new();
        params.insert(DOCK_PARAM_CODEX_NOT_BEFORE_MS.to_string(), "0".to_string());

        let (usage, extra) = resolve_codex_context(&base, "/home/u/proj", "", &params).unwrap();

        assert_eq!(usage.unwrap().limit_tokens, 353_400);
        assert_eq!(
            extra.get(DOCK_EXTRA_CODEX_MODEL).map(String::as_str),
            Some("gpt-5.6-sol")
        );
        assert_eq!(
            extra.get(DOCK_EXTRA_CODEX_EFFORT).map(String::as_str),
            Some("medium")
        );
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn codex_context_override_survives_rollout_creation_until_real_usage() {
        let base = std::env::temp_dir().join(format!(
            "muxdock_helper_codex_context_override_{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&base).unwrap();
        std::fs::write(
            base.join("config.toml"),
            "model = \"gpt-6-astra\"\nmodel_context_window = 1_000_000\n",
        )
        .unwrap();
        std::fs::write(
            base.join("models_cache.json"),
            r#"{"models":[{"slug":"gpt-6-astra","context_window":272000,"max_context_window":872000,"effective_context_window_percent":95}]}"#,
        )
        .unwrap();
        let params = BTreeMap::from([(
            muxdock_helper_proto::DOCK_PARAM_CODEX_NOT_BEFORE_MS.to_string(),
            "0".to_string(),
        )]);
        let empty_usage = Some(SessionUsage {
            used_tokens: 0,
            limit_tokens: 828_400,
        });
        assert_eq!(
            resolve_codex_context(&base, "/home/u/proj", "", &params)
                .unwrap()
                .0,
            empty_usage
        );

        let day = base.join("sessions").join("2026").join("06").join("14");
        std::fs::create_dir_all(&day).unwrap();
        std::fs::write(
            day.join("rollout-2026-06-14T00-00-00-fresh-override.jsonl"),
            r#"{"timestamp":"2026-06-14T00:00:00Z","type":"session_meta","payload":{"id":"fresh-override","timestamp":"2026-06-14T00:00:00Z","cwd":"/home/u/proj"}}"#,
        )
        .unwrap();
        let (usage, extra) = resolve_codex_context(&base, "/home/u/proj", "", &params).unwrap();
        assert_eq!(usage, empty_usage);
        assert_eq!(
            extra
                .get(muxdock_helper_proto::DOCK_EXTRA_CODEX_SESSION_ID)
                .map(String::as_str),
            Some("fresh-override")
        );

        write_codex_rollout(&base, "fresh-override", "/home/u/proj");
        assert_eq!(
            resolve_codex_context(&base, "/home/u/proj", "fresh-override", &params)
                .unwrap()
                .0,
            Some(SessionUsage {
                used_tokens: 45_200,
                limit_tokens: 258_400,
            })
        );
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn fresh_codex_rollout_without_token_count_reports_empty_context() {
        use muxdock_helper_proto::{
            DOCK_EXTRA_CODEX_SESSION_ID, DOCK_PARAM_CODEX_BASELINE_IDS,
            DOCK_PARAM_CODEX_NOT_BEFORE_MS,
        };

        let base =
            std::env::temp_dir().join(format!("muxdock_helper_codex_empty_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let day = base.join("sessions").join("2026").join("06").join("14");
        std::fs::create_dir_all(&day).unwrap();
        std::fs::write(
            day.join("rollout-2026-06-14T00-00-00-fresh-empty.jsonl"),
            r#"{"timestamp":"2026-06-14T00:00:00Z","type":"session_meta","payload":{"id":"fresh-empty","timestamp":"2026-06-14T00:00:00Z","cwd":"/home/u/proj"}}"#,
        )
        .unwrap();
        let mut params = BTreeMap::new();
        params.insert(DOCK_PARAM_CODEX_NOT_BEFORE_MS.to_string(), "0".to_string());
        params.insert(
            DOCK_PARAM_CODEX_BASELINE_IDS.to_string(),
            "old-id".to_string(),
        );

        let (usage, extra) = resolve_codex_context(&base, "/home/u/proj", "", &params).unwrap();

        assert_eq!(usage.map(|u| u.used_tokens), Some(0));
        assert_eq!(usage.map(|u| u.limit_tokens), Some(258_400));
        assert_eq!(
            extra.get(DOCK_EXTRA_CODEX_SESSION_ID).map(String::as_str),
            Some("fresh-empty")
        );
        let _ = std::fs::remove_dir_all(base);
    }
}
