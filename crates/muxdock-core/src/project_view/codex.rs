use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::{Read as _, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::agent_dock::{SessionUsage, SubscriptionUsage};
use crate::command_palette::{PromptEntry, SlashCommandPolicy};
use crate::project_view::claude_code::{
    extract_json_string, extract_json_u64, is_tool_on_path, parse_iso_to_epoch_ms, truncate_title,
};
use crate::project_view::path_encoding::same_project_path;
use crate::project_view::session::{AgentTool, SessionEntry, SessionReadError, SessionReader};

pub struct CodexReader {
    base_dir: PathBuf,
}

impl Default for CodexReader {
    fn default() -> Self {
        Self::new()
    }
}

impl CodexReader {
    #[must_use]
    pub fn new() -> Self {
        let base_dir = dirs::home_dir().map_or_default(|h| h.join(".codex"));
        Self { base_dir }
    }

    #[must_use]
    pub fn with_base_dir(base_dir: PathBuf) -> Self {
        Self { base_dir }
    }

    fn find_session_files(&self) -> Vec<PathBuf> {
        let sessions_dir = self.base_dir.join("sessions");
        let mut files = Vec::new();
        collect_jsonl_files(&sessions_dir, &mut files);
        files
    }

    fn read_session_file(path: &Path) -> Option<SessionEntry> {
        use std::io::BufRead;
        let file = fs::File::open(path).ok()?;
        let size_bytes = file.metadata().ok()?.len();
        let reader = std::io::BufReader::new(file);

        let first_line = reader.lines().next()?.ok()?;
        let session_id = extract_json_string(&first_line, "id")?;
        let timestamp_str = extract_json_string(&first_line, "timestamp")?;
        let started_at = parse_iso_ts(&timestamp_str)?;

        let updated_at = path
            .metadata()
            .ok()
            .and_then(|m| m.modified().ok())
            .unwrap_or(started_at);

        let title = read_last_user_message(path)
            .or_else(|| read_first_user_message(path))
            .unwrap_or_else(|| session_id.clone());

        Some(SessionEntry {
            id: session_id,
            tool: AgentTool::Codex,
            title,
            started_at,
            updated_at,
            size_bytes,
        })
    }
}

impl SessionReader for CodexReader {
    fn is_available(&self) -> bool {
        is_tool_on_path("codex")
    }

    fn list_sessions(&self, project_path: &str) -> Result<Vec<SessionEntry>, SessionReadError> {
        let files = self.find_session_files();
        if files.is_empty() {
            return Ok(Vec::new());
        }

        let mut sessions = Vec::new();
        for path in &files {
            // Codex stores every project's sessions in one flat tree, so scope
            // to the requested project by the working directory recorded in
            // each session file. Skip sessions whose cwd we can't read rather
            // than leaking them into an unrelated project.
            let Some(cwd) = session_cwd(path) else {
                continue;
            };
            if !same_project_path(&cwd, project_path) {
                continue;
            }
            if let Some(entry) = Self::read_session_file(path) {
                sessions.push(entry);
            }
        }
        sessions.sort_by_key(|s| std::cmp::Reverse(s.updated_at));
        Ok(sessions)
    }

    fn tool(&self) -> AgentTool {
        AgentTool::Codex
    }
}

fn collect_jsonl_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_jsonl_files(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "jsonl") {
            out.push(path);
        }
    }
}

/// Read the working directory a Codex session ran in.
///
/// Two on-disk formats are supported:
/// - 0.131+ rollouts: line 1 is a `session_meta` record with `payload.cwd`.
/// - Older rollouts: a `<environment_context>` user message carrying
///   `<cwd>…</cwd>` a few lines in.
///
/// Returns `None` if neither can be found.
#[must_use]
pub fn session_cwd(path: &Path) -> Option<String> {
    use std::io::BufRead;
    let file = fs::File::open(path).ok()?;
    let reader = std::io::BufReader::new(file);
    // The cwd lives at the top of the file in both formats; cap the scan so a
    // huge session never costs more than the first handful of lines.
    for line in reader.lines().take(12) {
        let line = line.ok()?;
        if let Some(cwd) = parse_cwd_from_meta_line(&line) {
            return Some(cwd);
        }
        if let Some(cwd) = parse_cwd_from_environment_context(&line) {
            return Some(cwd);
        }
    }
    None
}

/// Extract and unescape `payload.cwd` from a `session_meta` JSONL line
/// (0.131+ format). Returns `None` if the line carries no `cwd`.
fn parse_cwd_from_meta_line(line: &str) -> Option<String> {
    let raw = extract_raw_json_string(line, "cwd")?;
    Some(json_unescape(&raw))
}

/// Structured metadata carried by a Codex child rollout.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodexChildMeta {
    pub parent_thread_id: String,
    pub depth: u32,
    pub agent_path: Option<String>,
    pub agent_nickname: Option<String>,
    pub agent_role: Option<String>,
}

/// Parse both Codex child-source formats:
///
/// - legacy `thread_source: "subagent"` + root-level `parent_thread_id`;
/// - current `source.subagent.thread_spawn.{...}`.
///
/// The first tuple item is the coarse source kind used by main-rollout
/// filtering. A structured `source.subagent` without `thread_spawn` (such as an
/// approval guardian) is still classified as `subagent`, but has no attributable
/// [`CodexChildMeta`].
fn parse_codex_source_meta(line: &str) -> (Option<String>, Option<CodexChildMeta>) {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
        return (
            extract_raw_json_string(line, "thread_source").map(|raw| json_unescape(&raw)),
            None,
        );
    };
    let payload = value.get("payload").unwrap_or(&value);
    let legacy_source = payload
        .get("thread_source")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string);
    let spawn = payload
        .get("source")
        .and_then(|source| source.get("subagent"))
        .and_then(|subagent| subagent.get("thread_spawn"));
    let structured_subagent = payload
        .get("source")
        .and_then(|source| source.get("subagent"))
        .is_some();
    let parent = spawn
        .and_then(|spawn| spawn.get("parent_thread_id"))
        .or_else(|| payload.get("parent_thread_id"))
        .and_then(serde_json::Value::as_str)
        .filter(|parent| !parent.is_empty());
    let child = parent.map(|parent_thread_id| CodexChildMeta {
        parent_thread_id: parent_thread_id.to_string(),
        depth: spawn
            .and_then(|spawn| spawn.get("depth"))
            .and_then(serde_json::Value::as_u64)
            .and_then(|depth| u32::try_from(depth).ok())
            .unwrap_or(1),
        agent_path: spawn
            .and_then(|spawn| spawn.get("agent_path"))
            .and_then(serde_json::Value::as_str)
            .filter(|value| !value.is_empty())
            .map(str::to_string),
        agent_nickname: spawn
            .and_then(|spawn| spawn.get("agent_nickname"))
            .and_then(serde_json::Value::as_str)
            .filter(|value| !value.is_empty())
            .map(str::to_string),
        agent_role: spawn
            .and_then(|spawn| spawn.get("agent_role"))
            .and_then(serde_json::Value::as_str)
            .filter(|value| !value.is_empty())
            .map(str::to_string),
    });
    let source = if structured_subagent {
        Some("subagent".to_string())
    } else {
        legacy_source
    };
    (source, child)
}

#[must_use]
pub fn parse_codex_child_meta(line: &str) -> Option<CodexChildMeta> {
    parse_codex_source_meta(line).1
}

/// Extract and unescape the `<cwd>…</cwd>` value from an
/// `<environment_context>` user message (pre-0.131 format).
fn parse_cwd_from_environment_context(line: &str) -> Option<String> {
    let start = line.find("<cwd>")? + "<cwd>".len();
    let end = line[start..].find("</cwd>")? + start;
    Some(json_unescape(&line[start..end]))
}

/// Read the raw (still JSON-escaped) string value for `key` from a single
/// line, stopping at the first unescaped closing quote. Unlike
/// `claude_code::extract_json_string`, this neither rewrites escapes nor
/// truncates — a Windows path like `D:\\git\\muxdock` must survive verbatim so
/// `json_unescape` can collapse it correctly.
fn extract_raw_json_string(line: &str, key: &str) -> Option<String> {
    let pattern = format!("\"{key}\":\"");
    let start = line.find(&pattern)? + pattern.len();
    let rest = &line[start..];
    let mut end = 0;
    let mut chars = rest.chars();
    loop {
        match chars.next()? {
            '\\' => {
                let escaped = chars.next()?;
                end += '\\'.len_utf8() + escaped.len_utf8();
            }
            '"' => break,
            c => end += c.len_utf8(),
        }
    }
    Some(rest[..end].to_string())
}

/// Collapse JSON string escapes in a single pass. A naive
/// `s.replace("\\n", "\n")` corrupts Windows paths (`D:\\node` → `D:<NL>ode`)
/// because the backslash before `node` pairs with its `n`; consuming `\\` as
/// a unit first avoids that.
fn json_unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('r') => out.push('\r'),
                Some('"') => out.push('"'),
                Some('/') => out.push('/'),
                // Unknown escape: keep the following char verbatim.
                Some(other) => out.push(other),
                // Trailing backslash with nothing after it (or an escaped
                // backslash) stays literal.
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn read_last_user_message(path: &Path) -> Option<String> {
    let mut file = fs::File::open(path).ok()?;
    let file_len = file.metadata().ok()?.len();
    let read_from = file_len.saturating_sub(65_536);
    file.seek(SeekFrom::Start(read_from)).ok()?;

    // `read_from` is a byte offset and can land inside a multi-byte character.
    // Decode lossily so that only the partial leading line is affected; every
    // following JSONL record remains available for title extraction.
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).ok()?;
    let buf = String::from_utf8_lossy(&bytes);

    let mut last_title = None;
    for line in buf.lines() {
        if let Some(title) = user_title_from_line(line) {
            last_title = Some(title);
        }
    }
    last_title
}

fn read_first_user_message(path: &Path) -> Option<String> {
    use std::io::BufRead;
    let file = fs::File::open(path).ok()?;
    let reader = std::io::BufReader::new(file);
    for line in reader.lines().take(50) {
        let line = line.ok()?;
        if let Some(title) = user_title_from_line(&line) {
            return Some(title);
        }
    }
    None
}

/// Extract one real user prompt from a Codex JSONL line for session-list
/// titles. Rollouts emit `event_msg/item_completed` (`UserMessage`) or
/// `event_msg/user_message` (see `codex_user_prompt_text`); older rollouts used
/// a user-role message with string/array content or a `text` field. Assistant
/// `text` must never become the session title.
fn user_title_from_line(line: &str) -> Option<String> {
    if let Some(title) = parse_codex_first_task(line) {
        return Some(title);
    }

    let value = serde_json::from_str::<serde_json::Value>(line).ok()?;
    let payload = value.get("payload").unwrap_or(&value);
    let message = payload
        .get("message")
        .filter(|message| message.is_object())
        .unwrap_or(payload);
    if message.get("role").and_then(serde_json::Value::as_str) != Some("user") {
        return None;
    }
    let text = message
        .get("content")
        .and_then(|content| {
            content.as_str().or_else(|| {
                content.as_array()?.iter().find_map(|part| {
                    let kind = part.get("type").and_then(serde_json::Value::as_str);
                    matches!(kind, Some("input_text" | "text"))
                        .then(|| part.get("text").and_then(serde_json::Value::as_str))
                        .flatten()
                })
            })
        })
        .or_else(|| message.get("text").and_then(serde_json::Value::as_str))?;
    let text = text.trim();
    if text.is_empty() || text.starts_with("<environment_context>") {
        None
    } else {
        Some(truncate_title(text))
    }
}

const CUMULATIVE_MONTH_DAYS: [u64; 12] = [0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334];

fn parse_iso_ts(s: &str) -> Option<SystemTime> {
    let s = s.trim_end_matches('Z');
    let (date, time) = s.split_once('T')?;
    let mut dp = date.split('-');
    let year: u64 = dp.next()?.parse().ok()?;
    let month: u64 = dp.next()?.parse().ok()?;
    let day: u64 = dp.next()?.parse().ok()?;

    let (time_main, millis) = time
        .split_once('.')
        .map_or((time, 0u64), |(t, ms)| (t, ms.parse().unwrap_or(0)));
    let mut tp = time_main.split(':');
    let hour: u64 = tp.next()?.parse().ok()?;
    let min: u64 = tp.next()?.parse().ok()?;
    let sec: u64 = tp.next()?.parse().ok()?;

    let mdays = CUMULATIVE_MONTH_DAYS
        .get(usize::try_from(month - 1).unwrap_or(0))
        .copied()
        .unwrap_or(0);
    let days = (year - 1970) * 365 + (year - 1969) / 4 + mdays + day - 1;
    let secs = days * 86400 + hour * 3600 + min * 60 + sec;
    Some(UNIX_EPOCH + Duration::from_millis(secs * 1000 + millis))
}

// ── Codex context-window usage ───────────────────────────────────────────────
//
// Unlike Claude Code (whose JSONL carries per-request `usage` blocks), Codex
// records context usage in `event_msg`/`token_count` lines. The relevant shape:
//
//   {"type":"event_msg","payload":{"type":"token_count","info":{
//     "total_token_usage":{...},                 // CUMULATIVE billing — NOT context
//     "last_token_usage":{"input_tokens":N,"total_tokens":M,...},  // this turn
//     "model_context_window":258400}}}
//
// The context fill is the *latest* turn's `total_tokens` (input + output +
// reasoning of the most recent request), and the limit is `model_context_window`.
// `total_token_usage` is lifetime cumulative (can reach millions) and must NOT
// be used — note it appears BEFORE `last_token_usage` on the line, so a naive
// first-match extractor would grab the wrong number.

/// Codex's current default model context window, used only before the first
/// `token_count` event records the exact `model_context_window`.
pub const DEFAULT_CODEX_CONTEXT_WINDOW: u64 = 258_400;

/// Locate a Codex session's rollout JSONL by its session id.
///
/// Codex stores every project's sessions in one flat `~/.codex/sessions/
/// YYYY/MM/DD/` tree, with the session uuid embedded in the filename
/// (`rollout-<ts>-<uuid>.jsonl`). We can't reconstruct the date directory from
/// the id alone, so we walk the tree and match the suffix `-<id>.jsonl`.
/// Returns `None` if the id is empty or no file matches.
#[must_use]
pub fn find_session_file_by_id(codex_dir: &Path, session_id: &str) -> Option<PathBuf> {
    if session_id.is_empty() {
        return None;
    }
    with_rollout_index(codex_dir, false, |index| index.path_for_id(session_id))
}

/// [`find_session_file_by_id`] against the default `~/.codex` (or `$CODEX_HOME`).
#[must_use]
pub fn find_session_file_by_id_resolved(session_id: &str) -> Option<PathBuf> {
    let dir = std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|h| h.join(".codex")))?;
    find_session_file_by_id(&dir, session_id)
}

/// Extract a rollout's session id (a UUID) from its filename / basename.
///
/// Codex names rollouts `rollout-<ISO-ts>-<uuid>.jsonl`, where the timestamp
/// also contains hyphens (`2025-09-08T11-09-48`), so the id is the **last five
/// hyphen-separated groups** that form a UUID (`8-4-4-4-12` hex). This mirrors
/// [`find_session_file_by_id`], which trusts the filename suffix as the id, and
/// gives the resumable id (`codex resume <id>`) without opening the file —
/// used to tag prompt-history entries with the session they came from.
/// Returns `None` when the name has no UUID tail.
#[must_use]
pub fn codex_rollout_id(name: &str) -> Option<String> {
    // Use the basename's stem; tolerate a full path being passed.
    let stem = name
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(name)
        .strip_suffix(".jsonl")
        .unwrap_or(name);
    let groups: Vec<&str> = stem.split('-').collect();
    if groups.len() < 5 {
        return None;
    }
    let tail = &groups[groups.len() - 5..];
    let is_hex = |s: &str, len: usize| s.len() == len && s.bytes().all(|b| b.is_ascii_hexdigit());
    if is_hex(tail[0], 8)
        && is_hex(tail[1], 4)
        && is_hex(tail[2], 4)
        && is_hex(tail[3], 4)
        && is_hex(tail[4], 12)
    {
        Some(tail.join("-"))
    } else {
        None
    }
}

/// Read the current user-facing name for a Codex thread.
///
/// Codex stores thread-name changes as append-only JSONL entries in
/// `<CODEX_HOME>/session_index.jsonl`; the last matching entry is the current
/// name. Older Codex versions may not have this file, so a missing or malformed
/// index simply returns `None`.
#[must_use]
pub fn read_codex_thread_name(codex_dir: &Path, session_id: &str) -> Option<String> {
    if session_id.is_empty() {
        return None;
    }
    let body = fs::read_to_string(codex_dir.join("session_index.jsonl")).ok()?;
    parse_codex_thread_name_index(&body, session_id)
}

