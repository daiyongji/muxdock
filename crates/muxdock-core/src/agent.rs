//! `muxdock-core::agent` — agent adapters: argv assembly, banner-scrape
//! resume, and the static-dispatch enum that routes a [`profile::Agent`]
//! kind to the right adapter.
//!
//! Translated from `src/agent/{agent_adapter, adapter_claude_code,
//! adapter_opencode, adapter_shell}.{hpp,cpp}` at commit `0ae5368`.
//!
//! # Scope (spec §4.1)
//!
//! Static enum dispatch — no trait objects in v1. Token / cost
//! telemetry, the `OpenCode` key-interception side panel, agent events,
//! `is_busy` heuristic, and the Aider adapter are deferred to N7.
//! v1 ships exactly three adapters: `ClaudeCode`, `OpenCode`, `Shell`.
//!
//! `AgentKind::Custom` routes through `Shell` semantics (the Custom
//! profile kind supplies its own command; no "shell enhancements" are
//! appropriate).
//!
//! # Banner-scrape resume (ADR-0003)
//!
//! Claude Code's banner contains a session UUID (8-4-4-4-12 hex). The
//! adapter feeds streaming PTY output through a sliding-window scanner
//! and captures the first match. The captured `SessionMeta` is then
//! persisted via [`session::SessionStore`] and replayed on the next
//! launch via `prime_resume`.

use crate::profile::{Agent, AgentKind, Profile, Target};
use crate::session::SessionMeta;

/// Payload marker carried by muxdock's private OSC 777 frame.
///
/// An SSH launcher emits `ESC ] 777 ; <marker><pid> ST` before starting the
/// remote agent. The OSC is invisible to the terminal, while the adapter can
/// use the remote process id to select that process's Claude session manifest.
pub const REMOTE_PID_MARKER: &str = "MUXDOCK_REMOTE_PID=";

/// Concrete launch plan an integration translates to a real PTY spawn.
///
/// `target` carries the [`profile::Target`] verbatim — the actual
/// program/cwd transformation (local vs WSL vs SSH vs container) lives
/// in `muxdock-platform` (N2). Adapters here only adjust `args` (e.g.
/// adding `--continue`) and `env` (e.g. `CLICOLOR=1`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentLaunch {
    pub target: Target,
    /// Argv passed to the agent process (or to the wrapping shell when
    /// `kind == Shell`). Adapter-mutated.
    pub args: Vec<String>,
    /// Environment additions. Inherited; not a replacement set.
    pub env: std::collections::HashMap<String, String>,
    /// Optional explicit command (only set when `agent.kind == Custom`).
    pub command: Option<String>,
}

/// Static-dispatch adapter enum. Cheaper than `Box<dyn AgentAdapter>`
/// and easier to keep `Send`. Claude Code carries scrape state across
/// `parse_output` calls; the others are stateless.
#[derive(Debug)]
pub enum AgentAdapter {
    Shell,
    ClaudeCode(ClaudeCodeState),
    OpenCode,
}

/// Per-launch state for the Claude Code adapter — sliding window for
/// the UUID scanner + the captured `SessionMeta` + the resume meta
/// primed by the launcher.
#[derive(Debug, Default)]
pub struct ClaudeCodeState {
    /// Sliding window of recent stdout bytes, used to find the UUID.
    /// Capped at 128 bytes. Cleared once a UUID is captured (the UUID
    /// only appears in the boot banner).
    scan_buf: String,
    /// Sliding raw-byte window used to capture muxdock's private OSC 777
    /// remote-pid frame. Kept separate from `scan_buf` so finding either the
    /// marker or the banner UUID never stops the other scanner.
    remote_pid_scan_buf: Vec<u8>,
    /// Non-zero remote Claude process id captured from the private OSC frame.
    captured_remote_pid: Option<u32>,
    /// Captured session metadata. `id` populated when the banner UUID
    /// is found; `cwd` populated by `build_launch` from the target.
    captured: SessionMeta,
    /// Resume metadata primed by the launcher before `build_launch`.
    /// Adapter consults this to decide between fresh / `--continue` /
    /// `--resume <id>`.
    resume: SessionMeta,
}

