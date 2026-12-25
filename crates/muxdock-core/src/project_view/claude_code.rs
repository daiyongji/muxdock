use std::fs;
use std::io::{Read as _, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::agent_dock::SessionUsage;
use crate::agent_dock::{ErrorClass, TranscriptStatus, classify_api_error};
use crate::command_palette::{PromptEntry, SlashCommandPolicy};

use crate::project_view::path_encoding::encoded_matches_path;
use crate::project_view::session::{AgentTool, SessionEntry, SessionReadError, SessionReader};

#[cfg(feature = "balance")]
use crate::agent_dock::SubscriptionUsage;

pub struct ClaudeCodeReader {
    base_dir: PathBuf,
}

impl Default for ClaudeCodeReader {
    fn default() -> Self {
        Self::new()
    }
}

impl ClaudeCodeReader {
    #[must_use]
    pub fn new() -> Self {
        let base_dir = dirs::home_dir().map_or_default(|h| h.join(".claude").join("projects"));
        Self { base_dir }
    }

    #[must_use]
    pub fn with_base_dir(base_dir: PathBuf) -> Self {
        Self { base_dir }
    }

    fn find_project_dir(&self, project_path: &str) -> Option<PathBuf> {
        let entries = fs::read_dir(&self.base_dir).ok()?;
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if entry.file_type().is_ok_and(|ft| ft.is_dir())
                && encoded_matches_path(&name, project_path)
            {
                return Some(entry.path());
            }
        }
        None
    }

    fn read_session_from_jsonl(path: &Path) -> Option<SessionEntry> {
        let metadata = fs::metadata(path).ok()?;
        let updated_at = metadata.modified().unwrap_or_else(|_| SystemTime::now());
        let size_bytes = metadata.len();
        let session_id = path.file_stem()?.to_string_lossy().into_owned();

        let started_at = read_first_timestamp(path).unwrap_or(updated_at);
        let title = read_last_human_message(path)
            .or_else(|| read_first_human_message(path))
            .unwrap_or_else(|| session_id.clone());

        Some(SessionEntry {
            id: session_id,
            tool: AgentTool::ClaudeCode,
            title,
            started_at,
            updated_at,
            size_bytes,
        })
    }
}

impl SessionReader for ClaudeCodeReader {
    fn is_available(&self) -> bool {
        is_tool_on_path("claude")
    }

    fn list_sessions(&self, project_path: &str) -> Result<Vec<SessionEntry>, SessionReadError> {
        let project_dir = self
            .find_project_dir(project_path)
            .ok_or(SessionReadError::NotAvailable)?;

        let mut sessions = Vec::new();
        let entries = fs::read_dir(&project_dir)?;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "jsonl")
                && let Some(session) = Self::read_session_from_jsonl(&path)
            {
                sessions.push(session);
            }
        }
        sessions.sort_by_key(|s| std::cmp::Reverse(s.updated_at));
        Ok(sessions)
    }

    fn tool(&self) -> AgentTool {
        AgentTool::ClaudeCode
    }
}

fn read_first_timestamp(path: &Path) -> Option<SystemTime> {
    use std::io::BufRead;
    let file = fs::File::open(path).ok()?;
    let reader = std::io::BufReader::new(file);
    for line in reader.lines().take(5) {
        let line = line.ok()?;
        if let Some(ts) = extract_timestamp(&line) {
            return Some(ts);
        }
    }
    None
}

fn extract_timestamp(json_line: &str) -> Option<SystemTime> {
    let ts_key = "\"timestamp\":\"";
    let start = json_line.find(ts_key)? + ts_key.len();
    let end = json_line[start..].find('"')? + start;
    let ts_str = &json_line[start..end];
    parse_iso_timestamp(ts_str)
}

const CUMULATIVE_MONTH_DAYS: [u64; 12] = [0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334];

fn parse_iso_timestamp(s: &str) -> Option<SystemTime> {
    let s = s.trim_end_matches('Z');
    let (date_part, time_part) = s.split_once('T')?;
    let mut date_iter = date_part.split('-');
    let year: u64 = date_iter.next()?.parse().ok()?;
    let month: u64 = date_iter.next()?.parse().ok()?;
    let day: u64 = date_iter.next()?.parse().ok()?;

    let (time_main, millis) = time_part
        .split_once('.')
        .map_or((time_part, 0u64), |(t, ms)| {
            (t, ms.parse::<u64>().unwrap_or(0))
        });
    let mut time_iter = time_main.split(':');
    let hour: u64 = time_iter.next()?.parse().ok()?;
    let min: u64 = time_iter.next()?.parse().ok()?;
    let sec: u64 = time_iter.next()?.parse().ok()?;

    let mdays = CUMULATIVE_MONTH_DAYS
        .get(usize::try_from(month - 1).unwrap_or(0))
        .copied()
        .unwrap_or(0);
    let days = (year - 1970) * 365 + (year - 1969) / 4 + mdays + day - 1;
    let secs = days * 86400 + hour * 3600 + min * 60 + sec;
    Some(UNIX_EPOCH + Duration::from_millis(secs * 1000 + millis))
}

/// Parse an ISO-8601 timestamp to epoch **milliseconds** (reusing
/// [`parse_iso_timestamp`]). Used by the Codex prompt-history parser, whose
/// rollout lines carry an ISO `timestamp` string.
pub(crate) fn parse_iso_to_epoch_ms(s: &str) -> Option<i64> {
    let st = parse_iso_timestamp(s)?;
    let ms = st.duration_since(UNIX_EPOCH).ok()?.as_millis();
    i64::try_from(ms).ok()
}

/// Read the last human message (the session's task/subject) from a Claude Code
/// JSONL session file.
///
/// Escalating windows (8K → 64K → 256K): the latest prompt can sit far back
/// behind a long turn's tool results in a busy session, so an 8K-only scan
/// blanked the task line mid-turn. Lossy-decode so a window edge landing
/// mid-CJK-char doesn't drop the read (mirrors `scan_tail_for_usage`).
fn read_last_human_message(path: &Path) -> Option<String> {
    for window in [8192u64, 65536u64, 262_144u64] {
        if let Some(m) = scan_tail_for_human_message(path, window) {
            return Some(m);
        }
    }
    None
}

fn scan_tail_for_human_message(path: &Path, window: u64) -> Option<String> {
    let mut file = fs::File::open(path).ok()?;
    let file_len = file.metadata().ok()?.len();
    let read_from = file_len.saturating_sub(window);
    file.seek(SeekFrom::Start(read_from)).ok()?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).ok()?;
    let buf = String::from_utf8_lossy(&bytes);
    parse_last_human_message(&buf)
}

/// The latest human/user message (the session subject) from a transcript tail.
///
/// `None` if the tail has none. Scans every line independently (the tail may
/// begin mid-line; non-JSON lines are simply ignored), skipping `/`-command
/// lines, and returns the **last** match truncated for display.
///
/// Pure: shared by the local file read ([`read_last_human_message`]) and the
/// SSH path, which already has the remote transcript tail in hand.
#[must_use]
pub fn parse_last_human_message(tail: &str) -> Option<String> {
    let mut last_title = None;
    for line in tail.lines() {
        // Skip tool-result turns: Claude records a tool's output (e.g. a Bash
        // command's stdout) as a `role:"user"` message whose content is a
        // `tool_result` block, so without this guard the "task" would show
        // command output ("[master 08093c06] chore(…)") instead of the prompt.
        if line.contains("tool_result") || line.contains("\"toolUseResult\"") {
            continue;
        }
        // `last-prompt` is a dedicated JSONL entry type Claude Code writes with
        // the verbatim user prompt under `lastPrompt` (a compact alternative to
        // the full `role:user` message object).
        if line.contains("\"type\":\"last-prompt\"") {
            if let Some(prompt) = extract_json_string(line, "lastPrompt")
                && !prompt.is_empty()
                && !prompt.starts_with('/')
            {
                last_title = Some(truncate_title(&prompt));
            }
            continue;
        }
        if line.contains("\"type\":\"human\"") || line.contains("\"role\":\"user\"") {
            if let Some(display) = extract_json_string(line, "display") {
                if !display.is_empty() && !display.starts_with('/') {
                    last_title = Some(truncate_title(&display));
                }
            } else if let Some(content) = extract_json_string(line, "content")
                && !content.is_empty()
                && !content.starts_with('/')
            {
                last_title = Some(truncate_title(&content));
            }
        }
    }
    last_title
}

/// Read the first human message from the beginning of the file.
/// Fallback when `read_last_human_message` finds nothing in the tail.
fn read_first_human_message(path: &Path) -> Option<String> {
    use std::io::BufRead;
    let file = fs::File::open(path).ok()?;
    let reader = std::io::BufReader::new(file);
    for line in reader.lines().take(50) {
        let line = line.ok()?;
        if line.contains("\"type\":\"human\"") || line.contains("\"role\":\"user\"") {
            if let Some(display) = extract_json_string(&line, "display") {
                if !display.is_empty() && !display.starts_with('/') {
                    return Some(truncate_title(&display));
                }
            } else if let Some(content) = extract_json_string(&line, "content")
                && !content.is_empty()
                && !content.starts_with('/')
            {
                return Some(truncate_title(&content));
            }
        }
    }
    None
}

/// Every typed user prompt in `text`, oldest→newest, full (untruncated) text.
///
/// Used by the command palette's prompt-history category. Shared by the local
/// file read and the SSH path (which already holds the remote tail). Skips
/// `/`-command lines, empty prompts, and tool-result turns (Claude records a
/// tool's output as a `role:"user"` message whose `content` is a block array,
/// not the typed string — `as_str()` is `None` there, so it is naturally
/// dropped). Recognizes both `type:"user"` (string `content`) and the
/// `last-prompt` entry (`lastPrompt`).
#[must_use]
pub fn parse_user_prompts(text: &str) -> Vec<String> {
    parse_user_prompts_with_policy(text, SlashCommandPolicy::Exclude)
}

#[must_use]
pub fn parse_user_prompts_with_policy(text: &str, slash_policy: SlashCommandPolicy) -> Vec<String> {
    let mut out = Vec::new();
    for line in text.lines() {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let candidate = match v.get("type").and_then(serde_json::Value::as_str) {
            Some("last-prompt") => v.get("lastPrompt").and_then(serde_json::Value::as_str),
            Some("user") => v
                .get("message")
                .and_then(|m| m.get("content"))
                .and_then(serde_json::Value::as_str),
            _ => None,
        };
        if let Some(s) = candidate {
            let t = s.trim();
            if !t.is_empty() && slash_policy.allows(t) {
                out.push(t.to_string());
            }
        }
    }
    out
}

/// Every typed user prompt for `project_path`, oldest→newest, full text.
///
/// Read from a Claude `history.jsonl` (`~/.claude/history.jsonl`); each line is
/// `{"display":"<prompt>","project":"<cwd>","sessionId":…,…}`.
/// This is the authoritative, **complete** per-project input history (what the
/// up-arrow cycles), unlike a transcript tail which only holds a session's
/// latest turns — so older days are preserved. `project` is matched to
/// `project_path` case-insensitively and separator-normalized, since Claude
/// records e.g. both `D:\git\x` and `d:\git\x`; empty / `/`-command entries are
/// skipped. The cheap `"display"` substring guard avoids parsing unrelated lines.
#[must_use]
pub fn parse_history_prompts(text: &str, project_path: &str) -> Vec<PromptEntry> {
    parse_history_prompts_with_policy(text, project_path, SlashCommandPolicy::Exclude)
}

#[must_use]
pub fn parse_history_prompts_with_policy(
    text: &str,
    project_path: &str,
    slash_policy: SlashCommandPolicy,
) -> Vec<PromptEntry> {
    fn norm(p: &str) -> String {
        p.replace('\\', "/").trim_end_matches('/').to_lowercase()
    }
    let want = norm(project_path);
    let mut out = Vec::new();
    for line in text.lines() {
        if !line.contains("\"display\"") {
            continue;
        }
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let Some(proj) = v.get("project").and_then(serde_json::Value::as_str) else {
            continue;
        };
        if norm(proj) != want {
            continue;
        }
        if let Some(disp) = v.get("display").and_then(serde_json::Value::as_str) {
            let t = disp.trim();
            if !t.is_empty() && slash_policy.allows(t) {
                let ts_ms = v.get("timestamp").and_then(serde_json::Value::as_i64);
                let session_id = v
                    .get("sessionId")
                    .and_then(serde_json::Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                out.push(PromptEntry {
                    ts_ms,
                    text: t.to_string(),
                    session_id,
                });
            }
        }
    }
    out
}

#[must_use]
pub fn extract_json_string(json_line: &str, key: &str) -> Option<String> {
    let pattern = format!("\"{key}\":\"");
    let start = json_line.find(&pattern)? + pattern.len();
    let rest = &json_line[start..];
    let mut end = 0;
    let mut chars = rest.chars();
    loop {
        match chars.next()? {
            '\\' => {
                chars.next()?;
                end += 2;
            }
            '"' => break,
            c => end += c.len_utf8(),
        }
    }
    let mut cap = end.min(200);
    while !rest.is_char_boundary(cap) {
        cap -= 1;
    }
    let raw = &rest[..cap];
    Some(raw.replace("\\n", " ").replace("\\\"", "\""))
}

/// Extract an unsigned-integer JSON value for `key` from a single line.
/// Lightweight scan (no serde): finds `"key":` then parses the digits.
#[must_use]
pub fn extract_json_u64(json_line: &str, key: &str) -> Option<u64> {
    let pattern = format!("\"{key}\":");
    let start = json_line.find(&pattern)? + pattern.len();
    let rest = json_line[start..].trim_start();
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    if digits.is_empty() {
        None
    } else {
        digits.parse().ok()
    }
}

/// Context window size for a model identifier.
///
/// Resolution order:
/// 1. An explicit `[1m]` / `(1M)` / `1M context` / `[200k]` marker in the id
///    always wins (this is how Claude Code distinguishes a 1M *beta* session
///    of an otherwise-200k model, e.g. `claude-sonnet-4-6[1m]`).
/// 2. Otherwise, model *families* whose default window is 1M — Opus 4.8,
///    Sonnet 5.5, Fable 5, Claude Mythos 5 — resolve to `1_000_000` even with
///    no marker.
/// 3. Everything else (older Sonnet, Haiku, unknown) defaults to `200_000`.
///
/// Claude Code's 1M-context beta sessions carry the window in the *model id
/// string* — e.g. `claude-opus-4-8[1m]` — not in any token field. The JSONL
/// transcript strips this suffix, so the only place a marker survives is
/// `~/.claude.json` (see [`read_project_model`]). The marker grammar mirrors
/// ccstatusline's `parseContextWindowSize`: a bracketed or parenthesised
/// `<n><k|m>`, or a bare `<n><k|m> context`.
#[must_use]
pub fn model_context_limit(model: &str) -> u64 {
    if let Some(v) = parse_context_window_marker(model) {
        return v;
    }
    if is_million_context_family(model) {
        return 1_000_000;
    }
    200_000
}

/// Whether a model id belongs to a family whose *default* context window is
/// 1M (no marker needed): Opus 4.8, Sonnet 5.5, Fable 5, Claude Mythos 5.
/// Older Sonnet and Haiku models are 200k by default and only reach 1M via an
/// explicit `[1m]` marker.
fn is_million_context_family(model: &str) -> bool {
    let lower = model.to_ascii_lowercase();
    lower.contains("opus")
        || lower.contains("fable")
        || lower.contains("mythos")
        || is_sonnet_5_5(&lower)
}

/// Match Sonnet 5.5 across Claude model ids and human-readable labels. Claude
/// ids use hyphens (`claude-sonnet-5-5`), while labels may use a decimal
/// (`Sonnet 5.5`); splitting on non-alphanumeric separators handles both and
/// avoids treating a nearby version such as `5-50` as 5.5.
fn is_sonnet_5_5(model: &str) -> bool {
    model
        .split(|c: char| !c.is_ascii_alphanumeric())
        .collect::<Vec<_>>()
        .windows(3)
        .any(|tokens| tokens == ["sonnet", "5", "5"])
}

/// Parse a context-window marker out of a model identifier, returning the
/// window size in tokens. Unit `k` multiplies by 1000, `m` by 1000000.
/// Returns `None` when no marker is present (caller falls back to 200k).
fn parse_context_window_marker(model: &str) -> Option<u64> {
    let lower = model.to_ascii_lowercase();
    // Delimited form first: `[1m]`, `(1m)`, `[200k]`, `(1.0m)`.
    if let Some(v) = scan_marker(&lower, true) {
        return Some(v);
    }
    // Bare form: `... 1m context` / `1m token context`.
    if lower.contains("context") {
        return scan_marker(&lower, false);
    }
    None
}

/// Find a `<number><k|m>` magnitude in `s`. When `delimited`, the number+unit
/// must sit inside `[...]` or `(...)`. Digits may contain `_`/`,` separators
/// and a single decimal point (`1.0m`).
fn scan_marker(s: &str, delimited: bool) -> Option<u64> {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let unit = bytes[i];
        if unit == b'k' || unit == b'm' {
            // Walk backwards over an optional numeric run ending at i-1.
            let mut j = i;
            while j > 0 {
                let c = bytes[j - 1];
                if c.is_ascii_digit() || c == b'_' || c == b',' || c == b'.' {
                    j -= 1;
                } else {
                    break;
                }
            }
            if j < i {
                let has_open = delimited && j > 0 && (bytes[j - 1] == b'[' || bytes[j - 1] == b'(');
                let has_close = delimited
                    && i + 1 < bytes.len()
                    && (bytes[i + 1] == b']' || bytes[i + 1] == b')');
                if !delimited || (has_open && has_close) {
                    let num: String = s[j..i].chars().filter(|c| *c != '_' && *c != ',').collect();
                    if let Ok(value) = num.parse::<f64>()
                        && value > 0.0
                    {
                        let mult = if unit == b'm' { 1_000_000.0 } else { 1_000.0 };
                        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                        let tokens = (value * mult).round() as u64;
                        return Some(tokens);
                    }
                }
            }
        }
        i += 1;
    }
    None
}

