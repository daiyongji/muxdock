use std::path::{Path, PathBuf};

use muxdock_core::project_view::claude_code::ClaudeCodeReader;
use muxdock_core::project_view::codex::CodexReader;
use muxdock_core::project_view::session::SessionReader;
use muxdock_helper_proto::{
    AgentToolWire, ErrorCode, ErrorPayload, SessionMeta, system_time_to_ms,
};

/// List Claude Code sessions for a given project path, reading the local
/// (on the helper host) `~/.claude/projects/` store.
///
/// # Errors
/// Returns an `ErrorPayload` with a useful code when the read fails.
pub fn list_claude_sessions(project_path: &str) -> Result<Vec<SessionMeta>, ErrorPayload> {
    list_claude_sessions_in(claude_base_dir(), project_path)
}

pub fn list_claude_sessions_in(
    base_dir: PathBuf,
    project_path: &str,
) -> Result<Vec<SessionMeta>, ErrorPayload> {
    let reader = ClaudeCodeReader::with_base_dir(base_dir);
    match reader.list_sessions(project_path) {
        Ok(entries) => Ok(entries
            .into_iter()
            .map(|e| SessionMeta {
                tool: AgentToolWire::ClaudeCode,
                id: e.id,
                title: e.title,
                started_at_ms: system_time_to_ms(e.started_at),
                updated_at_ms: system_time_to_ms(e.updated_at),
                size_bytes: e.size_bytes,
            })
            .collect()),
        Err(e) => Err(ErrorPayload {
            code: match e {
                muxdock_core::project_view::session::SessionReadError::NotAvailable => {
                    ErrorCode::NotFound
                }
                _ => ErrorCode::Io,
            },
            message: e.to_string(),
        }),
    }
}

fn claude_base_dir() -> PathBuf {
    home_dir().join(".claude").join("projects")
}

fn home_dir() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| Path::new(".").to_path_buf())
}

/// List Codex sessions for the current host, scoped to `project_path`.
/// Codex stores all sessions in one flat tree, so the reader filters by the
/// working directory recorded inside each session file.
///
/// # Errors
/// Returns an `ErrorPayload` when the read fails.
pub fn list_codex_sessions(project_path: &str) -> Result<Vec<SessionMeta>, ErrorPayload> {
    list_codex_sessions_in(home_dir().join(".codex"), project_path)
}

pub fn list_codex_sessions_in(
    base_dir: PathBuf,
    project_path: &str,
) -> Result<Vec<SessionMeta>, ErrorPayload> {
    let reader = CodexReader::with_base_dir(base_dir);
    match reader.list_sessions(project_path) {
        Ok(entries) => Ok(entries
            .into_iter()
            .map(|e| SessionMeta {
                tool: AgentToolWire::Codex,
                id: e.id,
                title: e.title,
                started_at_ms: system_time_to_ms(e.started_at),
                updated_at_ms: system_time_to_ms(e.updated_at),
                size_bytes: e.size_bytes,
            })
            .collect()),
        Err(e) => Err(ErrorPayload {
            code: ErrorCode::Io,
            message: e.to_string(),
        }),
    }
}

/// `OpenCode` session listing — not yet implemented by this RPC. The helper now
/// includes `SQLite` for Agent Dock telemetry (ADR-0054), but the legacy
/// `ListOpenCodeSessions` request carries no project path and therefore cannot
/// apply the reader's required project scope without a typed protocol change.
/// Return an empty list rather than mixing every remote project's sessions.
///
/// # Errors
/// Currently infallible.
#[allow(clippy::unnecessary_wraps)] // shape matches the other list_* handlers for uniform dispatch
pub fn list_opencode_sessions() -> Result<Vec<SessionMeta>, ErrorPayload> {
    Ok(Vec::new())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic)]
    use super::*;
    use std::fs;

    #[test]
    fn empty_base_dir_returns_not_found() {
        let tmp = std::env::temp_dir().join("muxdock_helper_test_empty_base");
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let result = list_claude_sessions_in(tmp.clone(), "/anywhere");
        let _ = fs::remove_dir_all(&tmp);
        match result {
            Err(p) => assert_eq!(p.code, ErrorCode::NotFound),
            Ok(v) => panic!("expected NotFound, got {} entries", v.len()),
        }
    }

    #[test]
    fn matches_encoded_project_dir_and_reads_jsonl() {
        let tmp = std::env::temp_dir().join("muxdock_helper_test_one_session");
        let _ = fs::remove_dir_all(&tmp);
        let proj_dir = tmp.join("-home-u-foo");
        fs::create_dir_all(&proj_dir).unwrap();
        let session_file = proj_dir.join("aaaa-bbbb.jsonl");
        let line = "{\"type\":\"human\",\"timestamp\":\"2026-05-13T12:27:01.440Z\",\"content\":\"hello world\"}\n";
        fs::write(&session_file, line).unwrap();

        let metas = list_claude_sessions_in(tmp.clone(), "/home/u/foo").unwrap();
        let _ = fs::remove_dir_all(&tmp);

        assert_eq!(metas.len(), 1);
        assert_eq!(metas[0].id, "aaaa-bbbb");
        assert_eq!(metas[0].tool, AgentToolWire::ClaudeCode);
        assert_eq!(metas[0].title, "hello world");
    }

    #[test]
    fn opencode_listing_without_project_scope_returns_empty() {
        let result = list_opencode_sessions().unwrap();
        assert!(result.is_empty());
    }

    #[test]
    fn codex_empty_dir_returns_empty_list() {
        let tmp = std::env::temp_dir().join("muxdock_helper_test_codex_empty");
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("sessions")).unwrap();
        let result = list_codex_sessions_in(tmp.clone(), "/home/u/foo").unwrap();
        let _ = fs::remove_dir_all(&tmp);
        assert!(result.is_empty());
    }

    #[test]
    fn codex_filters_by_project_cwd() {
        let tmp = std::env::temp_dir().join("muxdock_helper_test_codex_filter");
        let _ = fs::remove_dir_all(&tmp);
        let day = tmp.join("sessions").join("2026").join("05").join("28");
        fs::create_dir_all(&day).unwrap();
        // Session in the requested project.
        fs::write(
            day.join("match.jsonl"),
            "{\"timestamp\":\"2026-05-28T15:45:11.915Z\",\"type\":\"session_meta\",\"payload\":{\"id\":\"match\",\"timestamp\":\"2026-05-28T15:03:25.347Z\",\"cwd\":\"/home/u/foo\"}}\n",
        )
        .unwrap();
        // Session in a different project — must be excluded.
        fs::write(
            day.join("other.jsonl"),
            "{\"timestamp\":\"2026-05-28T15:45:11.915Z\",\"type\":\"session_meta\",\"payload\":{\"id\":\"other\",\"timestamp\":\"2026-05-28T15:03:25.347Z\",\"cwd\":\"/home/u/bar\"}}\n",
        )
        .unwrap();

        let metas = list_codex_sessions_in(tmp.clone(), "/home/u/foo").unwrap();
        let _ = fs::remove_dir_all(&tmp);

        assert_eq!(metas.len(), 1);
        assert_eq!(metas[0].id, "match");
        assert_eq!(metas[0].tool, AgentToolWire::Codex);
    }
}