/// Provider credentials to inject into the agent's environment at spawn time.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProviderEnv {
    pub api_key: String,
    pub base_url: String,
    pub model: String,
}

impl AgentAdapter {
    /// Factory: returns the adapter that matches `kind`. `Custom` routes
    /// through `Shell`. Never fails.
    #[must_use]
    pub fn for_kind(kind: AgentKind) -> Self {
        match kind {
            AgentKind::ClaudeCode => Self::ClaudeCode(ClaudeCodeState::default()),
            AgentKind::OpenCode => Self::OpenCode,
            // Aider is deferred (spec): fall back to a plain shell so an
            // existing TOML with `kind = "aider"` still launches *something*
            // rather than failing — the user keeps their tab.
            AgentKind::Shell | AgentKind::Custom | AgentKind::Aider => Self::Shell,
        }
    }

    /// Build an `AgentLaunch` from a profile. Subclass of "argv mutation":
    /// the target is passed through verbatim (platform layer transforms
    /// it later); only `args` / `env` / `command` get adapter-shaped.
    #[must_use]
    pub fn build_launch(&self, profile: &Profile) -> AgentLaunch {
        match self {
            Self::Shell => AgentLaunch {
                target: profile.target.clone(),
                args: profile.agent.args.clone(),
                env: profile.agent.env.clone(),
                command: profile.agent.command.clone(),
            },
            Self::ClaudeCode(state) => AgentLaunch {
                target: profile.target.clone(),
                args: claude_argv(&profile.agent, &state.resume),
                env: profile.agent.env.clone(),
                command: profile.agent.command.clone(),
            },
            Self::OpenCode => AgentLaunch {
                target: profile.target.clone(),
                args: opencode_argv(&profile.agent, &SessionMeta::default()),
                env: profile.agent.env.clone(),
                command: profile.agent.command.clone(),
            },
        }
    }

    /// Prime the resume meta. Must be called before `build_launch` if
    /// the launcher has a saved [`SessionMeta`] for this profile.
    /// No-op for `Shell` / `OpenCode` (v1 `OpenCode` has stateless resume —
    /// the launcher embeds `--session <id>` directly via `args`).
    pub fn prime_resume(&mut self, meta: SessionMeta) {
        if let Self::ClaudeCode(state) = self {
            state.resume = meta;
        }
    }

    /// Stream PTY bytes through the adapter. Returns the new captured
    /// `SessionMeta` if a UUID was just observed; `None` otherwise.
    /// Stateless for `Shell` / `OpenCode` — those return `None` always.
    ///
    /// ADR-0003: scan buffer is 128 bytes; UUID matching is shape-only
    /// (8-4-4-4-12 hex), version-agnostic.
    pub fn parse_output(&mut self, bytes: &[u8]) -> Option<&SessionMeta> {
        let Self::ClaudeCode(state) = self else {
            return None;
        };
        if bytes.is_empty() {
            return None;
        }

        if state.captured_remote_pid.is_none() {
            state.remote_pid_scan_buf.extend_from_slice(bytes);
            if let Some(pid) = find_remote_pid(&state.remote_pid_scan_buf) {
                state.captured_remote_pid = Some(pid);
                state.remote_pid_scan_buf.clear();
            } else if state.remote_pid_scan_buf.len() > REMOTE_PID_WINDOW {
                let drop = state.remote_pid_scan_buf.len() - REMOTE_PID_WINDOW;
                state.remote_pid_scan_buf.drain(..drop);
            }
        }

        if !state.captured.id.is_empty() {
            return None;
        }
        // UTF-8 lossy in case Claude's banner ever sneaks in non-UTF-8;
        // UUIDs are pure ASCII so the lossy decode never affects matches.
        let text = String::from_utf8_lossy(bytes);
        state.scan_buf.push_str(&text);
        if state.scan_buf.len() > UUID_WINDOW {
            let drop = state.scan_buf.len() - UUID_WINDOW;
            // Find the nearest char boundary at or after `drop` so we
            // don't slice mid-UTF-8 (Claude's banner contains emoji).
            let mut boundary = drop;
            while boundary < state.scan_buf.len() && !state.scan_buf.is_char_boundary(boundary) {
                boundary += 1;
            }
            state.scan_buf.drain(..boundary);
        }
        if let Some(uuid) = find_uuid(&state.scan_buf) {
            state.captured.id = uuid;
            state.scan_buf.clear();
            Some(&state.captured)
        } else {
            None
        }
    }