/// Sum the context-window token fields on a single JSONL line, if present.
///
/// Context usage is **input-side only**: `input_tokens +
/// cache_read_input_tokens + cache_creation_input_tokens`. `output_tokens` is
/// the model's *generated* response, not part of the request context, so it is
/// excluded — this matches Claude Code's own context readout and ccstatusline.
/// (The previous turn's output re-enters as input on the next request, where it
/// is already counted in input/cache.)
fn usage_tokens_on_line(line: &str) -> Option<u64> {
    if !line.contains("\"usage\"") {
        return None;
    }
    let input = extract_json_u64(line, "input_tokens");
    let cache_read = extract_json_u64(line, "cache_read_input_tokens");
    let cache_create = extract_json_u64(line, "cache_creation_input_tokens");
    // Require at least one input-side field to treat this as a usage line. A
    // line carrying only `output_tokens` is not a context-usage signal.
    if input.is_none() && cache_read.is_none() && cache_create.is_none() {
        return None;
    }
    let total = input.unwrap_or(0) + cache_read.unwrap_or(0) + cache_create.unwrap_or(0);
    // All-zero input-side usage is a synthetic/aborted entry (e.g. the record
    // Claude writes for `/context` or an interrupted request), not a real
    // context measurement. Treat it as no signal so the tail scan keeps
    // looking back for the last *real* usage line instead of reporting 0.
    if total == 0 {
        return None;
    }
    Some(total)
}

/// Tail-read a Claude Code JSONL session file and return the latest
/// context-window usage. Reads the last 8KB first, widening once to 64KB
/// if no usage line is found there. Returns `None` if none is found.
#[must_use]
pub fn read_session_usage(jsonl_path: &Path, model: &str) -> Option<SessionUsage> {
    // Escalating windows: the 8K fast path covers the common case cheaply; the
    // 256K outer window catches a `usage` line buried behind a large tool result
    // (big Bash/Read output, a subagent turn) in a busy session, which a 64K cap
    // missed — surfacing as a flicker to the "new session" {0, 200k} fallback.
    for window in [8192u64, 65536u64, 262_144u64] {
        if let Some(used) = scan_tail_for_usage(jsonl_path, window) {
            return Some(SessionUsage {
                used_tokens: used,
                limit_tokens: model_context_limit(model),
            });
        }
    }
    None
}

/// Most recent context-window usage in a transcript tail.
///
/// Pure analog of [`read_session_usage`] for callers that already have a bounded
/// tail (notably SSH live-status). Latest real input-side usage wins; all-zero
/// synthetic entries are skipped by [`usage_tokens_on_line`].
#[must_use]
pub fn parse_usage_from_tail(tail: &str, model: &str) -> Option<SessionUsage> {
    tail.lines()
        .rev()
        .find_map(usage_tokens_on_line)
        .map(|used| SessionUsage {
            used_tokens: used,
            limit_tokens: model_context_limit(model),
        })
}

fn scan_tail_for_usage(path: &Path, window: u64) -> Option<u64> {
    let mut file = fs::File::open(path).ok()?;
    let file_len = file.metadata().ok()?.len();
    let read_from = file_len.saturating_sub(window);
    file.seek(SeekFrom::Start(read_from)).ok()?;
    // Decode lossily: the seek can land mid-multi-byte-char (CJK transcripts),
    // which a strict `read_to_string` rejects — silently dropping usage to
    // None and hiding the context meter. A partial char at the window's
    // leading edge only mangles that first (already-partial) line, which we
    // never need; the usage line we want sits whole further in. Mirrors
    // `read_session_status`, hardened the same way for the same reason.
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).ok()?;
    let buf = String::from_utf8_lossy(&bytes);
    // Last usage line in the window wins.
    buf.lines().rev().find_map(usage_tokens_on_line)
}

/// Tail-read a Claude Code JSONL transcript and return the most recent
/// concrete model id (e.g. `claude-opus-4-8`), skipping `<synthetic>` and
/// empty values.
///
/// This is the **primary** model source for the context meter (see
/// [`resolve_context_model`]): it reflects the model the *live* session is
/// running now, recorded on every assistant turn (`"model":"claude-opus-4-8"`),
/// reliably. It is preferred over [`read_project_model`] because the latter is a
/// cross-session lifetime aggregate that does not track the current session.
///
/// The transcript *strips* the `[1m]` marker, so a genuine 1M-beta older
/// Sonnet/Haiku session is indistinguishable here from a 200k one and resolves
/// to 200k — an accepted limitation (the marker survives nowhere session-local).
/// The Opus/Sonnet 5.5/Fable/Mythos default 1M case resolves correctly via
/// [`model_context_limit`]'s family fallback.
#[must_use]
pub fn read_session_model(jsonl_path: &Path) -> Option<String> {
    // Escalating windows (see read_session_usage): the 256K outer window catches
    // a `model` line buried behind a large tool result in a busy session, which
    // a 64K cap missed — surfacing as the model line flickering to empty (and the
    // context window marker dropping to the 200k default).
    for window in [8192u64, 65536u64, 262_144u64] {
        if let Some(m) = scan_tail_for_model(jsonl_path, window) {
            return Some(m);
        }
    }
    None
}

/// Most recent concrete model id in a transcript tail (latest turn wins).
/// Skips `<synthetic>` and empty values. Pure — shared by the local path
/// reader and the SSH tail parser.
#[must_use]
pub fn parse_model_from_tail(tail: &str) -> Option<String> {
    tail.lines().rev().find_map(|line| {
        let m = extract_json_string(line, "model")?;
        (!m.is_empty() && m != "<synthetic>").then_some(m)
    })
}

fn scan_tail_for_model(path: &Path, window: u64) -> Option<String> {
    let mut file = fs::File::open(path).ok()?;
    let file_len = file.metadata().ok()?.len();
    let read_from = file_len.saturating_sub(window);
    file.seek(SeekFrom::Start(read_from)).ok()?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).ok()?;
    let buf = String::from_utf8_lossy(&bytes);
    parse_model_from_tail(&buf)
}

/// Choose the model id whose context window the dock reports for a **live**
/// session, given the candidate ids from the three sources in order of trust.
///
/// The session transcript ([`read_session_model`]) is the source of truth for
/// *which model the session is running right now*, so it wins. The configured
/// profile model is next-best when no transcript exists yet. `~/.claude.json`'s
/// `lastModelUsage` ([`read_project_model`]) is a **lifetime, cross-session
/// aggregate** and only a last resort: preferring it (the old order) made a 200k
/// Sonnet session report 1M whenever the project's dominant *historical* model
/// was a 1M-family id like `claude-opus-4-8` — the SSH kestrelgen bug.
#[must_use]
pub fn resolve_context_model(
    session_model: Option<String>,
    profile_model: Option<String>,
    project_model: Option<String>,
) -> String {
    [session_model, profile_model, project_model]
        .into_iter()
        .flatten()
        .find(|m| !m.is_empty())
        .unwrap_or_default()
}

/// Extract Claude Code's global `effortLevel` (e.g. "xhigh") from the text of
/// `~/.claude/settings.json`. Pure; `None` when the key is absent or the input
/// isn't parseable.
///
/// `settings.json` is **pretty-printed** (`"effortLevel": "xhigh"`, with a space
/// after the colon), unlike the compact transcript JSONL that
/// [`extract_json_string`] targets (`"effortLevel":"xhigh"`, no space) — so this
/// scans tolerantly: find the key, skip the `:` and surrounding whitespace, then
/// read the quoted value. (Using `extract_json_string` here silently failed on
/// every real settings file, so effort never showed on any card.)
#[must_use]
pub fn parse_effort_level(settings_json: &str) -> Option<String> {
    let key = "\"effortLevel\"";
    let after = settings_json[settings_json.find(key)? + key.len()..].trim_start();
    let body = after.strip_prefix(':')?.trim_start().strip_prefix('"')?;
    let val = &body[..body.find('"')?];
    (!val.is_empty()).then(|| val.to_string())
}

/// The `model` a Claude Code settings file pins.
///
/// Values look like `opus` or `claude-opus-4-8[1m]`. Only the top-level key
/// counts, so a nested agent or hook `model` is ignored. `None` when absent,
/// empty, `default` (Claude's "use the account default") or when the text is
/// not JSON.
#[must_use]
pub fn parse_settings_model(settings_json: &str) -> Option<String> {
    let text = settings_json.trim_start_matches('\u{feff}');
    let root: serde_json::Value = serde_json::from_str(text).ok()?;
    let model = root.get("model")?.as_str()?.trim();
    (!model.is_empty() && !model.eq_ignore_ascii_case("default")).then(|| model.to_owned())
}

/// The model Claude Code starts a session in `project_dir` with, if its
/// settings name one (ADR-0285).
///
/// Reads `model` from the project's `.claude/settings.local.json`, then its
/// `.claude/settings.json`, then the user's `settings.json`
/// (`$CLAUDE_CONFIG_DIR`, else `~/.claude`), the order Claude applies them
/// in. Callers use it only while the session has no
/// transcript: Claude writes none before the first prompt, and the transcript
/// names the model actually running. `ANTHROPIC_MODEL` and managed settings
/// are not read.
#[must_use]
pub fn read_configured_model(project_dir: &Path) -> Option<String> {
    let user_dir = std::env::var_os("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|home| home.join(".claude")));
    read_configured_model_in(project_dir, user_dir.as_deref())
}

/// [`read_configured_model`] with the user's Claude config directory given.
fn read_configured_model_in(project_dir: &Path, user_dir: Option<&Path>) -> Option<String> {
    let project = (!project_dir.as_os_str().is_empty()).then(|| project_dir.join(".claude"));
    [
        project.as_ref().map(|dir| dir.join("settings.local.json")),
        project.as_ref().map(|dir| dir.join("settings.json")),
        user_dir.map(|dir| dir.join("settings.json")),
    ]
    .into_iter()
    .flatten()
    .find_map(|path| parse_settings_model(&fs::read_to_string(path).ok()?))
}

/// Read the global `effortLevel` from `~/.claude/settings.json`. Best-effort:
/// `None` if the file is missing/unreadable. It is a *global* setting, so one
/// read serves every local Claude card.
#[must_use]
pub fn read_claude_effort() -> Option<String> {
    let path = dirs::home_dir()?.join(".claude").join("settings.json");
    let text = fs::read_to_string(path).ok()?;
    parse_effort_level(&text)
}

/// Derive the live session status from a Claude Code JSONL transcript.
///
/// The transcript is append-only (written only on real events, never on
/// repaint/replay), so it is the reliable status source a rendered PTY byte
/// stream is not.
///
/// Returns `None` if the file can't be read. Otherwise:
/// - `last_event_ms` is the timestamp of the last entry carrying one.
/// - `error` is set only when the **last conversational entry**
///   (`type:"assistant"` / `type:"user"`) is an API error
///   (`isApiErrorMessage:true`). A newer message means the session
///   recovered, so `error` is cleared — matching what real transcripts show
///   (errors mid-file followed by continued work).
#[must_use]
pub fn read_session_status(jsonl_path: &Path) -> Option<TranscriptStatus> {
    // 64 KB tail is plenty: the last conversational turn plus its tool
    // results. Read on a char boundary so CJK error text isn't split.
    let mut file = fs::File::open(jsonl_path).ok()?;
    let file_len = file.metadata().ok()?.len();
    let read_from = file_len.saturating_sub(65_536);
    file.seek(SeekFrom::Start(read_from)).ok()?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).ok()?;
    let buf = String::from_utf8_lossy(&bytes);
    Some(parse_transcript_status(&buf))
}

/// Pure core of [`read_session_status`]: derive recency + error from a
/// transcript `tail` (a chunk of newline-delimited JSONL, possibly beginning
/// mid-line after a byte-bounded `tail -c`).
///
/// `last_event_ms` is the latest timestamp across all entries. `error` is set
/// only when the **last conversational entry** (`type:"assistant"` /
/// `type:"user"`) is an API error (`isApiErrorMessage:true`); a newer normal
/// entry clears it (recovery). A corrupt leading partial line simply fails the
/// `contains` checks and is ignored.
///
/// Shared so the SSH status path (which reads the tail over the wire) uses the
/// same error grammar as the local file read — no duplication.
#[must_use]
pub fn parse_transcript_status(tail: &str) -> TranscriptStatus {
    let mut last_event_ms = 0u64;
    let mut error: Option<(ErrorClass, Option<u16>)> = None;

    for line in tail.lines() {
        // Track recency from any timestamped entry.
        if let Some(ts) = extract_timestamp(line)
            && let Ok(d) = ts.duration_since(UNIX_EPOCH)
        {
            let ms = u64::try_from(d.as_millis()).unwrap_or(u64::MAX);
            if ms >= last_event_ms {
                last_event_ms = ms;
            }
        }
        // Only conversational entries flip the error state. Each new one
        // resets it, so only the *last* conversational entry's error
        // (or lack thereof) survives — a recovered session clears.
        if line.contains("\"type\":\"assistant\"") || line.contains("\"type\":\"user\"") {
            if line.contains("\"isApiErrorMessage\":true") {
                error = Some(classify_api_error(line));
            } else {
                error = None;
            }
        }
    }

    TranscriptStatus {
        last_event_ms,
        error,
    }
}

/// Build [`crate::agent_dock::AgentActivity`] for a Claude Code session.
///
/// Combines the latest user prompt (task), the last tool call (action), and a
/// Task-tool subagent in flight (subagent) from the transcript. Returns `None`
/// when both task and action are absent. The action and subagent share the same
/// 64 KB tail read as `read_session_status`.
#[must_use]
pub fn read_session_activity(jsonl_path: &Path) -> Option<crate::agent_dock::AgentActivity> {
    let task = read_last_human_message(jsonl_path).or_else(|| read_first_human_message(jsonl_path));

    let (action, subagent, child_agents) = (|| {
        let mut file = fs::File::open(jsonl_path).ok()?;
        let file_len = file.metadata().ok()?.len();
        let read_from = file_len.saturating_sub(65_536);
        file.seek(SeekFrom::Start(read_from)).ok()?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).ok()?;
        let tail = String::from_utf8_lossy(&bytes);
        Some((
            parse_last_action(&tail),
            parse_last_subagent(&tail),
            parse_claude_child_agents(&tail),
        ))
    })()
    .unwrap_or((None, None, Vec::new()));

    if task.is_none() && action.is_none() {
        return None;
    }
    Some(crate::agent_dock::AgentActivity {
        summary: None,
        task,
        action,
        subagent,
        child_agents,
        working: None,
        working_color: None,
    })
}

/// Extract Claude Code's generated session title (`ai-title`) from a transcript tail.
///
/// Claude writes `{"type":"ai-title","aiTitle":"…"}` repeatedly through a
/// session; the **last** one is current. Pure: each line is parsed independently
/// and non-matching / unparseable lines (incl. a leading partial line from a
/// `tail -c` cut) are skipped. `None` when no `ai-title` line is present.
#[must_use]
pub fn parse_ai_title(tail: &str) -> Option<String> {
    last_record_string(tail, "ai-title", "aiTitle")
}

