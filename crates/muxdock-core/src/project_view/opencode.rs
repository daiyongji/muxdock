use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::agent_dock::{AgentActivity, SessionUsage};
use crate::project_view::claude_code::{is_tool_on_path, truncate_title};
use crate::project_view::session::{AgentTool, SessionEntry, SessionReadError, SessionReader};

/// Agent Dock telemetry resolved from one `OpenCode` session in `opencode.db`.
///
/// `OpenCode` persists session identity, messages, parts, model, and per-turn
/// token usage in `SQLite`. Live busy/idle is deliberately not represented here:
/// that state is in-memory in `OpenCode`, so muxdock derives it from the rendered
/// `esc interrupt` footer instead.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenCodeSessionTelemetry {
    pub session_id: String,
    pub updated_at_ms: u64,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub usage: Option<SessionUsage>,
    pub activity: Option<AgentActivity>,
}

pub struct OpenCodeReader {
    db_path: PathBuf,
    models_path: PathBuf,
}

impl Default for OpenCodeReader {
    fn default() -> Self {
        Self::new()
    }
}

impl OpenCodeReader {
    #[must_use]
    pub fn new() -> Self {
        Self {
            db_path: default_db_path(),
            models_path: default_models_path(),
        }
    }

    #[must_use]
    pub fn with_db_path(db_path: PathBuf) -> Self {
        Self {
            db_path,
            models_path: default_models_path(),
        }
    }

    #[must_use]
    pub fn with_paths(db_path: PathBuf, models_path: PathBuf) -> Self {
        Self {
            db_path,
            models_path,
        }
    }