    /// The current captured session, if any. Empty `SessionMeta` until a
    /// UUID is observed (or for non-Claude adapters).
    #[must_use]
    pub fn captured_session(&self) -> &SessionMeta {
        if let Self::ClaudeCode(state) = self {
            return &state.captured;
        }
        empty_session_meta()
    }

    /// The remote Claude process id captured from muxdock's private OSC 777
    /// launch marker. `None` for local launches, invalid/zero markers, and
    /// non-Claude adapters.
    #[must_use]
    pub fn captured_remote_pid(&self) -> Option<u32> {
        if let Self::ClaudeCode(state) = self {
            return state.captured_remote_pid;
        }
        None
    }

    /// Set the captured session's `cwd`. Called by the launcher after
    /// `build_launch` so the eventual save-to-disk has a useful path
    /// even if banner-scrape misses. No-op for non-Claude adapters.
    pub fn set_captured_cwd(&mut self, cwd: String) {
        if let Self::ClaudeCode(state) = self {
            state.captured.cwd = cwd;
        }
    }

    /// Merge provider credentials into an `AgentLaunch`. Called by the
    /// launcher after `build_launch` when the profile has a `provider` set.
    /// Explicit `agent.env` entries in the profile always win (user override).
    pub fn inject_provider(launch: &mut AgentLaunch, kind: AgentKind, penv: &ProviderEnv) {
        match kind {
            AgentKind::ClaudeCode => {
                if !penv.api_key.is_empty() {
                    launch
                        .env
                        .entry("ANTHROPIC_API_KEY".to_string())
                        .or_insert_with(|| penv.api_key.clone());
                }
                if !penv.base_url.is_empty() {
                    launch
                        .env
                        .entry("ANTHROPIC_BASE_URL".to_string())
                        .or_insert_with(|| penv.base_url.clone());
                }
                if !penv.model.is_empty() && !launch.args.iter().any(|a| a == "--model") {
                    launch.args.push("--model".to_string());
                    launch.args.push(penv.model.clone());
                }
            }
            AgentKind::OpenCode => {
                if !penv.api_key.is_empty() {
                    launch
                        .env
                        .entry("ANTHROPIC_API_KEY".to_string())
                        .or_insert_with(|| penv.api_key.clone());
                }
                if !penv.base_url.is_empty() {
                    launch
                        .env
                        .entry("OPENAI_BASE_URL".to_string())
                        .or_insert_with(|| penv.base_url.clone());
                }
            }
            AgentKind::Shell | AgentKind::Custom | AgentKind::Aider => {
                if !penv.api_key.is_empty() {
                    launch
                        .env
                        .entry("API_KEY".to_string())
                        .or_insert_with(|| penv.api_key.clone());
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// argv assembly helpers (per-adapter)
// ---------------------------------------------------------------------------

/// `claude` argv: `--continue` (no id) or `--resume <id>` (primed).
/// User-supplied `--continue` / `-c` / `--resume` / `-r` always wins —
/// we never double-add.
fn claude_argv(agent: &Agent, resume: &SessionMeta) -> Vec<String> {
    let mut argv = agent.args.clone();
    let has = |a: &str| argv.iter().any(|x| x == a);
    if !agent.auto_resume {
        return argv;
    }
    if !resume.id.is_empty() {
        if !has("--resume") && !has("-r") {
            argv.push("--resume".to_string());
            argv.push(resume.id.clone());
        }
    } else if !has("--continue") && !has("-c") && !has("--resume") && !has("-r") {
        argv.push("--continue".to_string());
    }
    argv
}

/// `opencode` argv: `--session <id>` (primed) or `--continue` (no id).
fn opencode_argv(agent: &Agent, resume: &SessionMeta) -> Vec<String> {
    let mut argv = agent.args.clone();
    let has = |a: &str| argv.iter().any(|x| x == a);
    if !agent.auto_resume {
        return argv;
    }
    if !resume.id.is_empty() {
        if !has("--session") {
            argv.push("--session".to_string());
            argv.push(resume.id.clone());
        }
    } else if !has("--continue") && !has("-c") {
        argv.push("--continue".to_string());
    }
    argv
}

// ---------------------------------------------------------------------------
// UUID scanner
// ---------------------------------------------------------------------------

const UUID_WINDOW: usize = 128;
const REMOTE_PID_WINDOW: usize = 128;
const REMOTE_PID_OSC_PREFIX: &[u8] = b"\x1b]777;MUXDOCK_REMOTE_PID=";

/// Find a complete private OSC 777 remote-pid frame. Both standard OSC
/// terminators are accepted: BEL and ST (`ESC \\`).
fn find_remote_pid(buf: &[u8]) -> Option<u32> {
    let mut search_from = 0;
    while search_from + REMOTE_PID_OSC_PREFIX.len() <= buf.len() {
        let relative = buf[search_from..]
            .windows(REMOTE_PID_OSC_PREFIX.len())
            .position(|window| window == REMOTE_PID_OSC_PREFIX)?;
        let value_start = search_from + relative + REMOTE_PID_OSC_PREFIX.len();
        if let Some(value_end) = find_osc_terminator(buf, value_start) {
            if let Some(pid) = parse_nonzero_u32_decimal(&buf[value_start..value_end]) {
                return Some(pid);
            }
            search_from = value_end + 1;
        } else {
            // A later OSC introducer restarts an unterminated sequence. Keep
            // scanning so a malformed frame cannot hide a valid later one.
            search_from = value_start;
        }
    }
    None
}

fn find_osc_terminator(buf: &[u8], start: usize) -> Option<usize> {
    (start..buf.len())
        .find(|&i| buf[i] == 0x07 || (buf[i] == 0x1b && buf.get(i + 1).copied() == Some(b'\\')))
}

fn parse_nonzero_u32_decimal(bytes: &[u8]) -> Option<u32> {
    if bytes.is_empty() {
        return None;
    }
    let value = bytes.iter().try_fold(0u32, |value, &byte| {
        if !byte.is_ascii_digit() {
            return None;
        }
        value.checked_mul(10)?.checked_add(u32::from(byte - b'0'))
    })?;
    (value != 0).then_some(value)
}

fn empty_session_meta() -> &'static SessionMeta {
    static EMPTY: std::sync::OnceLock<SessionMeta> = std::sync::OnceLock::new();
    EMPTY.get_or_init(SessionMeta::default)
}

const fn is_hex(c: u8) -> bool {
    c.is_ascii_hexdigit()
}

/// 8-4-4-4-12 hex with `-` separators; case-insensitive. Matches Claude
/// Code's banner UUID shape.
fn looks_like_uuid(s: &[u8]) -> bool {
    if s.len() != 36 {
        return false;
    }
    for (i, &c) in s.iter().enumerate() {
        if matches!(i, 8 | 13 | 18 | 23) {
            if c != b'-' {
                return false;
            }
        } else if !is_hex(c) {
            return false;
        }
    }
    true
}

/// How a UUID-shaped run ends in the scan buffer.
enum UuidEnd {
    /// Followed by a separator: a UUID standing on its own.
    Free,
    /// Followed by a name or path character: part of a longer token.
    Joined,
    /// At the end of the buffer: the next read decides.
    Unknown,
}

fn uuid_end(bytes: &[u8], end: usize) -> UuidEnd {
    let joins = |c: u8| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'/' | b'\\');
    match bytes.get(end) {
        None => UuidEnd::Unknown,
        Some(&c) if joins(c) => UuidEnd::Joined,
        // `<uuid>.png` is a file name; `<uuid>.` ending a sentence is not.
        Some(b'.') => match bytes.get(end + 1) {
            None => UuidEnd::Unknown,
            Some(c) if c.is_ascii_alphanumeric() => UuidEnd::Joined,
            Some(_) => UuidEnd::Free,
        },
        Some(_) => UuidEnd::Free,
    }
}

/// Find a 36-byte UUID in `buf`. Returns the first match; empty when
/// nothing matches. Sliding-window scan — Claude's banner varies across
/// versions, so the match is shape-only (no anchor / context required),
/// except that a UUID inside a longer token is skipped (ADR-0298): a pasted
/// `@.muxdock/upload/<uuid>-V6FPCOzb.png` was taken as the session id, and
/// Enter-to-relaunch then resumed a conversation that never existed. A
/// preceding letter or digit is allowed, because styled text follows an
/// escape sequence whose final byte is a letter (`ESC[1m<uuid>`). A UUID at
/// the end of the buffer waits for the next read.
fn find_uuid(buf: &str) -> Option<String> {
    let bytes = buf.as_bytes();
    if bytes.len() < 36 {
        return None;
    }
    for i in 0..=bytes.len() - 36 {
        let win = &bytes[i..i + 36];
        if !looks_like_uuid(win) {
            continue;
        }
        if i > 0 && matches!(bytes[i - 1], b'-' | b'_' | b'.' | b'/' | b'\\') {
            continue;
        }
        match uuid_end(bytes, i + 36) {
            UuidEnd::Joined => continue,
            UuidEnd::Unknown => return None,
            UuidEnd::Free => {}
        }
        // Safe: looks_like_uuid passes only when every byte is ASCII.
        #[allow(clippy::expect_used)]
        return Some(
            std::str::from_utf8(win)
                .expect("uuid window is ASCII by construction")
                .to_string(),
        );
    }
    None
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic)]
    use super::*;
    use crate::profile::{Agent, AgentKind, LocalTarget, Profile, Target};

    fn profile(kind: AgentKind, args: Vec<String>, auto_resume: bool) -> Profile {
        Profile {
            id: "p".into(),
            name: "P".into(),
            target: Target::Local(LocalTarget::default()),
            agent: Agent {
                kind,
                args,
                auto_resume,
                ..Agent::default()
            },
            ..Profile::default()
        }
    }

    // -- factory ------------------------------------------------------------

    #[test]
    fn for_kind_returns_matching_adapter() {
        assert!(matches!(
            AgentAdapter::for_kind(AgentKind::ClaudeCode),
            AgentAdapter::ClaudeCode(_)
        ));
        assert!(matches!(
            AgentAdapter::for_kind(AgentKind::OpenCode),
            AgentAdapter::OpenCode
        ));
        assert!(matches!(
            AgentAdapter::for_kind(AgentKind::Shell),
            AgentAdapter::Shell
        ));
        assert!(matches!(
            AgentAdapter::for_kind(AgentKind::Custom),
            AgentAdapter::Shell
        ));
        // Aider is deferred → falls back to Shell.
        assert!(matches!(
            AgentAdapter::for_kind(AgentKind::Aider),
            AgentAdapter::Shell
        ));
    }

    // -- shell --------------------------------------------------------------

    #[test]
    fn shell_passes_args_through_untouched() {
        let p = profile(AgentKind::Shell, vec!["--foo".into(), "bar".into()], true);
        let a = AgentAdapter::for_kind(AgentKind::Shell);
        let l = a.build_launch(&p);
        assert_eq!(l.args, vec!["--foo".to_string(), "bar".to_string()]);
    }

    #[test]
    fn custom_routes_through_shell_semantics() {
        let mut p = profile(AgentKind::Custom, vec!["whoami".into()], true);
        p.agent.command = Some("whoami".into());
        let a = AgentAdapter::for_kind(AgentKind::Custom);
        assert!(matches!(a, AgentAdapter::Shell));
        let l = a.build_launch(&p);
        assert_eq!(l.args, vec!["whoami".to_string()]);
        assert_eq!(l.command.as_deref(), Some("whoami"));
    }

    // -- claude code argv ---------------------------------------------------

    #[test]
    fn claude_code_appends_continue_when_auto_resume_and_no_id() {
        let p = profile(AgentKind::ClaudeCode, vec![], true);
        let a = AgentAdapter::for_kind(AgentKind::ClaudeCode);
        let l = a.build_launch(&p);
        assert_eq!(l.args, vec!["--continue".to_string()]);
    }

    #[test]
    fn claude_code_uses_resume_id_when_primed() {
        let p = profile(AgentKind::ClaudeCode, vec![], true);
        let mut a = AgentAdapter::for_kind(AgentKind::ClaudeCode);
        a.prime_resume(SessionMeta {
            id: "abc-123".into(),
            cwd: "/tmp".into(),
            last_active: None,
        });
        let l = a.build_launch(&p);
        assert_eq!(l.args, vec!["--resume".to_string(), "abc-123".to_string()]);
    }

    #[test]
    fn claude_code_respects_auto_resume_false() {
        let p = profile(AgentKind::ClaudeCode, vec![], false);
        let mut a = AgentAdapter::for_kind(AgentKind::ClaudeCode);
        a.prime_resume(SessionMeta {
            id: "abc-123".into(),
            ..SessionMeta::default()
        });
        let l = a.build_launch(&p);
        assert!(l.args.is_empty());
    }

    #[test]
    fn claude_code_does_not_double_add_continue() {
        let p = profile(AgentKind::ClaudeCode, vec!["--continue".into()], true);
        let a = AgentAdapter::for_kind(AgentKind::ClaudeCode);
        let l = a.build_launch(&p);
        assert_eq!(l.args, vec!["--continue".to_string()]);
    }

    #[test]
    fn claude_code_does_not_double_add_resume_short_form() {
        let p = profile(
            AgentKind::ClaudeCode,
            vec!["-r".into(), "manual-id".into()],
            true,
        );
        let mut a = AgentAdapter::for_kind(AgentKind::ClaudeCode);
        a.prime_resume(SessionMeta {
            id: "from-disk".into(),
            ..SessionMeta::default()
        });
        let l = a.build_launch(&p);
        // User's `-r manual-id` wins; adapter doesn't append `--resume`.
        assert_eq!(l.args, vec!["-r".to_string(), "manual-id".to_string()]);
    }

    // -- opencode argv ------------------------------------------------------

    #[test]
    fn opencode_adds_continue_or_session() {
        let p = profile(AgentKind::OpenCode, vec![], true);
        let a = AgentAdapter::for_kind(AgentKind::OpenCode);
        let l = a.build_launch(&p);
        assert_eq!(l.args, vec!["--continue".to_string()]);
    }

    // OpenCode in v1 doesn't store resume across launches yet (the
    // launcher has to embed `--session <id>` directly via profile.args
    // — see commit message). The adapter still honours user-supplied
    // `--session`: when there's a primed resume id, it never duplicates
    // it; with no primed id, the adapter still appends `--continue`
    // because `--session` and `--continue` are independent flags
    // (matches the C++ logic exactly).
    #[test]
    fn opencode_does_not_double_add_session_when_primed() {
        let p = profile(
            AgentKind::OpenCode,
            vec!["--session".into(), "manual".into()],
            true,
        );
        let mut a = AgentAdapter::for_kind(AgentKind::OpenCode);
        // Force a primed resume by faking the launcher path.
        a.prime_resume(SessionMeta {
            id: "from-disk".into(),
            ..SessionMeta::default()
        });
        // OpenCode in this enum currently ignores prime_resume (v1 stateless),
        // so build_launch sees an empty resume.id and adds --continue.
        // The user's --session manual is preserved verbatim; --continue is
        // appended because it's independent of --session.
        let l = a.build_launch(&p);
        assert_eq!(
            l.args,
            vec![
                "--session".to_string(),
                "manual".to_string(),
                "--continue".to_string()
            ]
        );
    }

    // -- claude code banner scrape ------------------------------------------

    fn make_claude() -> AgentAdapter {
        AgentAdapter::for_kind(AgentKind::ClaudeCode)
    }

    #[test]
    fn claude_code_scrapes_uuid_from_banner_bytes() {
        let mut a = make_claude();
        let banner = "Welcome to Claude Code\nsession 12345678-1234-5678-9abc-1234567890ab ready\n";
        let captured = a.parse_output(banner.as_bytes());
        assert_eq!(
            captured.map(|m| m.id.clone()),
            Some("12345678-1234-5678-9abc-1234567890ab".to_string())
        );
        assert_eq!(
            a.captured_session().id,
            "12345678-1234-5678-9abc-1234567890ab"
        );
    }

    #[test]
    fn claude_code_tolerates_uuid_split_across_two_reads() {
        let mut a = make_claude();
        // Split mid-UUID.
        let one = "boot 12345678-1234-5678";
        let two = "-9abc-1234567890ab tail";
        assert!(a.parse_output(one.as_bytes()).is_none());
        let captured = a.parse_output(two.as_bytes());
        assert!(captured.is_some());
        assert_eq!(
            a.captured_session().id,
            "12345678-1234-5678-9abc-1234567890ab"
        );
    }

    #[test]
    fn claude_code_captures_remote_pid_osc_split_across_reads() {
        let mut a = make_claude();
        assert!(a.parse_output(b"\x1b]777;MUXDOCK_REMOTE_").is_none());
        assert_eq!(a.captured_remote_pid(), None);

        assert!(a.parse_output(b"PID=4242\x1b\\").is_none());
        assert_eq!(a.captured_remote_pid(), Some(4242));
    }

    #[test]
    fn claude_code_ignores_invalid_remote_pid_osc_values() {
        let mut a = make_claude();
        for value in ["0", "-1", "12x", "4294967296"] {
            let frame = format!("\x1b]777;{REMOTE_PID_MARKER}{value}\x07");
            assert!(a.parse_output(frame.as_bytes()).is_none());
            assert_eq!(a.captured_remote_pid(), None);
        }

        // An invalid marker must not poison the scanner for a later valid one.
        let valid = format!("\x1b]777;{REMOTE_PID_MARKER}77\x07");
        assert!(a.parse_output(valid.as_bytes()).is_none());
        assert_eq!(a.captured_remote_pid(), Some(77));
    }

    #[test]
    fn claude_code_remote_pid_and_uuid_capture_coexist() {
        let mut a = make_claude();
        let output = format!(
            "session 12345678-1234-5678-9abc-1234567890ab\n\x1b]777;{REMOTE_PID_MARKER}9012\x1b\\"
        );
        let captured = a.parse_output(output.as_bytes());
        assert_eq!(
            captured.map(|m| m.id.as_str()),
            Some("12345678-1234-5678-9abc-1234567890ab")
        );
        assert_eq!(a.captured_remote_pid(), Some(9012));
    }

    #[test]
    fn claude_code_stops_scanning_after_first_match() {
        let mut a = make_claude();
        let banner = "session 12345678-1234-5678-9abc-1234567890ab\n";
        a.parse_output(banner.as_bytes());
        // Now feed a *different* UUID; the adapter must ignore it.
        let later = "second deadbeef-cafe-feed-face-deadbeefcafe\n";
        assert!(a.parse_output(later.as_bytes()).is_none());
        assert_eq!(
            a.captured_session().id,
            "12345678-1234-5678-9abc-1234567890ab"
        );
    }

    #[test]
    fn claude_code_skips_a_uuid_inside_a_file_name_or_path() {
        // A pasted attachment named after a UUID is echoed in the input box.
        let mut a = make_claude();
        let echo = "> see @.muxdock/upload/0f1e2d3c-4b5a-4968-8776-a5b4c3d2e1f0-V6FPCOzb.png\n";
        assert!(a.parse_output(echo.as_bytes()).is_none());
        for token in [
            "/tmp/12345678-1234-5678-9abc-1234567890ab/out ",
            "12345678-1234-5678-9abc-1234567890ab.jsonl ",
            "req_12345678-1234-5678-9abc-1234567890ab ",
            "12345678-1234-5678-9abc-1234567890ab_2 ",
        ] {
            assert!(a.parse_output(token.as_bytes()).is_none(), "{token}");
        }
        assert!(a.captured_session().id.is_empty());

        // A UUID standing on its own is still taken, also when styled or
        // ending a sentence.
        let captured =
            a.parse_output(b"session \x1b[1m12345678-1234-5678-9abc-1234567890ab\x1b[0m.\n");
        assert_eq!(
            captured.map(|m| m.id.as_str()),
            Some("12345678-1234-5678-9abc-1234567890ab")
        );
    }

    #[test]
    fn claude_code_waits_for_the_byte_after_a_uuid() {
        // The read ends right after the UUID; the next read shows it is the
        // start of a file name.
        let mut a = make_claude();
        assert!(
            a.parse_output(b"@.muxdock/upload/x 0f1e2d3c-4b5a-4968-8776-a5b4c3d2e1f0")
                .is_none()
        );
        assert!(a.parse_output(b"-V6FPCOzb.png\n").is_none());
        assert!(a.captured_session().id.is_empty());

        let mut a = make_claude();
        assert!(
            a.parse_output(b"id 12345678-1234-5678-9abc-1234567890ab")
                .is_none()
        );
        assert!(a.parse_output(b"\r\n").is_some());
        assert_eq!(
            a.captured_session().id,
            "12345678-1234-5678-9abc-1234567890ab"
        );
    }

    #[test]
    fn claude_code_ignores_non_uuid_hex_strings() {
        let mut a = make_claude();
        // 36 hex chars but no dashes.
        let bad = "1234567812345678abcdef9abc1234567890ab\n";
        assert!(a.parse_output(bad.as_bytes()).is_none());
        assert!(a.captured_session().id.is_empty());
    }

    #[test]
    fn claude_code_resets_scan_state_on_fresh_launch() {
        let mut a = make_claude();
        a.parse_output(b"junk before");
        // Simulate a fresh launch by rebuilding state via for_kind.
        a = make_claude();
        let captured = a.parse_output(b"session 12345678-1234-5678-9abc-1234567890ab\n");
        assert!(captured.is_some());
    }

    #[test]
    fn claude_code_tracks_captured_cwd_via_setter() {
        let mut a = make_claude();
        a.set_captured_cwd("/work".into());
        assert_eq!(a.captured_session().cwd, "/work");
    }

    #[test]
    fn shell_parse_output_returns_none() {
        let mut a = AgentAdapter::for_kind(AgentKind::Shell);
        assert!(a.parse_output(b"any bytes").is_none());
        assert_eq!(a.captured_remote_pid(), None);
    }

    #[test]
    fn opencode_parse_output_returns_none() {
        let mut a = AgentAdapter::for_kind(AgentKind::OpenCode);
        assert!(a.parse_output(b"any bytes").is_none());
    }

    // -- provider injection ---------------------------------------------------

    #[test]
    fn inject_provider_sets_anthropic_env_for_claude_code() {
        let p = profile(AgentKind::ClaudeCode, vec![], true);
        let a = AgentAdapter::for_kind(AgentKind::ClaudeCode);
        let mut launch = a.build_launch(&p);
        let penv = ProviderEnv {
            api_key: "sk-test".into(),
            base_url: "https://relay.example.com".into(),
            model: "claude-opus-4-7".into(),
        };
        AgentAdapter::inject_provider(&mut launch, AgentKind::ClaudeCode, &penv);
        assert_eq!(launch.env.get("ANTHROPIC_API_KEY").unwrap(), "sk-test");
        assert_eq!(
            launch.env.get("ANTHROPIC_BASE_URL").unwrap(),
            "https://relay.example.com"
        );
        assert!(launch.args.contains(&"--model".to_string()));
        assert!(launch.args.contains(&"claude-opus-4-7".to_string()));
    }

    #[test]
    fn inject_provider_does_not_override_explicit_env() {
        let mut p = profile(AgentKind::ClaudeCode, vec![], true);
        p.agent
            .env
            .insert("ANTHROPIC_API_KEY".into(), "user-key".into());
        let a = AgentAdapter::for_kind(AgentKind::ClaudeCode);
        let mut launch = a.build_launch(&p);
        let penv = ProviderEnv {
            api_key: "provider-key".into(),
            base_url: String::new(),
            model: String::new(),
        };
        AgentAdapter::inject_provider(&mut launch, AgentKind::ClaudeCode, &penv);
        // User's explicit env wins.
        assert_eq!(launch.env.get("ANTHROPIC_API_KEY").unwrap(), "user-key");
    }

    #[test]
    fn inject_provider_does_not_double_add_model_arg() {
        let p = profile(
            AgentKind::ClaudeCode,
            vec!["--model".into(), "sonnet".into()],
            true,
        );
        let a = AgentAdapter::for_kind(AgentKind::ClaudeCode);
        let mut launch = a.build_launch(&p);
        let penv = ProviderEnv {
            api_key: String::new(),
            base_url: String::new(),
            model: "opus".into(),
        };
        AgentAdapter::inject_provider(&mut launch, AgentKind::ClaudeCode, &penv);
        // Should NOT add a second --model.
        let model_count = launch.args.iter().filter(|a| *a == "--model").count();
        assert_eq!(model_count, 1);
    }
}