/// Extract the session title Claude Code's `/resume` list shows from a
/// transcript tail: the title set with `/rename` (`custom-title`) when there is
/// one, else the generated title (`ai-title`).
///
/// Claude Code 2.1.330 picks `customTitle ?? aiTitle` for `/resume` rows, and it
/// re-appends both records together near the end of the transcript, so one
/// tail holds both. The **last** record of each type is current. Pure; `None`
/// when neither record is in `tail`.
#[must_use]
pub fn parse_session_title(tail: &str) -> Option<String> {
    last_record_string(tail, "custom-title", "customTitle").or_else(|| parse_ai_title(tail))
}

/// The last non-empty `key` string of the `record_type` metadata lines in
/// `tail`. The type is matched with its quotes, so a transcript message that
/// merely mentions it (escaped as `\"ai-title\"`) does not count.
fn last_record_string(tail: &str, record_type: &str, key: &str) -> Option<String> {
    let marker = format!("\"{record_type}\"");
    let mut last: Option<String> = None;
    for line in tail.lines() {
        if !line.contains(&marker) {
            continue;
        }
        if let Some(t) = extract_json_string(line, key)
            && !t.is_empty()
        {
            last = Some(t);
        }
    }
    last
}

/// Read the `/resume` title ([`parse_session_title`]) from a transcript file.
///
/// Reads the last 8 KB, widening once to 64 KB if no title is found there
/// (mirrors [`read_session_usage`]). `None` on IO error or when absent.
#[must_use]
pub fn read_session_title(jsonl_path: &Path) -> Option<String> {
    for window in [8_192u64, 65_536] {
        if let Some(title) = scan_tail_for_session_title(jsonl_path, window) {
            return Some(title);
        }
    }
    None
}

fn scan_tail_for_session_title(path: &Path, window: u64) -> Option<String> {
    let mut file = fs::File::open(path).ok()?;
    let file_len = file.metadata().ok()?.len();
    let read_from = file_len.saturating_sub(window);
    file.seek(SeekFrom::Start(read_from)).ok()?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).ok()?;
    parse_session_title(&String::from_utf8_lossy(&bytes))
}

/// Bring a session's most recent tool call over as a raw
/// `"<ToolName> · <salient input>"` string, scanned from a transcript tail.
///
/// Pure. Parses each line as JSON independently and skips lines that don't
/// parse (the tail may begin mid-line). Returns the **last** `tool_use` block
/// across all `assistant` entries in `tail`, or `None` if there is none. No
/// rephrasing — the tool name and one input value are joined verbatim.
#[must_use]
pub fn parse_last_action(tail: &str) -> Option<String> {
    let mut last: Option<String> = None;
    for line in tail.lines() {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if v.get("type").and_then(serde_json::Value::as_str) != Some("assistant") {
            continue;
        }
        let Some(content) = v
            .get("message")
            .and_then(|m| m.get("content"))
            .and_then(serde_json::Value::as_array)
        else {
            continue;
        };
        for block in content {
            if block.get("type").and_then(serde_json::Value::as_str) != Some("tool_use") {
                continue;
            }
            let Some(name) = block.get("name").and_then(serde_json::Value::as_str) else {
                continue;
            };
            if name.is_empty() {
                continue;
            }
            last = Some(format_action(name, block.get("input")));
        }
    }
    last
}

/// Detect a Claude Code Task-tool subagent **in flight**, derived from a
/// transcript tail.
///
/// Returns `Some` only when the **latest** `tool_use` in the
/// tail is a `Task` (the parent session blocks on a subagent, so its latest
/// action *being* a Task ≈ "a subagent is running"). For a parallel dispatch
/// (several `Task` blocks in one assistant turn) `kinds` lists every type, in
/// order, and `description` is `Some` only when there is exactly one.
///
/// Pure. Each line is parsed independently and a leading partial line (from a
/// `tail -c` cut) is skipped. `None` when the latest action is a non-Task tool,
/// or there is no `tool_use` at all. Uses structured `serde_json` parsing (not
/// `extract_json_string`) because a parallel dispatch has several
/// `subagent_type` values in one assistant entry, which a first-match scan
/// cannot enumerate. Mirrors [`parse_last_action`]'s line-scan shape.
#[must_use]
pub fn parse_last_subagent(tail: &str) -> Option<crate::agent_dock::SubagentActivity> {
    let mut result = None;
    for line in tail.lines() {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if v.get("type").and_then(serde_json::Value::as_str) != Some("assistant") {
            continue;
        }
        let Some(content) = v
            .get("message")
            .and_then(|m| m.get("content"))
            .and_then(serde_json::Value::as_array)
        else {
            continue;
        };
        let tool_uses: Vec<&serde_json::Value> = content
            .iter()
            .filter(|b| b.get("type").and_then(serde_json::Value::as_str) == Some("tool_use"))
            .collect();
        // No tool_use in this entry: it doesn't change the latest-action verdict.
        let Some(last) = tool_uses.last() else {
            continue;
        };
        // This entry holds the latest tool_use so far; its verdict replaces any
        // earlier one (last assistant-with-tool_use wins).
        if last.get("name").and_then(serde_json::Value::as_str) == Some("Task") {
            let tasks: Vec<&serde_json::Value> = tool_uses
                .iter()
                .copied()
                .filter(|b| b.get("name").and_then(serde_json::Value::as_str) == Some("Task"))
                .collect();
            let kinds: Vec<String> = tasks
                .iter()
                .map(|b| {
                    b.get("input")
                        .and_then(|i| i.get("subagent_type"))
                        .and_then(serde_json::Value::as_str)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("Agent")
                        .to_string()
                })
                .collect();
            let description = if kinds.len() == 1 {
                tasks[0]
                    .get("input")
                    .and_then(|i| i.get("description"))
                    .and_then(serde_json::Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(std::string::ToString::to_string)
            } else {
                None
            };
            result = Some(crate::agent_dock::SubagentActivity { kinds, description });
        } else {
            // Latest action is a non-Task tool → no subagent in flight.
            result = None;
        }
    }
    result
}

fn is_claude_agent_tool(block: &serde_json::Value) -> bool {
    matches!(
        block.get("name").and_then(serde_json::Value::as_str),
        Some("Task" | "Agent")
    )
}

fn claude_child_from_tool_use(
    index: usize,
    block: &serde_json::Value,
) -> crate::agent_dock::ChildAgentInfo {
    use crate::agent_dock::{ChildAgentInfo, ChildAgentStatus};

    let input = block.get("input");
    let name = input
        .and_then(|input| {
            input
                .get("subagent_type")
                .or_else(|| input.get("agent_type"))
        })
        .and_then(serde_json::Value::as_str)
        .filter(|name| !name.is_empty())
        .unwrap_or("Agent")
        .to_string();
    let task = input
        .and_then(|input| input.get("description"))
        .and_then(serde_json::Value::as_str)
        .filter(|task| !task.is_empty())
        .map(str::to_string);
    let id = block
        .get("id")
        .and_then(serde_json::Value::as_str)
        .filter(|id| !id.is_empty())
        .map_or_else(|| format!("claude-child-{index}"), str::to_string);
    ChildAgentInfo {
        id,
        name,
        role: None,
        task,
        action: None,
        status: ChildAgentStatus::Running,
        depth: 1,
        started_at_ms: None,
        updated_at_ms: None,
    }
}

fn apply_claude_tool_results(
    children: &mut [crate::agent_dock::ChildAgentInfo],
    content: &[serde_json::Value],
) -> bool {
    use crate::agent_dock::ChildAgentStatus;

    let mut found = false;
    for result in content.iter().filter(|block| {
        block.get("type").and_then(serde_json::Value::as_str) == Some("tool_result")
    }) {
        found = true;
        let Some(id) = result
            .get("tool_use_id")
            .and_then(serde_json::Value::as_str)
        else {
            continue;
        };
        let status = if result
            .get("is_error")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false)
        {
            ChildAgentStatus::Interrupted
        } else {
            ChildAgentStatus::Completed
        };
        if let Some(child) = children.iter_mut().find(|child| child.id == id) {
            child.status = status;
        }
    }
    found
}

/// Parse the latest Claude Code Task/Agent dispatch into detailed child rows.
///
/// A dispatch is one assistant entry whose last tool call is `Task` or `Agent`;
/// parallel children are the Task/Agent blocks in that entry. Later
/// `tool_result` blocks mark the matching child completed (or interrupted when
/// the result is an error). A later non-agent tool call clears a fully-finished
/// dispatch so historical children do not linger on the card.
#[must_use]
pub fn parse_claude_child_agents(tail: &str) -> Vec<crate::agent_dock::ChildAgentInfo> {
    let mut children = Vec::new();
    for line in tail.lines() {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let entry_type = value.get("type").and_then(serde_json::Value::as_str);
        let content = value
            .get("message")
            .and_then(|message| message.get("content"))
            .and_then(serde_json::Value::as_array);

        if entry_type == Some("assistant") {
            let Some(content) = content else {
                continue;
            };
            let tool_uses: Vec<&serde_json::Value> = content
                .iter()
                .filter(|block| {
                    block.get("type").and_then(serde_json::Value::as_str) == Some("tool_use")
                })
                .collect();
            let Some(last) = tool_uses.last() else {
                continue;
            };
            if is_claude_agent_tool(last) {
                children = tool_uses
                    .iter()
                    .copied()
                    .filter(|block| is_claude_agent_tool(block))
                    .enumerate()
                    .map(|(index, block)| claude_child_from_tool_use(index, block))
                    .collect();
            } else if children.iter().all(|child| !child.status.is_running()) {
                children.clear();
            }
        } else if entry_type == Some("user") {
            let Some(content) = content else {
                if children.iter().all(|child| !child.status.is_running()) {
                    children.clear();
                }
                continue;
            };
            let found_results = apply_claude_tool_results(&mut children, content);
            if !found_results && children.iter().all(|child| !child.status.is_running()) {
                children.clear();
            }
        }
    }
    children
}

/// Extract Claude Code's live "working" status line from the rendered terminal
/// rows (top-to-bottom, e.g. [`crate::vt::ScreenBuffer::visible_rows`]).
///
/// While a turn runs, Claude Code paints a line like
/// `✳ Photosynthesizing… (3m 13s · ↓ 10.1k tokens)` near the bottom of the
/// screen. During transient API failures it instead paints an automatic retry
/// line like `✳ Unable to connect to API (...) · Retrying in 1s · attempt 4/10`.
/// These lines exist **only** in the rendered grid — not in any transcript or
/// manifest. Returns the line **as rendered**, keeping the leading spinner glyph
/// (the dock mirrors it, painted in the grid's own colour) and trimming a
/// trailing `· esc to interrupt` hint. `None` when no such line is visible (the
/// session isn't mid-turn). Pure; scans bottom-up so the real status line
/// (always near the bottom) wins over any stray parenthesized text higher up.
#[must_use]
pub fn parse_claude_working_line(rows: &[String]) -> Option<String> {
    parse_claude_working_line_indexed(rows).map(|(_, body)| body)
}

/// Like [`parse_claude_working_line`] but also returns the matched **row index**.
///
/// The index (top-to-bottom, into `rows`) lets the dock read that row's
/// leading-glyph colour off the grid (`ScreenBuffer::row_lead_fg`), so the
/// working line is painted in the same colour Claude Code renders its spinner.
#[must_use]
pub fn parse_claude_working_line_indexed(rows: &[String]) -> Option<(usize, String)> {
    if let Some(retry) = parse_claude_retry_line_indexed(rows) {
        return Some(retry);
    }
    for (idx, raw) in rows.iter().enumerate().rev() {
        let line = raw.trim();
        if line.is_empty() || !line_has_paren_duration(line) {
            continue;
        }
        // Require the gerund ellipsis ("Verb…") that Claude always appends to the
        // working verb. This distinguishes the spinner line from other lines that
        // merely contain a parenthesized duration — e.g. the `/status` bar
        // "Context … Usage 53% (resets in 1h 42m) | Weekly …", which has no "…"
        // and would otherwise false-match `line_has_paren_duration`.
        if !line.contains('\u{2026}') {
            continue;
        }
        // Require an alphabetic char (the verb) as the "this is the status line"
        // guard, but keep the leading spinner glyph in the displayed text.
        if !line.contains(char::is_alphabetic) {
            continue;
        }
        let mut body = line;
        // Trim a trailing interrupt hint, with or without its " · " separator,
        // e.g. "… (12s · ↓ 1.2k tokens · esc to interrupt)".
        if let Some(pos) = body.to_ascii_lowercase().find("esc to interrupt") {
            body = body[..pos].trim_end_matches([' ', '·', '(']).trim_end();
        }
        if body.is_empty() {
            continue;
        }
        return Some((idx, body.to_string()));
    }
    None
}

/// Extract Claude Code's live automatic API-retry line.
///
/// Only the last six physical rows are considered, and both the retry countdown
/// and a numeric `attempt current/total` counter are required. That keeps prose
/// or an old error elsewhere in the viewport from falsely holding the session in
/// Running. A final failure no longer carries the retry counter, so it naturally
/// falls back to transcript error/manifest status handling.
#[must_use]
pub fn parse_claude_retry_line_indexed(rows: &[String]) -> Option<(usize, String)> {
    for (idx, raw) in rows.iter().enumerate().rev().take(6) {
        let line = raw.trim();
        let lower = line.to_ascii_lowercase();
        if line.is_empty() || !lower.contains("retrying in") {
            continue;
        }
        let Some((_, attempt)) = lower.rsplit_once("attempt ") else {
            continue;
        };
        let Some(counter) = attempt.split_whitespace().next() else {
            continue;
        };
        let counter = counter.trim_matches(|c: char| !c.is_ascii_digit() && c != '/');
        let Some((current, total)) = counter.split_once('/') else {
            continue;
        };
        let (Ok(current), Ok(total)) = (current.parse::<u16>(), total.parse::<u16>()) else {
            continue;
        };
        if current == 0 || total == 0 || current > total {
            continue;
        }
        return Some((idx, line.to_string()));
    }
    None
}

/// Extract Claude Code's live background-shell wait line from its terminal
/// chrome.
///
/// When Claude has handed commands to background shells and returned to the
/// composer, its manifest reports `idle`, but the bottom status bar contains a
/// middle-dot-delimited segment such as `3 shells`:
/// `▶▶ auto mode on · 3 shells · ← for agents`.
///
/// This scans only the last six physical rows and requires another recognizable
/// Claude chrome segment (`... mode on` or `for agents`) so quoted or historical
/// prose elsewhere in the viewport cannot keep a session falsely active.
/// Returns a normalized line for the Agent Dock plus the source row index.
#[must_use]
pub fn parse_claude_shell_wait_line_indexed(rows: &[String]) -> Option<(usize, String)> {
    for (idx, raw) in rows.iter().enumerate().rev().take(6) {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        let lower = line.to_ascii_lowercase();
        let looks_like_chrome = lower
            .split('·')
            .any(|segment| segment.trim().ends_with("mode on"))
            || lower.contains("for agents");
        if !looks_like_chrome {
            continue;
        }
        for segment in line.split('·') {
            let mut words = segment.split_whitespace();
            let Some(count) = words.next().and_then(|word| word.parse::<usize>().ok()) else {
                continue;
            };
            let Some(noun) = words.next() else {
                continue;
            };
            if count == 0
                || !matches!(noun.to_ascii_lowercase().as_str(), "shell" | "shells")
                || words.next().is_some()
            {
                continue;
            }
            let suffix = if count == 1 { "shell" } else { "shells" };
            return Some((idx, format!("Waiting for {count} {suffix}")));
        }
    }
    None
}

/// True when `line` contains a parenthesized duration like `(12s …)` or
/// `(3m 13s …)` — the distinguishing mark of Claude Code's working line. Looks
/// for a `(` followed (before the matching `)`) by a digit run that ends in a
/// time unit (`s`/`m`/`h`). Avoids regex to match the rest of this module.
fn line_has_paren_duration(line: &str) -> bool {
    let Some(open) = line.find('(') else {
        return false;
    };
    let after = &line[open + 1..];
    let end = after.find(')').unwrap_or(after.len());
    let inside = &after[..end];
    let bytes = inside.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            let mut j = i + 1;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if j < bytes.len() && matches!(bytes[j], b's' | b'm' | b'h') {
                return true;
            }
            i = j;
        } else {
            i += 1;
        }
    }
    false
}

/// Join a tool name with one salient input value as `"<name> · <value>"`,
/// or just the name when no usable value is present.
fn format_action(name: &str, input: Option<&serde_json::Value>) -> String {
    match input.and_then(|i| salient_input(name, i)) {
        Some(v) if !v.is_empty() => format!("{name} · {v}"),
        _ => name.to_string(),
    }
}