    #[cfg(feature = "opencode")]
    fn query_sessions(&self, project_path: &str) -> Result<Vec<SessionEntry>, SessionReadError> {
        use rusqlite::Connection;

        if !self.db_path.is_file() {
            return Ok(Vec::new());
        }

        let conn = Connection::open_with_flags(
            &self.db_path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|e| SessionReadError::Parse(e.to_string()))?;

        let normalized = normalize_path_for_match(project_path);

        let mut stmt = conn
            .prepare(
                "SELECT s.id, s.title, s.time_created, s.time_updated \
                 FROM session s \
                 JOIN project p ON s.project_id = p.id \
                 WHERE LOWER(REPLACE(p.worktree, '\\', '/')) = LOWER(?1) \
                 ORDER BY s.time_updated DESC",
            )
            .map_err(|e| SessionReadError::Parse(e.to_string()))?;

        let rows = stmt
            .query_map([&normalized], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                ))
            })
            .map_err(|e| SessionReadError::Parse(e.to_string()))?;

        let mut sessions = Vec::new();
        for row in rows.flatten() {
            let (id, title, created, updated) = row;
            let display_title = if title.is_empty() {
                id.clone()
            } else {
                truncate_title(&title)
            };
            sessions.push(SessionEntry {
                id,
                tool: AgentTool::OpenCode,
                title: display_title,
                started_at: epoch_to_systime(created),
                updated_at: epoch_to_systime(updated),
                size_bytes: 0,
            });
        }
        Ok(sessions)
    }

    /// Epoch-ms of the most recently updated `OpenCode` session whose project
    /// `worktree` matches `project_path`, or `None` when the db is absent or
    /// has no session for that worktree. Used as a "running" recency signal
    /// (mapped into `agent_dock::TranscriptStatus`).
    #[must_use]
    pub fn latest_update_ms(&self, project_path: &str) -> Option<u64> {
        #[cfg(feature = "opencode")]
        {
            self.query_latest_update_ms(project_path)
        }
        #[cfg(not(feature = "opencode"))]
        {
            let _ = project_path;
            None
        }
    }

    /// Resolve the `OpenCode` session owned by one terminal and return the fields
    /// needed by Agent Dock.
    ///
    /// Binding priority is the live terminal title (`OC | …`), exact session
    /// id, then a root session created at/after this terminal's launch cutoff.
    /// The cutoff keeps two fresh same-project terminals from immediately
    /// inheriting an old session; once `OpenCode` generates a title, that title
    /// becomes the stronger discriminator.
    #[must_use]
    pub fn session_telemetry(
        &self,
        project_path: &str,
        session_id: &str,
        terminal_title: &str,
        not_before_ms: u64,
    ) -> Option<OpenCodeSessionTelemetry> {
        #[cfg(feature = "opencode")]
        {
            self.query_session_telemetry(project_path, session_id, terminal_title, not_before_ms)
        }
        #[cfg(not(feature = "opencode"))]
        {
            let _ = (project_path, session_id, terminal_title, not_before_ms);
            None
        }
    }

    /// Read the searchable dialogue text for one session without exposing the
    /// SQLite connection to callers. `OpenCode` keeps message text in `part`;
    /// this projection intentionally ignores tool payloads and metadata.
    #[must_use]
    pub fn session_content(&self, session_id: &str) -> Option<String> {
        #[cfg(feature = "opencode")]
        {
            use rusqlite::Connection;
            if !self.db_path.is_file() || session_id.is_empty() {
                return None;
            }
            let conn = Connection::open_with_flags(
                &self.db_path,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
                    | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )
            .ok()?;
            let mut stmt = conn
                .prepare(
                    "SELECT p.data, m.data FROM part p \
                     JOIN message m ON m.id = p.message_id \
                     WHERE p.session_id = ?1 ORDER BY p.time_created ASC, p.id ASC",
                )
                .ok()?;
            let rows = stmt
                .query_map([session_id], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })
                .ok()?;
            let mut out = String::new();
            for row in rows.flatten() {
                let (part_raw, message_raw) = row;
                let Ok(part) = serde_json::from_str::<serde_json::Value>(&part_raw) else {
                    continue;
                };
                if json_str(&part, "type") != Some("text")
                    || part
                        .get("synthetic")
                        .and_then(serde_json::Value::as_bool)
                        .unwrap_or(false)
                    || part
                        .get("ignored")
                        .and_then(serde_json::Value::as_bool)
                        .unwrap_or(false)
                {
                    continue;
                }
                let Some(text) = json_str(&part, "text")
                    .map(str::trim)
                    .filter(|text| !text.is_empty())
                else {
                    continue;
                };
                let role = serde_json::from_str::<serde_json::Value>(&message_raw)
                    .ok()
                    .and_then(|message| json_str(&message, "role").map(str::to_owned))
                    .unwrap_or_default();
                if !out.is_empty() {
                    out.push('\n');
                }
                if !role.is_empty() {
                    out.push_str(&role);
                    out.push_str(": ");
                }
                out.push_str(text);
            }
            (!out.is_empty()).then_some(out)
        }
        #[cfg(not(feature = "opencode"))]
        {
            let _ = session_id;
            None
        }
    }

    #[cfg(feature = "opencode")]
    fn query_session_telemetry(
        &self,
        project_path: &str,
        session_id: &str,
        terminal_title: &str,
        not_before_ms: u64,
    ) -> Option<OpenCodeSessionTelemetry> {
        use rusqlite::Connection;

        if !self.db_path.is_file() {
            return None;
        }
        let conn = Connection::open_with_flags(
            &self.db_path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .ok()?;
        let _ = conn.busy_timeout(Duration::from_millis(250));
        let candidates = query_candidates(&conn, project_path).ok()?;
        let candidate = resolve_candidate(&candidates, session_id, terminal_title, not_before_ms)?;
        let assistant = read_last_assistant(&conn, &candidate.id);
        let activity = read_activity(&conn, &candidate.id, &candidate.title);

        let session_model = candidate
            .model
            .as_deref()
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok());
        let model_id = assistant
            .as_ref()
            .and_then(|turn| turn.model_id.as_deref())
            .or_else(|| session_model.as_ref().and_then(|m| json_str(m, "id")));
        let provider_id = assistant
            .as_ref()
            .and_then(|turn| turn.provider_id.as_deref())
            .or_else(|| {
                session_model
                    .as_ref()
                    .and_then(|m| json_str(m, "providerID"))
            });
        let effort = session_model
            .as_ref()
            .and_then(|m| json_str(m, "variant"))
            .map(str::to_owned);
        let model_info = provider_id
            .zip(model_id)
            .and_then(|(provider, model)| read_model_info(&self.models_path, provider, model));
        let model = model_info
            .as_ref()
            .map(|info| info.name.clone())
            .or_else(|| model_id.map(str::to_owned));
        let usage = assistant.map(|turn| SessionUsage {
            used_tokens: turn.used_tokens,
            limit_tokens: model_info.map_or(0, |info| info.context_limit),
        });

        Some(OpenCodeSessionTelemetry {
            session_id: candidate.id.clone(),
            updated_at_ms: u64::try_from(candidate.updated_at_ms).unwrap_or(0),
            model,
            effort,
            usage,
            activity,
        })
    }

    #[cfg(feature = "opencode")]
    fn query_latest_update_ms(&self, project_path: &str) -> Option<u64> {
        use rusqlite::Connection;
        if !self.db_path.is_file() {
            return None;
        }
        let conn = Connection::open_with_flags(
            &self.db_path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .ok()?;
        let normalized = normalize_path_for_match(project_path);
        conn.query_row(
            "SELECT MAX(s.time_updated) FROM session s \
             JOIN project p ON s.project_id = p.id \
             WHERE LOWER(REPLACE(p.worktree, '\\', '/')) = LOWER(?1)",
            [&normalized],
            |row| row.get::<_, Option<i64>>(0),
        )
        .ok()
        .flatten()
        .and_then(|ms| u64::try_from(ms).ok())
    }
}