/// Parse the latest matching entry from Codex's append-only session index.
///
/// This is public so the SSH fast-status parser can use the exact same format
/// as the local/helper readers without duplicating JSONL semantics.
#[must_use]
pub fn parse_codex_thread_name_index(index: &str, session_id: &str) -> Option<String> {
    if session_id.is_empty() {
        return None;
    }
    let mut current = None;
    for line in index.lines() {
        let Ok(entry) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if entry.get("id").and_then(serde_json::Value::as_str) != Some(session_id) {
            continue;
        }
        let Some(name) = entry
            .get("thread_name")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
        else {
            continue;
        };
        current = Some(name.to_owned());
    }
    current
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodexRolloutCandidate {
    pub session_id: String,
    pub path: PathBuf,
    pub size_bytes: u64,
    pub started_at: SystemTime,
    pub thread_source: Option<String>,
    pub child: Option<CodexChildMeta>,
}

fn rollout_candidate(path: &Path) -> Option<CodexRolloutCandidate> {
    use std::io::BufRead;

    let file = fs::File::open(path).ok()?;
    let size_bytes = file.metadata().ok()?.len();
    let first_line = std::io::BufReader::new(file).lines().next()?.ok()?;
    let session_id = extract_json_string(&first_line, "id")?;
    let timestamp = extract_json_string(&first_line, "timestamp")?;
    let (thread_source, child) = parse_codex_source_meta(&first_line);
    Some(CodexRolloutCandidate {
        session_id,
        path: path.to_path_buf(),
        size_bytes,
        started_at: parse_iso_ts(&timestamp)?,
        thread_source,
        child,
    })
}

/// Incremental metadata index for Codex's global rollout tree.
///
/// The Agent Dock polls several local sessions every four seconds. Walking the
/// complete `sessions/YYYY/MM/DD` tree for each card made that poll scale with
/// all historical rollouts (and repeatedly opened every file just to inspect
/// its first line). Directory mtimes are sufficient to discover new rollout
/// files: appending to a known JSONL does not require re-indexing its immutable
/// first-line metadata. Known live files are still tailed normally by callers.
#[derive(Default)]
struct CodexRolloutIndex {
    last_refreshed: Option<Instant>,
    directories: HashMap<PathBuf, Option<SystemTime>>,
    indexed_files: HashSet<PathBuf>,
    pending_files: HashSet<PathBuf>,
    entries: HashMap<PathBuf, IndexedRollout>,
    by_id: HashMap<String, PathBuf>,
    child_activity: HashMap<PathBuf, CachedChildActivity>,
    #[cfg(test)]
    indexed_file_reads: usize,
    #[cfg(test)]
    child_file_reads: usize,
}

#[derive(Clone)]
struct IndexedRollout {
    candidate: CodexRolloutCandidate,
    cwd: Option<String>,
}

#[derive(Clone)]
struct CachedChildActivity {
    size_bytes: u64,
    modified: Option<SystemTime>,
    info: crate::agent_dock::ChildAgentInfo,
}

impl CodexRolloutIndex {
    fn refresh(&mut self, codex_dir: &Path, coalesce: bool) {
        const REFRESH_COALESCE: Duration = Duration::from_millis(500);
        let now = Instant::now();
        if coalesce
            && self
                .last_refreshed
                .is_some_and(|previous| now.duration_since(previous) < REFRESH_COALESCE)
        {
            return;
        }
        self.last_refreshed = Some(now);
        let sessions = codex_dir.join("sessions");
        if self.directories.is_empty() {
            self.scan_new_subtree(sessions);
        } else {
            // Checking metadata for the small YYYY/MM/DD directory set keeps
            // steady-state work independent of the number/size of rollouts.
            let tracked: Vec<_> = self.directories.keys().cloned().collect();
            for directory in tracked {
                let Ok(metadata) = fs::metadata(&directory) else {
                    self.directories.remove(&directory);
                    continue;
                };
                let modified = metadata.modified().ok();
                let previous = self.directories.get(&directory).copied().flatten();
                // A filesystem that cannot report mtimes degrades safely to a
                // directory listing; ordinary Windows/macOS filesystems take
                // the change-only path.
                if modified.is_none() || previous != modified {
                    for child in self.scan_directory(&directory) {
                        self.scan_new_subtree(child);
                    }
                }
            }
        }

        // A newly-created rollout can briefly exist before Codex writes its
        // session_meta line. Retry only those few incomplete paths; appends to
        // every already-indexed historical file remain untouched.
        let pending: Vec<_> = self.pending_files.iter().cloned().collect();
        for path in pending {
            self.index_file(path);
        }
    }

    fn scan_new_subtree(&mut self, root: PathBuf) {
        let mut pending_directories = vec![root];
        while let Some(directory) = pending_directories.pop() {
            let discovered = self.scan_directory(&directory);
            pending_directories.extend(discovered);
        }
    }

    fn scan_directory(&mut self, directory: &Path) -> Vec<PathBuf> {
        let Ok(read_dir) = fs::read_dir(directory) else {
            return Vec::new();
        };
        let mut discovered = Vec::new();
        for entry in read_dir.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if !self.directories.contains_key(&path) {
                    discovered.push(path);
                }
            } else if path
                .extension()
                .is_some_and(|extension| extension == "jsonl")
                && !self.indexed_files.contains(&path)
            {
                // Exact lookup historically trusts Codex's UUID filename
                // suffix, even if a just-created file has not received its
                // session_meta line yet. Preserve that fast path while the
                // richer metadata entry remains pending.
                if let Some(id) = path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .and_then(codex_rollout_id)
                {
                    self.by_id.entry(id).or_insert_with(|| path.clone());
                }
                self.index_file(path);
            }
        }
        self.directories.insert(
            directory.to_path_buf(),
            fs::metadata(directory)
                .ok()
                .and_then(|metadata| metadata.modified().ok()),
        );
        discovered
    }

    fn index_file(&mut self, path: PathBuf) {
        #[cfg(test)]
        {
            self.indexed_file_reads += 1;
        }
        let Some(candidate) = rollout_candidate(&path) else {
            self.pending_files.insert(path);
            return;
        };
        let cwd = session_cwd(&path);
        self.pending_files.remove(&path);
        self.indexed_files.insert(path.clone());
        self.by_id
            .insert(candidate.session_id.clone(), path.clone());
        self.entries.insert(path, IndexedRollout { candidate, cwd });
    }

    fn path_for_id(&self, session_id: &str) -> Option<PathBuf> {
        self.by_id
            .get(session_id)
            .filter(|path| path.is_file())
            .cloned()
    }

    fn candidate_for_path(&self, path: &Path) -> Option<CodexRolloutCandidate> {
        let indexed = self.entries.get(path)?;
        let metadata = fs::metadata(path).ok()?;
        let mut candidate = indexed.candidate.clone();
        candidate.size_bytes = metadata.len();
        Some(candidate)
    }

    fn candidate_for_id(&self, session_id: &str) -> Option<CodexRolloutCandidate> {
        let path = self.by_id.get(session_id)?;
        self.candidate_for_path(path)
    }

    fn child_agents(&mut self, parent_thread_id: &str) -> Vec<crate::agent_dock::ChildAgentInfo> {
        let entries = &self.entries;
        let child_activity = &mut self.child_activity;
        #[cfg(test)]
        let child_file_reads = &mut self.child_file_reads;
        entries
            .values()
            .filter(|entry| {
                entry
                    .candidate
                    .child
                    .as_ref()
                    .is_some_and(|child| child.parent_thread_id == parent_thread_id)
            })
            .filter_map(|entry| {
                let path = &entry.candidate.path;
                let Ok(metadata) = fs::metadata(path) else {
                    child_activity.remove(path);
                    return None;
                };
                let size_bytes = metadata.len();
                let modified = metadata.modified().ok();
                if let Some(cached) = child_activity.get(path)
                    && cached.size_bytes == size_bytes
                    && cached.modified == modified
                {
                    return Some(cached.info.clone());
                }
                #[cfg(test)]
                {
                    *child_file_reads += 1;
                }
                let parsed = read_head(path, 4096).and_then(|head| {
                    let tail = read_tail(path, 65_536)?;
                    parse_codex_child_record(&format!("{head}\n{tail}"))
                });
                if let Some(info) = parsed {
                    child_activity.insert(
                        path.clone(),
                        CachedChildActivity {
                            size_bytes,
                            modified,
                            info: info.clone(),
                        },
                    );
                    Some(info)
                } else {
                    child_activity.get(path).map(|cached| cached.info.clone())
                }
            })
            .collect()
    }
}

static ROLLOUT_INDICES: OnceLock<Mutex<HashMap<PathBuf, CodexRolloutIndex>>> = OnceLock::new();

fn with_rollout_index<T>(
    codex_dir: &Path,
    coalesce: bool,
    read: impl FnOnce(&mut CodexRolloutIndex) -> T,
) -> T {
    let indices = ROLLOUT_INDICES.get_or_init(|| Mutex::new(HashMap::new()));
    let mut indices = indices
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let index = indices.entry(codex_dir.to_path_buf()).or_default();
    index.refresh(codex_dir, coalesce);
    let result = read(index);
    drop(indices);
    result
}

fn is_main_codex_rollout(candidate: &CodexRolloutCandidate) -> bool {
    !matches!(candidate.thread_source.as_deref(), Some("subagent"))
}

/// Parse one sentinel-framed Codex child rollout record (metadata plus a
/// bounded tail) into the provider-neutral Agent Dock model.
#[must_use]
pub fn parse_codex_child_record(record: &str) -> Option<crate::agent_dock::ChildAgentInfo> {
    use crate::agent_dock::{ChildAgentInfo, ChildAgentStatus};

    let meta_line = record
        .lines()
        .find(|line| parse_codex_child_meta(line).is_some())?;
    let meta = parse_codex_child_meta(meta_line)?;
    let id = extract_json_string(meta_line, "id")?;
    let started_at_ms = extract_json_string(meta_line, "timestamp")
        .and_then(|timestamp| parse_iso_to_epoch_ms(&timestamp));
    let mut status = ChildAgentStatus::Running;
    let mut updated_at_ms = started_at_ms;
    for line in record.lines() {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let Some(payload_type) = value
            .get("payload")
            .and_then(|payload| payload.get("type"))
            .and_then(serde_json::Value::as_str)
        else {
            continue;
        };
        let next_status = match payload_type {
            "task_started" => Some(ChildAgentStatus::Running),
            "task_complete" => Some(ChildAgentStatus::Completed),
            "turn_aborted" => Some(ChildAgentStatus::Interrupted),
            _ => None,
        };
        if let Some(next_status) = next_status {
            status = next_status;
            updated_at_ms = value
                .get("timestamp")
                .and_then(serde_json::Value::as_str)
                .and_then(parse_iso_to_epoch_ms)
                .or(updated_at_ms);
        }
    }
    let path_name = meta.agent_path.as_deref().and_then(|path| {
        path.trim_end_matches('/')
            .rsplit('/')
            .next()
            .filter(|name| !name.is_empty() && *name != "root")
    });
    let name = meta
        .agent_nickname
        .clone()
        .or_else(|| path_name.map(str::to_string))
        .or_else(|| meta.agent_role.clone())
        .unwrap_or_else(|| "Agent".to_string());
    Some(ChildAgentInfo {
        id,
        name,
        role: meta.agent_role,
        task: parse_codex_last_task(record).or_else(|| parse_codex_first_task(record)),
        action: parse_codex_last_action(record),
        status,
        depth: meta.depth,
        started_at_ms,
        updated_at_ms,
    })
}

/// Discover direct Codex child rollouts for `parent_thread_id`.
///
/// Results are bounded and ordered with running children first, then newest
/// completed/interrupted children. Approval guardians carry no parent id and
/// are therefore excluded naturally.
#[must_use]
pub fn read_codex_child_agents(
    codex_dir: &Path,
    parent_thread_id: &str,
) -> Vec<crate::agent_dock::ChildAgentInfo> {
    const MAX_CHILDREN: usize = 8;
    let mut children = with_rollout_index(codex_dir, true, |index| {
        index.child_agents(parent_thread_id)
    });
    if !children.iter().any(|child| child.status.is_running()) {
        return Vec::new();
    }
    children.sort_by(|left, right| {
        right
            .status
            .is_running()
            .cmp(&left.status.is_running())
            .then_with(|| right.updated_at_ms.cmp(&left.updated_at_ms))
    });
    children.truncate(MAX_CHILDREN);
    children
}

fn codex_dir_for_rollout(path: &Path) -> Option<&Path> {
    let sessions = path
        .ancestors()
        .find(|ancestor| ancestor.file_name().is_some_and(|name| name == "sessions"))?;
    sessions.parent()
}

/// Snapshot every rollout id that exists before a fresh local Codex launch.
///
/// This deliberately reads directory entries and filename UUIDs only. The
/// fresh-session resolver already filters candidates by cwd, launch time, and
/// main-thread source, so a global id superset is as safe as a cwd-scoped
/// baseline. Avoiding rollout contents here is important: this function runs
/// before PTY spawn on the iced update thread, while the complete metadata
/// index is built later by the blocking Agent Dock worker.
#[must_use]
pub fn snapshot_rollout_ids(codex_dir: &Path) -> BTreeSet<String> {
    fn collect(dir: &Path, ids: &mut BTreeSet<String>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            if file_type.is_dir() {
                collect(&path, ids);
            } else if path
                .extension()
                .is_some_and(|extension| extension == "jsonl")
                && let Some(name) = path.file_name().and_then(|name| name.to_str())
                && let Some(id) = codex_rollout_id(name)
            {
                ids.insert(id);
            }
        }
    }

    let mut ids = BTreeSet::new();
    collect(&codex_dir.join("sessions"), &mut ids);
    ids
}

#[must_use]
pub fn resolve_session_rollout(
    codex_dir: &Path,
    exact_id: &str,
    project_path: &str,
    not_before: SystemTime,
    baseline_ids: &BTreeSet<String>,
) -> Option<CodexRolloutCandidate> {
    if !exact_id.is_empty() {
        return with_rollout_index(codex_dir, true, |index| index.candidate_for_id(exact_id));
    }

    let threshold = not_before
        .checked_sub(Duration::from_secs(2))
        .unwrap_or(UNIX_EPOCH);
    with_rollout_index(codex_dir, false, |index| {
        index
            .entries
            .values()
            .filter(|entry| {
                entry
                    .cwd
                    .as_ref()
                    .is_some_and(|cwd| same_project_path(cwd, project_path))
                    && !baseline_ids.contains(&entry.candidate.session_id)
                    && entry.candidate.started_at >= threshold
                    && is_main_codex_rollout(&entry.candidate)
            })
            .max_by_key(|entry| entry.candidate.started_at)
            .and_then(|entry| index.candidate_for_path(&entry.candidate.path))
    })
}

/// Fresh main-thread candidates for callers that bind by an exact startup
/// prompt. Never choose the newest same-directory session as task ownership.
#[must_use]
pub fn fresh_session_rollouts(
    codex_dir: &Path,
    not_before: SystemTime,
    excluded_ids: &BTreeSet<String>,
) -> Vec<CodexRolloutCandidate> {
    let threshold = not_before
        .checked_sub(Duration::from_secs(2))
        .unwrap_or(UNIX_EPOCH);
    with_rollout_index(codex_dir, true, |index| {
        let mut candidates: Vec<_> = index
            .entries
            .values()
            .filter(|entry| {
                !excluded_ids.contains(&entry.candidate.session_id)
                    && entry.candidate.started_at >= threshold
                    && is_main_codex_rollout(&entry.candidate)
            })
            .map(|entry| entry.candidate.clone())
            .collect();
        candidates.sort_by_key(|entry| entry.started_at);
        candidates.truncate(64);
        candidates
    })
}

/// Locate the rollout a running Codex TUI switched to with `/resume`.
///
/// Resuming a thread appends nothing to its rollout until the next prompt, so
/// the rollout alone cannot show the switch. Codex does take a per-thread
/// writer lock the moment the thread loads
/// (`<codex_dir>/thread-writer-locks/<id>.lock`). Since 0.172 the shared
/// app-server daemon holds every TUI's locks, so a lock can be tied to a time
/// but not to a process. A lock created at or after `since` (the moment this
/// tab submitted `/resume`) whose thread already had a main rollout before
/// `since` is the resumed thread. The `started_at` test drops threads that
/// another tab creates in the meantime; `excluded_ids` drops threads another
/// tab already shows, plus this tab's own current thread.
///
/// A thread that was still loaded (resumed back into, or open in another
/// client) keeps its old lock, so no new lock appears. Then the first prompt
/// is the only evidence: a pre-existing same-cwd main rollout written at or
/// after `since`.
#[must_use]
pub fn resolve_resumed_rollout(
    codex_dir: &Path,
    project_path: &str,
    since: SystemTime,
    excluded_ids: &BTreeSet<String>,
) -> Option<CodexRolloutCandidate> {
    let locks = thread_locks_created_since(codex_dir, since);
    with_rollout_index(codex_dir, true, |index| {
        let index = &*index;
        let resumable = |candidate: &CodexRolloutCandidate| {
            !excluded_ids.contains(&candidate.session_id)
                && candidate.started_at < since
                && is_main_codex_rollout(candidate)
        };
        locks
            .iter()
            .filter_map(|id| index.candidate_for_id(id))
            .find(|candidate| resumable(candidate))
            .or_else(|| {
                index
                    .entries
                    .values()
                    .filter(|entry| {
                        entry
                            .cwd
                            .as_ref()
                            .is_some_and(|cwd| same_project_path(cwd, project_path))
                            && resumable(&entry.candidate)
                    })
                    .filter_map(|entry| {
                        let modified = fs::metadata(&entry.candidate.path).ok()?.modified().ok()?;
                        (modified >= since).then_some((modified, &entry.candidate.path))
                    })
                    .max_by_key(|(modified, _)| *modified)
                    .and_then(|(_, path)| index.candidate_for_path(path))
            })
    })
}

/// The SSH form of [`resolve_resumed_rollout`], returning the thread id.
///
/// The remote probe ships the first line (cut at 4 KiB) of each candidate
/// rollout instead of a local index. `lock_heads` are the rollouts whose
/// writer lock appeared at or after `since`, newest lock first.
/// `written_heads` are rollouts written at or after `since`, newest first.
/// The same rules as the local resolver pick the thread.
#[must_use]
pub fn pick_resumed_thread_from_heads<'a>(
    lock_heads: impl IntoIterator<Item = &'a str>,
    written_heads: impl IntoIterator<Item = &'a str>,
    project_path: &str,
    since: SystemTime,
    excluded_ids: &BTreeSet<String>,
) -> Option<String> {
    let resumable = |head: &&ResumeHead| {
        !excluded_ids.contains(&head.id) && head.started_at < since && head.main
    };
    lock_heads
        .into_iter()
        .filter_map(parse_resume_head)
        .find(|head| resumable(&head))
        .or_else(|| {
            written_heads
                .into_iter()
                .filter_map(parse_resume_head)
                .find(|head| {
                    head.cwd
                        .as_ref()
                        .is_some_and(|cwd| same_project_path(cwd, project_path))
                        && resumable(&head)
                })
        })
        .map(|head| head.id)
}

struct ResumeHead {
    id: String,
    started_at: SystemTime,
    main: bool,
    cwd: Option<String>,
}

/// Read a rollout's `session_meta` line, possibly cut short. A cut line
/// fails JSON parsing, so a structured child source is also recognised from
/// its text.
fn parse_resume_head(head: &str) -> Option<ResumeHead> {
    let line = head.lines().find(|line| !line.trim().is_empty())?;
    let (source, child) = parse_codex_source_meta(line);
    Some(ResumeHead {
        id: extract_json_string(line, "id")?,
        started_at: parse_iso_ts(&extract_json_string(line, "timestamp")?)?,
        main: source.as_deref() != Some("subagent")
            && child.is_none()
            && !line.contains("\"source\":{\"subagent\""),
        cwd: parse_cwd_from_meta_line(line),
    })
}

/// Thread ids whose Codex writer lock file appeared at or after `since`,
/// newest first. Lock files are empty, so their creation (or last
/// modification, where the filesystem has no creation time) is the moment
/// the thread was loaded.
fn thread_locks_created_since(codex_dir: &Path, since: SystemTime) -> Vec<String> {
    let Ok(entries) = fs::read_dir(codex_dir.join("thread-writer-locks")) else {
        return Vec::new();
    };
    let mut locks: Vec<(SystemTime, String)> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if path.extension().is_none_or(|extension| extension != "lock") {
                return None;
            }
            // `.coordination.lock` guards the directory itself.
            let id = path
                .file_stem()?
                .to_str()
                .filter(|id| !id.is_empty() && !id.starts_with('.'))?;
            let metadata = entry.metadata().ok()?;
            let loaded_at = metadata.created().ok().max(metadata.modified().ok())?;
            (loaded_at >= since).then(|| (loaded_at, id.to_owned()))
        })
        .collect();
    locks.sort_by_key(|(loaded_at, _)| std::cmp::Reverse(*loaded_at));
    locks.into_iter().map(|(_, id)| id).collect()
}

// ── Codex card activity (task + last tool call) ──────────────────────────────
//
// The Agent Dock footer mirrors Claude Code's: a "task" line (the latest user
// prompt) and an "action" line (the most recent tool call, `"<Tool> · <input>"`).
// Codex records both in its rollout JSONL, but in its own shapes:
//   - task:   the typed prompt, in `event_msg`/`user_message` (`payload.message`)
//             or, in current Codex, `event_msg`/`item_completed` with a
//             `UserMessage` item (see `codex_user_prompt_text`). Neither carries
//             the `<environment_context>` wrapper, which lives in a separate
//             `response_item`/`message`.
//   - action: `response_item` / `function_call` lines carry `name` (e.g.
//             `shell_command`, `update_plan`) and a JSON `arguments` string.
// The action comes from a 64 KB tail; the task is scanned back further, since a
// long turn's tool output pushes its prompt out of any fixed tail.