/// Pick the one input field worth showing for a tool, verbatim (paths reduced
/// to their leaf, long free-text clipped). Unknown tools fall back to the
/// first string-valued input (without `preserve_order`, `serde_json::Map` is a
/// `BTreeMap` — alphabetical key order — so `.values()` order is deterministic
/// across runs).
fn salient_input(name: &str, input: &serde_json::Value) -> Option<String> {
    let get = |k: &str| input.get(k).and_then(serde_json::Value::as_str);
    match name {
        "Edit" | "Write" | "MultiEdit" | "NotebookEdit" | "Read" => {
            let p = get("file_path").or_else(|| get("notebook_path"))?;
            Some(crate::project_view::last_path_segment(p).to_string())
        }
        "Bash" => {
            let v = get("description")
                .filter(|s| !s.is_empty())
                .or_else(|| get("command"))?;
            Some(clip_chars(v, 28))
        }
        "Grep" | "Glob" => Some(format!("\"{}\"", get("pattern")?)),
        "Task" | "Agent" => Some(clip_chars(get("description")?, 28)),
        "WebSearch" => Some(format!("\"{}\"", get("query")?)),
        "WebFetch" => get("url").map(str::to_string),
        _ => {
            let v = input
                .as_object()?
                .values()
                .find_map(serde_json::Value::as_str)?;
            Some(clip_chars(v, 28))
        }
    }
}

/// Trim and clip to `max` chars on a char boundary, appending `…` when cut.
fn clip_chars(s: &str, max: usize) -> String {
    let s = s.trim();
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max).collect();
    out.push('…');
    out
}

#[must_use]
pub fn truncate_title(s: &str) -> String {
    let stripped = strip_xml_tags(s);
    let trimmed = stripped.trim();
    if trimmed.len() <= 80 {
        trimmed.to_string()
    } else {
        let boundary = trimmed
            .char_indices()
            .take_while(|(i, _)| *i < 77)
            .last()
            .map_or(77, |(i, c)| i + c.len_utf8());
        format!("{}...", &trimmed[..boundary])
    }
}

fn strip_xml_tags(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for ch in s.chars() {
        if ch == '<' {
            in_tag = true;
        } else if ch == '>' {
            in_tag = false;
        } else if !in_tag {
            out.push(ch);
        }
    }
    out
}

#[must_use]
pub fn is_tool_on_path(name: &str) -> bool {
    let path_var = std::env::var("PATH").unwrap_or_default();
    let sep = if cfg!(windows) { ';' } else { ':' };
    let extensions: &[&str] = if cfg!(windows) {
        &[".exe", ".cmd", ".bat", ""]
    } else {
        &[""]
    };
    for dir in path_var.split(sep) {
        for ext in extensions {
            let full = Path::new(dir).join(format!("{name}{ext}"));
            if full.is_file() {
                return true;
            }
        }
    }
    false
}

/// Parse the JSON body of the `oauth/usage` API into [`SubscriptionUsage`].
///
/// A `null` or absent bucket yields `None`: the plan has no such limit, so the
/// dock hides that meter. Invalid JSON yields all-`None`.
#[cfg(feature = "balance")]
#[must_use]
pub fn parse_usage_api_response(body: &str) -> SubscriptionUsage {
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
    SubscriptionUsage {
        five_hour_pct: bucket_pct(&v, "five_hour"),
        week_pct: bucket_pct(&v, "seven_day"),
        five_hour_resets_at: bucket_resets_at(&v, "five_hour"),
        week_resets_at: bucket_resets_at(&v, "seven_day"),
    }
}

/// Read a usage bucket's `resets_at` as UTC epoch seconds. The usage API
/// sends RFC 3339 offsets even when it omits fractional seconds. Numeric
/// timestamps may be in seconds or milliseconds.
#[cfg(feature = "balance")]
fn bucket_resets_at(v: &serde_json::Value, key: &str) -> Option<i64> {
    let raw = v.get(key)?.get("resets_at")?;
    if let Some(s) = raw.as_str() {
        return Some(chrono::DateTime::parse_from_rfc3339(s).ok()?.timestamp());
    }
    if let Some(n) = raw.as_i64() {
        return Some(if n > 10_000_000_000 { n / 1000 } else { n });
    }
    None
}

/// Read a usage bucket's utilization. Returns `None` if the key is absent or
/// the bucket is JSON `null`, else the `utilization` number (defaulting to 0.0
/// if the field is missing).
///
/// `null` means the plan has no such limit, not 0% used. Claude plans that
/// dropped the 5h limit return `"five_hour": null`, and the response's
/// `limits` array then lists only weekly limits (verified live 2026-11-15 on a
/// `default_claude_max_20x` account). Mapping `null` to 0% (ccstatusline's
/// convention) left a permanent "5h 0%" meter on those cards.
#[cfg(feature = "balance")]
fn bucket_pct(v: &serde_json::Value, key: &str) -> Option<f32> {
    let bucket = v.get(key)?;
    if bucket.is_null() {
        return None;
    }
    #[allow(clippy::cast_possible_truncation)]
    Some(
        bucket
            .get("utilization")
            .and_then(serde_json::Value::as_f64)
            .unwrap_or(0.0) as f32,
    )
}

/// Read the Claude OAuth access token from `<claude_dir>/.credentials.json`.
#[must_use]
pub fn read_oauth_token_from(claude_dir: &Path) -> Option<String> {
    let body = fs::read_to_string(claude_dir.join(".credentials.json")).ok()?;
    let v: serde_json::Value = serde_json::from_str(&body).ok()?;
    v.get("claudeAiOauth")?
        .get("accessToken")?
        .as_str()
        .map(str::to_string)
}

/// Read the Claude OAuth access token from `$CLAUDE_CONFIG_DIR` or `~/.claude`.
/// macOS keychain fallback is a `TODO(N+)`.
#[must_use]
pub fn read_oauth_token() -> Option<String> {
    let dir = std::env::var_os("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|h| h.join(".claude")))?;
    read_oauth_token_from(&dir)
}

/// The live session a Claude Code process reports in its per-PID manifest.
///
/// Claude Code (>= ~2.1.x) writes `<config>/sessions/<pid>.json` for every
/// running interactive process and rewrites it continuously. Crucially the
/// `sessionId` is the *resolved* session — a process launched `--continue` or
/// `--resume <x>` reports the real id, and after `/clear` the **same** process
/// rewrites this with the **new** session id. That makes it the only reliable
/// way to follow `/clear` from outside the process (Claude doesn't reprint the
/// UUID to the PTY, and `/clear` rotates to a fresh transcript file whose name
/// we'd otherwise have to guess by mtime).
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct SessionManifest {
    /// Remote or local Claude process id reported by the manifest; 0 if absent
    /// or outside the `u32` range.
    pub pid: u32,
    pub session_id: String,
    pub cwd: String,
    /// `"busy"` / `"idle"` as reported by Claude Code; empty if absent.
    pub status: String,
    /// Claude Code's auto-generated session summary (the bottom-right label,
    /// e.g. `fix-ssh-error-status`); empty if absent (older builds, or before
    /// the name is generated).
    pub name: String,
    /// Epoch millis of the manifest's last rewrite (`updatedAt`), 0 if absent.
    pub updated_at_ms: u64,
}

impl SessionManifest {
    /// Map Claude Code's manifest `status` to a [`StatusHint`].
    ///
    /// Claude writes `"busy"` while a turn runs, `"waiting"` when blocked on
    /// user input (a permission/approval prompt), and `"idle"` otherwise. This
    /// is the authoritative waiting signal — more reliable than the BEL, and it
    /// works for SSH sessions where the bell never reaches us. Any other /
    /// empty value → `None` (caller falls back to BEL + transcript).
    #[must_use]
    pub fn status_hint(&self) -> Option<crate::agent_dock::StatusHint> {
        match self.status.as_str() {
            "busy" => Some(crate::agent_dock::StatusHint::Running),
            "waiting" => Some(crate::agent_dock::StatusHint::Waiting),
            "idle" => Some(crate::agent_dock::StatusHint::Idle),
            _ => None,
        }
    }
}

/// Read the per-PID session manifest for `pid`, if present and parseable.
///
/// Path: `$CLAUDE_CONFIG_DIR/sessions/<pid>.json` (fallback `~/.claude/...`).
/// Returns `None` when the dir/file is missing or the JSON lacks a non-empty
/// `sessionId` — callers fall back to the pinned id.
#[must_use]
pub fn read_session_manifest(pid: u32) -> Option<SessionManifest> {
    let dir = std::env::var_os("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|h| h.join(".claude")))?;
    read_session_manifest_from(&dir.join("sessions"), pid)
}

/// Pure core of [`read_session_manifest`]: read `<sessions_dir>/<pid>.json`.
#[must_use]
pub fn read_session_manifest_from(sessions_dir: &Path, pid: u32) -> Option<SessionManifest> {
    let path = sessions_dir.join(format!("{pid}.json"));
    let body = fs::read_to_string(&path).ok()?;
    parse_session_manifest(&body)
}

/// Parse a manifest's JSON body. Lightweight field scans (no serde), matching
/// the rest of this module. Requires a non-empty `sessionId`.
#[must_use]
pub fn parse_session_manifest(body: &str) -> Option<SessionManifest> {
    let session_id = extract_json_string(body, "sessionId")?;
    if session_id.is_empty() {
        return None;
    }
    Some(SessionManifest {
        pid: extract_json_u64(body, "pid")
            .and_then(|pid| u32::try_from(pid).ok())
            .unwrap_or(0),
        session_id,
        cwd: extract_json_string(body, "cwd").unwrap_or_default(),
        status: extract_json_string(body, "status").unwrap_or_default(),
        name: extract_json_string(body, "name").unwrap_or_default(),
        updated_at_ms: extract_json_u64(body, "updatedAt").unwrap_or(0),
    })
}

/// The canonical Anthropic API host for the subscription usage call.
pub const ANTHROPIC_API_BASE: &str = "https://api.anthropic.com";

/// Token + base URL for the Claude subscription usage call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsageEndpoint {
    pub token: String,
    /// Base URL (no trailing slash); `/api/oauth/usage` is appended.
    pub base_url: String,
}

/// Resolve where to fetch Claude subscription usage and with which token.
///
/// A real Anthropic OAuth *subscription* token (from
/// `<claude_dir>/.credentials.json` → `claudeAiOauth.accessToken`) always
/// queries `api.anthropic.com` directly — that's the only host that answers
/// the oauth/usage endpoint, and the token is an Anthropic token regardless of
/// any gateway configured for the messages API.
///
/// API keys and gateway credentials (`ANTHROPIC_AUTH_TOKEN` /
/// `ANTHROPIC_API_KEY`) are deliberately not used for this request. They are
/// not subscription credentials and must not be sent to the OAuth-only usage
/// endpoint. Their dock quota remains unavailable.
#[must_use]
pub fn resolve_usage_endpoint() -> Option<UsageEndpoint> {
    resolve_usage_endpoint_from(
        read_oauth_token(),
        std::env::var("ANTHROPIC_AUTH_TOKEN").ok(),
        std::env::var("ANTHROPIC_API_KEY").ok(),
        std::env::var("ANTHROPIC_BASE_URL").ok(),
    )
}

/// Pure core of [`resolve_usage_endpoint`] — testable without env/filesystem.
fn resolve_usage_endpoint_from(
    file_token: Option<String>,
    _auth_token: Option<String>,
    _api_key: Option<String>,
    _base_url: Option<String>,
) -> Option<UsageEndpoint> {
    if let Some(token) = file_token.filter(|t| !t.is_empty()) {
        return Some(UsageEndpoint {
            token,
            base_url: ANTHROPIC_API_BASE.to_string(),
        });
    }
    None
}

/// Resolve the model identifier Claude Code most recently ran in
/// `project_path`, reading `~/.claude.json`. Returns `None` if the file,
/// the project entry, or its `lastModelUsage` map is missing.
///
/// `lastModelUsage` accumulates **every model the project ever used** with no
/// timestamps, so this is a lifetime, *cross-session* aggregate — it does not
/// track which model the live session runs. It is therefore only the
/// **last-resort** fallback in [`resolve_context_model`] (used before any
/// session transcript exists); preferring it over the transcript made a 200k
/// Sonnet session report 1M whenever the project's dominant historical model was
/// a 1M-family id (`claude-opus-4-8`). We pick the dominant non-Haiku id by
/// total token volume — Haiku is the background-task model, never the user's
/// foreground choice. The returned id (suffix intact) feeds
/// [`model_context_limit`].
#[must_use]
pub fn read_project_model(project_path: &str) -> Option<String> {
    let home = dirs::home_dir()?;
    read_project_model_from(&home.join(".claude.json"), project_path)
}

/// [`read_project_model`] against an explicit config file — the testable core.
#[must_use]
pub fn read_project_model_from(config_path: &Path, project_path: &str) -> Option<String> {
    let body = fs::read_to_string(config_path).ok()?;
    let root: serde_json::Value = serde_json::from_str(&body).ok()?;
    project_model_from_config(&root, project_path)
}

/// Resolve a project's dominant foreground model from an already-parsed
/// `~/.claude.json` root.
///
/// Batch collectors should parse the global file once and call this per cwd;
/// [`read_project_model_from`] remains the convenient one-project wrapper.
#[must_use]
pub fn project_model_from_config(root: &serde_json::Value, project_path: &str) -> Option<String> {
    let projects = root.get("projects")?.as_object()?;

    // `.claude.json` keys projects by raw path (e.g. `D:/git/muxdock`), not the
    // encoded `~/.claude/projects` dir name. Match case-insensitively with
    // separators normalised so `D:\git\muxdock` and `d:/git/muxdock` collide.
    let want = normalise_project_key(project_path);
    let usage = projects
        .iter()
        .find(|(k, _)| normalise_project_key(k) == want)
        .and_then(|(_, v)| v.get("lastModelUsage"))
        .and_then(serde_json::Value::as_object)?;

    // Dominant non-Haiku model by total token volume. When two ids tie close
    // (e.g. a project ran both `claude-opus-4-8[1m]` and bare `claude-opus-4-8`),
    // prefer the one carrying a context-window marker — the bare duplicate
    // would silently downgrade a 1M session's reported limit to 200k.
    let mut best: Option<(&String, u64)> = None;
    for (model, stats) in usage {
        if model.to_ascii_lowercase().contains("haiku") {
            continue;
        }
        let total = [
            "inputTokens",
            "outputTokens",
            "cacheReadInputTokens",
            "cacheCreationInputTokens",
        ]
        .iter()
        .filter_map(|f| stats.get(*f).and_then(serde_json::Value::as_u64))
        .sum::<u64>();
        best = Some(best.map_or((model, total), |cur| {
            pick_dominant_model(cur, (model, total))
        }));
    }
    best.map(|(m, _)| m.clone())
}

/// Choose between two `(model_id, token_total)` candidates for the dominant
/// project model. Higher token volume wins; on a near-tie (within 10%), an id
/// carrying a context-window marker beats a bare one so a 1M session isn't
/// downgraded to 200k by a stray bare-id duplicate.
fn pick_dominant_model<'a>(a: (&'a String, u64), b: (&'a String, u64)) -> (&'a String, u64) {
    let (hi, lo) = if a.1 >= b.1 { (a, b) } else { (b, a) };
    // Near-tie window: lo is at least 90% of hi.
    let near_tie = hi.1 > 0 && lo.1.saturating_mul(10) >= hi.1.saturating_mul(9);
    if near_tie
        && parse_context_window_marker(lo.0).is_some()
        && parse_context_window_marker(hi.0).is_none()
    {
        return lo;
    }
    hi
}

/// Normalise a project path for case-insensitive, separator-insensitive
/// comparison of `.claude.json` keys: lowercase, `\` → `/`, trailing `/`
/// stripped.
fn normalise_project_key(path: &str) -> String {
    let lower = path.to_ascii_lowercase().replace('\\', "/");
    lower.trim_end_matches('/').to_string()
}

/// Fetch Claude subscription usage from `<base>/api/oauth/usage`. Blocking
/// HTTP. `None` on missing token, network error, or non-2xx.
///
/// `token` is the bearer token; the base URL and any gateway routing are
/// resolved by [`resolve_usage_endpoint`]. The `User-Agent: claude-code/<ver>`
/// header matches what the endpoint expects (Anthropic gates oauth/usage on a
/// Claude Code user agent); omitting it is the likeliest cause of a silent
/// blank meter against a token that is otherwise valid.
#[cfg(feature = "balance")]
#[must_use]
pub fn fetch_subscription_usage(token: &str) -> Option<SubscriptionUsage> {
    let base = std::env::var("ANTHROPIC_BASE_URL")
        .ok()
        .map(|b| b.trim_end_matches('/').to_string())
        .filter(|b| !b.is_empty())
        .unwrap_or_else(|| ANTHROPIC_API_BASE.to_string());
    fetch_subscription_usage_at(token, &base)
}