impl SessionReader for OpenCodeReader {
    fn is_available(&self) -> bool {
        is_tool_on_path("opencode")
    }

    fn list_sessions(&self, project_path: &str) -> Result<Vec<SessionEntry>, SessionReadError> {
        #[cfg(feature = "opencode")]
        {
            self.query_sessions(project_path)
        }
        #[cfg(not(feature = "opencode"))]
        {
            let _ = project_path;
            Err(SessionReadError::NotAvailable)
        }
    }

    fn tool(&self) -> AgentTool {
        AgentTool::OpenCode
    }
}

/// Resolve opencode's data-dir db path.
///
/// opencode is XDG-native on **every** platform (it's a Bun/Node CLI that
/// does not follow the Windows `%LOCALAPPDATA%` convention): the db lives at
/// `$XDG_DATA_HOME/opencode/opencode.db`, falling back to
/// `~/.local/share/opencode/opencode.db` when `XDG_DATA_HOME` is unset.
/// `dirs::data_local_dir()` returns `%LOCALAPPDATA%` on Windows, which is the
/// wrong place — hence the dedicated resolver.
fn default_db_path() -> PathBuf {
    let data =
        opencode_data_dir(std::env::var_os("XDG_DATA_HOME"), dirs::home_dir()).join("opencode");
    match std::env::var_os("OPENCODE_DB") {
        Some(value) if !value.is_empty() => {
            let path = PathBuf::from(value);
            if path.is_absolute() {
                path
            } else {
                data.join(path)
            }
        }
        _ => data.join("opencode.db"),
    }
}

fn default_models_path() -> PathBuf {
    if let Some(path) = std::env::var_os("OPENCODE_MODELS_PATH")
        && !path.is_empty()
    {
        return PathBuf::from(path);
    }
    opencode_cache_dir(std::env::var_os("XDG_CACHE_HOME"), dirs::home_dir())
        .join("opencode")
        .join("models.json")
}