/// Build [`crate::agent_dock::AgentActivity`] for a Codex session from its
/// rollout JSONL.
///
/// Combines the current thread name, latest user prompt (task), and most recent
/// tool call (action). Returns `None` when none are present. The working line is
/// scraped from the rendered grid separately (see [`parse_codex_working_line`]).
#[must_use]
pub fn read_codex_session_activity(jsonl_path: &Path) -> Option<crate::agent_dock::AgentActivity> {
    session_activity(jsonl_path, read_codex_last_task(jsonl_path))
}

/// Settings usually precede the prompt. Find both in one bounded reverse scan
/// so a large tool result cannot push just the settings out of the dock's view.
#[must_use]
pub fn read_codex_activity_and_config(
    path: &Path,
) -> (
    Option<crate::agent_dock::AgentActivity>,
    Option<CodexSessionConfig>,
) {
    let mut task = None;
    let mut config = None;
    scan_rollout(path, LAST_TASK_SCAN_CAP, LAST_TASK_SCAN_CHUNK, |line| {
        if task.is_none() {
            task = task_from_line(line);
        }
        if config.is_none() {
            config = config_from_line(line);
        }
        (task.is_some() && config.is_some()).then_some(())
    });
    (session_activity(path, task), config)
}

fn session_activity(
    jsonl_path: &Path,
    task: Option<String>,
) -> Option<crate::agent_dock::AgentActivity> {
    let tail = read_tail(jsonl_path, 65_536)?;
    let action = parse_codex_last_action(&tail);
    // The task is the latest user prompt, scanned back past the action tail: a
    // long turn writes megabytes of tool output after its prompt. Beyond the
    // scan cap, fall back to the session's first prompt in the head, mirroring
    // Claude's last-or-first scan (`read_session_activity`).
    let task = task.or_else(|| {
        let head = read_head(jsonl_path, 65_536)?;
        parse_codex_first_task(&head)
    });
    let candidate = rollout_candidate(jsonl_path);
    let thread_name = candidate.as_ref().and_then(|candidate| {
        let codex_dir = codex_dir_for_rollout(jsonl_path)?;
        read_codex_thread_name(codex_dir, &candidate.session_id)
    });
    let child_agents = candidate
        .as_ref()
        .and_then(|candidate| {
            let codex_dir = codex_dir_for_rollout(jsonl_path)?;
            Some(read_codex_child_agents(codex_dir, &candidate.session_id))
        })
        .unwrap_or_default();
    if thread_name.is_none() && task.is_none() && action.is_none() && child_agents.is_empty() {
        return None;
    }
    Some(crate::agent_dock::AgentActivity {
        summary: thread_name,
        task,
        action,
        subagent: None,
        child_agents,
        working: None,
        working_color: None,
    })
}

/// Read the last `cap` bytes of a file as a lossy UTF-8 string.
fn read_tail(path: &Path, cap: u64) -> Option<String> {
    let mut file = fs::File::open(path).ok()?;
    let file_len = file.metadata().ok()?.len();
    file.seek(SeekFrom::Start(file_len.saturating_sub(cap)))
        .ok()?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// Read the first `cap` bytes of a file as a lossy UTF-8 string.
fn read_head(path: &Path, cap: usize) -> Option<String> {
    let mut file = fs::File::open(path).ok()?;
    let mut bytes = vec![0u8; cap];
    let n = std::io::Read::read(&mut file, &mut bytes).ok()?;
    bytes.truncate(n);
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// Cheap pre-filter: only lines carrying one of these markers can hold a typed
/// prompt, so scans skip JSON-parsing the tool and assistant records around it.
fn may_hold_user_prompt(line: &str) -> bool {
    line.contains("user_message") || line.contains("UserMessage")
}

const QUESTION_REPLY_OPEN: &str = "<send_user_message_question_reply>";
const QUESTION_REPLY_CLOSE: &str = "</send_user_message_question_reply>";

/// The typed text of one Codex user-prompt record, in either rollout shape:
///
/// - legacy `event_msg`/`user_message`: the prompt is `payload.message`;
/// - current `event_msg`/`item_completed` whose `payload.item.type` is
///   `UserMessage`: the prompt is the `text` parts of `payload.item.content`
///   (attached images are separate `local_image` parts).
///
/// The switch is not cleanly version-gated: local Windows rollouts use only the
/// current shape from 0.131 on, while one Linux host still wrote the legacy
/// shape at 0.142.5 and had switched by 0.160.0. Both carry only what the user
/// typed; the `<environment_context>` and AGENTS.md wrappers are separate
/// `response_item` messages that this never reads. A reply to a Codex question
/// arrives wrapped in `<send_user_message_question_reply>`; the wrapper is
/// dropped so the reply reads like any other prompt. The text is returned
/// untrimmed; callers apply their own skip rules.
#[must_use]
pub fn codex_user_prompt_text(record: &serde_json::Value) -> Option<String> {
    let payload = record.get("payload").unwrap_or(record);
    let text = match payload.get("type").and_then(serde_json::Value::as_str)? {
        "user_message" => payload.get("message")?.as_str()?.to_owned(),
        "item_completed" => {
            let item = payload.get("item")?;
            if item.get("type").and_then(serde_json::Value::as_str) != Some("UserMessage") {
                return None;
            }
            let parts = item
                .get("content")?
                .as_array()?
                .iter()
                .filter(|part| part.get("type").and_then(serde_json::Value::as_str) == Some("text"))
                .filter_map(|part| part.get("text").and_then(serde_json::Value::as_str))
                .collect::<Vec<_>>();
            if parts.is_empty() {
                return None;
            }
            parts.join("\n")
        }
        _ => return None,
    };
    if let Some(reply) = text
        .trim()
        .strip_prefix(QUESTION_REPLY_OPEN)
        .and_then(|reply| reply.strip_suffix(QUESTION_REPLY_CLOSE))
    {
        return Some(reply.to_owned());
    }
    Some(text)
}

/// A task-line candidate from one rollout line: a typed prompt that is neither
/// empty nor a `/`-command, shortened for the card. Lines that aren't JSON (a
/// window can start mid-record) yield `None`.
fn task_from_line(line: &str) -> Option<String> {
    if !may_hold_user_prompt(line) {
        return None;
    }
    let record = serde_json::from_str::<serde_json::Value>(line).ok()?;
    let text = codex_user_prompt_text(&record)?;
    let trimmed = text.trim();
    (!trimmed.is_empty() && !trimmed.starts_with('/')).then(|| truncate_title(trimmed))
}

/// The latest typed user prompt in `tail`.
///
/// Reads both prompt shapes (see `codex_user_prompt_text`), skips `/`-command
/// lines and empty messages, and returns the **last** match. Pure; lines that
/// don't parse are ignored (the tail may begin mid-line).
#[must_use]
pub fn parse_codex_last_task(tail: &str) -> Option<String> {
    tail.lines().rev().find_map(task_from_line)
}

/// The **first** typed user prompt in `text`.
///
/// The head-window fallback for [`parse_codex_last_task`], and the *newest*
/// prompt when `text` lists records newest-first (the SSH status script's
/// `tac | grep` block). Same shapes and skip rules; a partial trailing line
/// never matters.
#[must_use]
pub fn parse_codex_first_task(text: &str) -> Option<String> {
    text.lines().find_map(task_from_line)
}

/// How far back [`read_codex_last_task`] looks for the latest prompt.
///
/// One turn can write megabytes of tool output after its prompt (on one SSH
/// host the median gap between prompts was 260 KB, p90 2.2 MB, max 6 MB), so a
/// fixed 64 KB tail loses the task for most of a long turn.
pub const LAST_TASK_SCAN_CAP: u64 = 8 * 1024 * 1024;
const LAST_TASK_SCAN_CHUNK: u64 = 256 * 1024;

/// The latest typed user prompt in a rollout file.
///
/// Scans backwards from the end until a prompt is found or
/// [`LAST_TASK_SCAN_CAP`] bytes have been read, so the cost follows the length
/// of the current turn, not of the file.
#[must_use]
pub fn read_codex_last_task(path: &Path) -> Option<String> {
    scan_last_task(path, LAST_TASK_SCAN_CAP, LAST_TASK_SCAN_CHUNK)
}

fn scan_last_task(path: &Path, cap: u64, chunk_len: u64) -> Option<String> {
    scan_rollout(path, cap, chunk_len, task_from_line)
}

fn scan_rollout<T>(
    path: &Path,
    cap: u64,
    chunk_len: u64,
    mut parse: impl FnMut(&str) -> Option<T>,
) -> Option<T> {
    let mut file = fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let floor = len.saturating_sub(cap);
    let mut end = len;
    // The start of the line that straddles the previously read chunk's start.
    let mut carry = Vec::new();
    while end > floor {
        let start = end.saturating_sub(chunk_len.max(1)).max(floor);
        let mut chunk = vec![0; usize::try_from(end - start).ok()?];
        file.seek(SeekFrom::Start(start)).ok()?;
        file.read_exact(&mut chunk).ok()?;
        chunk.append(&mut carry);
        // Except at the start of the file, the first line may begin before
        // `start`: hold it back and complete it with the next chunk. Splitting
        // only at newlines also keeps multi-byte characters whole.
        let split = if start == 0 {
            0
        } else {
            chunk
                .iter()
                .position(|&byte| byte == b'\n')
                .map_or(chunk.len(), |newline| newline + 1)
        };
        if let Some(result) = String::from_utf8_lossy(&chunk[split..])
            .lines()
            .rev()
            .find_map(&mut parse)
        {
            return Some(result);
        }
        chunk.truncate(split);
        carry = chunk;
        end = start;
    }
    None
}

/// Every typed user prompt in a Codex rollout `text`, oldest→newest, full text.
///
/// The command palette's prompt-history category. Reads both prompt shapes
/// (see `codex_user_prompt_text`) but collects all matches and keeps full text.
/// Skips empty / `/`-command messages and `<environment_context>` wrappers.
#[must_use]
pub fn parse_user_prompts(text: &str) -> Vec<PromptEntry> {
    parse_user_prompts_with_policy(text, SlashCommandPolicy::Exclude)
}

#[must_use]
pub fn parse_user_prompts_with_policy(
    text: &str,
    slash_policy: SlashCommandPolicy,
) -> Vec<PromptEntry> {
    let mut out = Vec::new();
    for line in text.lines() {
        // Cheap guard so a full-rollout read doesn't JSON-parse every assistant
        // / tool line.
        if !may_hold_user_prompt(line) {
            continue;
        }
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let Some(msg) = codex_user_prompt_text(&v) else {
            continue;
        };
        let t = msg.trim();
        if t.is_empty() || t.starts_with("<environment_context>") || !slash_policy.allows(t) {
            continue;
        }
        // Rollout lines carry a top-level ISO `timestamp`; absent → no time shown.
        let ts_ms = v
            .get("timestamp")
            .and_then(serde_json::Value::as_str)
            .and_then(parse_iso_to_epoch_ms);
        out.push(PromptEntry {
            ts_ms,
            text: t.to_string(),
            // A rollout file *is* one session, but the id is the filename, not
            // in the line — the caller (which has the path) tags each entry.
            session_id: None,
        });
    }
    out
}

/// Bring a Codex session's most recent tool call over as a raw
/// `"<Tool> · <salient input>"` string, scanned from a rollout tail.
///
/// Reads the `response_item` call shapes Codex writes:
///
/// - `function_call`: `name` plus a JSON `arguments` string;
/// - `custom_tool_call` named `exec` (code mode, current Codex): `input` is a
///   JavaScript snippet whose `tools.<name>({…})` calls are the real actions;
/// - other `custom_tool_call`s, such as the freeform `apply_patch`: `input` is
///   the tool's raw text.
///
/// A `write_stdin` poll (empty `chars`) only waits on a running command, so it
/// is skipped and that command keeps showing. Returns the **last** action in
/// `tail`, or `None`. Pure; non-JSON lines are skipped.
#[must_use]
pub fn parse_codex_last_action(tail: &str) -> Option<String> {
    tail.lines().rev().find_map(action_from_line)
}

fn action_from_line(line: &str) -> Option<String> {
    if !line.contains("_call\"") {
        return None;
    }
    let record = serde_json::from_str::<serde_json::Value>(line).ok()?;
    let payload = record.get("payload").unwrap_or(&record);
    let name = payload
        .get("name")
        .and_then(serde_json::Value::as_str)
        .filter(|name| !name.is_empty())?;
    match payload.get("type").and_then(serde_json::Value::as_str)? {
        "function_call" => {
            // `arguments` is a JSON-encoded string; parse it so we can pluck a
            // salient field. A non-object or unparsable value just yields the name.
            let args = payload
                .get("arguments")
                .and_then(serde_json::Value::as_str)
                .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok());
            format_codex_action(name, args.as_ref())
        }
        "custom_tool_call" => {
            let input = payload
                .get("input")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default();
            match name {
                "exec" => code_mode_action(input),
                "apply_patch" => Some(labelled(codex_action_label(name), patch_target(input))),
                _ => Some(labelled(
                    codex_action_label(name),
                    Some(clip_chars(input, 28)),
                )),
            }
        }
        _ => None,
    }
}

/// Map a Codex tool name to the friendly label the dock shows.
fn codex_action_label(name: &str) -> &str {
    match name {
        // `shell_command` (older) and `exec_command` (newer Codex) are both the
        // shell-exec tool — just renamed across versions; show "Run" for either.
        "shell_command" | "exec_command" => "Run",
        "update_plan" => "Plan",
        "view_image" => "View",
        "apply_patch" => "Edit",
        "write_stdin" | "send_input" => "Input",
        "spawn_agent" => "Spawn",
        "wait_agent" => "Wait",
        "close_agent" => "Close",
        "web__run" => "Web",
        other => other,
    }
}

/// `"<label> · <detail>"`, or the bare label when there is no detail.
fn labelled(label: &str, detail: Option<String>) -> String {
    match detail {
        Some(detail) if !detail.is_empty() => format!("{label} · {detail}"),
        _ => label.to_string(),
    }
}

/// Format one `function_call` as `"Run · cargo build"`.
///
/// Returns `None` for a `write_stdin` poll, which is not an action of its own.
fn format_codex_action(name: &str, args: Option<&serde_json::Value>) -> Option<String> {
    if name == "write_stdin" {
        return stdin_action(
            args.and_then(|args| args.get("chars"))
                .and_then(serde_json::Value::as_str),
        );
    }
    Some(labelled(
        codex_action_label(name),
        args.and_then(|args| codex_salient_input(name, args)),
    ))
}

/// `write_stdin` with text is real input; without text it only polls a running
/// command's output.
fn stdin_action(chars: Option<&str>) -> Option<String> {
    let chars = chars.filter(|chars| !chars.is_empty())?;
    Some(labelled(
        codex_action_label("write_stdin"),
        Some(clip_chars(&caret_notation(chars), 28)),
    ))
}

/// Show control characters (Ctrl-C arrives as `\u{3}`) in caret notation so
/// they stay visible on the card; whitespace is left for `clip_chars`.
fn caret_notation(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match u8::try_from(ch) {
            Ok(byte @ 0x00..=0x1f) if !ch.is_whitespace() => {
                out.push('^');
                out.push(char::from(byte + 0x40));
            }
            Ok(0x7f) => out.push_str("^?"),
            _ => out.push(ch),
        }
    }
    out
}

/// Pick the one argument worth showing for a Codex tool call, clipped for
/// display. `shell_command` shows its command, `update_plan` the in-progress
/// step, `view_image` the file leaf, `apply_patch` the patched file; unknown
/// tools fall back to the first string-valued argument.
fn codex_salient_input(name: &str, args: &serde_json::Value) -> Option<String> {
    let get = |k: &str| args.get(k).and_then(serde_json::Value::as_str);
    match name {
        // `shell_command` carries `command`; the newer `exec_command` carries
        // `cmd`. Accept either so the shell line shows for both Codex versions.
        "shell_command" | "exec_command" => {
            Some(clip_chars(get("command").or_else(|| get("cmd"))?, 28))
        }
        "view_image" => get("path").map(|p| crate::project_view::last_path_segment(p).to_string()),
        "apply_patch" => patch_target(get("input").or_else(|| get("patch"))?),
        "update_plan" => {
            // Show the step currently in progress (else the first step).
            let plan = args.get("plan").and_then(serde_json::Value::as_array)?;
            let step = plan
                .iter()
                .find(|s| {
                    s.get("status").and_then(serde_json::Value::as_str) == Some("in_progress")
                })
                .or_else(|| plan.first())?;
            Some(clip_chars(
                step.get("step").and_then(serde_json::Value::as_str)?,
                28,
            ))
        }
        _ => {
            let v = args
                .as_object()?
                .values()
                .find_map(serde_json::Value::as_str)?;
            Some(clip_chars(v, 28))
        }
    }
}

/// The first file a patch touches (`*** Update File: <path>`), as a leaf name.
fn patch_target(patch: &str) -> Option<String> {
    patch
        .lines()
        .find_map(|line| {
            let line = line.trim();
            ["*** Update File:", "*** Add File:", "*** Delete File:"]
                .iter()
                .find_map(|marker| line.strip_prefix(marker))
        })
        .map(|path| crate::project_view::last_path_segment(path.trim()).to_string())
        .filter(|leaf| !leaf.is_empty())
}

/// The action inside a code-mode `exec` snippet.
///
/// That is the snippet's first `tools.<name>(…)` call that is an action (a
/// `write_stdin` poll is not), so `Promise.allSettled([tools.exec_command(…),
/// …])` shows its first command. The snippet is model-written JavaScript, so it
/// is tokenized rather than parsed: string literals and comments stay whole, and
/// an argument is only shown when written as a literal (`cmd:"…"`). A snippet
/// that calls no tool shows the file of any patch it builds, else `Script`.
fn code_mode_action(js: &str) -> Option<String> {
    let tokens = js_tokens(js);
    let calls = tokens
        .windows(4)
        .enumerate()
        .filter_map(|(at, window)| match window {
            [
                JsToken::Ident("tools"),
                JsToken::Punct('.'),
                JsToken::Ident(name),
                JsToken::Punct('('),
            ] => Some((at, *name)),
            _ => None,
        })
        .collect::<Vec<_>>();
    let patch_in = |tokens: &[JsToken<'_>]| {
        tokens.iter().find_map(|token| match token {
            JsToken::Str(text) => patch_target(text),
            _ => None,
        })
    };
    if calls.is_empty() {
        return Some(
            patch_in(&tokens)
                .map_or_else(|| "Script".to_string(), |file| labelled("Edit", Some(file))),
        );
    }
    calls.iter().enumerate().find_map(|(index, &(at, name))| {
        let end = calls.get(index + 1).map_or(tokens.len(), |&(next, _)| next);
        let args = &tokens[at + 4..end];
        let label = codex_action_label(name);
        match name {
            "exec_command" | "shell_command" => Some(labelled(
                label,
                js_field(args, &["cmd", "command"]).map(|cmd| clip_chars(cmd, 28)),
            )),
            "write_stdin" => stdin_action(js_field(args, &["chars"])),
            // The patch text is usually a variable assigned earlier in the snippet.
            "apply_patch" => Some(labelled(
                label,
                patch_in(args).or_else(|| patch_in(&tokens)),
            )),
            "view_image" => Some(labelled(
                label,
                js_field(args, &["path"])
                    .map(|path| crate::project_view::last_path_segment(path).to_string()),
            )),
            _ => Some(labelled(
                label,
                first_value_literal(args).map(|value| clip_chars(value, 28)),
            )),
        }
    })
}