/// [`fetch_subscription_usage`] against an explicit base URL.
#[cfg(feature = "balance")]
#[must_use]
pub fn fetch_subscription_usage_at(token: &str, base_url: &str) -> Option<SubscriptionUsage> {
    if token.is_empty() {
        return None;
    }
    let client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .ok()?;
    let resp = client
        .get(format!("{base_url}/api/oauth/usage"))
        .header("Authorization", format!("Bearer {token}"))
        .header("anthropic-beta", "oauth-2025-04-20")
        .header("User-Agent", "claude-code/2.1.0")
        .header("Accept", "application/json")
        .send()
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    Some(parse_usage_api_response(&resp.text().ok()?))
}

/// Resolve the token + endpoint and fetch subscription usage in one call.
/// This is the entry point collectors should use — it only fetches for a
/// resolved subscription OAuth credential.
#[cfg(feature = "balance")]
#[must_use]
pub fn fetch_subscription_usage_resolved() -> Option<SubscriptionUsage> {
    let ep = resolve_usage_endpoint()?;
    fetch_subscription_usage_at(&ep.token, &ep.base_url)
}

/// Stub when the `balance` feature is disabled.
#[cfg(not(feature = "balance"))]
#[must_use]
pub fn fetch_subscription_usage(_token: &str) -> Option<crate::agent_dock::SubscriptionUsage> {
    None
}

/// Stub when the `balance` feature is disabled.
#[cfg(not(feature = "balance"))]
#[must_use]
pub fn fetch_subscription_usage_at(
    _token: &str,
    _base_url: &str,
) -> Option<crate::agent_dock::SubscriptionUsage> {
    None
}