fn opencode_data_dir(xdg_data_home: Option<std::ffi::OsString>, home: Option<PathBuf>) -> PathBuf {
    if let Some(xdg) = xdg_data_home {
        let p = PathBuf::from(xdg);
        if !p.as_os_str().is_empty() {
            return p;
        }
    }
    home.map_or_default(|h| h.join(".local").join("share"))
}

fn opencode_cache_dir(
    xdg_cache_home: Option<std::ffi::OsString>,
    home: Option<PathBuf>,
) -> PathBuf {
    if let Some(xdg) = xdg_cache_home {
        let path = PathBuf::from(xdg);
        if !path.as_os_str().is_empty() {
            return path;
        }
    }
    home.map_or_default(|h| h.join(".cache"))
}

fn normalize_path_for_match(path: &str) -> String {
    let trimmed = path.trim_end_matches(['/', '\\']);
    trimmed.replace('\\', "/")
}

/// opencode stores `time_created` / `time_updated` as Unix epoch
/// **milliseconds** (JS `Date.now()`), not seconds. Treating them as seconds
/// overflows `SystemTime` (≈1.78e12 s past the epoch).
fn epoch_to_systime(epoch_ms: i64) -> SystemTime {
    if epoch_ms <= 0 {
        return UNIX_EPOCH;
    }
    UNIX_EPOCH + Duration::from_millis(u64::try_from(epoch_ms).unwrap_or(0))
}

#[cfg(feature = "opencode")]
#[derive(Clone, Debug)]
struct SessionCandidate {
    id: String,
    parent_id: Option<String>,
    title: String,
    created_at_ms: i64,
    updated_at_ms: i64,
    model: Option<String>,
}

#[cfg(feature = "opencode")]
fn query_candidates(
    conn: &rusqlite::Connection,
    project_path: &str,
) -> rusqlite::Result<Vec<SessionCandidate>> {
    let normalized = normalize_path_for_match(project_path);
    let mut stmt = conn.prepare(
        "SELECT s.id, s.parent_id, s.title, s.time_created, s.time_updated, s.model \
         FROM session s \
         JOIN project p ON s.project_id = p.id \
         WHERE LOWER(REPLACE(p.worktree, '\\', '/')) = LOWER(?1) \
            OR LOWER(REPLACE(s.directory, '\\', '/')) = LOWER(?1) \
         ORDER BY s.time_updated DESC \
         LIMIT 64",
    )?;
    let rows = stmt.query_map([normalized], |row| {
        Ok(SessionCandidate {
            id: row.get(0)?,
            parent_id: row.get(1)?,
            title: row.get(2)?,
            created_at_ms: row.get(3)?,
            updated_at_ms: row.get(4)?,
            model: row.get(5)?,
        })
    })?;
    rows.collect()
}

#[cfg(feature = "opencode")]
fn resolve_candidate<'a>(
    candidates: &'a [SessionCandidate],
    session_id: &str,
    terminal_title: &str,
    not_before_ms: u64,
) -> Option<&'a SessionCandidate> {
    if terminal_title.starts_with("OC | ")
        && let Some(titled) = candidates.iter().find(|candidate| {
            candidate.parent_id.is_none()
                && terminal_title_matches(terminal_title, &candidate.title)
        })
    {
        return Some(titled);
    }
    if !session_id.is_empty()
        && let Some(exact) = candidates
            .iter()
            .find(|candidate| candidate.id == session_id)
    {
        return Some(exact);
    }
    let cutoff = not_before_ms.saturating_sub(5_000);
    candidates.iter().find(|candidate| {
        candidate.parent_id.is_none()
            && u64::try_from(candidate.created_at_ms).is_ok_and(|created| created >= cutoff)
    })
}

fn terminal_title_matches(terminal_title: &str, title: &str) -> bool {
    if is_default_title(title) || title.is_empty() {
        return false;
    }
    let Some(displayed) = terminal_title.strip_prefix("OC | ") else {
        return false;
    };
    displayed == title
        || displayed
            .strip_suffix("...")
            .is_some_and(|prefix| title.starts_with(prefix))
}