/// A JavaScript token, as far as [`code_mode_action`] needs one.
#[derive(Debug, PartialEq, Eq)]
enum JsToken<'a> {
    Ident(&'a str),
    /// A string or template literal, unescaped.
    Str(String),
    Punct(char),
}

/// Split JavaScript into identifiers, unescaped string literals and single
/// punctuation characters, dropping whitespace and comments. Numbers come out as
/// punctuation; nothing here needs them.
fn js_tokens(src: &str) -> Vec<JsToken<'_>> {
    let mut tokens = Vec::new();
    let mut chars = src.char_indices().peekable();
    while let Some((start, ch)) = chars.next() {
        match ch {
            '/' if chars.next_if(|&(_, next)| next == '/').is_some() => {
                while chars.next_if(|&(_, next)| next != '\n').is_some() {}
            }
            '/' if chars.next_if(|&(_, next)| next == '*').is_some() => {
                let mut previous = '\0';
                for (_, next) in chars.by_ref() {
                    if previous == '*' && next == '/' {
                        break;
                    }
                    previous = next;
                }
            }
            '"' | '\'' | '`' => tokens.push(JsToken::Str(js_string_body(&mut chars, ch))),
            _ if ch == '_' || ch == '$' || ch.is_alphabetic() => {
                let mut end = start + ch.len_utf8();
                while let Some((at, next)) =
                    chars.next_if(|&(_, next)| next == '_' || next == '$' || next.is_alphanumeric())
                {
                    end = at + next.len_utf8();
                }
                tokens.push(JsToken::Ident(&src[start..end]));
            }
            _ if ch.is_whitespace() => {}
            _ => tokens.push(JsToken::Punct(ch)),
        }
    }
    tokens
}

/// Read a literal's body up to the closing `quote`, resolving escapes.
fn js_string_body(
    chars: &mut std::iter::Peekable<std::str::CharIndices<'_>>,
    quote: char,
) -> String {
    let mut out = String::new();
    while let Some((_, ch)) = chars.next() {
        if ch == quote {
            break;
        }
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        let Some((_, escaped)) = chars.next() else {
            break;
        };
        match escaped {
            'n' => out.push('\n'),
            't' => out.push('\t'),
            'r' => out.push('\r'),
            'b' => out.push('\u{8}'),
            'f' => out.push('\u{c}'),
            'v' => out.push('\u{b}'),
            '0' => out.push('\0'),
            // A backslash before a line break continues the literal.
            '\n' => {}
            'x' | 'u' => {
                let braced = escaped == 'u' && chars.next_if(|&(_, next)| next == '{').is_some();
                let width = match (escaped, braced) {
                    ('x', _) => 2,
                    (_, true) => 6,
                    _ => 4,
                };
                let mut hex = String::new();
                while hex.len() < width {
                    let Some((_, digit)) = chars.next_if(|&(_, next)| next.is_ascii_hexdigit())
                    else {
                        break;
                    };
                    hex.push(digit);
                }
                if braced {
                    chars.next_if(|&(_, next)| next == '}');
                }
                if let Some(decoded) = u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32) {
                    out.push(decoded);
                }
            }
            other => out.push(other),
        }
    }
    out
}

/// The literal value of the first `key: "value"` (or `"key": …`) in `args`.
fn js_field<'t>(args: &'t [JsToken<'_>], keys: &[&str]) -> Option<&'t str> {
    args.windows(3).find_map(|window| match window {
        [key, JsToken::Punct(':'), JsToken::Str(value)]
            if js_key(key).is_some_and(|key| keys.contains(&key)) =>
        {
            Some(value.as_str())
        }
        _ => None,
    })
}

fn js_key<'t>(token: &'t JsToken<'_>) -> Option<&'t str> {
    match token {
        JsToken::Ident(key) => Some(key),
        JsToken::Str(key) => Some(key.as_str()),
        JsToken::Punct(_) => None,
    }
}

/// The first string literal in `args` that is a value, not an object key.
fn first_value_literal<'t>(args: &'t [JsToken<'_>]) -> Option<&'t str> {
    args.iter()
        .enumerate()
        .find_map(|(index, token)| match token {
            JsToken::Str(value) if args.get(index + 1) != Some(&JsToken::Punct(':')) => {
                Some(value.as_str())
            }
            _ => None,
        })
}

/// Collapse internal whitespace, then clip to `max` chars (appending `…`).
///
/// Runs of whitespace — newlines, tabs, spaces — become single spaces so a
/// multi-line shell command (e.g. a `python3 - <<'PY'` heredoc) stays on the
/// card's single action line. Mirrors `claude_code::clip_chars` plus the
/// whitespace collapse.
fn clip_chars(s: &str, max: usize) -> String {
    let collapsed = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= max {
        return collapsed;
    }
    let mut out: String = collapsed.chars().take(max).collect();
    out.push('\u{2026}');
    out
}

/// Extract Codex's live "working" status line from the rendered terminal rows
/// (top-to-bottom, e.g. [`crate::vt::ScreenBuffer::visible_rows`]).
///
/// While a turn runs, Codex paints a line like `• Working (13s · esc to
/// interrupt)` near the bottom of the screen — the verb, elapsed seconds and
/// interrupt hint exist **only** in the rendered grid, never on disk. Returns
/// the line **as rendered**, keeping the leading status glyph (the dock mirrors
/// it in the grid's own colour) and trimming a trailing `· esc to interrupt`
/// hint. `None` when no such line is visible. Pure; scans bottom-up so the live
/// status line wins over any stray parenthesized text higher up.
///
/// Unlike Claude's working line, Codex's has no gerund ellipsis, so the
/// distinguishing mark is the `esc to interrupt` hint inside the parentheses.
#[must_use]
pub fn parse_codex_working_line(rows: &[String]) -> Option<String> {
    parse_codex_working_line_indexed(rows).map(|(_, body)| body)
}

/// Codex can keep terminals alive between turns. Match its controls near the
/// composer, excluding the prompt itself and older transcript rows.
#[must_use]
pub fn parse_codex_background_terminals(rows: &[String], cursor: usize) -> Option<u32> {
    let prompt = rows.iter().rposition(|row| {
        let row = row.trim_start();
        row == "›" || row.starts_with("› ")
    })?;
    if !(prompt..rows.len()).contains(&cursor) {
        return None;
    }
    rows[cursor + 1..]
        .iter()
        .take(4)
        .rev()
        .chain(rows[..prompt].iter().rev().take(4))
        .find_map(|row| {
            let (status, _) = row.split_once(" · /ps to view")?;
            let segment = status
                .rsplit('·')
                .next()?
                .trim()
                .trim_start_matches(['•', '⎿', ' ']);
            let count = segment
                .strip_suffix(" background terminals running")
                .or_else(|| segment.strip_suffix(" background terminal running"))?;
            count.parse::<u32>().ok().filter(|n| *n > 0)
        })
}

/// Only inspect rows below the last composer prompt on the active grid; quoted
/// status text in the transcript or the user's input must not become telemetry.
fn composer_footer(rows: &[String], cursor_row: usize) -> Option<(usize, &[String])> {
    let prompt = rows.iter().rposition(|row| {
        let row = row.trim_start();
        row == "›" || row.starts_with("› ")
    })?;
    if cursor_row < prompt || cursor_row >= rows.len() {
        return None;
    }
    let footer = &rows[cursor_row + 1..];
    // Codex's footer occupies at most a few rows below its composer. A prompt
    // high up in transcript history is not evidence of a currently live footer.
    (footer.iter().filter(|row| !row.trim().is_empty()).count() <= 3).then_some((prompt, footer))
}

/// The live model/effort pair can change before Codex writes another turn.
///
/// Match complete footer items only. A narrow or customized footer may omit
/// the pair, in which case accept only the confirmation adjacent to the prompt.
#[must_use]
pub fn parse_codex_model_effort(rows: &[String], cursor_row: usize) -> Option<(String, String)> {
    let (prompt, footer) = composer_footer(rows, cursor_row)?;
    for row in footer {
        for item in row.split('·') {
            if let Some(pair) = model_effort_item(item.trim()) {
                return Some(pair);
            }
        }
    }
    let last = rows[..prompt]
        .iter()
        .rev()
        .take(4)
        .map(|row| row.trim())
        .find(|row| !row.is_empty())?;
    let confirmation = last.strip_prefix("• Model changed to ")?;
    model_effort_item(
        confirmation
            .strip_suffix(" for this session only")
            .unwrap_or(confirmation),
    )
}

fn model_effort_item(item: &str) -> Option<(String, String)> {
    let item = item.trim_start_matches('⚡').trim_start();
    let (model, effort) = item
        .strip_suffix(" fast")
        .unwrap_or(item)
        .rsplit_once(' ')?;
    if !matches!(
        effort,
        "none" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max" | "ultra" | "persistent"
    ) {
        return None;
    }
    // Codex has displayed the same slug as both "GPT-6-Astra" and "GPT-6 Astra".
    let model = model.to_ascii_lowercase().replace(' ', "-");
    if !(model.starts_with("gpt-")
        || model.starts_with("codex-")
        || matches!(model.as_str(), "o3" | "o4-mini"))
        || model.ends_with('-')
        || model.contains("--")
        || !model
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b'_'))
    {
        return None;
    }
    Some((model, effort.to_owned()))
}

/// Read Codex's context percentage from its live composer footer.
///
/// In-TUI `/resume` can switch to a historical rollout without exposing its identity
/// to the terminal, so the displayed percentage can be newer than dock stats.
/// This is display-only evidence, never a session id or an exact token count.
#[must_use]
pub fn parse_codex_context_percent(rows: &[String], cursor_row: usize) -> Option<u8> {
    let (_, footer) = composer_footer(rows, cursor_row)?;
    let mut percent = None;
    for row in footer {
        for item in row.split('·').map(str::trim) {
            let parsed = item.strip_prefix("Context ").map_or_else(
                || {
                    // The default footer uses "62% context left".
                    item.strip_prefix("? for shortcuts")
                        .unwrap_or(item)
                        .trim()
                        .strip_suffix("% context left")
                        .and_then(parse_context_percent)
                        .map(|left| 100 - left)
                },
                |context| {
                    context
                        .strip_suffix("% used")
                        .and_then(parse_context_percent)
                        .or_else(|| {
                            context
                                .strip_suffix("% left")
                                .and_then(parse_context_percent)
                                .map(|left| 100 - left)
                        })
                },
            );
            if let Some(parsed) = parsed {
                if percent.is_some_and(|previous| previous != parsed) {
                    return None;
                }
                percent = Some(parsed);
            }
        }
    }
    percent
}

fn parse_context_percent(value: &str) -> Option<u8> {
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    value.parse::<u8>().ok().filter(|value| *value <= 100)
}

/// Like [`parse_codex_working_line`] but also returns the matched **row index**.
///
/// The index (top-to-bottom, into `rows`) lets the dock read that row's
/// leading-glyph colour off the grid and paint the line in Codex's own spinner
/// colour.
#[must_use]
pub fn parse_codex_working_line_indexed(rows: &[String]) -> Option<(usize, String)> {
    for (idx, raw) in rows.iter().enumerate().rev() {
        let line = raw.trim();
        // The interrupt hint is the live-turn signal. Requiring it (rather than
        // a bare parenthesized duration) avoids matching Codex's idle composer
        // footer or scrollback. Case-insensitive: Codex renders "Esc"/"esc".
        let lower = line.to_ascii_lowercase();
        let Some(pos) = lower.find("esc to interrupt") else {
            continue;
        };
        // Trim the interrupt hint and its separator/opening punctuation.
        let body = line[..pos]
            .trim_end_matches([' ', '\u{00b7}', '('])
            .trim_end();
        if body.is_empty() || !body.contains(char::is_alphabetic) {
            continue;
        }
        return Some((idx, body.to_string()));
    }
    None
}

/// Read the latest context-window usage from a Codex rollout JSONL.
///
/// Tail-reads (last 8 KB, widening once to 64 KB) and returns the most recent
/// `token_count` line's `last_token_usage.total_tokens` as the fill and
/// `model_context_window` as the limit. Returns `None` when no `token_count`
/// line is found (e.g. a session too old to record one) or the window is 0.
#[must_use]
pub fn read_codex_session_usage(jsonl_path: &Path) -> Option<SessionUsage> {
    for window in [8192u64, 65536u64] {
        if let Some(u) = scan_tail_for_codex_usage(jsonl_path, window) {
            return Some(u);
        }
    }
    None
}

/// Live model and reasoning effort recorded by Codex for a rollout.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CodexSessionConfig {
    pub model: Option<String>,
    pub effort: Option<String>,
}

/// Model defaults available before a fresh Codex session writes its rollout.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CodexDefaultConfig {
    pub model: Option<String>,
    pub effort: Option<String>,
    pub effective_context_window: Option<u64>,
}

/// Read Codex's configured model/effort and effective context window.
///
/// Explicit windows override the cached default, subject to the model's maximum
/// and effective-window percentage, just as in Codex's model resolver.
#[must_use]
pub fn read_codex_default_config(codex_dir: &Path) -> CodexDefaultConfig {
    #[derive(Default, serde::Deserialize)]
    struct Config {
        model: Option<String>,
        model_reasoning_effort: Option<String>,
        model_context_window: Option<u64>,
    }

    let config_text = fs::read_to_string(codex_dir.join("config.toml")).unwrap_or_default();
    let config: Config =
        toml::from_str(config_text.trim_start_matches('\u{feff}')).unwrap_or_default();
    let configured_window = config.model_context_window.filter(|window| *window > 0);
    let effective_context_window = config
        .model
        .as_deref()
        .and_then(|model| {
            let body = fs::read_to_string(codex_dir.join("models_cache.json")).ok()?;
            parse_effective_context_window(&body, model, configured_window)
        })
        .or(configured_window);
    CodexDefaultConfig {
        model: config.model,
        effort: config.model_reasoning_effort,
        effective_context_window,
    }
}

fn parse_effective_context_window(
    body: &str,
    model: &str,
    configured_window: Option<u64>,
) -> Option<u64> {
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    let entry = value
        .get("models")?
        .as_array()?
        .iter()
        .find(|entry| entry.get("slug").and_then(serde_json::Value::as_str) == Some(model))?;
    let maximum = entry
        .get("max_context_window")
        .and_then(serde_json::Value::as_u64);
    let window = configured_window
        .map(|window| maximum.map_or(window, |maximum| window.min(maximum)))
        .or_else(|| {
            entry
                .get("context_window")
                .and_then(serde_json::Value::as_u64)
        })
        .or(maximum)?;
    let percent = entry
        .get("effective_context_window_percent")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(100);
    window.checked_mul(percent)?.checked_div(100)
}

/// Read the latest model + effort from a Codex rollout tail.
#[must_use]
pub fn read_codex_session_config(jsonl_path: &Path) -> Option<CodexSessionConfig> {
    scan_rollout(
        jsonl_path,
        LAST_TASK_SCAN_CAP,
        LAST_TASK_SCAN_CHUNK,
        config_from_line,
    )
}

/// Parse the newest `thread_settings_applied` or `turn_context` event.
#[must_use]
pub fn parse_codex_session_config_from_tail(tail: &str) -> Option<CodexSessionConfig> {
    tail.lines().rev().find_map(config_from_line)
}

fn config_from_line(line: &str) -> Option<CodexSessionConfig> {
    if !line.contains("thread_settings_applied") && !line.contains("turn_context") {
        return None;
    }
    let value: serde_json::Value = serde_json::from_str(line).ok()?;
    let event_type = value.get("type")?.as_str()?;
    let payload = value.get("payload")?;
    let settings = if event_type == "turn_context" {
        payload
    } else if event_type == "event_msg"
        && payload.get("type").and_then(serde_json::Value::as_str)
            == Some("thread_settings_applied")
    {
        payload.get("thread_settings")?
    } else {
        return None;
    };
    let model = settings.get("model").and_then(serde_json::Value::as_str);
    let effort = settings
        .get("effort")
        .or_else(|| settings.get("reasoning_effort"))
        .and_then(serde_json::Value::as_str);
    (model.is_some() || effort.is_some()).then(|| CodexSessionConfig {
        model: model.map(str::to_owned),
        effort: effort.map(str::to_owned),
    })
}

/// Parse the latest context-window usage from an already-read Codex rollout tail.
#[must_use]
pub fn parse_codex_usage_from_tail(tail: &str) -> Option<SessionUsage> {
    tail.lines().rev().find_map(parse_token_count_line)
}

/// Context usage for a resolved live Codex rollout.
///
/// `read_codex_session_usage` intentionally returns `None` when no
/// `token_count` exists, which is the right answer for historical rollouts.
/// A live dock card has already resolved the rollout for the running session,
/// so before the first turn commits we show the same empty context state Codex
/// renders in its TUI: 0 tokens used in the configured effective context window.
/// A recorded usage always wins over defaults, including for resumed sessions
/// whose window differs from the current configuration.
#[must_use]
pub fn codex_usage_for_resolved_rollout(
    parsed: Option<SessionUsage>,
    default_context_window: Option<u64>,
) -> SessionUsage {
    parsed.unwrap_or_else(|| SessionUsage {
        used_tokens: 0,
        limit_tokens: default_context_window
            .filter(|window| *window > 0)
            .unwrap_or(DEFAULT_CODEX_CONTEXT_WINDOW),
    })
}

fn scan_tail_for_codex_usage(path: &Path, window: u64) -> Option<SessionUsage> {
    let mut file = fs::File::open(path).ok()?;
    let file_len = file.metadata().ok()?.len();
    let read_from = file_len.saturating_sub(window);
    file.seek(SeekFrom::Start(read_from)).ok()?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).ok()?;
    let buf = String::from_utf8_lossy(&bytes);
    // Last token_count line in the window wins.
    parse_codex_usage_from_tail(&buf)
}

/// Parse one JSONL line into a [`SessionUsage`] if it is a `token_count` event.
///
/// Scopes extraction to the `last_token_usage` object so the cumulative
/// `total_token_usage` (which appears earlier on the line) is never read.
fn parse_token_count_line(line: &str) -> Option<SessionUsage> {
    if !line.contains("\"token_count\"") {
        return None;
    }
    // Slice from the `last_token_usage` key so `total_tokens` resolves within
    // that object, not the preceding cumulative one.
    let lt_start = line.find("\"last_token_usage\"")?;
    let used = extract_json_u64(&line[lt_start..], "total_tokens")?;
    let limit = extract_json_u64(line, "model_context_window").unwrap_or(0);
    if limit == 0 {
        return None;
    }
    Some(SessionUsage {
        used_tokens: used,
        limit_tokens: limit,
    })
}