/// Stub when the `balance` feature is disabled.
#[cfg(not(feature = "balance"))]
#[must_use]
pub fn fetch_subscription_usage_resolved() -> Option<crate::agent_dock::SubscriptionUsage> {
    None
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn truncate_short_title_unchanged() {
        assert_eq!(truncate_title("hello world"), "hello world");
    }

    #[test]
    fn truncate_long_title() {
        let long = "a".repeat(100);
        let result = truncate_title(&long);
        assert!(result.len() <= 80);
        assert!(result.ends_with("..."));
    }

    #[test]
    fn extract_json_string_basic() {
        let line = r#"{"display":"hello world","other":"x"}"#;
        assert_eq!(
            extract_json_string(line, "display"),
            Some("hello world".into())
        );
    }

    #[test]
    fn extract_json_string_with_escape() {
        let line = r#"{"display":"say \"hi\"","other":"x"}"#;
        assert_eq!(
            extract_json_string(line, "display"),
            Some(r#"say "hi""#.into())
        );
    }

    #[test]
    fn extract_json_string_truncates_on_char_boundary() {
        // Repro for panic when the 200-byte cap landed mid-`├` (U+251C, 3 bytes).
        let body = "├ ƒ /api/[...path]\\n".repeat(20);
        let line = format!(r#"{{"display":"{body}"}}"#);
        let got = extract_json_string(&line, "display").unwrap();
        assert!(got.len() <= 200);
        assert!(got.is_char_boundary(got.len()));
    }

    #[test]
    fn parse_iso_timestamp_basic() {
        let ts = parse_iso_timestamp("2026-05-13T12:27:01.440Z");
        assert!(ts.is_some());
        assert!(ts.unwrap() > UNIX_EPOCH);
    }

    #[test]
    fn extract_u64_basic() {
        let line = r#"{"usage":{"input_tokens":1200,"output_tokens":34}}"#;
        assert_eq!(extract_json_u64(line, "input_tokens"), Some(1200));
        assert_eq!(extract_json_u64(line, "output_tokens"), Some(34));
    }

    #[test]
    fn extract_u64_absent_key() {
        let line = r#"{"usage":{"input_tokens":5}}"#;
        assert_eq!(extract_json_u64(line, "nope"), None);
    }

    #[test]
    fn extract_u64_large_value() {
        let line = r#"{"cache_read_input_tokens":199999}"#;
        assert_eq!(
            extract_json_u64(line, "cache_read_input_tokens"),
            Some(199_999)
        );
    }

    #[test]
    fn model_limit_known_and_default() {
        // Opus is a 1M-default family even without a marker (Claude Code's
        // current default for Opus 4.8 is the 1M window).
        assert_eq!(model_context_limit("claude-opus-4-8"), 1_000_000);
        // Older Sonnet/Haiku and unknown ids default to 200k.
        assert_eq!(model_context_limit("claude-sonnet-4-6"), 200_000);
        assert_eq!(model_context_limit("claude-haiku-4-5"), 200_000);
        assert_eq!(model_context_limit("totally-unknown"), 200_000);
    }

    #[test]
    fn model_limit_million_context_families() {
        // Fable 5 and Claude Mythos 5 default to 1M (128k output) with no
        // marker. Opus too.
        assert_eq!(model_context_limit("claude-fable-5"), 1_000_000);
        assert_eq!(model_context_limit("claude-mythos-5"), 1_000_000);
        assert_eq!(model_context_limit("Fable 5"), 1_000_000);
        assert_eq!(model_context_limit("claude-opus-4-8"), 1_000_000);
        // Older Sonnet stays 200k; the marked variant is 1M (marker wins).
        assert_eq!(model_context_limit("claude-sonnet-4-6"), 200_000);
        assert_eq!(model_context_limit("claude-sonnet-4-6[1m]"), 1_000_000);
    }

    #[test]
    fn model_limit_sonnet_5_5_defaults_to_million_with_marker_override() {
        for model in [
            "claude-sonnet-5-5",
            "claude-sonnet-5-5-20260928",
            "claude-sonnet-5.5",
            "Claude Sonnet 5.5",
            "CLAUDE-SONNET-5-5",
            "anthropic.claude-sonnet-5-5-v1:0",
        ] {
            assert_eq!(model_context_limit(model), 1_000_000, "{model}");
        }
        assert_eq!(model_context_limit("claude-sonnet-5-5[200k]"), 200_000);
        assert_eq!(model_context_limit("Sonnet 5.5 (500k)"), 500_000);
        assert_eq!(model_context_limit("claude-sonnet-4-6"), 200_000);
        assert_eq!(model_context_limit("claude-sonnet-5-4"), 200_000);
        assert_eq!(model_context_limit("claude-sonnet-5-50"), 200_000);
        assert_eq!(model_context_limit("claude-sonnet-5-5foo"), 200_000);
        assert_eq!(model_context_limit("sonnet"), 200_000);
    }

    #[test]
    fn sonnet_5_5_transcript_reports_million_context_without_marker() {
        let tail = concat!(
            r#"{"type":"assistant","message":{"model":"claude-sonnet-4-6","usage":{"input_tokens":100}}}"#,
            "\n",
            r#"{"type":"assistant","message":{"model":"claude-sonnet-5-5","usage":{"input_tokens":40000,"cache_read_input_tokens":5000,"cache_creation_input_tokens":200}}}"#,
            "\n",
            r#"{"type":"assistant","message":{"model":"<synthetic>","usage":{"input_tokens":0}}}"#,
        );
        let model = resolve_context_model(
            parse_model_from_tail(tail),
            Some("sonnet".to_owned()),
            Some("claude-sonnet-4-6".to_owned()),
        );
        assert_eq!(model, "claude-sonnet-5-5");
        let usage = parse_usage_from_tail(tail, &model).unwrap();
        assert_eq!(usage.used_tokens, 45_200);
        assert_eq!(usage.limit_tokens, 1_000_000);
    }

    #[test]
    fn model_limit_detects_1m_marker() {
        // The forms Claude Code / ccstatusline emit.
        assert_eq!(model_context_limit("claude-opus-4-8[1m]"), 1_000_000);
        assert_eq!(
            model_context_limit("claude-sonnet-4-5-20250929[1M]"),
            1_000_000
        );
        assert_eq!(model_context_limit("Opus 4.6 (1M context)"), 1_000_000);
        assert_eq!(model_context_limit("Opus 4.6 (1m)"), 1_000_000);
        assert_eq!(
            model_context_limit("Claude Opus 4.6 - 1M token context"),
            1_000_000
        );
        // Explicit k marker.
        assert_eq!(model_context_limit("some-model[200k]"), 200_000);
        assert_eq!(model_context_limit("some-model[500k]"), 500_000);
        // Decimal magnitude.
        assert_eq!(model_context_limit("x[1.0m]"), 1_000_000);
    }

    #[test]
    fn model_limit_ignores_bare_unit_without_context() {
        // A bare `1m` not inside brackets and not near "context" must NOT
        // trigger — guards against false positives on arbitrary ids.
        assert_eq!(model_context_limit("model-1m-variant"), 200_000);
    }

    #[test]
    fn resolve_context_model_prefers_live_session_over_project_history() {
        // The SSH kestrelgen bug: the live session runs Sonnet (200k), but the
        // project's dominant *historical* model in `lastModelUsage` is Opus
        // (1M). The session transcript must win so the meter reads 200k.
        let resolved = resolve_context_model(
            Some("claude-sonnet-4-6".to_string()), // read_session_model (live)
            None,                                  // profile (project session)
            Some("claude-opus-4-8".to_string()),   // read_project_model (history)
        );
        assert_eq!(resolved, "claude-sonnet-4-6");
        assert_eq!(model_context_limit(&resolved), 200_000);

        // No transcript yet → fall back to profile, then project.
        assert_eq!(
            resolve_context_model(None, Some("claude-opus-4-8".to_string()), None),
            "claude-opus-4-8"
        );
        assert_eq!(
            resolve_context_model(None, None, Some("claude-opus-4-8".to_string())),
            "claude-opus-4-8"
        );

        // A genuine 1M Opus session still resolves to 1M via the family default.
        assert_eq!(
            model_context_limit(&resolve_context_model(
                Some("claude-opus-4-8".to_string()),
                None,
                None
            )),
            1_000_000
        );

        // Empty strings are skipped, not treated as a resolved value.
        assert_eq!(
            resolve_context_model(
                Some(String::new()),
                Some(String::new()),
                Some("x".to_string())
            ),
            "x"
        );
        assert_eq!(resolve_context_model(None, None, None), String::new());
    }

    #[test]
    fn read_project_model_picks_dominant_non_haiku() {
        use std::io::Write;
        let dir = std::env::temp_dir().join(format!("muxdock_projmodel_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(".claude.json");
        let mut f = std::fs::File::create(&path).unwrap();
        // Haiku has the most tokens but must be skipped; between the two opus
        // ids the [1m] one dominates.
        write!(
            f,
            r#"{{"projects":{{"D:/install":{{"lastModelUsage":{{
                "claude-3-5-haiku-20241022":{{"inputTokens":999999,"outputTokens":0,"cacheReadInputTokens":0,"cacheCreationInputTokens":0}},
                "claude-opus-4-8[1m]":{{"inputTokens":50000,"outputTokens":40000,"cacheReadInputTokens":4000000,"cacheCreationInputTokens":1000000}},
                "claude-opus-4-8":{{"inputTokens":1000,"outputTokens":1000,"cacheReadInputTokens":2000,"cacheCreationInputTokens":3000}}
            }}}}}}}}"#
        )
        .unwrap();

        // Case- and separator-insensitive match.
        let m = read_project_model_from(&path, r"d:\install").unwrap();
        assert_eq!(m, "claude-opus-4-8[1m]");
        assert_eq!(model_context_limit(&m), 1_000_000);

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn read_project_model_prefers_marked_id_on_near_tie() {
        use std::io::Write;
        let dir =
            std::env::temp_dir().join(format!("muxdock_projmodel_tie_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(".claude.json");
        let mut f = std::fs::File::create(&path).unwrap();
        // Bare id has slightly MORE tokens, but within the near-tie window the
        // marker-bearing id must win so the 1M limit isn't downgraded to 200k.
        write!(
            f,
            r#"{{"projects":{{"D:/install":{{"lastModelUsage":{{
                "claude-opus-4-8":{{"inputTokens":105000,"outputTokens":0,"cacheReadInputTokens":0,"cacheCreationInputTokens":0}},
                "claude-opus-4-8[1m]":{{"inputTokens":100000,"outputTokens":0,"cacheReadInputTokens":0,"cacheCreationInputTokens":0}}
            }}}}}}}}"#
        )
        .unwrap();
        let m = read_project_model_from(&path, "D:/install").unwrap();
        assert_eq!(m, "claude-opus-4-8[1m]");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn parsed_project_model_keeps_full_context_marker_syntax() {
        let root = serde_json::json!({
            "projects": {
                "D:/small": {
                    "lastModelUsage": {
                        "claude-sonnet-4-6": { "inputTokens": 105_000 },
                        "claude-sonnet-4-6[200k]": { "inputTokens": 100_000 }
                    }
                },
                "D:/large": {
                    "lastModelUsage": {
                        "claude-sonnet-4-6": { "inputTokens": 105_000 },
                        "claude-sonnet-4-6[1.0m]": { "inputTokens": 100_000 }
                    }
                }
            }
        });

        assert_eq!(
            project_model_from_config(&root, r"d:\small").as_deref(),
            Some("claude-sonnet-4-6[200k]")
        );
        assert_eq!(
            project_model_from_config(&root, "D:/large").as_deref(),
            Some("claude-sonnet-4-6[1.0m]")
        );
    }

    #[test]
    fn read_project_model_missing_project_is_none() {
        use std::io::Write;
        let dir =
            std::env::temp_dir().join(format!("muxdock_projmodel_none_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(".claude.json");
        let mut f = std::fs::File::create(&path).unwrap();
        write!(
            f,
            r#"{{"projects":{{"/other":{{"lastModelUsage":{{}}}}}}}}"#
        )
        .unwrap();
        assert!(read_project_model_from(&path, "/git/plan").is_none());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn read_session_model_falls_back_to_transcript() {
        use std::io::Write;
        // Repro for the SSH `kestrelgen` bug: `.claude.json` lastModelUsage is
        // `{}` (this Claude Code leaves it empty per project), so
        // read_project_model returns None and the model would resolve to "".
        // The transcript still records the real model on every assistant turn;
        // reading it back + the opus family fallback restores the 1M limit.
        let dir = std::env::temp_dir().join(format!("muxdock_sessmodel_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("s.jsonl");
        let mut f = std::fs::File::create(&path).unwrap();
        writeln!(f, r#"{{"type":"user","message":{{"role":"user"}}}}"#).unwrap();
        writeln!(
            f,
            r#"{{"type":"assistant","message":{{"model":"claude-opus-4-8","usage":{{"input_tokens":100}}}}}}"#
        )
        .unwrap();
        // A trailing synthetic entry must be skipped, not reported as the model.
        writeln!(
            f,
            r#"{{"type":"assistant","message":{{"model":"<synthetic>"}}}}"#
        )
        .unwrap();

        let m = read_session_model(&path).unwrap();
        assert_eq!(m, "claude-opus-4-8");
        // The whole point: empty `model` → 200k (the bug); transcript → 1M.
        assert_eq!(model_context_limit(""), 200_000);
        assert_eq!(model_context_limit(&m), 1_000_000);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn read_session_model_missing_file_is_none() {
        let path = std::env::temp_dir().join("muxdock_no_such_transcript.jsonl");
        std::fs::remove_file(&path).ok();
        assert!(read_session_model(&path).is_none());
    }

    #[test]
    fn model_and_usage_survive_large_buried_tool_result() {
        use std::io::Write;
        // Busy-session repro: the last assistant turn's model+usage sit *before*
        // a huge tool_result that pushes them past the 64K window but within the
        // 256K escalation. A 64K-only scan returned None → the card flickered to
        // "Opus 4.8 · 200k · 0%" mid-turn (often during a subagent turn). The
        // escalating window must still find both.
        let dir = std::env::temp_dir().join(format!("muxdock_buried_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("s.jsonl");
        let mut f = std::fs::File::create(&path).unwrap();
        writeln!(
            f,
            r#"{{"type":"assistant","message":{{"model":"claude-opus-4-8","usage":{{"input_tokens":50000,"cache_read_input_tokens":40000}}}}}}"#
        )
        .unwrap();
        // ~120K tool_result line — larger than the 64K window, smaller than 256K.
        let big = "x".repeat(120_000);
        writeln!(f, r#"{{"type":"user","toolUseResult":"{big}"}}"#).unwrap();

        assert_eq!(
            read_session_model(&path).as_deref(),
            Some("claude-opus-4-8"),
            "model must be read from before the buried tool result"
        );
        let usage = read_session_usage(&path, "claude-opus-4-8").unwrap();
        assert!(
            usage.used_tokens > 0,
            "usage must be read from before the buried tool result"
        );
        assert_eq!(usage.limit_tokens, 1_000_000);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn parse_model_from_tail_cases() {
        let tail = "{\"model\":\"<synthetic>\"}\n{\"model\":\"claude-opus-4-8\"}\n{\"model\":\"\"}";
        assert_eq!(
            parse_model_from_tail(tail).as_deref(),
            Some("claude-opus-4-8")
        );
        assert_eq!(parse_model_from_tail("no model here"), None);
    }

    #[test]
    fn parse_usage_from_tail_returns_latest_context_usage() {
        let tail = concat!(
            r#"{"type":"assistant","message":{"usage":{"input_tokens":100,"output_tokens":10}}}"#,
            "\n",
            r#"{"type":"assistant","model":"claude-opus-4-8","message":{"usage":{"input_tokens":40000,"cache_read_input_tokens":5000,"cache_creation_input_tokens":200,"output_tokens":300}}}"#
        );
        let u = parse_usage_from_tail(tail, "claude-opus-4-8").unwrap();
        assert_eq!(u.used_tokens, 40000 + 5000 + 200);
        assert_eq!(u.limit_tokens, 1_000_000);
    }

    #[test]
    fn read_usage_last_line_wins() {
        use std::io::Write;
        let dir = std::env::temp_dir().join(format!("muxdock_usage_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("s.jsonl");
        let mut f = std::fs::File::create(&path).unwrap();
        // First assistant turn: small context.
        writeln!(
            f,
            r#"{{"type":"assistant","message":{{"usage":{{"input_tokens":100,"output_tokens":10}}}}}}"#
        )
        .unwrap();
        // Latest assistant turn: larger context — this one must win.
        writeln!(
            f,
            r#"{{"type":"assistant","message":{{"usage":{{"input_tokens":40000,"cache_read_input_tokens":5000,"cache_creation_input_tokens":200,"output_tokens":300}}}}}}"#
        )
        .unwrap();
        let u = read_session_usage(&path, "claude-opus-4-8").unwrap();
        // Context is input-side only: input + cache_read + cache_creation.
        // output_tokens (300) is excluded.
        assert_eq!(u.used_tokens, 40000 + 5000 + 200);
        // Opus defaults to the 1M window.
        assert_eq!(u.limit_tokens, 1_000_000);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn read_usage_survives_window_landing_mid_utf8() {
        // Regression: the tail-window seek (`file_len - window`) can land in
        // the middle of a multi-byte char when the transcript carries CJK text
        // (common in real sessions). A strict `read_to_string` of that window
        // errors and drops usage to None, hiding the context meter — and since
        // the offset shifts as the file grows, the same session flickers
        // context-on / context-off between events.
        //
        // Drive `scan_tail_for_usage` directly with a window deterministically
        // chosen so `file_len - window` is a UTF-8 continuation byte.
        use std::io::Write;
        let dir = std::env::temp_dir().join(format!("muxdock_usage_utf8_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("s.jsonl");
        let mut f = std::fs::File::create(&path).unwrap();
        // CJK padding (3-byte chars) followed by the usage line we must find.
        let pad = "我".repeat(2000);
        writeln!(f, r#"{{"type":"user","text":"{pad}"}}"#).unwrap();
        writeln!(
            f,
            r#"{{"type":"assistant","message":{{"usage":{{"input_tokens":40000,"cache_read_input_tokens":5000,"output_tokens":300}}}}}}"#
        )
        .unwrap();
        drop(f);

        let data = std::fs::read(&path).unwrap();
        let file_len = data.len();
        // Pick a window whose start offset is a continuation byte (0b10xxxxxx),
        // landing mid-char — and before the usage line so it's still in range.
        let off = (1..file_len)
            .find(|&off| data[off] & 0b1100_0000 == 0b1000_0000)
            .unwrap();
        let window = u64::try_from(file_len - off).unwrap();
        // Without the lossy decode this returns None (strict UTF-8 rejects the
        // partial leading char), hiding the context meter — the bug we fixed.
        let used = scan_tail_for_usage(&path, window).unwrap();
        assert_eq!(used, 40000 + 5000);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn usage_excludes_output_tokens() {
        // Context = input + cache_read + cache_creation; output_tokens is the
        // generated response, not request context, so it must NOT be counted.
        let line = r#"{"type":"assistant","message":{"usage":{"input_tokens":378,"cache_read_input_tokens":133835,"cache_creation_input_tokens":29461,"output_tokens":500}}}"#;
        assert_eq!(usage_tokens_on_line(line), Some(378 + 133_835 + 29461));
    }

    #[test]
    fn usage_output_only_line_is_none() {
        // A usage object carrying only output_tokens is not a context signal.
        let line = r#"{"usage":{"output_tokens":500}}"#;
        assert_eq!(usage_tokens_on_line(line), None);
    }

    #[test]
    fn usage_all_zero_input_side_is_none() {
        // Synthetic/aborted entry (e.g. what Claude writes for `/context`):
        // input-side fields are present but all zero → no context signal, so
        // the tail scan keeps looking for the last real usage line.
        let line = r#"{"type":"assistant","message":{"usage":{"input_tokens":0,"output_tokens":0,"cache_creation_input_tokens":0,"cache_read_input_tokens":0}}}"#;
        assert_eq!(usage_tokens_on_line(line), None);
    }

    #[test]
    fn read_usage_skips_trailing_zero_line() {
        use std::io::Write;
        // A real usage line followed by a zero-token `/context` entry: the
        // meter must report the real value, not 0.
        let dir = std::env::temp_dir().join(format!("muxdock_usage_zero_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("s.jsonl");
        let mut f = std::fs::File::create(&path).unwrap();
        writeln!(
            f,
            r#"{{"type":"assistant","message":{{"usage":{{"input_tokens":651,"cache_creation_input_tokens":16352,"cache_read_input_tokens":146525,"output_tokens":266}}}}}}"#
        )
        .unwrap();
        writeln!(
            f,
            r#"{{"type":"assistant","message":{{"usage":{{"input_tokens":0,"output_tokens":0,"cache_creation_input_tokens":0,"cache_read_input_tokens":0}}}}}}"#
        )
        .unwrap();
        let usage = read_session_usage(&path, "claude-opus-4-8").unwrap();
        assert_eq!(usage.used_tokens, 651 + 16352 + 146_525);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn read_usage_no_usage_line_is_none() {
        use std::io::Write;
        let dir = std::env::temp_dir().join(format!("muxdock_usage_none_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("s.jsonl");
        let mut f = std::fs::File::create(&path).unwrap();
        writeln!(f, r#"{{"type":"human","content":"hi"}}"#).unwrap();
        assert!(read_session_usage(&path, "claude-opus-4-8").is_none());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn parse_manifest_extracts_resolved_session() {
        // A process launched `--continue` still reports its *resolved* id here,
        // which is exactly what lets the dock follow `/clear`.
        let body = r#"{"pid":30856,"sessionId":"5fd6aea9-28c4-4239-86a0-215ce0ed750b","cwd":"D:\\git\\muxdock","status":"busy","updatedAt":1781190028277}"#;
        let m = parse_session_manifest(body).unwrap();
        assert_eq!(m.pid, 30_856);
        assert_eq!(m.session_id, "5fd6aea9-28c4-4239-86a0-215ce0ed750b");
        // `cwd` keeps JSON backslash escapes raw (the shared extractor only
        // collapses \n and \"); we key on session_id, so cwd is informational.
        assert_eq!(m.cwd, "D:\\\\git\\\\muxdock");
        assert_eq!(m.status, "busy");
        assert_eq!(m.updated_at_ms, 1_781_190_028_277);
    }

    #[test]
    fn parse_manifest_missing_session_is_none() {
        assert!(parse_session_manifest(r#"{"pid":1,"cwd":"x"}"#).is_none());
        assert!(parse_session_manifest(r#"{"sessionId":""}"#).is_none());
        assert!(parse_session_manifest("not json").is_none());
    }

    #[test]
    fn parse_manifest_extracts_name() {
        let body = r#"{"pid":27160,"sessionId":"4d12","cwd":"D:\\git\\muxdock","status":"busy","name":"fix-ssh-error-status","updatedAt":1781456772709}"#;
        let m = parse_session_manifest(body);
        assert_eq!(m.map(|m| m.name).as_deref(), Some("fix-ssh-error-status"));
    }

    #[test]
    fn parse_manifest_name_absent_is_empty() {
        let body = r#"{"sessionId":"a","status":"idle","updatedAt":1}"#;
        let m = parse_session_manifest(body);
        assert_eq!(m.map(|m| m.name).as_deref(), Some(""));
    }

    #[test]
    fn manifest_status_hint_maps_busy_idle() {
        use crate::agent_dock::StatusHint;
        let busy =
            parse_session_manifest(r#"{"sessionId":"a","status":"busy","updatedAt":1}"#).unwrap();
        assert_eq!(busy.status_hint(), Some(StatusHint::Running));

        let waiting =
            parse_session_manifest(r#"{"sessionId":"a","status":"waiting","updatedAt":1}"#)
                .unwrap();
        assert_eq!(waiting.status_hint(), Some(StatusHint::Waiting));

        let idle =
            parse_session_manifest(r#"{"sessionId":"a","status":"idle","updatedAt":1}"#).unwrap();
        assert_eq!(idle.status_hint(), Some(StatusHint::Idle));

        // Unknown / empty status → no hint.
        let other = parse_session_manifest(r#"{"sessionId":"a","status":"x"}"#).unwrap();
        assert_eq!(other.status_hint(), None);
        let none = parse_session_manifest(r#"{"sessionId":"a"}"#).unwrap();
        assert_eq!(none.status_hint(), None);
    }

    #[test]
    fn read_manifest_from_dir_roundtrip() {
        use std::io::Write;
        let dir = std::env::temp_dir().join(format!("muxdock_manifest_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pid = 4242u32;
        let mut f = std::fs::File::create(dir.join(format!("{pid}.json"))).unwrap();
        writeln!(
            f,
            r#"{{"pid":{pid},"sessionId":"abc-123","status":"idle"}}"#
        )
        .unwrap();
        let m = read_session_manifest_from(&dir, pid).unwrap();
        assert_eq!(m.pid, pid);
        assert_eq!(m.session_id, "abc-123");
        assert_eq!(m.status, "idle");
        // Missing pid → None.
        assert!(read_session_manifest_from(&dir, 9999).is_none());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn status_error_when_api_error_is_last_entry() {
        use std::io::Write;
        let dir = std::env::temp_dir().join(format!("muxdock_status_err_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("s.jsonl");
        let mut f = std::fs::File::create(&path).unwrap();
        writeln!(
            f,
            r#"{{"type":"user","timestamp":"2026-06-09T10:00:00.000Z","message":{{"content":"go"}}}}"#
        )
        .unwrap();
        // Real-shape API-error record (CJK quota message) as the LAST
        // conversational entry → session is stuck on it.
        writeln!(
            f,
            r#"{{"type":"assistant","timestamp":"2026-06-09T10:00:05.000Z","isApiErrorMessage":true,"message":{{"model":"<synthetic>","content":[{{"type":"text","text":"Please run /login · API Error: 403 令牌额度不足"}}]}}}}"#
        )
        .unwrap();
        let st = read_session_status(&path).unwrap();
        assert_eq!(st.error, Some((ErrorClass::Quota, Some(403))));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn status_clears_error_after_recovery() {
        use std::io::Write;
        let dir = std::env::temp_dir().join(format!("muxdock_status_rec_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("s.jsonl");
        let mut f = std::fs::File::create(&path).unwrap();
        // Error mid-transcript...
        writeln!(
            f,
            r#"{{"type":"assistant","timestamp":"2026-06-09T10:00:05.000Z","isApiErrorMessage":true,"message":{{"model":"<synthetic>","content":[{{"type":"text","text":"API Error: 529 overloaded"}}]}}}}"#
        )
        .unwrap();
        // ...followed by a normal assistant turn → recovered.
        writeln!(
            f,
            r#"{{"type":"assistant","timestamp":"2026-06-09T10:00:30.000Z","message":{{"model":"claude-opus-4-8","content":[{{"type":"text","text":"done"}}]}}}}"#
        )
        .unwrap();
        let st = read_session_status(&path).unwrap();
        assert_eq!(st.error, None, "newer message must clear the error");
        assert!(st.last_event_ms > 0);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn parse_transcript_status_flags_last_api_error() {
        let tail = concat!(
            r#"{"type":"user","timestamp":"2026-06-09T10:00:00.000Z","message":{"content":"go"}}"#,
            "\n",
            r#"{"type":"assistant","timestamp":"2026-06-09T10:00:05.000Z","isApiErrorMessage":true,"message":{"content":[{"type":"text","text":"API Error: 403 令牌额度不足"}]}}"#,
        );
        let st = parse_transcript_status(tail);
        assert_eq!(st.error, Some((ErrorClass::Quota, Some(403))));
        assert!(st.last_event_ms > 0);
    }

    #[test]
    fn parse_transcript_status_clears_after_recovery() {
        let tail = concat!(
            r#"{"type":"assistant","timestamp":"2026-06-09T10:00:05.000Z","isApiErrorMessage":true,"message":{"content":[{"type":"text","text":"API Error: 529 overloaded"}]}}"#,
            "\n",
            r#"{"type":"assistant","timestamp":"2026-06-09T10:00:30.000Z","message":{"content":[{"type":"text","text":"done"}]}}"#,
        );
        assert_eq!(parse_transcript_status(tail).error, None);
    }

    #[test]
    fn parse_transcript_status_tolerates_partial_first_line() {
        // A `tail -c` cut leaves a corrupt leading partial line — it must be
        // ignored, not crash, and the real error on the next line still wins.
        let tail = concat!(
            r#"sage":{"content":[{"type":"text","text":"truncated mid-object"#,
            "\n",
            r#"{"type":"assistant","timestamp":"2026-06-09T10:00:05.000Z","isApiErrorMessage":true,"message":{"content":[{"type":"text","text":"API Error: 529 overloaded"}]}}"#,
        );
        assert_eq!(
            parse_transcript_status(tail).error,
            Some((ErrorClass::Overloaded, Some(529)))
        );
    }

    #[test]
    fn parse_transcript_status_empty_is_default() {
        assert_eq!(parse_transcript_status(""), TranscriptStatus::default());
    }

    #[cfg(feature = "balance")]
    #[test]
    fn usage_api_both_buckets() {
        let body = r#"{"five_hour":{"utilization":68.0,"resets_at":"x"},
                       "seven_day":{"utilization":31.5,"resets_at":"y"}}"#;
        let u = parse_usage_api_response(body);
        assert_eq!(u.five_hour_pct, Some(68.0));
        assert_eq!(u.week_pct, Some(31.5));
    }

    #[cfg(feature = "balance")]
    #[test]
    fn usage_api_null_bucket_means_no_limit() {
        let body = r#"{"five_hour":null,"seven_day":{"utilization":10.0}}"#;
        let u = parse_usage_api_response(body);
        assert_eq!(u.five_hour_pct, None);
        assert_eq!(u.five_hour_resets_at, None);
        assert_eq!(u.week_pct, Some(10.0));
    }

    #[cfg(feature = "balance")]
    #[test]
    fn usage_api_plan_without_five_hour_limit_reports_only_the_week() {
        // Trimmed from a live 2026-11-15 response for a plan with no 5h limit.
        let body = r#"{"five_hour":null,
            "seven_day":{"utilization":7.0,"resets_at":"2026-11-17T04:00:00.118315+00:00",
                         "limit_dollars":null,"used_dollars":null},
            "seven_day_opus":null,"seven_day_sonnet":null,
            "limits":[{"kind":"weekly_all","group":"weekly","percent":7,
                       "resets_at":"2026-11-17T04:00:00.118315+00:00","is_active":true}]}"#;
        let u = parse_usage_api_response(body);
        assert_eq!(u.five_hour_pct, None);
        assert_eq!(u.five_hour_resets_at, None);
        assert_eq!(u.week_pct, Some(7.0));
        assert_eq!(u.week_resets_at, Some(1_794_888_000));
    }

    #[cfg(feature = "balance")]
    #[test]
    fn usage_api_missing_bucket_is_none() {
        let body = r#"{"seven_day":{"utilization":10.0}}"#;
        let u = parse_usage_api_response(body);
        assert_eq!(u.five_hour_pct, None);
        assert_eq!(u.week_pct, Some(10.0));
    }

    #[cfg(feature = "balance")]
    #[test]
    fn usage_api_garbage_is_all_none() {
        let u = parse_usage_api_response("not json");
        assert_eq!(u.five_hour_pct, None);
        assert_eq!(u.week_pct, None);
    }

    #[cfg(feature = "balance")]
    #[test]
    fn parse_usage_api_response_extracts_resets_at() {
        let body = r#"{"five_hour":{"utilization":68.0,"resets_at":"2026-06-24T11:00:00Z"},
                       "seven_day":{"utilization":31.5,"resets_at":"2026-06-30T00:00:00Z"}}"#;
        let u = parse_usage_api_response(body);
        assert_eq!(u.five_hour_pct, Some(68.0));
        assert_eq!(u.week_pct, Some(31.5));
        assert_eq!(u.five_hour_resets_at, Some(1_782_298_800));
        assert_eq!(u.week_resets_at, Some(1_782_777_600));
    }

    #[cfg(feature = "balance")]
    #[test]
    fn usage_api_reset_offsets_with_and_without_fractional_seconds() {
        let body = r#"{"five_hour":{"utilization":68.0,"resets_at":"2026-06-24T11:00:00+00:00"},
                       "seven_day":{"utilization":31.5,"resets_at":"2026-06-30T08:00:00.123456+08:00"}}"#;
        let u = parse_usage_api_response(body);
        assert_eq!(u.five_hour_pct, Some(68.0));
        assert_eq!(u.five_hour_resets_at, Some(1_782_298_800));
        assert_eq!(u.week_resets_at, Some(1_782_777_600));
    }

    #[cfg(feature = "balance")]
    #[test]
    fn parse_usage_api_response_missing_resets_is_none() {
        let body = r#"{"five_hour":{"utilization":10.0},"seven_day":null}"#;
        let u = parse_usage_api_response(body);
        assert_eq!(u.five_hour_resets_at, None);
        assert_eq!(u.week_resets_at, None);
    }

    #[test]
    fn oauth_token_absent_dir_is_none() {
        let tmp = std::env::temp_dir().join(format!("muxdock_cred_{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        assert_eq!(read_oauth_token_from(&tmp), None);
        std::fs::remove_dir_all(&tmp).ok();
    }

    #[test]
    fn oauth_token_parsed_from_file() {
        let tmp = std::env::temp_dir().join(format!("muxdock_cred2_{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        std::fs::write(
            tmp.join(".credentials.json"),
            r#"{"claudeAiOauth":{"accessToken":"tok-123"}}"#,
        )
        .unwrap();
        assert_eq!(read_oauth_token_from(&tmp), Some("tok-123".to_string()));
        std::fs::remove_dir_all(&tmp).ok();
    }

    // -- resolve_usage_endpoint_from ----------------------------------------

    #[test]
    fn usage_endpoint_subscription_token_always_anthropic() {
        // A real subscription token from the file always hits api.anthropic.com,
        // even when a gateway base URL is configured for the messages API.
        let ep = resolve_usage_endpoint_from(
            Some("sub-tok".into()),
            Some("gw-tok".into()),
            None,
            Some("https://gateway.example.net".into()),
        )
        .unwrap();
        assert_eq!(ep.token, "sub-tok");
        assert_eq!(ep.base_url, "https://api.anthropic.com");
    }

    #[test]
    fn usage_endpoint_does_not_fallback_to_gateway_token() {
        // A gateway token is not a Claude subscription credential and must not
        // be sent to the OAuth-only usage endpoint.
        assert_eq!(
            resolve_usage_endpoint_from(
                None,
                Some("gw-tok".into()),
                None,
                Some("https://gateway.example.net/".into()),
            ),
            None
        );
    }

    #[test]
    fn usage_endpoint_does_not_fallback_to_api_key() {
        assert_eq!(
            resolve_usage_endpoint_from(None, None, Some("key-tok".into()), None),
            None
        );
    }

    #[test]
    fn usage_endpoint_none_when_no_token() {
        assert_eq!(
            resolve_usage_endpoint_from(None, None, None, Some("https://x".into())),
            None
        );
        // Empty strings are treated as absent.
        assert_eq!(
            resolve_usage_endpoint_from(Some(String::new()), Some(String::new()), None, None),
            None
        );
    }

    #[test]
    fn parse_action_edit_uses_path_leaf() {
        let line = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","name":"Edit","input":{"file_path":"crates/muxdock-ui/src/agent_dock.rs"}}]}}"#;
        assert_eq!(
            parse_last_action(line).as_deref(),
            Some("Edit · agent_dock.rs")
        );
    }

    #[test]
    fn parse_action_bash_prefers_description_then_clips_command() {
        let with_desc = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","name":"Bash","input":{"command":"cargo test --workspace --all-features","description":"Run tests"}}]}}"#;
        assert_eq!(
            parse_last_action(with_desc).as_deref(),
            Some("Bash · Run tests")
        );

        let long_cmd = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","name":"Bash","input":{"command":"cargo test --workspace --all-features --no-fail-fast -- --nocapture"}}]}}"#;
        let got = parse_last_action(long_cmd).unwrap();
        assert!(
            got.starts_with("Bash · cargo test --workspace"),
            "got {got}"
        );
        assert!(got.ends_with('…'), "got {got}");
    }

    #[test]
    fn parse_action_grep_quotes_pattern() {
        let line = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","name":"Grep","input":{"pattern":"derive_status"}}]}}"#;
        assert_eq!(
            parse_last_action(line).as_deref(),
            Some("Grep · \"derive_status\"")
        );
    }

    #[test]
    fn parse_action_unknown_tool_uses_first_string_input() {
        let line = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","name":"Skill","input":{"skill":"superpowers:brainstorming"}}]}}"#;
        assert_eq!(
            parse_last_action(line).as_deref(),
            Some("Skill · superpowers:brainstorming")
        );
    }

    #[test]
    fn parse_action_takes_last_tool_use_and_skips_partial_first_line() {
        let tail = concat!(
            "ent\":[{\"type\":\"tool_use\"}]}}\n",
            r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","name":"Read","input":{"file_path":"a.rs"}}]}}"#,
            "\n",
            r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","name":"Edit","input":{"file_path":"b.rs"}}]}}"#,
        );
        assert_eq!(parse_last_action(tail).as_deref(), Some("Edit · b.rs"));
    }

    #[test]
    fn parse_action_none_when_text_only() {
        let line = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"hello"}]}}"#;
        assert_eq!(parse_last_action(line), None);
        assert_eq!(parse_last_action(""), None);
    }

    #[test]
    fn parse_subagent_single_type_and_description() {
        let line = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","name":"Task","input":{"subagent_type":"Explore","description":"Map left-panel UI structure"}}]}}"#;
        let sa = parse_last_subagent(line).unwrap();
        assert_eq!(sa.kinds, vec!["Explore".to_string()]);
        assert_eq!(
            sa.description.as_deref(),
            Some("Map left-panel UI structure")
        );
    }

    #[test]
    fn parse_subagent_parallel_lists_types_without_description() {
        let line = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","name":"Task","input":{"subagent_type":"Explore","description":"a"}},{"type":"tool_use","name":"Task","input":{"subagent_type":"Plan","description":"b"}},{"type":"tool_use","name":"Task","input":{"subagent_type":"general-purpose","description":"c"}}]}}"#;
        let sa = parse_last_subagent(line).unwrap();
        assert_eq!(
            sa.kinds,
            vec![
                "Explore".to_string(),
                "Plan".to_string(),
                "general-purpose".to_string()
            ]
        );
        assert_eq!(sa.description, None);
    }

    #[test]
    fn parse_subagent_none_when_latest_action_is_not_a_task() {
        // A Task earlier in the tail, but the latest tool_use is an Edit →
        // the subagent has returned and the parent moved on → no subagent line.
        let tail = concat!(
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Task","input":{"subagent_type":"Explore","description":"x"}}]}}"#,
            "\n",
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Edit","input":{"file_path":"a.rs"}}]}}"#,
        );
        assert_eq!(parse_last_subagent(tail), None);
    }

    #[test]
    fn parse_subagent_keys_off_last_block_within_one_entry() {
        // The verdict keys off the LAST tool_use in an entry, not whether the
        // entry contains a Task. `[Edit, Task]` → the latest action is the Task
        // (subagent in flight, only the Task contributes to `kinds`).
        let edit_then_task = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Edit","input":{"file_path":"a.rs"}},{"type":"tool_use","name":"Task","input":{"subagent_type":"Explore","description":"map UI"}}]}}"#;
        let sa = parse_last_subagent(edit_then_task).unwrap();
        assert_eq!(sa.kinds, vec!["Explore".to_string()]);
        assert_eq!(sa.description.as_deref(), Some("map UI"));
        // `[Task, Edit]` → the latest action is the Edit, so no subagent line.
        let task_then_edit = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Task","input":{"subagent_type":"Explore","description":"x"}},{"type":"tool_use","name":"Edit","input":{"file_path":"a.rs"}}]}}"#;
        assert_eq!(parse_last_subagent(task_then_edit), None);
    }

    #[test]
    fn parse_subagent_last_assistant_entry_wins() {
        // Two assistant turns each ending in a Task → the later one's subagent.
        let tail = concat!(
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Task","input":{"subagent_type":"Plan","description":"old"}}]}}"#,
            "\n",
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Task","input":{"subagent_type":"Explore","description":"new"}}]}}"#,
        );
        let sa = parse_last_subagent(tail).unwrap();
        assert_eq!(sa.kinds, vec!["Explore".to_string()]);
        assert_eq!(sa.description.as_deref(), Some("new"));
    }

    #[test]
    fn parse_subagent_skips_partial_first_line_and_none_when_text_only() {
        let partial = concat!(
            "type\":\"tool_use\"}]}}\n",
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"hi"}]}}"#,
        );
        assert_eq!(parse_last_subagent(partial), None);
        assert_eq!(parse_last_subagent(""), None);
    }

    #[test]
    fn parse_subagent_missing_type_falls_back_to_agent() {
        let line = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Task","input":{"description":"no type field"}}]}}"#;
        let sa = parse_last_subagent(line).unwrap();
        assert_eq!(sa.kinds, vec!["Agent".to_string()]);
        assert_eq!(sa.description.as_deref(), Some("no type field"));
    }

    #[test]
    fn child_agents_track_parallel_completion_by_tool_use_id() {
        use crate::agent_dock::ChildAgentStatus;

        let tail = concat!(
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"task-a","name":"Task","input":{"subagent_type":"Explore","description":"map UI"}},{"type":"tool_use","id":"task-b","name":"Agent","input":{"agent_type":"worker","description":"run tests"}}]}}"#,
            "\n",
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"task-a","content":"done"}]}}"#,
        );
        let children = parse_claude_child_agents(tail);
        assert_eq!(children.len(), 2);
        assert_eq!(children[0].name, "Explore");
        assert_eq!(children[0].status, ChildAgentStatus::Completed);
        assert_eq!(children[1].name, "worker");
        assert_eq!(children[1].status, ChildAgentStatus::Running);
    }

    #[test]
    fn child_agents_mark_error_interrupted_and_clear_after_next_tool() {
        use crate::agent_dock::ChildAgentStatus;

        let interrupted = concat!(
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"task-a","name":"Task","input":{"subagent_type":"Plan","description":"draft"}}]}}"#,
            "\n",
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"task-a","is_error":true}]}}"#,
        );
        let children = parse_claude_child_agents(interrupted);
        assert_eq!(children[0].status, ChildAgentStatus::Interrupted);

        let followed_by_edit = format!(
            "{interrupted}\n{}",
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"edit","name":"Edit","input":{"file_path":"a.rs"}}]}}"#
        );
        assert!(parse_claude_child_agents(&followed_by_edit).is_empty());

        let followed_by_prompt = format!(
            "{interrupted}\n{}",
            r#"{"type":"user","message":{"content":"start something else"}}"#
        );
        assert!(parse_claude_child_agents(&followed_by_prompt).is_empty());
    }

    #[test]
    fn working_line_keeps_spinner_glyph_and_detail() {
        let rows = vec![
            "  some content above".to_string(),
            "\u{2733} Photosynthesizing\u{2026} (3m 13s \u{00b7} \u{2193} 10.1k tokens)"
                .to_string(),
            "> ".to_string(),
        ];
        // The leading spinner glyph is kept as rendered (the dock mirrors it).
        assert_eq!(
            parse_claude_working_line(&rows).as_deref(),
            Some("\u{2733} Photosynthesizing\u{2026} (3m 13s \u{00b7} \u{2193} 10.1k tokens)")
        );
    }

    #[test]
    fn working_line_indexed_returns_matched_row() {
        let rows = vec![
            "  some content above".to_string(),
            "\u{2733} Photosynthesizing\u{2026} (3m 13s \u{00b7} \u{2193} 10.1k tokens)"
                .to_string(),
            "> ".to_string(),
        ];
        let (idx, body) = parse_claude_working_line_indexed(&rows).unwrap();
        assert_eq!(idx, 1);
        assert_eq!(
            body,
            "\u{2733} Photosynthesizing\u{2026} (3m 13s \u{00b7} \u{2193} 10.1k tokens)"
        );
    }

    #[test]
    fn retry_line_is_a_live_working_state() {
        let retry = "\u{2733} Unable to connect to API (ECONNRESET) \u{00b7} Retrying in 0s \u{00b7} attempt 4/10";
        let rows = vec![
            "response above".to_string(),
            retry.to_string(),
            String::new(),
        ];

        assert_eq!(
            parse_claude_retry_line_indexed(&rows),
            Some((1, retry.to_string()))
        );
        assert_eq!(parse_claude_working_line(&rows).as_deref(), Some(retry));
    }

    #[test]
    fn retry_line_requires_a_valid_attempt_counter_near_the_bottom() {
        let mut rows = vec![
            "Retrying in a moment after the attempt failed".to_string(),
            "\u{2733} Unable to connect to API \u{00b7} Retrying in 1s \u{00b7} attempt 11/10"
                .to_string(),
        ];
        rows.extend((0..6).map(|_| "terminal content".to_string()));
        rows.push("Retrying in 1s \u{00b7} attempt four/ten".to_string());

        assert_eq!(parse_claude_retry_line_indexed(&rows), None);
    }

    #[test]
    fn working_line_ignores_status_bar_with_paren_duration() {
        // The `/status`-style line has a parenthesized duration ("resets in 1h
        // 42m") but no gerund ellipsis — it must NOT be taken as the working line.
        let rows = vec![
            "Context \u{2591}\u{2591} 4% \u{2502} Usage 53% (resets in 1h 42m) | Weekly 79% (resets in 1d 1h)".to_string(),
            "> ".to_string(),
        ];
        assert_eq!(parse_claude_working_line(&rows), None);
    }

    #[test]
    fn working_line_trims_interrupt_hint() {
        let rows = vec!["\u{2733} Simmering\u{2026} (12s \u{00b7} esc to interrupt)".to_string()];
        assert_eq!(
            parse_claude_working_line(&rows).as_deref(),
            Some("\u{2733} Simmering\u{2026} (12s")
        );
    }

    #[test]
    fn working_line_none_when_no_status_line() {
        // No parenthesized duration anywhere → not a working line.
        let rows = vec![
            "> type a message".to_string(),
            "? for shortcuts".to_string(),
            String::new(),
        ];
        assert_eq!(parse_claude_working_line(&rows), None);
        assert_eq!(parse_claude_working_line(&[]), None);
    }

    #[test]
    fn working_line_picks_bottom_most_match() {
        // A parenthesized duration in scrollback above must not win over the
        // live status line near the bottom.
        let rows = vec![
            "ran build (2m 0s) earlier".to_string(),
            "\u{2733} Churning\u{2026} (5s \u{00b7} \u{2193} 1.2k tokens)".to_string(),
        ];
        assert_eq!(
            parse_claude_working_line(&rows).as_deref(),
            Some("\u{2733} Churning\u{2026} (5s \u{00b7} \u{2193} 1.2k tokens)")
        );
    }

    #[test]
    fn shell_wait_line_reads_live_claude_chrome() {
        let rows = vec![
            "9 tasks (8 done, 1 in progress, 0 open)".to_string(),
            "> wait for the command to finish".to_string(),
            "carol@nova:/git/kestrelgen".to_string(),
            "\u{25b6}\u{25b6} auto mode on \u{00b7} 3 shells \u{00b7} \u{2190} for agents"
                .to_string(),
            String::new(),
        ];
        assert_eq!(
            parse_claude_shell_wait_line_indexed(&rows),
            Some((3, "Waiting for 3 shells".to_string()))
        );
    }

    #[test]
    fn shell_wait_line_handles_singular_and_ignores_zero() {
        let one =
            vec!["accept edits mode on \u{00b7} 1 shell \u{00b7} \u{2190} for agents".to_string()];
        assert_eq!(
            parse_claude_shell_wait_line_indexed(&one),
            Some((0, "Waiting for 1 shell".to_string()))
        );
        let zero = vec!["auto mode on \u{00b7} 0 shells \u{00b7} \u{2190} for agents".to_string()];
        assert_eq!(parse_claude_shell_wait_line_indexed(&zero), None);
    }

    #[test]
    fn shell_wait_line_rejects_history_and_rows_far_from_chrome() {
        let prose = vec!["the log mentioned \u{00b7} 3 shells \u{00b7} yesterday".to_string()];
        assert_eq!(parse_claude_shell_wait_line_indexed(&prose), None);

        let mut far =
            vec!["auto mode on \u{00b7} 3 shells \u{00b7} \u{2190} for agents".to_string()];
        far.extend((0..6).map(|_| String::new()));
        assert_eq!(parse_claude_shell_wait_line_indexed(&far), None);
    }

    #[test]
    fn parse_last_human_message_picks_latest_skipping_commands() {
        let tail = concat!(
            r#"{"type":"user","message":{"role":"user","content":"first prompt"}}"#,
            "\n",
            r#"not json, ignored"#,
            "\n",
            r#"{"type":"user","message":{"role":"user","content":"/clear"}}"#,
            "\n",
            r#"{"type":"user","message":{"role":"user","content":"latest real prompt"}}"#,
            "\n",
        );
        // Latest non-`/`-command human message wins; the `/clear` line is skipped.
        assert_eq!(
            parse_last_human_message(tail).as_deref(),
            Some("latest real prompt")
        );
        // No human message anywhere → None.
        assert_eq!(
            parse_last_human_message(r#"{"type":"assistant","message":{}}"#),
            None
        );
    }

    #[test]
    fn parse_last_human_message_ignores_tool_results() {
        // A real prompt followed by a Bash tool_result (recorded as role:user
        // with command output). The task must stay the prompt, not the output.
        let tail = concat!(
            r#"{"type":"user","message":{"role":"user","content":"commit and push"}}"#,
            "\n",
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Bash","input":{"command":"git commit","description":"Commit and push"}}]}}"#,
            "\n",
            r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","content":"[master 08093c06] chore: stuff"}]}}"#,
            "\n",
        );
        assert_eq!(
            parse_last_human_message(tail).as_deref(),
            Some("commit and push")
        );
    }

    #[test]
    fn read_activity_combines_task_and_action() {
        let dir = std::env::temp_dir();
        let path = dir.join("muxdock_activity_combine.jsonl");
        let body = concat!(
            r#"{"type":"user","timestamp":"2026-06-13T10:00:00.000Z","message":{"role":"user","content":"add a description line to cards"}}"#,
            "\n",
            r#"{"type":"assistant","timestamp":"2026-06-13T10:00:01.000Z","message":{"role":"assistant","content":[{"type":"tool_use","name":"Edit","input":{"file_path":"src/agent_dock.rs"}}]}}"#,
            "\n",
        );
        std::fs::write(&path, body).unwrap();
        let act = read_session_activity(&path).unwrap();
        assert_eq!(act.task.as_deref(), Some("add a description line to cards"));
        assert_eq!(act.action.as_deref(), Some("Edit · agent_dock.rs"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn read_activity_task_only_when_no_tool() {
        let dir = std::env::temp_dir();
        let path = dir.join("muxdock_activity_taskonly.jsonl");
        let body = concat!(
            r#"{"type":"user","timestamp":"2026-06-13T10:00:00.000Z","message":{"role":"user","content":"hello there"}}"#,
            "\n",
            r#"{"type":"assistant","timestamp":"2026-06-13T10:00:01.000Z","message":{"role":"assistant","content":[{"type":"text","text":"hi"}]}}"#,
            "\n",
        );
        std::fs::write(&path, body).unwrap();
        let act = read_session_activity(&path).unwrap();
        assert_eq!(act.task.as_deref(), Some("hello there"));
        assert_eq!(act.action, None);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn read_activity_none_when_empty_file() {
        let dir = std::env::temp_dir();
        let path = dir.join("muxdock_activity_empty.jsonl");
        std::fs::write(&path, "").unwrap();
        assert_eq!(read_session_activity(&path), None);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn read_session_activity_sets_subagent_when_latest_is_task() {
        let dir = std::env::temp_dir();
        let path = dir.join("muxdock_activity_subagent.jsonl");
        std::fs::write(
            &path,
            concat!(
                r#"{"type":"user","message":{"role":"user","content":"please test the dock"}}"#,
                "\n",
                r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Task","input":{"subagent_type":"Explore","description":"map UI"}}]}}"#,
                "\n",
            ),
        )
        .unwrap();
        let act = read_session_activity(&path).unwrap();
        assert_eq!(act.action.as_deref(), Some("Task · map UI"));
        let sa = act.subagent.unwrap();
        assert_eq!(sa.kinds, vec!["Explore".to_string()]);
        assert_eq!(sa.description.as_deref(), Some("map UI"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn parse_ai_title_takes_last_entry() {
        let tail = concat!(
            "{\"type\":\"ai-title\",\"aiTitle\":\"old title\",\"sessionId\":\"s\"}\n",
            "{\"type\":\"last-prompt\",\"lastPrompt\":\"hi\"}\n",
            "{\"type\":\"ai-title\",\"aiTitle\":\"new title\",\"sessionId\":\"s\"}\n",
        );
        assert_eq!(parse_ai_title(tail).as_deref(), Some("new title"));
    }

    #[test]
    fn parse_ai_title_none_when_absent() {
        let tail = "{\"type\":\"mode\",\"mode\":\"normal\"}\n{\"type\":\"last-prompt\",\"lastPrompt\":\"x\"}";
        assert_eq!(parse_ai_title(tail), None);
    }

    #[test]
    fn parse_ai_title_skips_leading_partial_line() {
        // A `tail -c` cut can leave a partial first line; it must not break later matches.
        let tail = concat!(
            "Title\",\"sessionId\":\"s\"}\n",
            "{\"type\":\"ai-title\",\"aiTitle\":\"real title\",\"sessionId\":\"s\"}\n",
        );
        assert_eq!(parse_ai_title(tail).as_deref(), Some("real title"));
    }

    #[test]
    fn session_title_prefers_the_rename_title_like_resume() {
        // Claude Code re-appends its metadata as custom-title then ai-title.
        let tail = concat!(
            "{\"type\":\"custom-title\",\"customTitle\":\"老名字\",\"sessionId\":\"s\"}\n",
            "{\"type\":\"custom-title\",\"customTitle\":\"Agent dock 会话标签\",\"sessionId\":\"s\"}\n",
            "{\"type\":\"ai-title\",\"aiTitle\":\"generated title\",\"sessionId\":\"s\"}\n",
        );
        assert_eq!(
            parse_session_title(tail).as_deref(),
            Some("Agent dock 会话标签")
        );
    }

    #[test]
    fn session_title_falls_back_to_the_generated_title() {
        let tail = concat!(
            "{\"type\":\"ai-title\",\"aiTitle\":\"共享模式缩放时输入框消失\",\"sessionId\":\"s\"}\n",
            "{\"type\":\"last-prompt\",\"lastPrompt\":\"hi\",\"sessionId\":\"s\"}\n",
        );
        assert_eq!(
            parse_session_title(tail).as_deref(),
            Some("共享模式缩放时输入框消失")
        );
        assert_eq!(
            parse_session_title("{\"type\":\"mode\",\"mode\":\"normal\"}"),
            None
        );
    }

    #[test]
    fn session_title_ignores_a_message_that_mentions_the_record() {
        // A prompt quoting the record is escaped JSON, not a metadata line.
        let tail = concat!(
            r#"{"type":"user","message":{"role":"user","content":"{\"type\":\"custom-title\",\"customTitle\":\"fake\"}"}}"#,
            "\n",
            "{\"type\":\"ai-title\",\"aiTitle\":\"real title\",\"sessionId\":\"s\"}\n",
        );
        assert_eq!(parse_session_title(tail).as_deref(), Some("real title"));
    }

    #[test]
    fn read_session_title_reads_the_transcript_tail() {
        let path = std::env::temp_dir().join("muxdock_session_title_tail.jsonl");
        let mut body = String::from(
            "{\"type\":\"ai-title\",\"aiTitle\":\"early title\",\"sessionId\":\"s\"}\n",
        );
        // Push the early record out of the 8 KB window but keep it inside 64 KB.
        let filler = format!(
            "{{\"type\":\"user\",\"message\":{{\"role\":\"user\",\"content\":\"{}\"}}}}\n",
            "x".repeat(1_000)
        );
        for _ in 0..20 {
            body.push_str(&filler);
        }
        std::fs::write(&path, &body).unwrap();
        assert_eq!(read_session_title(&path).as_deref(), Some("early title"));

        body.push_str(
            "{\"type\":\"custom-title\",\"customTitle\":\"renamed\",\"sessionId\":\"s\"}\n",
        );
        std::fs::write(&path, &body).unwrap();
        assert_eq!(read_session_title(&path).as_deref(), Some("renamed"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn parse_effort_level_cases() {
        assert_eq!(
            parse_effort_level(r#"{"model":"x","effortLevel":"xhigh"}"#).as_deref(),
            Some("xhigh")
        );
        assert_eq!(
            parse_effort_level(r#"{"effortLevel":"medium"}"#).as_deref(),
            Some("medium")
        );
        assert_eq!(parse_effort_level(r#"{"model":"x"}"#), None);
        assert_eq!(parse_effort_level("not json"), None);
    }

    #[test]
    fn parse_effort_level_pretty_printed() {
        // The real ~/.claude/settings.json is pretty-printed with a space after
        // the colon — the shape that silently failed before (effort never showed).
        let settings = "{\n  \"model\": \"claude-opus-4-8[1m]\",\n  \"effortLevel\": \"xhigh\",\n  \"theme\": \"dark\"\n}";
        assert_eq!(parse_effort_level(settings).as_deref(), Some("xhigh"));
        // Extra whitespace variants.
        assert_eq!(
            parse_effort_level("{ \"effortLevel\" :   \"max\" }").as_deref(),
            Some("max")
        );
    }

    #[test]
    fn parse_settings_model_reads_only_the_top_level_key() {
        let settings = "\u{feff}{\n  \"model\": \"opus\",\n  \"effortLevel\": \"xhigh\"\n}";
        assert_eq!(parse_settings_model(settings).as_deref(), Some("opus"));
        assert_eq!(
            parse_settings_model(r#"{"model":"claude-opus-4-8[1m]"}"#).as_deref(),
            Some("claude-opus-4-8[1m]")
        );
        // A nested agent model is not the session's model.
        assert_eq!(
            parse_settings_model(r#"{"agents":{"x":{"model":"haiku"}}}"#),
            None
        );
        assert_eq!(parse_settings_model(r#"{"model":"default"}"#), None);
        assert_eq!(parse_settings_model(r#"{"model":"  "}"#), None);
        assert_eq!(parse_settings_model(r#"{"model":7}"#), None);
        assert_eq!(parse_settings_model("not json"), None);
    }

    #[test]
    fn configured_model_follows_claude_settings_precedence() {
        let root =
            std::env::temp_dir().join(format!("muxdock_configured_model_{}", std::process::id()));
        let project = root.join("project");
        let user = root.join("user");
        std::fs::create_dir_all(project.join(".claude")).unwrap();
        std::fs::create_dir_all(&user).unwrap();
        let write = |path: std::path::PathBuf, model: &str| {
            std::fs::write(path, format!(r#"{{"model":"{model}"}}"#)).unwrap();
        };

        assert_eq!(read_configured_model_in(&project, Some(&user)), None);
        write(user.join("settings.json"), "opus");
        assert_eq!(
            read_configured_model_in(&project, Some(&user)).as_deref(),
            Some("opus")
        );
        write(project.join(".claude").join("settings.json"), "sonnet");
        assert_eq!(
            read_configured_model_in(&project, Some(&user)).as_deref(),
            Some("sonnet")
        );
        write(project.join(".claude").join("settings.local.json"), "haiku");
        assert_eq!(
            read_configured_model_in(&project, Some(&user)).as_deref(),
            Some("haiku")
        );
        // A local file that names no model falls through to the next one.
        std::fs::write(
            project.join(".claude").join("settings.local.json"),
            r#"{"permissions":{}}"#,
        )
        .unwrap();
        assert_eq!(
            read_configured_model_in(&project, Some(&user)).as_deref(),
            Some("sonnet")
        );
        // An empty project path reads only the user's settings.
        assert_eq!(
            read_configured_model_in(std::path::Path::new(""), Some(&user)).as_deref(),
            Some("opus")
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn parse_user_prompts_skips_slash_commands_by_default_and_can_include_them() {
        let text = concat!(
            r#"{"type":"user","message":{"role":"user","content":"first prompt"}}"#,
            "\n",
            r#"{"type":"user","message":{"role":"user","content":"/context"}}"#,
            "\n",
            r#"{"type":"last-prompt","lastPrompt":"/clear"}"#,
            "\n",
        );

        assert_eq!(parse_user_prompts(text), vec!["first prompt".to_string()]);
        assert_eq!(
            parse_user_prompts_with_policy(
                text,
                crate::command_palette::SlashCommandPolicy::Include
            ),
            vec![
                "first prompt".to_string(),
                "/context".to_string(),
                "/clear".to_string(),
            ]
        );
    }

    #[test]
    fn parse_user_prompts_skips_tool_result_array_content() {
        let text = concat!(
            r#"{"type":"user","message":{"role":"user","content":"first prompt"}}"#,
            "\n",
            r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","content":"build output"}]}}"#,
            "\n",
            r#"{"type":"user","message":{"role":"user","content":"second prompt"}}"#,
        );

        assert_eq!(
            parse_user_prompts(text),
            vec!["first prompt".to_string(), "second prompt".to_string()]
        );
    }

    #[test]
    fn parse_user_prompts_preserves_long_prompt_full_text() {
        let long = "x".repeat(400);
        let text = format!(r#"{{"type":"user","message":{{"role":"user","content":"{long}"}}}}"#);

        let got = parse_user_prompts(&text);
        assert_eq!(got, vec![long]);
    }

    #[test]
    fn parse_user_prompts_reads_last_prompt_entry() {
        let text = r#"{"type":"last-prompt","lastPrompt":"reuse this"}"#;
        assert_eq!(parse_user_prompts(text), vec!["reuse this".to_string()]);
    }

    #[test]
    fn parse_history_prompts_filters_by_project_normalized() {
        let text = concat!(
            r#"{"display":"first","project":"D:\\git\\muxdock","sessionId":"a","timestamp":1}"#,
            "\n",
            r#"{"display":"/clear","project":"d:\\git\\muxdock","sessionId":"a","timestamp":2}"#,
            "\n",
            r#"{"display":"other","project":"D:\\git\\elsewhere","sessionId":"b","timestamp":3}"#,
            "\n",
            r#"{"display":"second","project":"d:/git/muxdock/","sessionId":"a","timestamp":4}"#,
        );
        // Case, separator, and trailing-slash variants all match; the `/clear`
        // command and the other-project entry are excluded. Each kept entry
        // carries its numeric `timestamp` and its `sessionId`.
        let got = parse_history_prompts(text, "d:\\git\\muxdock");
        assert_eq!(
            got,
            vec![
                PromptEntry {
                    ts_ms: Some(1),
                    text: "first".to_string(),
                    session_id: Some("a".to_string()),
                },
                PromptEntry {
                    ts_ms: Some(4),
                    text: "second".to_string(),
                    session_id: Some("a".to_string()),
                },
            ]
        );
    }

    #[test]
    fn parse_history_prompts_skips_slash_commands_by_default_and_can_include_them() {
        let text = concat!(
            r#"{"display":"first","project":"D:\\git\\muxdock","sessionId":"a","timestamp":1}"#,
            "\n",
            r#"{"display":"/context","project":"D:\\git\\muxdock","sessionId":"b","timestamp":2}"#,
        );

        let default = parse_history_prompts(text, "D:\\git\\muxdock");
        assert_eq!(default.len(), 1);
        assert_eq!(default[0].text, "first");

        let with_slash = parse_history_prompts_with_policy(
            text,
            "D:\\git\\muxdock",
            crate::command_palette::SlashCommandPolicy::Include,
        );
        assert_eq!(
            with_slash
                .iter()
                .map(|p| p.text.as_str())
                .collect::<Vec<_>>(),
            vec!["first", "/context"]
        );
    }

    #[test]
    fn history_prompts_without_session_id_are_kept_with_none() {
        let text = r#"{"display":"hi","project":"D:\\git\\muxdock","timestamp":1}"#;
        let got = parse_history_prompts(text, "D:\\git\\muxdock");
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].session_id, None);
    }
}