fn is_default_title(title: &str) -> bool {
    title.starts_with("New session - ") || title.starts_with("Child session - ")
}

#[cfg(feature = "opencode")]
#[derive(Clone, Debug)]
struct AssistantTurn {
    provider_id: Option<String>,
    model_id: Option<String>,
    used_tokens: u64,
}

#[cfg(feature = "opencode")]
fn read_last_assistant(conn: &rusqlite::Connection, session_id: &str) -> Option<AssistantTurn> {
    let mut stmt = conn
        .prepare(
            "SELECT data FROM message WHERE session_id = ?1 \
             ORDER BY time_created DESC, id DESC LIMIT 128",
        )
        .ok()?;
    let rows = stmt
        .query_map([session_id], |row| row.get::<_, String>(0))
        .ok()?;
    for raw in rows.flatten() {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&raw) else {
            continue;
        };
        if json_str(&value, "role") != Some("assistant") {
            continue;
        }
        let Some(tokens) = value.get("tokens") else {
            continue;
        };
        let output = json_u64(tokens, "output");
        if output == 0 {
            continue;
        }
        let cache = tokens.get("cache");
        return Some(AssistantTurn {
            provider_id: json_str(&value, "providerID").map(str::to_owned),
            model_id: json_str(&value, "modelID").map(str::to_owned),
            used_tokens: json_u64(tokens, "input")
                .saturating_add(output)
                .saturating_add(json_u64(tokens, "reasoning"))
                .saturating_add(cache.map_or(0, |c| json_u64(c, "read")))
                .saturating_add(cache.map_or(0, |c| json_u64(c, "write"))),
        });
    }
    None
}

#[cfg(feature = "opencode")]
fn read_activity(
    conn: &rusqlite::Connection,
    session_id: &str,
    title: &str,
) -> Option<AgentActivity> {
    let mut stmt = conn
        .prepare(
            "SELECT p.data, m.data FROM part p \
             JOIN message m ON m.id = p.message_id \
             WHERE p.session_id = ?1 \
             ORDER BY p.time_updated DESC, p.time_created DESC, p.id DESC LIMIT 256",
        )
        .ok()?;
    let rows = stmt
        .query_map([session_id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .ok()?;
    let mut task = None;
    let mut action = None;
    for row in rows.flatten() {
        let (part_raw, message_raw) = row;
        let Ok(part) = serde_json::from_str::<serde_json::Value>(&part_raw) else {
            continue;
        };
        if action.is_none()
            && json_str(&part, "type") == Some("tool")
            && let Some(tool) = json_str(&part, "tool")
        {
            let input = part.get("state").and_then(|s| s.get("input"));
            action = Some(format_open_code_action(tool, input));
        }
        if task.is_none()
            && json_str(&part, "type") == Some("text")
            && !part
                .get("synthetic")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false)
            && !part
                .get("ignored")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false)
            && let Ok(message) = serde_json::from_str::<serde_json::Value>(&message_raw)
            && json_str(&message, "role") == Some("user")
            && let Some(text) = json_str(&part, "text").map(str::trim)
            && !text.is_empty()
            && !text.starts_with('/')
        {
            task = Some(clip_text(text, 160));
        }
        if task.is_some() && action.is_some() {
            break;
        }
    }
    let summary = (!is_default_title(title) && !title.is_empty()).then(|| clip_text(title, 80));
    if summary.is_none() && task.is_none() && action.is_none() {
        return None;
    }
    Some(AgentActivity {
        summary,
        task,
        action,
        ..AgentActivity::default()
    })
}

#[cfg(feature = "opencode")]
fn format_open_code_action(name: &str, input: Option<&serde_json::Value>) -> String {
    let display = {
        let mut chars = name.chars();
        chars.next().map_or_else(String::new, |first| {
            first.to_uppercase().chain(chars).collect::<String>()
        })
    };
    let salient = input.and_then(|input| {
        [
            "description",
            "filePath",
            "file_path",
            "path",
            "command",
            "query",
            "pattern",
            "url",
            "prompt",
        ]
        .iter()
        .find_map(|key| json_str(input, key).filter(|value| !value.trim().is_empty()))
    });
    salient.map_or_else(
        || display.clone(),
        |value| format!("{display} · {}", clip_text(value.trim(), 96)),
    )
}