// ── Codex usage / quota ──────────────────────────────────────────────────────
//
// Codex exposes the same rate-limit windows the `codex` CLI shows, via an
// OAuth-token call to ChatGPT's backend. The token lives in `~/.codex/auth.json`
// (`tokens.access_token` + `tokens.account_id`), and the endpoint is
// `<base>/wham/usage` where `<base>` is `https://chatgpt.com/backend-api` unless
// overridden by `chatgpt_base_url` in `~/.codex/config.toml`. Mirrors CodexBar's
// `CodexOAuthUsageFetcher` (D:\git\codexbar). Maps the primary (5h) and
// secondary (weekly) windows onto [`SubscriptionUsage`] so the Agent Dock shows
// Codex quota the same way it shows Claude's.

/// Default `ChatGPT` backend base (no trailing slash). `/wham/usage` is appended.
pub const CHATGPT_API_BASE: &str = "https://chatgpt.com/backend-api";

/// Codex OAuth credentials read from `~/.codex/auth.json`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodexCredentials {
    pub access_token: String,
    /// `ChatGPT-Account-Id` header value. Its presence identifies a `ChatGPT`
    /// OAuth subscription; API-key auth has no corresponding subscription
    /// quota endpoint.
    pub account_id: Option<String>,
}

impl CodexCredentials {
    /// Whether these credentials may query `ChatGPT` subscription usage.
    ///
    /// An `OPENAI_API_KEY` can authenticate API requests, but it must never be
    /// sent to `ChatGPT`'s OAuth-only `/wham/usage` endpoint. That endpoint also
    /// requires the account id supplied by Codex's OAuth login.
    #[cfg(any(feature = "balance", test))]
    fn can_fetch_chatgpt_usage(&self) -> bool {
        !self.access_token.trim().is_empty()
            && self
                .account_id
                .as_deref()
                .is_some_and(|account_id| !account_id.trim().is_empty())
    }
}

/// Read Codex OAuth credentials from `$CODEX_HOME/auth.json` or
/// `~/.codex/auth.json`. Returns `None` if absent or tokenless.
#[must_use]
pub fn read_codex_token() -> Option<CodexCredentials> {
    let dir = std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|h| h.join(".codex")))?;
    read_codex_token_from(&dir)
}

/// [`read_codex_token`] against an explicit `.codex` dir — the testable core.
#[must_use]
pub fn read_codex_token_from(codex_dir: &Path) -> Option<CodexCredentials> {
    let body = fs::read_to_string(codex_dir.join("auth.json")).ok()?;
    parse_codex_auth(&body)
}

/// Parse the JSON body of `auth.json` into [`CodexCredentials`].
///
/// Precedence matches the Codex CLI: a top-level `OPENAI_API_KEY` (API-key
/// auth) wins; otherwise `tokens.access_token` (+ optional `tokens.account_id`)
/// is the OAuth path. Accepts `snake_case` or `camelCase` token keys.
#[must_use]
pub fn parse_codex_auth(body: &str) -> Option<CodexCredentials> {
    let v: serde_json::Value = serde_json::from_str(body).ok()?;
    if let Some(key) = v.get("OPENAI_API_KEY").and_then(serde_json::Value::as_str)
        && !key.trim().is_empty()
    {
        return Some(CodexCredentials {
            access_token: key.to_string(),
            account_id: None,
        });
    }
    let tokens = v.get("tokens")?;
    let access_token = tokens
        .get("access_token")
        .or_else(|| tokens.get("accessToken"))
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty())?
        .to_string();
    let account_id = tokens
        .get("account_id")
        .or_else(|| tokens.get("accountId"))
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    Some(CodexCredentials {
        access_token,
        account_id,
    })
}

/// Resolve the `ChatGPT` backend base URL.
///
/// Honours `chatgpt_base_url` in `~/.codex/config.toml` (the CLI's own
/// override knob), falling back to [`CHATGPT_API_BASE`]. The returned value
/// has no trailing slash and ends in `/backend-api` when it points at
/// chatgpt.com / chat.openai.com.
#[must_use]
pub fn resolve_chatgpt_base() -> String {
    let dir = std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|h| h.join(".codex")));
    let cfg = dir.and_then(|d| fs::read_to_string(d.join("config.toml")).ok());
    normalize_chatgpt_base(cfg.as_deref().and_then(parse_chatgpt_base_url))
}

/// Pure core of [`resolve_chatgpt_base`]: normalise an optional override to a
/// trailing-slash-free base that includes `/backend-api` for `ChatGPT` hosts.
fn normalize_chatgpt_base(override_url: Option<String>) -> String {
    let mut trimmed = override_url
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| CHATGPT_API_BASE.to_string());
    while trimmed.ends_with('/') {
        trimmed.pop();
    }
    if (trimmed.starts_with("https://chatgpt.com")
        || trimmed.starts_with("https://chat.openai.com"))
        && !trimmed.contains("/backend-api")
    {
        trimmed.push_str("/backend-api");
    }
    trimmed
}

/// Extract `chatgpt_base_url = "..."` from `config.toml` contents (ignoring
/// `#` comments and surrounding quotes). Returns `None` if the key is absent.
fn parse_chatgpt_base_url(contents: &str) -> Option<String> {
    for raw in contents.lines() {
        let line = raw.split('#').next().unwrap_or("").trim();
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if key.trim() != "chatgpt_base_url" {
            continue;
        }
        let v = value.trim().trim_matches(|c| c == '"' || c == '\'').trim();
        if !v.is_empty() {
            return Some(v.to_string());
        }
    }
    None
}

/// Parse the JSON body of `/wham/usage` into [`SubscriptionUsage`].
///
/// Maps `rate_limit.primary_window.used_percent` → `five_hour_pct` and
/// `rate_limit.secondary_window.used_percent` → `week_pct`. A missing window
/// yields `None` for that field. Invalid JSON yields all-`None`.
#[must_use]
pub fn parse_codex_usage_response(body: &str) -> SubscriptionUsage {
    let v: serde_json::Value = match serde_json::from_str(body) {
        Ok(v) => v,
        Err(_) => {
            return SubscriptionUsage {
                five_hour_pct: None,
                week_pct: None,
                five_hour_resets_at: None,
                week_resets_at: None,
            };
        }
    };
    let Some(rate) = v.get("rate_limit") else {
        return SubscriptionUsage::default();
    };
    let mut usage = SubscriptionUsage::default();
    for name in ["primary_window", "secondary_window"] {
        let Some(window) = rate.get(name).filter(|window| !window.is_null()) else {
            continue;
        };
        let seconds = window
            .get("limit_window_seconds")
            .and_then(serde_json::Value::as_u64);
        let pct = window_used_percent_value(window);
        let reset = window_reset_at_value(window);
        // Current Codex may return the weekly window as `primary_window` with
        // no secondary window. Classify by duration; retain the historical
        // primary=5h/secondary=week mapping when duration is absent.
        let is_week = seconds.is_some_and(|seconds| seconds >= 24 * 60 * 60)
            || (seconds.is_none() && name == "secondary_window");
        if is_week {
            usage.week_pct = pct;
            usage.week_resets_at = reset;
        } else {
            usage.five_hour_pct = pct;
            usage.five_hour_resets_at = reset;
        }
    }
    usage
}

#[allow(clippy::cast_possible_truncation)]
fn window_used_percent_value(window: &serde_json::Value) -> Option<f32> {
    window
        .get("used_percent")
        .and_then(serde_json::Value::as_f64)
        .map(|p| p as f32)
}

fn window_reset_at_value(window: &serde_json::Value) -> Option<i64> {
    let raw = window.get("reset_at")?;
    if let Some(n) = raw.as_i64() {
        return (n >= 0).then_some(n);
    }
    let n = raw.as_u64()?;
    i64::try_from(n).ok()
}

/// Fetch Codex subscription/rate-limit usage. Blocking HTTP. `None` on missing
/// token, network error, or non-2xx.
#[cfg(feature = "balance")]
#[must_use]
pub fn fetch_codex_usage_resolved() -> Option<SubscriptionUsage> {
    let creds = read_codex_token()?;
    fetch_codex_usage(&creds, &resolve_chatgpt_base())
}

/// [`fetch_codex_usage_resolved`] against explicit creds + base URL.
#[cfg(feature = "balance")]
#[must_use]
pub fn fetch_codex_usage(creds: &CodexCredentials, base_url: &str) -> Option<SubscriptionUsage> {
    if !creds.can_fetch_chatgpt_usage() {
        return None;
    }
    let account_id = creds.account_id.as_deref()?;
    let client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .ok()?;
    let req = client
        .get(format!("{base_url}/wham/usage"))
        .header("Authorization", format!("Bearer {}", creds.access_token))
        .header("ChatGPT-Account-Id", account_id)
        .header("User-Agent", "CodexBar")
        .header("Accept", "application/json");
    let resp = req.send().ok()?;
    if !resp.status().is_success() {
        return None;
    }
    Some(parse_codex_usage_response(&resp.text().ok()?))
}

/// Stub when the `balance` feature is disabled.
#[cfg(not(feature = "balance"))]
#[must_use]
pub fn fetch_codex_usage_resolved() -> Option<SubscriptionUsage> {
    None
}