fn clip_text(value: &str, max_chars: usize) -> String {
    let compact = value.split_whitespace().collect::<Vec<_>>().join(" ");
    if compact.chars().count() <= max_chars {
        compact
    } else {
        format!(
            "{}…",
            compact
                .chars()
                .take(max_chars.saturating_sub(1))
                .collect::<String>()
        )
    }
}

#[cfg(feature = "opencode")]
#[derive(Clone, Debug)]
struct ModelInfo {
    name: String,
    context_limit: u64,
}

#[cfg(feature = "opencode")]
fn read_model_info(path: &std::path::Path, provider_id: &str, model_id: &str) -> Option<ModelInfo> {
    let raw = std::fs::read(path).ok()?;
    let root: serde_json::Value = serde_json::from_slice(&raw).ok()?;
    let provider = root.get(provider_id)?;
    let provider = provider.get("provider").unwrap_or(provider);
    let model = provider.get("models")?.get(model_id)?;
    Some(ModelInfo {
        name: json_str(model, "name").unwrap_or(model_id).to_owned(),
        context_limit: model
            .get("limit")
            .map_or(0, |limit| json_u64(limit, "context")),
    })
}

#[cfg(feature = "opencode")]
fn json_str<'a>(value: &'a serde_json::Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(serde_json::Value::as_str)
}

#[cfg(feature = "opencode")]
fn json_u64(value: &serde_json::Value, key: &str) -> u64 {
    value
        .get(key)
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[cfg(feature = "opencode")]
    fn telemetry_fixture(label: &str) -> (PathBuf, OpenCodeReader) {
        use rusqlite::Connection;
        use std::sync::atomic::{AtomicU64, Ordering};

        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "muxdock-oc-{label}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("opencode.db");
        let models = dir.join("models.json");
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(
            r#"
            CREATE TABLE project (id TEXT PRIMARY KEY, worktree TEXT);
            CREATE TABLE session (
                id TEXT PRIMARY KEY, project_id TEXT, parent_id TEXT,
                directory TEXT, title TEXT, model TEXT,
                time_created INTEGER, time_updated INTEGER
            );
            CREATE TABLE message (
                id TEXT PRIMARY KEY, session_id TEXT,
                time_created INTEGER, time_updated INTEGER, data TEXT
            );
            CREATE TABLE part (
                id TEXT PRIMARY KEY, message_id TEXT, session_id TEXT,
                time_created INTEGER, time_updated INTEGER, data TEXT
            );
            INSERT INTO project VALUES ('p1', '/home/u/proj');
            INSERT INTO session VALUES (
                'old','p1',NULL,'/home/u/proj','Older session',NULL,1000,1100
            );
            INSERT INTO session VALUES (
                'wanted','p1',NULL,'/home/u/proj','Implement OpenCode telemetry',
                '{"id":"mimo-v2.5-free","providerID":"opencode","variant":"high"}',
                2000000,2100000
            );
            INSERT INTO session VALUES (
                'newer','p1',NULL,'/home/u/proj','Unrelated newer session',NULL,2200000,2300000
            );
            INSERT INTO message VALUES (
                'u1','wanted',2000100,2000100,'{"role":"user","time":{"created":2000100}}'
            );
            INSERT INTO message VALUES (
                'a1','wanted',2000200,2000200,
                '{"role":"assistant","providerID":"opencode","modelID":"mimo-v2.5-free","tokens":{"input":100,"output":20,"reasoning":10,"cache":{"read":5,"write":2}}}'
            );
            INSERT INTO message VALUES (
                'a2','wanted',2000300,2000300,
                '{"role":"assistant","providerID":"opencode","modelID":"mimo-v2.5-free","tokens":{"input":999,"output":0,"reasoning":0,"cache":{"read":0,"write":0}}}'
            );
            INSERT INTO message VALUES (
                'a3','wanted',2000400,2000400,
                '{"role":"assistant","providerID":"opencode","modelID":"mimo-v2.5-free","error":{"name":"transient"}}'
            );
            INSERT INTO part VALUES (
                'ptask','u1','wanted',2000100,2000100,
                '{"type":"text","text":"完善 OpenCode Agent Dock"}'
            );
            INSERT INTO part VALUES (
                'ptool','a1','wanted',2000200,2000400,
                '{"type":"tool","tool":"bash","state":{"status":"completed","input":{"command":"cargo test","description":"Run focused tests"}}}'
            );
            "#,
        )
        .unwrap();
        std::fs::write(
            &models,
            r#"{"opencode":{"id":"opencode","models":{"mimo-v2.5-free":{"name":"MiMo V2.5 Free","limit":{"context":131072}}}}}"#,
        )
        .unwrap();
        let reader = OpenCodeReader::with_paths(db, models);
        (dir, reader)
    }

    #[test]
    fn normalize_path_strips_trailing_slash() {
        assert_eq!(normalize_path_for_match("/opt/app/"), "/opt/app");
        assert_eq!(
            normalize_path_for_match(r"D:\git\muxdock\"),
            "D:/git/muxdock"
        );
    }

    #[test]
    fn epoch_to_systime_positive() {
        // Input is milliseconds: 1_700_000_000_000 ms = 1_700_000_000 s.
        let t = epoch_to_systime(1_700_000_000_000);
        let secs = t.duration_since(UNIX_EPOCH).unwrap().as_secs();
        assert_eq!(secs, 1_700_000_000);
    }

    #[test]
    fn epoch_to_systime_handles_present_day_ms_without_overflow() {
        // Regression: a 2026-era ms timestamp must not overflow SystemTime
        // (it does if mis-parsed as seconds).
        let t = epoch_to_systime(1_780_000_000_000);
        assert!(t > UNIX_EPOCH);
    }

    #[test]
    fn epoch_to_systime_zero() {
        assert_eq!(epoch_to_systime(0), UNIX_EPOCH);
    }

    #[test]
    fn data_dir_prefers_xdg_data_home_when_set() {
        let p = opencode_data_dir(Some("/custom/data".into()), Some(PathBuf::from("/home/u")));
        assert_eq!(p, PathBuf::from("/custom/data"));
    }

    #[test]
    fn data_dir_ignores_empty_xdg_and_uses_dot_local_share() {
        // Empty XDG_DATA_HOME must not win — fall back to ~/.local/share.
        let p = opencode_data_dir(Some("".into()), Some(PathBuf::from("/home/u")));
        assert_eq!(p, PathBuf::from("/home/u/.local/share"));
    }

    #[test]
    fn data_dir_unset_xdg_uses_dot_local_share() {
        let p = opencode_data_dir(None, Some(PathBuf::from("/home/u")));
        // Never %LOCALAPPDATA% — opencode is XDG-native on every platform.
        assert_eq!(p, PathBuf::from("/home/u/.local/share"));
    }

    #[test]
    fn cache_dir_unset_xdg_uses_dot_cache() {
        let p = opencode_cache_dir(None, Some(PathBuf::from("/home/u")));
        assert_eq!(p, PathBuf::from("/home/u/.cache"));
    }

    #[test]
    fn terminal_title_matches_upstream_exact_and_truncated_forms() {
        assert!(terminal_title_matches("OC | Short title", "Short title"));
        assert!(!terminal_title_matches(
            "OpenCode",
            "New session - 2026-08-20T00:00:00.000Z"
        ));
        assert!(terminal_title_matches(
            "OC | abcdefghijklmnopqrstuvwxyzABCDEFGHIJK...",
            "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNO"
        ));
        // Match the actual displayed prefix instead of reimplementing JS UTF-16
        // slicing, so non-BMP titles do not fail binding at a surrogate boundary.
        assert!(terminal_title_matches(
            "OC | plan 🚀 telemetry title...",
            "plan 🚀 telemetry title with more detail"
        ));
    }

    #[cfg(feature = "opencode")]
    #[test]
    fn session_content_reads_user_text_parts() {
        let (dir, reader) = telemetry_fixture("content");
        let text = reader.session_content("wanted").unwrap();
        assert!(text.contains("user: 完善 OpenCode Agent Dock"));
        assert!(!text.contains("cargo test"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn default_db_path_ends_with_opencode_db() {
        let p = default_db_path();
        assert!(p.ends_with("opencode.db"), "got {}", p.display());
    }

    #[cfg(feature = "opencode")]
    #[test]
    fn latest_update_ms_returns_max_for_worktree() {
        use rusqlite::Connection;
        let dir = std::env::temp_dir().join("muxdock-oc-latest-test");
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("opencode.db");
        let _ = std::fs::remove_file(&db);
        {
            let conn = Connection::open(&db).unwrap();
            conn.execute_batch(
                "CREATE TABLE project (id TEXT PRIMARY KEY, worktree TEXT);
                 CREATE TABLE session (id TEXT PRIMARY KEY, project_id TEXT, title TEXT, \
                     time_created INTEGER, time_updated INTEGER);
                 INSERT INTO project VALUES ('p1', '/home/u/proj');
                 INSERT INTO session VALUES ('s1','p1','a',100,1700000000000);
                 INSERT INTO session VALUES ('s2','p1','b',200,1700000005000);",
            )
            .unwrap();
        }
        let reader = OpenCodeReader::with_db_path(db.clone());
        assert_eq!(
            reader.latest_update_ms("/home/u/proj"),
            Some(1_700_000_005_000)
        );
        assert_eq!(reader.latest_update_ms("/home/u/other"), None);
        let _ = std::fs::remove_file(&db);
    }

    #[cfg(feature = "opencode")]
    #[test]
    fn telemetry_follows_last_assistant_context_and_activity() {
        let (dir, reader) = telemetry_fixture("telemetry");
        let telemetry = reader
            .session_telemetry("/home/u/proj", "wanted", "OpenCode", 2_000_000)
            .unwrap();

        assert_eq!(telemetry.session_id, "wanted");
        assert_eq!(telemetry.updated_at_ms, 2_100_000);
        assert_eq!(telemetry.model.as_deref(), Some("MiMo V2.5 Free"));
        assert_eq!(telemetry.effort.as_deref(), Some("high"));
        assert_eq!(
            telemetry.usage,
            Some(SessionUsage {
                used_tokens: 137,
                limit_tokens: 131_072,
            })
        );
        let activity = telemetry.activity.unwrap();
        assert_eq!(
            activity.summary.as_deref(),
            Some("Implement OpenCode telemetry")
        );
        assert_eq!(activity.task.as_deref(), Some("完善 OpenCode Agent Dock"));
        assert_eq!(activity.action.as_deref(), Some("Bash · Run focused tests"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(feature = "opencode")]
    #[test]
    fn telemetry_title_beats_newest_same_project_session() {
        let (dir, reader) = telemetry_fixture("title");
        let telemetry = reader
            .session_telemetry(
                "/home/u/proj",
                "",
                "OC | Implement OpenCode telemetry",
                1_900_000,
            )
            .unwrap();
        assert_eq!(telemetry.session_id, "wanted");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(feature = "opencode")]
    #[test]
    fn fresh_binding_does_not_inherit_prelaunch_session() {
        let (dir, reader) = telemetry_fixture("cutoff");
        assert!(
            reader
                .session_telemetry("/home/u/proj", "", "OpenCode", 3_000_000)
                .is_none()
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