/// Stub when the `balance` feature is disabled.
#[cfg(not(feature = "balance"))]
#[must_use]
pub fn fetch_codex_usage(_creds: &CodexCredentials, _base_url: &str) -> Option<SubscriptionUsage> {
    None
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn codex_rollout_id_extracts_uuid_tail() {
        // Full rollout filename, with the hyphenated timestamp before the uuid.
        assert_eq!(
            codex_rollout_id(
                "rollout-2025-09-08T11-09-48-7eb96288-79b1-4518-8010-f6176ee78fa7.jsonl"
            ),
            Some("7eb96288-79b1-4518-8010-f6176ee78fa7".to_string())
        );
        // Bare basename works too (the remote reader frames by basename).
        assert_eq!(
            codex_rollout_id(
                "rollout-2026-06-14T00-00-00-4eddef31-f648-41ed-8aeb-11d00d43b5ae.jsonl"
            ),
            Some("4eddef31-f648-41ed-8aeb-11d00d43b5ae".to_string())
        );
    }

    #[test]
    fn codex_rollout_id_rejects_non_uuid_names() {
        assert_eq!(codex_rollout_id("notes.jsonl"), None);
        assert_eq!(codex_rollout_id("rollout-2025-09-08.jsonl"), None);
        assert_eq!(codex_rollout_id(""), None);
    }

    #[test]
    fn launch_baseline_uses_rollout_filenames_without_parsing_metadata() {
        let base = std::env::temp_dir().join(format!(
            "muxdock_codex_launch_baseline_{}",
            std::process::id()
        ));
        let day = base.join("sessions").join("2026").join("08").join("31");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&day).unwrap();
        let first = "019e6f1c-0123-7456-89ab-0123456789ab";
        let second = "019ea093-f20b-7211-a7cd-f8933d417dc9";
        fs::write(
            day.join(format!("rollout-2026-08-31T01-02-03-{first}.jsonl")),
            "not valid rollout metadata",
        )
        .unwrap();
        fs::write(
            day.join(format!("rollout-2026-08-31T01-02-04-{second}.jsonl")),
            "",
        )
        .unwrap();
        fs::write(day.join("notes.jsonl"), "ignored").unwrap();

        assert_eq!(
            snapshot_rollout_ids(&base),
            [first.to_string(), second.to_string()]
                .into_iter()
                .collect()
        );
        let _ = fs::remove_dir_all(&base);
    }

    fn write_rollout_with_source(
        base: &Path,
        id: &str,
        timestamp: &str,
        cwd: &str,
        thread_source: &str,
        parent_thread_id: Option<&str>,
    ) -> PathBuf {
        let day = base.join("sessions").join("2026").join("06").join("14");
        fs::create_dir_all(&day).unwrap();
        let path = day.join(format!("rollout-2026-06-14T00-00-00-{id}.jsonl"));
        let cwd = cwd.replace('\\', "\\\\");
        let parent = parent_thread_id.map_or_default(|p| format!("\"parent_thread_id\":\"{p}\","));
        fs::write(
            &path,
            format!(
                "{{\"timestamp\":\"{timestamp}\",\"type\":\"session_meta\",\"payload\":{{\"id\":\"{id}\",{parent}\"timestamp\":\"{timestamp}\",\"cwd\":\"{cwd}\",\"thread_source\":\"{thread_source}\"}}}}\n"
            ),
        )
        .unwrap();
        path
    }

    fn write_rollout(base: &Path, id: &str, timestamp: &str, cwd: &str) -> PathBuf {
        write_rollout_with_source(base, id, timestamp, cwd, "user", None)
    }

    #[test]
    fn rollout_index_stable_refresh_does_not_reopen_known_metadata() {
        let base =
            std::env::temp_dir().join(format!("muxdock_codex_index_stable_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        write_rollout(
            &base,
            "stable-session",
            "2026-08-28T01:00:00.000Z",
            "D:/git/muxdock",
        );
        let mut index = CodexRolloutIndex::default();

        index.refresh(&base, false);
        assert_eq!(index.indexed_file_reads, 1);
        assert_eq!(index.entries.len(), 1);

        index.refresh(&base, false);
        assert_eq!(
            index.indexed_file_reads, 1,
            "stable polls must not reopen immutable rollout metadata"
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn rollout_index_reuses_unchanged_child_tail_and_drops_deleted_child() {
        let base = std::env::temp_dir().join(format!(
            "muxdock_codex_index_child_cache_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        let child = write_rollout_with_source(
            &base,
            "running-child",
            "2026-08-28T01:00:00.000Z",
            "D:/git/muxdock",
            "subagent",
            Some("parent-id"),
        );
        let mut index = CodexRolloutIndex::default();
        index.refresh(&base, false);

        assert_eq!(index.child_agents("parent-id").len(), 1);
        assert_eq!(index.child_file_reads, 1);
        assert_eq!(index.child_agents("parent-id").len(), 1);
        assert_eq!(
            index.child_file_reads, 1,
            "an unchanged child must reuse its parsed head/tail"
        );

        fs::remove_file(&child).unwrap();
        assert!(index.child_agents("parent-id").is_empty());
        assert!(!index.child_activity.contains_key(&child));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn parse_iso_ts_basic() {
        let ts = parse_iso_ts("2025-09-08T03:09:48.091Z");
        assert!(ts.is_some());
        assert!(ts.unwrap() > UNIX_EPOCH);
    }

    // -- Codex auth + usage parsing -----------------------------------------

    #[test]
    fn parse_codex_auth_oauth_tokens() {
        let body = r#"{"tokens":{"access_token":"at-123","refresh_token":"rt","account_id":"acc-9"},"last_refresh":"2026-06-08T03:59:56Z"}"#;
        let c = parse_codex_auth(body).unwrap();
        assert_eq!(c.access_token, "at-123");
        assert_eq!(c.account_id.as_deref(), Some("acc-9"));
    }

    #[test]
    fn parse_codex_auth_api_key_wins() {
        let body = r#"{"OPENAI_API_KEY":"sk-abc","tokens":{"access_token":"ignored"}}"#;
        let c = parse_codex_auth(body).unwrap();
        assert_eq!(c.access_token, "sk-abc");
        assert_eq!(c.account_id, None);
        assert!(
            !c.can_fetch_chatgpt_usage(),
            "API keys must never trigger a ChatGPT subscription-usage request"
        );
    }

    #[test]
    fn chatgpt_usage_requires_an_oauth_account_id() {
        let oauth = CodexCredentials {
            access_token: "oauth-token".into(),
            account_id: Some("account-123".into()),
        };
        assert!(oauth.can_fetch_chatgpt_usage());

        let missing_account = CodexCredentials {
            access_token: "oauth-token".into(),
            account_id: None,
        };
        assert!(!missing_account.can_fetch_chatgpt_usage());
    }

    #[test]
    fn parse_codex_auth_missing_tokens_is_none() {
        assert!(parse_codex_auth(r#"{"last_refresh":"x"}"#).is_none());
        assert!(parse_codex_auth("not json").is_none());
    }

    #[test]
    fn normalize_chatgpt_base_adds_backend_api() {
        assert_eq!(
            normalize_chatgpt_base(None),
            "https://chatgpt.com/backend-api"
        );
        assert_eq!(
            normalize_chatgpt_base(Some("https://chatgpt.com/".into())),
            "https://chatgpt.com/backend-api"
        );
        // A self-hosted gateway is left as-is (no backend-api suffix forced).
        assert_eq!(
            normalize_chatgpt_base(Some("https://gw.example.com/v1/".into())),
            "https://gw.example.com/v1"
        );
    }

    #[test]
    fn parse_chatgpt_base_url_from_config() {
        let cfg = "model = \"gpt-5\"\nchatgpt_base_url = \"https://chatgpt.com\" # override\n";
        assert_eq!(
            parse_chatgpt_base_url(cfg),
            Some("https://chatgpt.com".into())
        );
        assert_eq!(parse_chatgpt_base_url("model = \"x\"\n"), None);
    }

    #[test]
    fn parse_codex_usage_maps_windows() {
        let body = r#"{"plan_type":"pro","rate_limit":{"primary_window":{"used_percent":68,"reset_at":1234,"limit_window_seconds":18000},"secondary_window":{"used_percent":31.5,"reset_at":5678,"limit_window_seconds":604800}}}"#;
        let u = parse_codex_usage_response(body);
        assert_eq!(u.five_hour_pct, Some(68.0));
        assert_eq!(u.week_pct, Some(31.5));
        assert_eq!(u.five_hour_resets_at, Some(1234));
        assert_eq!(u.week_resets_at, Some(5678));
    }

    #[test]
    fn parse_codex_usage_classifies_weekly_primary_by_duration() {
        let body = r#"{"rate_limit":{"primary_window":{"used_percent":7,"reset_at":1784508534,"limit_window_seconds":604800},"secondary_window":null}}"#;

        let usage = parse_codex_usage_response(body);

        assert_eq!(usage.five_hour_pct, None);
        assert_eq!(usage.five_hour_resets_at, None);
        assert_eq!(usage.week_pct, Some(7.0));
        assert_eq!(usage.week_resets_at, Some(1_784_508_534));
    }

    #[test]
    fn parse_codex_usage_missing_window_is_none() {
        let body = r#"{"rate_limit":{"primary_window":{"used_percent":10,"reset_at":0,"limit_window_seconds":0}}}"#;
        let u = parse_codex_usage_response(body);
        assert_eq!(u.five_hour_pct, Some(10.0));
        assert_eq!(u.five_hour_resets_at, Some(0));
        assert_eq!(u.week_pct, None);
        assert_eq!(u.week_resets_at, None);
    }

    #[test]
    fn parse_codex_usage_invalid_reset_is_none() {
        let body = r#"{"rate_limit":{"primary_window":{"used_percent":10,"reset_at":-1},"secondary_window":{"used_percent":20,"reset_at":"soon"}}}"#;
        let u = parse_codex_usage_response(body);
        assert_eq!(u.five_hour_pct, Some(10.0));
        assert_eq!(u.week_pct, Some(20.0));
        assert_eq!(u.five_hour_resets_at, None);
        assert_eq!(u.week_resets_at, None);
    }

    #[test]
    fn parse_codex_usage_garbage_is_all_none() {
        let u = parse_codex_usage_response("nope");
        assert_eq!(u.five_hour_pct, None);
        assert_eq!(u.week_pct, None);
    }

    // -- Codex context-window usage -----------------------------------------

    #[test]
    fn parse_token_count_uses_last_not_cumulative() {
        // `total_token_usage` (cumulative, 17M) precedes `last_token_usage` on
        // the line — the parser must read the latter's total_tokens, not the
        // former's.
        let line = r#"{"type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":16999447,"total_tokens":17065024},"last_token_usage":{"input_tokens":224752,"output_tokens":56,"total_tokens":224808},"model_context_window":258400}}}"#;
        let u = parse_token_count_line(line).unwrap();
        assert_eq!(u.used_tokens, 224_808);
        assert_eq!(u.limit_tokens, 258_400);
    }

    #[test]
    fn parse_token_count_non_token_line_is_none() {
        let line = r#"{"type":"event_msg","payload":{"type":"agent_message","message":"hi"}}"#;
        assert!(parse_token_count_line(line).is_none());
    }

    #[test]
    fn parse_token_count_zero_window_is_none() {
        let line = r#"{"type":"token_count","info":{"last_token_usage":{"total_tokens":10},"model_context_window":0}}"#;
        assert!(parse_token_count_line(line).is_none());
    }

    #[test]
    fn read_codex_session_usage_tails_last_token_count() {
        let dir = std::env::temp_dir().join(format!("muxdock_codex_usage_{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let path = dir.join("rollout.jsonl");
        let body = concat!(
            "{\"type\":\"session_meta\",\"payload\":{\"id\":\"x\"}}\n",
            "{\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"info\":{\"last_token_usage\":{\"total_tokens\":1000},\"model_context_window\":258400}}}\n",
            "{\"type\":\"event_msg\",\"payload\":{\"type\":\"agent_message\",\"message\":\"working\"}}\n",
            "{\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"info\":{\"total_token_usage\":{\"total_tokens\":9999999},\"last_token_usage\":{\"total_tokens\":2500},\"model_context_window\":258400}}}\n",
        );
        fs::write(&path, body).unwrap();
        let u = read_codex_session_usage(&path).unwrap();
        assert_eq!(u.used_tokens, 2500, "latest token_count wins");
        assert_eq!(u.limit_tokens, 258_400);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_codex_session_usage_no_token_count_is_none() {
        let dir =
            std::env::temp_dir().join(format!("muxdock_codex_usage_none_{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let path = dir.join("rollout.jsonl");
        fs::write(
            &path,
            "{\"type\":\"session_meta\",\"payload\":{\"id\":\"x\"}}\n",
        )
        .unwrap();
        assert!(read_codex_session_usage(&path).is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn codex_model_effort_tracks_the_composer_not_the_picker_or_history() {
        let parse = |rows: &[&str], cursor| {
            parse_codex_model_effort(
                &rows.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>(),
                cursor,
            )
        };
        let old = "• Model changed to gpt-6-astra high";
        for footer in [
            "  GPT-6.2 Sol medium · ~/sample",
            "GPT-6.2-Sol medium · Context 55% used",
            "Context 55% used · gpt-6.2-sol medium",
        ] {
            assert_eq!(
                parse(&[old, "› ", "", footer], 1),
                Some(("gpt-6.2-sol".into(), "medium".into()))
            );
        }
        assert_eq!(
            parse(&[old, "", "", "› ", "? for shortcuts"], 3),
            Some(("gpt-6-astra".into(), "high".into()))
        );
        assert_eq!(
            parse(
                &[
                    "• Model changed to gpt-6-sol xhigh for this session only",
                    "",
                    "› "
                ],
                2
            ),
            Some(("gpt-6-sol".into(), "xhigh".into()))
        );
        assert_eq!(
            parse(&[old, "later output", "› ", "? for shortcuts"], 2),
            None
        );
        assert_eq!(
            parse(
                &[
                    "› 1. GPT-6 Astra (current)",
                    "  2. GPT-6 Sol",
                    "enter select · esc back"
                ],
                0
            ),
            None
        );
        assert_eq!(
            parse(&["› GPT-6 Sol high", "GPT-6 Sol low", "? for shortcuts"], 1),
            None
        );
        assert_eq!(parse(&["› ", "GPT-6 Sol default · ~/sample"], 0), None);
        assert_eq!(parse(&["GPT-6 Sol low"], 0), None);
    }

    #[test]
    fn parse_codex_session_config_prefers_latest_settings_event() {
        let tail = concat!(
            "{\"type\":\"turn_context\",\"payload\":{\"model\":\"gpt-5.5\",\"effort\":\"high\"}}\n",
            "{\"type\":\"event_msg\",\"payload\":{\"type\":\"thread_settings_applied\",\"thread_settings\":{\"model\":\"gpt-5.6-sol\",\"reasoning_effort\":\"medium\"}}}\n",
        );

        let config = parse_codex_session_config_from_tail(tail).unwrap();

        assert_eq!(config.model.as_deref(), Some("gpt-5.6-sol"));
        assert_eq!(config.effort.as_deref(), Some("medium"));
    }

    #[test]
    fn codex_defaults_fill_model_effort_and_effective_window_before_rollout() {
        let dir =
            std::env::temp_dir().join(format!("muxdock_codex_defaults_{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        fs::write(
            dir.join("config.toml"),
            "model = \"gpt-5.6-sol\"\nmodel_reasoning_effort = \"medium\"\n",
        )
        .unwrap();
        fs::write(
            dir.join("models_cache.json"),
            r#"{"models":[{"slug":"gpt-5.6-sol","context_window":372000,"effective_context_window_percent":95}]}"#,
        )
        .unwrap();

        let defaults = read_codex_default_config(&dir);

        assert_eq!(defaults.model.as_deref(), Some("gpt-5.6-sol"));
        assert_eq!(defaults.effort.as_deref(), Some("medium"));
        assert_eq!(defaults.effective_context_window, Some(353_400));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn codex_defaults_honor_context_override_and_model_limits() {
        let dir = std::env::temp_dir().join(format!(
            "muxdock_codex_context_override_{}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("config.toml"),
            "model = \"gpt-6-astra\"\nmodel_context_window = 1_000_000\n",
        )
        .unwrap();

        for (cache, expected) in [
            (
                r#"{"models":[{"slug":"gpt-6-astra","context_window":272000,"max_context_window":872000,"effective_context_window_percent":95}]}"#,
                828_400,
            ),
            (
                r#"{"models":[{"slug":"gpt-6-astra","context_window":272000,"max_context_window":1050000,"effective_context_window_percent":95}]}"#,
                950_000,
            ),
            (
                r#"{"models":[{"slug":"gpt-6-astra","context_window":272000,"effective_context_window_percent":95}]}"#,
                950_000,
            ),
        ] {
            fs::write(dir.join("models_cache.json"), cache).unwrap();
            assert_eq!(
                read_codex_default_config(&dir).effective_context_window,
                Some(expected),
                "{cache}"
            );
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn codex_defaults_read_top_level_window_without_model_or_cache() {
        let dir = std::env::temp_dir().join(format!(
            "muxdock_codex_context_top_level_{}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("config.toml"),
            concat!(
                "\u{feff}model_context_window = 1_000_000 # user override\n",
                "[projects.example]\n",
                "model = \"different-model\"\n",
                "model_reasoning_effort = \"high\"\n",
                "model_context_window = 128_000\n",
            ),
        )
        .unwrap();

        let defaults = read_codex_default_config(&dir);

        assert_eq!(defaults.model, None);
        assert_eq!(defaults.effort, None);
        assert_eq!(defaults.effective_context_window, Some(1_000_000));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn codex_resolved_rollout_prefers_actual_usage_over_configured_window() {
        assert_eq!(
            codex_usage_for_resolved_rollout(None, Some(828_400)),
            SessionUsage {
                used_tokens: 0,
                limit_tokens: 828_400,
            }
        );
        let actual = SessionUsage {
            used_tokens: 45_200,
            limit_tokens: 258_400,
        };
        assert_eq!(
            codex_usage_for_resolved_rollout(Some(actual), Some(828_400)),
            actual
        );
        assert_eq!(
            codex_usage_for_resolved_rollout(None, None).limit_tokens,
            DEFAULT_CODEX_CONTEXT_WINDOW
        );
    }

    #[test]
    fn read_codex_usage_survives_window_landing_mid_utf8() {
        let dir =
            std::env::temp_dir().join(format!("muxdock_codex_usage_utf8_{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let path = dir.join("rollout.jsonl");
        let window = 512usize;
        let token_line = "{\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"info\":{\"last_token_usage\":{\"total_tokens\":45200},\"model_context_window\":258400}}}\n";
        let body = (0..3)
            .find_map(|extra| {
                let body = format!(
                    "{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"x\"}}}}\n{}{}\n{token_line}",
                    "界".repeat(400),
                    "x".repeat(extra)
                );
                let read_from = body.len().saturating_sub(window);
                (body.as_bytes()[read_from] & 0b1100_0000 == 0b1000_0000).then_some(body)
            })
            .expect("fixture should place the tail window inside a UTF-8 character");
        fs::write(&path, body).unwrap();

        let usage = scan_tail_for_codex_usage(&path, 512).unwrap();

        assert_eq!(usage.used_tokens, 45_200);
        assert_eq!(usage.limit_tokens, 258_400);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn find_session_file_by_id_matches_suffix() {
        let base = std::env::temp_dir().join(format!("muxdock_codex_find_{}", std::process::id()));
        let day = base.join("sessions").join("2026").join("06").join("07");
        let _ = fs::create_dir_all(&day);
        let id = "019ea093-f20b-7211-a7cd-f8933d417dc9";
        let name = format!("rollout-2026-06-07T13-35-11-{id}.jsonl");
        fs::write(day.join(&name), "{}\n").unwrap();
        fs::write(
            day.join("rollout-2026-06-07T10-00-00-other-uuid.jsonl"),
            "{}\n",
        )
        .unwrap();

        let got = find_session_file_by_id(&base, id).unwrap();
        assert_eq!(got.file_name().unwrap().to_str().unwrap(), name);
        assert!(find_session_file_by_id(&base, "missing").is_none());
        assert!(find_session_file_by_id(&base, "").is_none());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn resolve_exact_id_precedes_launch_filters() {
        let base = std::env::temp_dir().join(format!(
            "muxdock_codex_resolve_exact_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        let exact = write_rollout(
            &base,
            "exact-session",
            "2026-06-10T10:00:00.000Z",
            "/home/u/proj",
        );
        write_rollout(
            &base,
            "newer-session",
            "2026-06-14T12:05:00.000Z",
            "/home/u/proj",
        );
        let baseline = BTreeSet::new();
        let launch = parse_iso_ts("2026-06-14T12:00:00.000Z").unwrap();

        let candidate =
            resolve_session_rollout(&base, "exact-session", "/home/u/proj", launch, &baseline)
                .unwrap();

        assert_eq!(candidate.session_id, "exact-session");
        assert_eq!(candidate.path, exact);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn resolve_fresh_rollout_excludes_baseline_old_and_wrong_cwd() {
        let base = std::env::temp_dir().join(format!(
            "muxdock_codex_resolve_fresh_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        let baseline_id = "019ec0ee-447a-7821-94e1-d611caed8ec7";
        write_rollout(
            &base,
            baseline_id,
            "2026-06-14T11:50:00.000Z",
            "/home/u/proj",
        );
        let baseline = snapshot_rollout_ids(&base);
        assert!(baseline.contains(baseline_id));
        write_rollout(
            &base,
            "prelaunch-session",
            "2026-06-14T11:59:00.000Z",
            "/home/u/proj",
        );
        write_rollout(
            &base,
            "wrong-cwd",
            "2026-06-14T12:10:00.000Z",
            "/home/u/other",
        );
        write_rollout(
            &base,
            "first-candidate",
            "2026-06-14T12:01:00.000Z",
            "/home/u/proj",
        );
        let newest = write_rollout(
            &base,
            "newest-candidate",
            "2026-06-14T12:02:00.000Z",
            "/home/u/proj",
        );
        let launch = parse_iso_ts("2026-06-14T12:00:00.000Z").unwrap();

        let candidate =
            resolve_session_rollout(&base, "", "/home/u/proj", launch, &baseline).unwrap();

        assert_eq!(candidate.session_id, "newest-candidate");
        assert_eq!(candidate.path, newest);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn resolve_fresh_rollout_rejects_a_recent_prelaunch_filename_baseline() {
        let base = std::env::temp_dir().join(format!(
            "muxdock_codex_resolve_filename_baseline_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        let baseline_id = "019ec0ee-447a-7821-94e1-d611caed8ec7";
        write_rollout(
            &base,
            baseline_id,
            "2026-06-14T11:59:59.000Z",
            "/home/u/proj",
        );
        let baseline = snapshot_rollout_ids(&base);
        let launch = parse_iso_ts("2026-06-14T12:00:00.000Z").unwrap();

        assert!(resolve_session_rollout(&base, "", "/home/u/proj", launch, &baseline).is_none());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn resolve_fresh_rollout_skips_newer_subagent_for_main_session() {
        let base = std::env::temp_dir().join(format!(
            "muxdock_codex_resolve_subagent_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        let main = write_rollout_with_source(
            &base,
            "main-session",
            "2026-06-14T12:01:00.000Z",
            "/home/u/proj",
            "user",
            None,
        );
        write_rollout_with_source(
            &base,
            "subagent-session",
            "2026-06-14T12:02:00.000Z",
            "/home/u/proj",
            "subagent",
            Some("main-session"),
        );
        let launch = parse_iso_ts("2026-06-14T12:00:00.000Z").unwrap();

        let candidate =
            resolve_session_rollout(&base, "", "/home/u/proj", launch, &BTreeSet::new()).unwrap();

        assert_eq!(candidate.session_id, "main-session");
        assert_eq!(candidate.path, main);
        let _ = fs::remove_dir_all(&base);
    }

    fn set_mtime(path: &Path, at: SystemTime) {
        fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(at)
            .unwrap();
    }

    fn write_thread_lock(base: &Path, id: &str) {
        let locks = base.join("thread-writer-locks");
        fs::create_dir_all(&locks).unwrap();
        fs::write(locks.join(format!("{id}.lock")), "").unwrap();
    }

    #[test]
    fn resumed_rollout_follows_a_thread_lock_taken_after_the_gesture() {
        let base =
            std::env::temp_dir().join(format!("muxdock_codex_resume_lock_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let resumed = write_rollout(
            &base,
            "resumed-thread",
            "2026-06-10T10:00:00.000Z",
            "/home/u/elsewhere",
        );
        write_rollout(
            &base,
            "current-thread",
            "2026-06-14T10:00:00.000Z",
            "/home/u/proj",
        );
        write_rollout_with_source(
            &base,
            "old-child",
            "2026-06-10T10:00:01.000Z",
            "/home/u/elsewhere",
            "subagent",
            Some("resumed-thread"),
        );
        let since = SystemTime::now()
            .checked_sub(Duration::from_millis(50))
            .unwrap();
        let mut excluded = BTreeSet::new();
        excluded.insert("current-thread".to_string());
        assert!(
            resolve_resumed_rollout(&base, "/home/u/proj", since, &excluded).is_none(),
            "a gesture alone (picker opened or cancelled) must not rebind"
        );

        // Resuming a parent also loads its children; only the main thread
        // qualifies, and the current thread's lock is never a switch target.
        write_thread_lock(&base, "current-thread");
        write_thread_lock(&base, "old-child");
        write_thread_lock(&base, "resumed-thread");
        fs::write(
            base.join("thread-writer-locks").join(".coordination.lock"),
            "",
        )
        .unwrap();

        let candidate = resolve_resumed_rollout(&base, "/home/u/proj", since, &excluded).unwrap();
        assert_eq!(candidate.session_id, "resumed-thread");
        assert_eq!(candidate.path, resumed);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn resumed_rollout_ignores_locks_of_new_or_claimed_threads() {
        let base = std::env::temp_dir().join(format!(
            "muxdock_codex_resume_claimed_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        write_rollout(
            &base,
            "other-tab-thread",
            "2026-06-10T10:00:00.000Z",
            "/home/u/proj",
        );
        let since = SystemTime::now()
            .checked_sub(Duration::from_millis(50))
            .unwrap();
        write_rollout(
            &base,
            "brand-new-thread",
            "2999-01-01T00:00:00.000Z",
            "/home/u/proj",
        );
        write_thread_lock(&base, "other-tab-thread");
        write_thread_lock(&base, "brand-new-thread");
        write_thread_lock(&base, "thread-without-rollout");
        let mut excluded = BTreeSet::new();
        excluded.insert("other-tab-thread".to_string());

        assert!(resolve_resumed_rollout(&base, "/home/u/proj", since, &excluded).is_none());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn resumed_rollout_falls_back_to_a_same_cwd_rollout_written_after_the_gesture() {
        let base = std::env::temp_dir().join(format!(
            "muxdock_codex_resume_growth_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        let since = SystemTime::now()
            .checked_sub(Duration::from_secs(60))
            .unwrap();
        let before = since.checked_sub(Duration::from_secs(60)).unwrap();
        let after = since.checked_add(Duration::from_secs(5)).unwrap();
        let idle = write_rollout(
            &base,
            "idle-thread",
            "2026-06-10T10:00:00.000Z",
            "/home/u/proj",
        );
        set_mtime(&idle, before);
        let other_cwd = write_rollout(
            &base,
            "other-cwd-thread",
            "2026-06-10T10:00:00.000Z",
            "/home/u/other",
        );
        set_mtime(&other_cwd, after);
        let current = write_rollout(
            &base,
            "current-thread",
            "2026-06-11T10:00:00.000Z",
            "/home/u/proj",
        );
        set_mtime(&current, after);
        let resumed = write_rollout(
            &base,
            "still-loaded-thread",
            "2026-06-09T10:00:00.000Z",
            "/home/u/proj",
        );
        set_mtime(&resumed, before);
        let mut excluded = BTreeSet::new();
        excluded.insert("current-thread".to_string());
        assert!(resolve_resumed_rollout(&base, "/home/u/proj", since, &excluded).is_none());

        // The thread was still loaded, so no lock appears; its first prompt
        // after the switch is what reveals it.
        set_mtime(&resumed, after);

        let candidate = resolve_resumed_rollout(&base, "/home/u/proj", since, &excluded).unwrap();
        assert_eq!(candidate.session_id, "still-loaded-thread");
        let _ = fs::remove_dir_all(&base);
    }

    fn meta_head(id: &str, timestamp: &str, cwd: &str, source: &str) -> String {
        format!(
            "{{\"timestamp\":\"{timestamp}\",\"type\":\"session_meta\",\"payload\":{{\"id\":\"{id}\",\"timestamp\":\"{timestamp}\",\"cwd\":\"{cwd}\",{source},\"base_instructions\":{{\"text\":\"cut here"
        )
    }

    #[test]
    fn remote_resume_pick_prefers_a_fresh_lock_and_skips_children_and_new_threads() {
        let since = parse_iso_ts("2026-11-26T10:54:00.000Z").unwrap();
        let mut excluded = BTreeSet::new();
        excluded.insert("current".to_string());
        let child = meta_head(
            "child",
            "2026-11-20T00:00:00.000Z",
            "/git/p",
            "\"source\":{\"subagent\":{\"thread_spawn\":{\"parent_thread_id\":\"resumed\"",
        );
        let fresh = meta_head(
            "fresh",
            "2026-11-26T10:54:30.000Z",
            "/git/p",
            "\"thread_source\":\"user\"",
        );
        let current = meta_head(
            "current",
            "2026-11-25T00:00:00.000Z",
            "/git/p",
            "\"thread_source\":\"user\"",
        );
        let resumed = meta_head(
            "resumed",
            "2026-11-23T13:29:06.150Z",
            "/git/other",
            "\"thread_source\":\"user\"",
        );

        assert_eq!(
            pick_resumed_thread_from_heads(
                [
                    child.as_str(),
                    fresh.as_str(),
                    current.as_str(),
                    resumed.as_str()
                ],
                [current.as_str()],
                "/git/p",
                since,
                &excluded,
            ),
            Some("resumed".to_string())
        );
        assert_eq!(
            pick_resumed_thread_from_heads(
                [child.as_str(), fresh.as_str(), current.as_str()],
                [current.as_str(), fresh.as_str()],
                "/git/p",
                since,
                &excluded,
            ),
            None
        );
    }

    #[test]
    fn remote_resume_pick_falls_back_to_a_same_cwd_rollout_written_since() {
        let since = parse_iso_ts("2026-11-26T10:54:00.000Z").unwrap();
        let other_cwd = meta_head(
            "other-cwd",
            "2026-11-20T00:00:00.000Z",
            "/git/other",
            "\"thread_source\":\"user\"",
        );
        let resumed = meta_head(
            "still-loaded",
            "2026-11-21T00:00:00.000Z",
            "/git/p",
            "\"thread_source\":\"user\"",
        );

        assert_eq!(
            pick_resumed_thread_from_heads(
                std::iter::empty(),
                ["", other_cwd.as_str(), resumed.as_str()],
                "/git/p",
                since,
                &BTreeSet::new(),
            ),
            Some("still-loaded".to_string())
        );
    }

    #[test]
    fn resolve_exact_id_can_return_subagent_rollout() {
        let base = std::env::temp_dir().join(format!(
            "muxdock_codex_resolve_exact_subagent_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        let subagent = write_rollout_with_source(
            &base,
            "subagent-session",
            "2026-06-14T12:02:00.000Z",
            "/home/u/proj",
            "subagent",
            Some("main-session"),
        );
        let launch = parse_iso_ts("2026-06-14T12:00:00.000Z").unwrap();

        let candidate = resolve_session_rollout(
            &base,
            "subagent-session",
            "/home/u/proj",
            launch,
            &BTreeSet::new(),
        )
        .unwrap();

        assert_eq!(candidate.session_id, "subagent-session");
        assert_eq!(candidate.path, subagent);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn current_structured_child_source_is_parsed_and_not_main() {
        let line = r#"{"timestamp":"2026-08-04T01:00:00Z","type":"session_meta","payload":{"id":"child-id","timestamp":"2026-08-04T01:00:00Z","cwd":"D:\\git\\muxdock","source":{"subagent":{"thread_spawn":{"parent_thread_id":"parent-id","depth":2,"agent_path":"/root/tests","agent_nickname":"Lagrange","agent_role":"explorer"}}}}}"#;
        let (source, child) = parse_codex_source_meta(line);
        assert_eq!(source.as_deref(), Some("subagent"));
        assert_eq!(
            child,
            Some(CodexChildMeta {
                parent_thread_id: "parent-id".into(),
                depth: 2,
                agent_path: Some("/root/tests".into()),
                agent_nickname: Some("Lagrange".into()),
                agent_role: Some("explorer".into()),
            })
        );
        let candidate = CodexRolloutCandidate {
            session_id: "child-id".into(),
            path: PathBuf::new(),
            size_bytes: 0,
            started_at: UNIX_EPOCH,
            thread_source: source,
            child,
        };
        assert!(!is_main_codex_rollout(&candidate));

        let guardian = r#"{"type":"session_meta","payload":{"id":"guard","source":{"subagent":{"other":"guardian"}}}}"#;
        let (source, child) = parse_codex_source_meta(guardian);
        assert_eq!(source.as_deref(), Some("subagent"));
        assert_eq!(child, None);
    }

    #[test]
    fn child_record_lifecycle_last_event_wins() {
        use crate::agent_dock::ChildAgentStatus;

        let record = concat!(
            r#"{"timestamp":"2026-08-04T01:00:00Z","type":"session_meta","payload":{"id":"child-id","timestamp":"2026-08-04T01:00:00Z","cwd":"D:\\git\\muxdock","source":{"subagent":{"thread_spawn":{"parent_thread_id":"parent-id","depth":1,"agent_path":"/root/run_tests","agent_nickname":"Lagrange","agent_role":"worker"}}}}}"#,
            "\n",
            r#"{"timestamp":"2026-08-04T01:00:01Z","type":"event_msg","payload":{"type":"task_started"}}"#,
            "\n",
            r#"{"timestamp":"2026-08-04T01:00:02Z","type":"event_msg","payload":{"type":"task_complete"}}"#,
            "\n",
            r#"{"timestamp":"2026-08-04T01:00:03Z","type":"event_msg","payload":{"type":"task_started"}}"#,
            "\n",
            r#"{"timestamp":"2026-08-04T01:00:04Z","type":"response_item","payload":{"type":"function_call","name":"shell_command","arguments":"{\"command\":\"cargo test\"}"}}"#,
        );
        let child = parse_codex_child_record(record).unwrap();
        assert_eq!(child.name, "Lagrange");
        assert_eq!(child.role.as_deref(), Some("worker"));
        assert_eq!(child.status, ChildAgentStatus::Running);
        assert_eq!(child.action.as_deref(), Some("Run · cargo test"));
    }

    #[test]
    fn local_child_discovery_joins_only_matching_parent() {
        use crate::agent_dock::ChildAgentStatus;
        use std::io::Write as _;

        let base = std::env::temp_dir().join(format!(
            "muxdock_codex_child_discovery_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        let matching = write_rollout_with_source(
            &base,
            "matching-child",
            "2026-08-04T01:00:00.000Z",
            "D:/git/muxdock",
            "subagent",
            Some("parent-id"),
        );
        let _other = write_rollout_with_source(
            &base,
            "other-child",
            "2026-08-04T01:00:01.000Z",
            "D:/git/muxdock",
            "subagent",
            Some("other-parent"),
        );
        let _running = write_rollout_with_source(
            &base,
            "running-child",
            "2026-08-04T01:00:03.000Z",
            "D:/git/muxdock",
            "subagent",
            Some("parent-id"),
        );
        fs::OpenOptions::new()
            .append(true)
            .open(&matching)
            .unwrap()
            .write_all(
                b"{\"timestamp\":\"2026-08-04T01:00:02Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"task_complete\"}}\n",
            )
            .unwrap();

        let children = read_codex_child_agents(&base, "parent-id");
        assert_eq!(children.len(), 2);
        assert_eq!(children[0].id, "running-child");
        assert_eq!(children[0].status, ChildAgentStatus::Running);
        assert!(children.iter().any(|child| {
            child.id == "matching-child" && child.status == ChildAgentStatus::Completed
        }));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn read_codex_token_from_dir() {
        let dir = std::env::temp_dir().join(format!("muxdock_codex_auth_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("auth.json"),
            r#"{"tokens":{"access_token":"at-xyz","account_id":"acc-1"}}"#,
        )
        .unwrap();
        let c = read_codex_token_from(&dir).unwrap();
        assert_eq!(c.access_token, "at-xyz");
        assert_eq!(c.account_id.as_deref(), Some("acc-1"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn collect_jsonl_empty_dir() {
        let tmp = std::env::temp_dir().join("muxdock_test_codex_empty");
        let _ = fs::create_dir_all(&tmp);
        let mut files = Vec::new();
        collect_jsonl_files(&tmp, &mut files);
        assert!(files.is_empty());
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn parse_cwd_from_2026_session_meta() {
        // First line of a 0.131+ rollout file. Note JSON-escaped backslashes
        // in the Windows path: the on-disk bytes are `D:\\git\\muxdock`.
        let line = r#"{"timestamp":"2026-05-28T15:45:11.915Z","type":"session_meta","payload":{"id":"019e6f1c","timestamp":"2026-05-28T15:03:25.347Z","cwd":"D:\\git\\muxdock","originator":"codex-tui"}}"#;
        assert_eq!(
            parse_cwd_from_meta_line(line),
            Some(r"D:\git\muxdock".into())
        );
    }

    #[test]
    fn parse_cwd_unescapes_without_corrupting_n() {
        // `\node` must NOT become a newline. Sequential `.replace("\\n")`
        // would corrupt this; a single unescape pass must not.
        let line = r#"{"type":"session_meta","payload":{"cwd":"D:\\node\\app"}}"#;
        assert_eq!(parse_cwd_from_meta_line(line), Some(r"D:\node\app".into()));
    }

    #[test]
    fn session_cwd_reads_2026_format() {
        let dir = std::env::temp_dir().join(format!("muxdock_codex_cwd_{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let path = dir.join("rollout.jsonl");
        fs::write(
            &path,
            "{\"timestamp\":\"2026-05-28T15:45:11.915Z\",\"type\":\"session_meta\",\"payload\":{\"id\":\"x\",\"timestamp\":\"2026-05-28T15:03:25.347Z\",\"cwd\":\"D:\\\\git\\\\muxdock\"}}\n",
        )
        .unwrap();
        assert_eq!(session_cwd(&path), Some(r"D:\git\muxdock".into()));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn session_cwd_reads_2025_environment_context() {
        let dir = std::env::temp_dir().join(format!("muxdock_codex_cwd25_{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let path = dir.join("rollout.jsonl");
        fs::write(
            &path,
            concat!(
                "{\"id\":\"7eb96288\",\"timestamp\":\"2025-09-08T03:09:48.091Z\",\"instructions\":null}\n",
                "{\"record_type\":\"state\"}\n",
                "{\"type\":\"message\",\"role\":\"user\",\"content\":[{\"type\":\"input_text\",\"text\":\"<environment_context>\\n  <cwd>D:\\\\install</cwd>\\n  <approval_policy>on-request</approval_policy>\\n</environment_context>\"}]}\n",
            ),
        )
        .unwrap();
        assert_eq!(session_cwd(&path), Some(r"D:\install".into()));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn list_sessions_filters_by_project_cwd() {
        let base =
            std::env::temp_dir().join(format!("muxdock_codex_filter_{}", std::process::id()));
        let sessions = base.join("sessions").join("2026").join("05").join("28");
        let _ = fs::create_dir_all(&sessions);

        let mk = |name: &str, cwd_json: &str| {
            fs::write(
                sessions.join(name),
                format!(
                    "{{\"timestamp\":\"2026-05-28T15:45:11.915Z\",\"type\":\"session_meta\",\"payload\":{{\"id\":\"{name}\",\"timestamp\":\"2026-05-28T15:03:25.347Z\",\"cwd\":\"{cwd_json}\"}}}}\n"
                ),
            )
            .unwrap();
        };
        mk("a.jsonl", "D:\\\\git\\\\muxdock");
        mk("b.jsonl", "D:\\\\other\\\\repo");
        mk("c.jsonl", "D:/git/muxdock"); // forward-slash variant of the same project

        let reader = CodexReader::with_base_dir(base.clone());
        let got = reader.list_sessions(r"D:\git\muxdock").unwrap();
        let ids: std::collections::HashSet<_> = got.iter().map(|s| s.id.as_str()).collect();

        assert_eq!(got.len(), 2, "only muxdock sessions should match");
        assert!(ids.contains("a.jsonl"));
        assert!(ids.contains("c.jsonl"));
        assert!(!ids.contains("b.jsonl"));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn session_title_reads_modern_user_message_and_ignores_assistant_text() {
        let dir =
            std::env::temp_dir().join(format!("muxdock_codex_modern_title_{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let path = dir.join("rollout.jsonl");
        fs::write(
            &path,
            concat!(
                r#"{"timestamp":"2026-09-03T06:29:33.458Z","type":"session_meta","payload":{"id":"session-a","timestamp":"2026-09-03T06:29:02.390Z","cwd":"D:\\git\\muxdock"}}"#,
                "\n",
                r#"{"timestamp":"2026-09-03T06:30:00Z","type":"event_msg","payload":{"type":"user_message","message":"set USERSPACE1 for this schema"}}"#,
                "\n",
                r#"{"timestamp":"2026-09-03T06:30:01Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"assistant text must not win"}]}}"#,
                "\n",
            ),
        )
        .unwrap();

        let entry = CodexReader::read_session_file(&path).unwrap();
        assert_eq!(entry.title, "set USERSPACE1 for this schema");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn session_title_supports_legacy_user_text_but_rejects_assistant_text() {
        assert_eq!(
            user_title_from_line(r#"{"role":"user","text":"legacy prompt"}"#).as_deref(),
            Some("legacy prompt")
        );
        assert_eq!(
            user_title_from_line(r#"{"role":"assistant","text":"assistant answer"}"#),
            None
        );
    }

    #[test]
    fn session_title_tail_tolerates_a_mid_utf8_seek_boundary() {
        let dir =
            std::env::temp_dir().join(format!("muxdock_codex_utf8_title_{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let path = dir.join("rollout.jsonl");
        let user_line =
            r#"{"type":"event_msg","payload":{"type":"user_message","message":"边界后的 prompt"}}"#;
        let suffix = format!("\n{user_line}\n");
        let target_len = 65_537usize;
        assert!(suffix.len() < target_len);
        let padding_len = target_len - suffix.len();
        let mut fixture = "界".repeat(padding_len / "界".len());
        while fixture.len() < padding_len {
            fixture.push('x');
        }
        fixture.push_str(&suffix);
        assert_eq!(fixture.len(), target_len);
        fs::write(&path, fixture).unwrap();

        assert_eq!(
            read_last_user_message(&path).as_deref(),
            Some("边界后的 prompt")
        );
        let _ = fs::remove_dir_all(dir);
    }

    // -- Codex activity (task + action) -------------------------------------

    #[test]
    fn parse_codex_last_task_picks_latest_real_prompt() {
        let tail = concat!(
            r#"{"type":"event_msg","payload":{"type":"user_message","message":"first prompt","images":[]}}"#,
            "\n",
            r#"not json, ignored"#,
            "\n",
            r#"{"type":"event_msg","payload":{"type":"user_message","message":"/clear"}}"#,
            "\n",
            r#"{"type":"event_msg","payload":{"type":"agent_message","message":"working on it"}}"#,
            "\n",
            r#"{"type":"event_msg","payload":{"type":"user_message","message":"检查一下当前改动"}}"#,
            "\n",
        );
        assert_eq!(
            parse_codex_last_task(tail).as_deref(),
            Some("检查一下当前改动")
        );
    }

    #[test]
    fn parse_codex_last_task_none_when_only_commands() {
        let tail = r#"{"type":"event_msg","payload":{"type":"user_message","message":"/status"}}"#;
        assert_eq!(parse_codex_last_task(tail), None);
    }

    #[test]
    fn parse_codex_thread_name_index_uses_latest_matching_entry() {
        let index = concat!(
            r#"{"id":"thread-1","thread_name":"old name","updated_at":"2026-10-05T12:00:00Z"}"#,
            "\n",
            r#"{"id":"other","thread_name":"unrelated","updated_at":"2026-10-05T12:01:00Z"}"#,
            "\n",
            r#"{"id":"thread-1","thread_name":"当前线程名称","updated_at":"2026-10-05T12:02:00Z"}"#,
            "\n",
        );
        assert_eq!(
            parse_codex_thread_name_index(index, "thread-1").as_deref(),
            Some("当前线程名称")
        );
        assert_eq!(parse_codex_thread_name_index(index, "missing"), None);
    }

    #[test]
    fn parse_codex_last_action_shell_command() {
        let tail = r#"{"timestamp":"t","type":"response_item","payload":{"type":"function_call","name":"shell_command","arguments":"{\"command\":\"cargo build --workspace\",\"workdir\":\"d:\\\\git\\\\muxdock\"}","call_id":"c1"}}"#;
        assert_eq!(
            parse_codex_last_action(tail).as_deref(),
            Some("Run · cargo build --workspace")
        );
    }

    #[test]
    fn parse_codex_first_task_returns_first_prompt() {
        // Head-window fallback: the first user_message wins (a partial trailing
        // line is ignored).
        let head = concat!(
            r#"{"type":"session_meta","payload":{"id":"x"}}"#,
            "\n",
            r#"{"type":"event_msg","payload":{"type":"user_message","message":"总结一下工程现状"}}"#,
            "\n",
            r#"{"type":"event_msg","payload":{"type":"user_message","message":"second"}}"#,
        );
        assert_eq!(
            parse_codex_first_task(head).as_deref(),
            Some("总结一下工程现状")
        );
        assert_eq!(
            parse_codex_first_task(
                r#"{"type":"event_msg","payload":{"type":"user_message","message":"/clear"}}"#
            ),
            None
        );
    }

    /// A current-shape prompt record (`item_completed` / `UserMessage`), as
    /// Codex 0.131+ writes it.
    fn user_message_item(parts: &serde_json::Value) -> String {
        serde_json::json!({
            "timestamp": "2026-11-05T16:00:32.751Z",
            "type": "event_msg",
            "payload": {
                "type": "item_completed",
                "thread_id": "thread",
                "turn_id": "turn",
                "item": {"type": "UserMessage", "id": "item", "content": parts},
                "started_at_ms": 1,
                "completed_at_ms": 2
            }
        })
        .to_string()
    }

    fn user_message_text(text: &str) -> String {
        user_message_item(&serde_json::json!([
            {"type": "text", "text": text, "text_elements": []}
        ]))
    }

    /// Filler that pushes earlier records out of a fixed tail window.
    fn tool_output_line(bytes: usize) -> String {
        serde_json::json!({
            "type": "response_item",
            "payload": {"type": "function_call_output", "call_id": "c", "output": "x".repeat(bytes)}
        })
        .to_string()
    }

    #[test]
    fn current_user_message_items_are_tasks_and_prompts() {
        let rollout = [
            r#"{"type":"event_msg","payload":{"type":"user_message","message":"legacy prompt"}}"#
                .to_string(),
            // The typed text is echoed in a user-role response item; only the
            // event record may count, or the prompt would appear twice.
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"检查一下当前改动"}]}}"#
                .to_string(),
            user_message_text("检查一下当前改动"),
            user_message_text("/goal"),
            r#"{"type":"event_msg","payload":{"type":"item_completed","item":{"type":"AgentMessage","content":[{"type":"text","text":"done"}]}}}"#
                .to_string(),
        ]
        .join("\n");

        assert_eq!(
            parse_codex_last_task(&rollout).as_deref(),
            Some("检查一下当前改动")
        );
        assert_eq!(
            parse_codex_first_task(&rollout).as_deref(),
            Some("legacy prompt")
        );
        assert_eq!(
            parse_user_prompts(&rollout)
                .into_iter()
                .map(|prompt| prompt.text)
                .collect::<Vec<_>>(),
            vec!["legacy prompt".to_string(), "检查一下当前改动".to_string()]
        );
    }

    #[test]
    fn user_message_item_skips_images_and_unwraps_question_reply() {
        let with_image = user_message_item(&serde_json::json!([
            {"type": "local_image", "path": "/tmp/shot.png"},
            {"type": "text", "text": "[Image #1] 这个按钮错位了", "text_elements": []}
        ]));
        let reply = user_message_text(
            "<send_user_message_question_reply>用方案 B</send_user_message_question_reply>",
        );
        let image_only = user_message_item(&serde_json::json!([
            {"type": "local_image", "path": "/tmp/shot.png"}
        ]));

        assert_eq!(
            parse_codex_last_task(&with_image).as_deref(),
            Some("[Image #1] 这个按钮错位了")
        );
        assert_eq!(
            parse_user_prompts(&reply)
                .into_iter()
                .map(|prompt| prompt.text)
                .collect::<Vec<_>>(),
            vec!["用方案 B".to_string()]
        );
        assert_eq!(parse_codex_last_task(&image_only), None);
    }

    #[test]
    fn read_codex_last_task_finds_prompt_beyond_the_tail_window() {
        let dir =
            std::env::temp_dir().join(format!("muxdock_codex_last_task_{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("rollout.jsonl");
        let mut lines = vec![
            r#"{"type":"session_meta","payload":{"id":"s","cwd":"/tmp"}}"#.to_string(),
            user_message_text("第一个任务"),
            r#"{"type":"turn_context","payload":{"model":"gpt-6-astra","effort":"high"}}"#.to_string(),
            user_message_text("长任务：继续检查"),
            r#"{"type":"event_msg","payload":{"type":"thread_settings_applied","thread_settings":{"model":"gpt-6-sol","reasoning_effort":"medium"}}}"#.to_string(),
        ];
        // ~300 KB of tool output after the prompt: a 64 KB tail cannot see it.
        lines.extend((0..300).map(|_| tool_output_line(1000)));
        lines.push(
            r#"{"type":"response_item","payload":{"type":"function_call","name":"exec_command","arguments":"{\"cmd\":\"cargo test\"}"}}"#
                .to_string(),
        );
        fs::write(&path, lines.join("\n") + "\n").unwrap();

        assert_eq!(
            parse_codex_last_task(&read_tail(&path, 65_536).unwrap()),
            None
        );
        assert_eq!(
            read_codex_last_task(&path).as_deref(),
            Some("长任务：继续检查")
        );
        let (activity, config) = read_codex_activity_and_config(&path);
        assert_eq!(config, read_codex_session_config(&path));
        let config = config.unwrap();
        assert_eq!(config.model.as_deref(), Some("gpt-6-sol"));
        assert_eq!(config.effort.as_deref(), Some("medium"));
        let activity = activity.unwrap();
        assert_eq!(activity.task.as_deref(), Some("长任务：继续检查"));
        assert_eq!(activity.action.as_deref(), Some("Run · cargo test"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn scan_last_task_reassembles_lines_across_chunks_and_honours_cap() {
        let dir =
            std::env::temp_dir().join(format!("muxdock_codex_scan_chunks_{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("rollout.jsonl");
        let body = [
            user_message_text("较早的任务"),
            user_message_text("最新的任务：检查多字节字符"),
            user_message_text("/status"),
            tool_output_line(200),
        ]
        .join("\n");
        fs::write(&path, &body).unwrap();

        // Chunks far smaller than a record, and not aligned to UTF-8, must
        // still reassemble whole lines.
        for chunk_len in [1, 7, 64, 4096] {
            assert_eq!(
                scan_last_task(&path, u64::MAX, chunk_len).as_deref(),
                Some("最新的任务：检查多字节字符"),
                "chunk_len {chunk_len}"
            );
        }
        // A cap that stops inside the filler finds nothing: the partial record
        // at the cap boundary is never parsed.
        assert_eq!(scan_last_task(&path, 150, 64), None);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn codex_action_collapses_multiline_command() {
        // A heredoc command with newlines renders on the single card line. The
        // newline is `\\n` on disk (escaped once for the inner `arguments` JSON
        // string, once for the outer line) so it survives the outer parse as a
        // real newline in `cmd`, which the whitespace collapse then flattens.
        let tail = r#"{"type":"response_item","payload":{"type":"function_call","name":"exec_command","arguments":"{\"cmd\":\"python3 - <<'PY'\\nimport json\\nPY\"}"}}"#;
        let got = parse_codex_last_action(tail).unwrap();
        assert!(!got.contains('\n'), "action must be single-line: {got:?}");
        assert!(got.starts_with("Run · python3"), "got: {got}");
    }

    #[test]
    fn parse_codex_last_action_exec_command_newer_shape() {
        // Newer remote Codex renames the shell tool to `exec_command` with a
        // `cmd` arg (verified live on nova). It must still read as "Run · <cmd>".
        let tail = r#"{"type":"response_item","payload":{"type":"function_call","name":"exec_command","arguments":"{\"cmd\":\"git status\",\"workdir\":\"/git/kestrelgen\"}","call_id":"c"}}"#;
        assert_eq!(
            parse_codex_last_action(tail).as_deref(),
            Some("Run · git status")
        );
    }

    #[test]
    fn parse_codex_last_action_update_plan_shows_in_progress_step() {
        let tail = r#"{"type":"response_item","payload":{"type":"function_call","name":"update_plan","arguments":"{\"plan\":[{\"step\":\"done step\",\"status\":\"completed\"},{\"step\":\"current step\",\"status\":\"in_progress\"}]}","call_id":"c2"}}"#;
        assert_eq!(
            parse_codex_last_action(tail).as_deref(),
            Some("Plan · current step")
        );
    }

    #[test]
    fn parse_codex_last_action_picks_last_call() {
        let tail = concat!(
            r#"{"type":"response_item","payload":{"type":"function_call","name":"shell_command","arguments":"{\"command\":\"ls\"}"}}"#,
            "\n",
            r#"{"type":"response_item","payload":{"type":"function_call","name":"view_image","arguments":"{\"path\":\"/tmp/shot.png\"}"}}"#,
        );
        assert_eq!(
            parse_codex_last_action(tail).as_deref(),
            Some("View · shot.png")
        );
    }

    #[test]
    fn parse_codex_last_action_long_command_is_clipped() {
        let tail = r#"{"type":"response_item","payload":{"type":"function_call","name":"shell_command","arguments":"{\"command\":\"this is a very long command line that exceeds the clip limit\"}"}}"#;
        let got = parse_codex_last_action(tail).unwrap();
        assert!(got.starts_with("Run · "), "got: {got}");
        assert!(got.ends_with('\u{2026}'), "expected ellipsis, got: {got}");
    }

    /// A code-mode `exec` call, as current Codex writes it.
    fn code_mode_exec(js: &str) -> String {
        serde_json::json!({
            "type": "response_item",
            "payload": {
                "type": "custom_tool_call",
                "id": "ctc",
                "call_id": "c",
                "name": "exec",
                "input": js,
                "status": "completed"
            }
        })
        .to_string()
    }

    #[test]
    fn code_mode_exec_shows_the_inner_tool_call() {
        let cases = [
            (
                r#"const r = await tools.exec_command({cmd:"rg -n \"zoom|wheel\" crates",workdir:"D:\\git\\muxdock"}); text(r.output);"#,
                r#"Run · rg -n "zoom|wheel" crates"#,
            ),
            (
                "const r = await tools.exec_command({\n  \"cmd\": \"cargo test -p muxdock-core\",\n  \"workdir\": \"/x\"\n});",
                "Run · cargo test -p muxdock-core",
            ),
            // A poll is skipped in favour of the snippet's real command.
            (
                "text(await tools.write_stdin({session_id:47393,chars:\"\",yield_time_ms:1000}));\ntext(await tools.exec_command({cmd:\"sed -n '1,20p' a.py\"}));",
                "Run · sed -n '1,20p' a.py",
            ),
            (
                "const r = await Promise.allSettled([\n  tools.exec_command({cmd:\"git status --short\"}),\n  tools.exec_command({cmd:\"git log -1\"}),\n]);",
                "Run · git status --short",
            ),
            // An apostrophe in a comment must not open a string literal.
            (
                "// don't page the output\nconst r = await tools.exec_command({cmd:'ls -la /tmp'});",
                "Run · ls -la /tmp",
            ),
            (
                r#"const patch = "*** Begin Patch\n*** Update File: D:\\git\\muxdock\\crates\\muxdock-ui\\src\\terminal_state.rs\n@@\n-old\n+new\n*** End Patch";
text(await tools.apply_patch(patch));"#,
                "Edit · terminal_state.rs",
            ),
            // A patch assembled without a recognizable tool call still names its file.
            (
                "const patch = [\n\"*** Begin Patch\",\n\"*** Add File: docs/ADR/ADR-0300-x.md\",\n\"+# x\",\n\"*** End Patch\"].join(\"\\n\");\nawait apply(patch);",
                "Edit · ADR-0300-x.md",
            ),
            (
                r#"await tools.view_image({path:"/tmp/shots/after.png"})"#,
                "View · after.png",
            ),
            (
                r#"await tools.write_stdin({session_id:1,chars:"\u0003"})"#,
                "Input · ^C",
            ),
            (
                r#"await tools.web__run({search_query:[{q:"tac coreutils"}]})"#,
                "Web · tac coreutils",
            ),
            (
                r#"await tools.exec_command({cmd:"echo \u4f60\u597d"})"#,
                "Run · echo 你好",
            ),
            (r#"text(ALL_TOOLS.map(t => t.name).join("\n"))"#, "Script"),
        ];
        for (js, expected) in cases {
            assert_eq!(
                parse_codex_last_action(&code_mode_exec(js)).as_deref(),
                Some(expected),
                "{js}"
            );
        }
    }

    #[test]
    fn write_stdin_polls_keep_the_running_command() {
        let tail = [
            code_mode_exec(
                r#"const r = await tools.exec_command({cmd:"cargo test --workspace",yield_time_ms:1000});"#,
            ),
            code_mode_exec(
                r#"const r = await tools.write_stdin({session_id:28192,chars:"",yield_time_ms:1000});"#,
            ),
            r#"{"type":"response_item","payload":{"type":"function_call","name":"write_stdin","arguments":"{\"session_id\":1,\"chars\":\"\"}"}}"#
                .to_string(),
        ]
        .join("\n");
        assert_eq!(
            parse_codex_last_action(&tail).as_deref(),
            Some("Run · cargo test --workspace")
        );
    }

    #[test]
    fn freeform_apply_patch_shows_the_patched_file() {
        let line = serde_json::json!({
            "type": "response_item",
            "payload": {
                "type": "custom_tool_call",
                "call_id": "c",
                "name": "apply_patch",
                "input": "*** Begin Patch\n*** Add File: /git/mytrade/docs/plans/migration.md\n+# Plan\n*** End Patch\n",
                "status": "completed"
            }
        })
        .to_string();
        assert_eq!(
            parse_codex_last_action(&line).as_deref(),
            Some("Edit · migration.md")
        );
    }

    #[test]
    fn read_codex_session_activity_combines_task_and_action() {
        let dir =
            std::env::temp_dir().join(format!("muxdock_codex_activity_{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let path = dir.join("rollout.jsonl");
        let body = concat!(
            r#"{"type":"event_msg","payload":{"type":"user_message","message":"fix the bug"}}"#,
            "\n",
            r#"{"type":"response_item","payload":{"type":"function_call","name":"shell_command","arguments":"{\"command\":\"cargo test\"}"}}"#,
            "\n",
        );
        fs::write(&path, body).unwrap();
        let act = read_codex_session_activity(&path).unwrap();
        assert_eq!(act.task.as_deref(), Some("fix the bug"));
        assert_eq!(act.action.as_deref(), Some("Run · cargo test"));
        assert_eq!(act.summary, None);
        assert_eq!(act.working, None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_codex_session_activity_includes_current_thread_name() {
        let dir =
            std::env::temp_dir().join(format!("muxdock_codex_thread_name_{}", std::process::id()));
        let sessions = dir.join("sessions").join("2026").join("10").join("05");
        let _ = fs::create_dir_all(&sessions);
        let id = "11111111-2222-3333-4444-555555555555";
        let path = sessions.join(format!("rollout-2026-10-05T00-00-00-{id}.jsonl"));
        fs::write(
            &path,
            format!(
                "{{\"timestamp\":\"2026-10-05T00:00:00Z\",\"type\":\"session_meta\",\"payload\":{{\"id\":\"{id}\",\"timestamp\":\"2026-10-05T00:00:00Z\",\"cwd\":\"/tmp\"}}}}\n"
            ),
        )
        .unwrap();
        fs::write(
            dir.join("session_index.jsonl"),
            format!(
                "{{\"id\":\"{id}\",\"thread_name\":\"当前线程\",\"updated_at\":\"2026-10-05T00:01:00Z\"}}\n"
            ),
        )
        .unwrap();

        let activity = read_codex_session_activity(&path).unwrap();
        assert_eq!(activity.summary.as_deref(), Some("当前线程"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn read_codex_session_activity_none_when_empty() {
        let dir = std::env::temp_dir().join(format!(
            "muxdock_codex_activity_none_{}",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&dir);
        let path = dir.join("rollout.jsonl");
        fs::write(
            &path,
            "{\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"info\":{}}}\n",
        )
        .unwrap();
        assert!(read_codex_session_activity(&path).is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    // -- Codex working line --------------------------------------------------

    #[test]
    fn codex_context_percent_reads_live_footer_after_resume() {
        let rows = [
            "Earlier output: Context 0% used",
            "› ",
            "",
            "  gpt-6-astra xhigh · Context 38% used · 5h 79% left · Context 62% left",
        ]
        .map(str::to_owned);
        assert_eq!(parse_codex_context_percent(&rows, 1), Some(38));
    }

    #[test]
    fn codex_context_percent_supports_default_footer_and_boundaries() {
        for (footer, expected) in [
            ("? for shortcuts             62% context left", Some(38)),
            ("100% context left", Some(0)),
            ("Context 100% used", Some(100)),
            ("Context 101% used", None),
            ("Context -1% used", None),
            ("Context 3.8% used", None),
            ("Context 38% used · Context 40% left", None),
            ("week 38% used", None),
        ] {
            let rows = ["› ".to_owned(), footer.to_owned()];
            assert_eq!(parse_codex_context_percent(&rows, 0), expected, "{footer}");
        }
    }

    #[test]
    fn codex_context_percent_ignores_transcript_and_multiline_input() {
        let rows =
            ["Context 38% used", "› Context 38% used", "Context 38% used"].map(str::to_owned);
        assert_eq!(parse_codex_context_percent(&rows, 2), None);
        assert_eq!(parse_codex_context_percent(&rows, 0), None);
        assert_eq!(parse_codex_context_percent(&rows, rows.len()), None);
        assert_eq!(
            parse_codex_context_percent(&["Context 38% used".into()], 0),
            None
        );
        let rows = ["› old prompt", "one", "two", "three", "Context 38% used"].map(str::to_owned);
        assert_eq!(parse_codex_context_percent(&rows, 0), None);
    }

    #[test]
    fn codex_background_terminals_follow_composer() {
        let hint = "2 background terminals running · /ps to view · /stop to close";
        let rows = [hint.into(), "› ".into(), "Context 30% used".into()];
        assert_eq!(parse_codex_background_terminals(&rows, 1), Some(2));
        let rows = [
            format!("› {hint}"),
            "1 background terminal running · /ps to view".into(),
        ];
        assert_eq!(parse_codex_background_terminals(&rows, 0), Some(1));
        assert_eq!(parse_codex_background_terminals(&rows[..1], 0), None);
        assert_eq!(parse_codex_background_terminals(&[hint.into()], 0), None);
    }

    #[test]
    fn parse_codex_working_line_trims_interrupt_hint() {
        let rows = vec!["\u{2022} Working (13s \u{00b7} esc to interrupt)".to_string()];
        assert_eq!(
            parse_codex_working_line(&rows).as_deref(),
            Some("\u{2022} Working (13s")
        );
    }

    #[test]
    fn parse_codex_working_line_case_insensitive_esc() {
        let rows = vec!["\u{2022} Thinking (2m 5s \u{00b7} Esc to interrupt)".to_string()];
        assert_eq!(
            parse_codex_working_line(&rows).as_deref(),
            Some("\u{2022} Thinking (2m 5s")
        );
    }

    #[test]
    fn parse_codex_working_line_none_when_no_hint() {
        let rows = vec![
            "› type a message".to_string(),
            "myproject  100% context left".to_string(),
            String::new(),
        ];
        assert_eq!(parse_codex_working_line(&rows), None);
        assert_eq!(parse_codex_working_line(&[]), None);
    }

    #[test]
    fn parse_codex_working_line_picks_bottom_most() {
        let rows = vec![
            "earlier (esc to interrupt) noise".to_string(),
            "\u{2022} Compiling (5s \u{00b7} esc to interrupt)".to_string(),
        ];
        let (idx, body) = parse_codex_working_line_indexed(&rows).unwrap();
        assert_eq!(idx, 1);
        assert_eq!(body, "\u{2022} Compiling (5s");
    }

    #[test]
    fn parse_user_prompts_collects_codex_prompts() {
        let text = concat!(
            r#"{"payload":{"type":"user_message","message":"first task"}}"#,
            "\n",
            r#"{"payload":{"type":"user_message","message":"/status"}}"#,
            "\n",
            r#"{"payload":{"type":"user_message","message":"<environment_context>cwd=/x</environment_context>"}}"#,
            "\n",
            r#"{"payload":{"type":"user_message","message":"second task"}}"#,
        );
        let texts: Vec<String> = parse_user_prompts(text)
            .into_iter()
            .map(|e| e.text)
            .collect();
        assert_eq!(
            texts,
            vec!["first task".to_string(), "second task".to_string()]
        );
    }

    #[test]
    fn parse_user_prompts_skips_slash_commands_by_default_and_can_include_them() {
        let text = concat!(
            r#"{"timestamp":"2026-07-03T10:00:00.000Z","payload":{"type":"user_message","message":"do it"}}"#,
            "\n",
            r#"{"timestamp":"2026-07-03T10:01:00.000Z","payload":{"type":"user_message","message":"/context"}}"#,
            "\n",
            r#"{"timestamp":"2026-07-03T10:02:00.000Z","payload":{"type":"user_message","message":"<environment_context>\n</environment_context>"}}"#,
        );

        assert_eq!(
            parse_user_prompts(text)
                .into_iter()
                .map(|p| p.text)
                .collect::<Vec<_>>(),
            vec!["do it".to_string()]
        );
        assert_eq!(
            parse_user_prompts_with_policy(
                text,
                crate::command_palette::SlashCommandPolicy::Include
            )
            .into_iter()
            .map(|p| p.text)
            .collect::<Vec<_>>(),
            vec!["do it".to_string(), "/context".to_string()]
        );
    }

    #[test]
    fn parse_user_prompts_extracts_iso_timestamp() {
        let text = r#"{"timestamp":"2026-05-13T12:27:01.440Z","payload":{"type":"user_message","message":"hello"}}"#;
        let got = parse_user_prompts(text);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].text, "hello");
        // ISO string parsed to an epoch-ms value (None would mean extraction
        // silently failed).
        assert!(got[0].ts_ms.is_some());
    }
}
