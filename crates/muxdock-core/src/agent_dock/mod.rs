//! Agent Dock data model — per-session status displayed in the sidebar.

pub mod capacity_retry;
pub mod launcher;
pub mod location_picker;
pub mod session_actions;
pub mod title_state;

use std::time::SystemTime;

use crate::profile::{AgentKind, TargetKind};
use crate::provider::BalanceInfo;
use crate::tool::ToolKind;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentStatus {
    /// PTY produced output within [`ACTIVE_WINDOW_MS`].
    Running,
    /// Quiet longer than [`ACTIVE_WINDOW_MS`]; nothing happening.
    Idle,
    /// The terminal bell (BEL) fired and the user hasn't replied since —
    /// agents ring it on permission prompts and at turn end.
    WaitingForInput,
    /// Claude has returned to its composer while one or more background shell
    /// commands are still running. This is active work, but the agent itself
    /// is waiting on those commands rather than on the user.
    WaitingForShell,
    /// Process exited cleanly (code 0). Not shown in the live dock (exited
    /// sessions are reaped) but kept for the status bar / gallery.
    Completed,
    /// The agent reported an API error in its transcript and is currently
    /// stuck on it (e.g. overloaded, quota, network). Carries the class and
    /// any HTTP status code so the card can surface the reason. Clears once
    /// the session recovers (a newer transcript entry follows the error).
    Error {
        class: ErrorClass,
        code: Option<u16>,
    },
    /// Process was canceled / stopped by the user.
    Canceled,
}

/// Coarse classification of an agent API error from its transcript.
/// Tool-agnostic — the same table serves Claude Code, Codex, and `OpenCode`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorClass {
    /// Server overloaded (HTTP 529, "overloaded").
    Overloaded,
    /// Usage / rate limit hit (HTTP 429, "quota", "usage limit").
    Quota,
    /// Network failure (timeouts, DNS, connection reset, fetch failed).
    Network,
    /// Server-side failure (HTTP 5xx, "internal server error").
    Server,
    /// Recognized as an error but not one of the above.
    Other,
}

impl ErrorClass {
    /// A short human word for the class, used in the card's status pill.
    #[must_use]
    pub fn word(self) -> &'static str {
        match self {
            Self::Overloaded => "overloaded",
            Self::Quota => "quota",
            Self::Network => "network",
            Self::Server => "server",
            Self::Other => "error",
        }
    }
}

/// An authoritative live-activity signal from a tool's own state output.
///
/// Codex encodes this in its OSC terminal title (spinner = running,
/// "[ ! ] Action Required" = waiting, plain title = idle); Claude Code in its
/// per-PID manifest `status` field (busy = running, idle = idle). `None`
/// (absence of this hint) means the tool exposes no authoritative signal and
/// `derive_status` falls back to BEL / screen-scrape / transcript recency.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatusHint {
    /// A turn is actively running.
    Running,
    /// The agent is blocked on user input (a prompt / approval).
    Waiting,
    /// Idle — no turn in progress (Codex composer at rest, Claude manifest idle).
    Idle,
}

/// How long after the last transcript event a session is still "Running".
///
/// Before it drops to "Idle". Transcript writes are append-only real events
/// (not repaint), so this can be generous without strobing.
pub const ACTIVE_WINDOW_MS: u64 = 8_000;

impl AgentStatus {
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Running => "Running",
            Self::Idle => "Idle",
            Self::WaitingForInput => "Waiting",
            Self::WaitingForShell => "Waiting for Shell",
            Self::Completed => "Completed",
            Self::Error { .. } => "Error",
            Self::Canceled => "Canceled",
        }
    }

    /// Extra reason text for the status pill, e.g. `"overloaded 529"`.
    /// `None` for every non-error state.
    #[must_use]
    pub fn detail(self) -> Option<String> {
        match self {
            Self::Error { class, code } => Some(code.map_or_else(
                || class.word().to_string(),
                |c| format!("{} {c}", class.word()),
            )),
            _ => None,
        }
    }
}

/// Refine a derived status with Claude Code's live background-shell signal.
///
/// Claude reports `idle` in its manifest while background shells continue to
/// run. The terminal chrome is the only live signal for that state. It may
/// refine only `Idle`: an API error, an approval prompt, or an active turn is
/// more specific and must keep its existing status.
#[must_use]
pub fn with_background_shell_wait(status: AgentStatus, background_shells: bool) -> AgentStatus {
    if background_shells && status == AgentStatus::Idle {
        AgentStatus::WaitingForShell
    } else {
        status
    }
}

/// The status signal derived from a session's transcript file on disk.
///
/// The transcript is append-only — written only on real events, never on
/// repaint or replay — so it is the reliable source of truth that a
/// rendered PTY byte stream is not.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct TranscriptStatus {
    /// Epoch ms of the transcript's last entry (its activity recency).
    pub last_event_ms: u64,
    /// Set when the *last conversational entry* is an API error — i.e. the
    /// session is currently stuck on it. `None` once the session recovers
    /// (a newer message follows the error).
    pub error: Option<(ErrorClass, Option<u16>)>,
}

/// Derive the live session status.
///
/// Priority:
/// 1. A current transcript error → `Error` (the transcript is the only error
///    source; it survives repaint/replay).
/// 2. `hint == Waiting` → `WaitingForInput` (Codex "Action Required").
/// 3. `hint == Running` → `Running` (Codex spinner / Claude manifest busy).
/// 4. Secondary signals when the hint is `Idle` or absent: an on-screen
///    interrupt hint (`busy_screen`) → `Running` (covers Codex with animations
///    disabled, and Claude mid-turn); else BEL (`waiting_bel`) →
///    `WaitingForInput` (Claude permission prompt; its manifest has no waiting
///    state).
/// 5. `hint == Idle` → `Idle` (authoritative idle: Codex composer at rest, or
///    a Claude manifest idle).
/// 6. No hint → legacy transcript recency: recent → `Running`, else `Idle`.
///
/// `transcript` is the on-disk signal (`None` for a tool with no readable
/// transcript). `hint` is the authoritative per-tool signal ([`StatusHint`],
/// `None` when the tool exposes none). `waiting_bel` is the terminal-bell flag.
/// `busy_screen` is the rendered "interrupt hint visible" scrape. All times are
/// epoch ms. Pure and unit-testable without a PTY or filesystem.
#[must_use]
pub fn derive_status(
    transcript: Option<TranscriptStatus>,
    hint: Option<StatusHint>,
    waiting_bel: bool,
    busy_screen: bool,
    now_ms: u64,
) -> AgentStatus {
    if let Some(t) = transcript
        && let Some((class, code)) = t.error
    {
        return AgentStatus::Error { class, code };
    }
    match hint {
        Some(StatusHint::Waiting) => return AgentStatus::WaitingForInput,
        Some(StatusHint::Running) => return AgentStatus::Running,
        // Idle hint or no hint: consult the secondary signals below.
        Some(StatusHint::Idle) | None => {}
    }
    // The interrupt hint is on screen → a turn is actively running. Covers
    // Codex with animations disabled (no spinner in the title) and Claude
    // mid-turn before the BEL.
    if busy_screen {
        return AgentStatus::Running;
    }
    // BEL fired and not yet cleared → waiting on input (Claude permission
    // prompts; the manifest reports `idle` in that window).
    if waiting_bel {
        return AgentStatus::WaitingForInput;
    }
    if hint == Some(StatusHint::Idle) {
        return AgentStatus::Idle;
    }
    // No hint at all: fall back to transcript recency.
    match transcript {
        Some(t) if now_ms <= t.last_event_ms.saturating_add(ACTIVE_WINDOW_MS) => {
            AgentStatus::Running
        }
        Some(_) | None => AgentStatus::Idle,
    }
}

/// Classify the text of a Claude Code `API Error: …` transcript entry.
///
/// Returns an [`ErrorClass`] and its status code. The text shape is stable
/// across providers: `"API Error: <code> <message>"` (the message may be
/// CJK).
///
/// Examples seen in real transcripts: `API Error: 403 令牌…额度不足`,
/// `API Error: 401 该令牌额度已用尽`, `API Error: 529 overloaded`.
#[must_use]
pub fn classify_api_error(text: &str) -> (ErrorClass, Option<u16>) {
    let lower = text.to_ascii_lowercase();
    let code = api_error_code(text);
    // Keyword wins over code where both are present (e.g. "overloaded 529").
    let class = if lower.contains("overloaded") {
        ErrorClass::Overloaded
    } else if lower.contains("额度")
        || lower.contains("quota")
        || lower.contains("usage limit")
        || lower.contains("rate limit")
        || lower.contains("insufficient")
    {
        ErrorClass::Quota
    } else if lower.contains("network")
        || lower.contains("connection")
        || lower.contains("timeout")
        || lower.contains("econnreset")
        || lower.contains("fetch failed")
    {
        ErrorClass::Network
    } else {
        match code {
            // 401/403/429 are all auth/quota-class for our purposes.
            Some(401 | 403 | 429) => ErrorClass::Quota,
            Some(529) => ErrorClass::Overloaded,
            Some(500 | 502 | 503) => ErrorClass::Server,
            _ => ErrorClass::Other,
        }
    };
    (class, code)
}

/// Pull the leading numeric status code out of an `API Error: <code> …`
/// string. Returns the first 3-digit run after the `api error:` marker, or
/// the first 3-digit run anywhere as a fallback.
fn api_error_code(text: &str) -> Option<u16> {
    let lower = text.to_ascii_lowercase();
    let rest = lower
        .find("api error:")
        .map_or(lower.as_str(), |i| &lower[i + "api error:".len()..]);
    let mut digits = String::new();
    for ch in rest.chars() {
        if ch.is_ascii_digit() {
            digits.push(ch);
            if digits.len() == 3 {
                return digits.parse().ok();
            }
        } else if !digits.is_empty() {
            break;
        }
    }
    None
}

#[derive(Clone, Debug)]
pub struct HostInfo {
    pub label: String,
    pub target_kind: TargetKind,
}

#[derive(Clone, Debug)]
pub struct ProviderRef {
    pub id: String,
    pub name: String,
    pub model: String,
}

/// The linked git worktree a session's cwd lives in, when it is one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorktreeInfo {
    /// Worktree directory leaf, e.g. "lexical-spinning-tide".
    pub name: String,
    /// Main repository directory leaf, e.g. "muxdock".
    pub repo: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitInfo {
    /// Branch name, e.g. "main". "(detached)" when HEAD is detached,
    /// "(no commits)" before the first commit.
    pub branch: String,
    /// True when the working tree or index has any change.
    pub dirty: bool,
    /// Working-tree changes: unstaged-modified + untracked.
    pub changed: u32,
    /// Index (staged) changes.
    pub staged: u32,
    /// Uncommitted lines added (working tree + index), via `diff --shortstat`.
    pub insertions: u32,
    /// Uncommitted lines removed (working tree + index).
    pub deletions: u32,
    /// Commits ahead of upstream (from `# branch.ab`).
    pub ahead: u32,
    /// Commits behind upstream.
    pub behind: u32,
    /// The linked worktree the cwd lives in, or `None` for the main
    /// working tree / non-repo.
    pub worktree: Option<WorktreeInfo>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SessionUsage {
    /// Tokens in the latest assistant turn's context.
    pub used_tokens: u64,
    /// Model context window (e.g. `200_000`). Falls back to a default
    /// when the model is unknown.
    pub limit_tokens: u64,
}

impl SessionUsage {
    /// Percent of the context window consumed, 0.0..=100.0, matching the
    /// formula a tool uses for its own status line.
    ///
    /// `baseline` is the count of tokens that are *always* resident (system
    /// prompt + tool schemas) and which the tool carves out of both the used
    /// count and the window before computing its percentage — see
    /// [`crate::tool::ToolKind::context_baseline_tokens`]. Codex subtracts a
    /// fixed 12 000-token baseline this way; Claude and others pass `0`, which
    /// reduces this to the raw `used / limit` ratio.
    ///
    /// Mirrors Codex's `percent_of_context_window_remaining`
    /// (`codex-rs/tui/src/token_usage.rs`), inverted to percent *used*. When
    /// the window is at or below the baseline (only possible for an
    /// implausibly small window) the baseline is ignored and the raw ratio is
    /// returned, so the meter never spuriously pins to 100%.
    #[must_use]
    #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
    pub fn context_used_percent(self, baseline: u64) -> f32 {
        if self.limit_tokens == 0 {
            return 0.0;
        }
        // A window at or below the baseline (only an implausibly small one)
        // can't be baseline-adjusted, so fall back to the raw used/limit ratio.
        let (used, window) = match self.limit_tokens.checked_sub(baseline) {
            Some(effective) if effective > 0 => {
                (self.used_tokens.saturating_sub(baseline), effective)
            }
            _ => (self.used_tokens, self.limit_tokens),
        };
        ((used as f64 / window as f64) * 100.0).clamp(0.0, 100.0) as f32
    }
}

/// Claude subscription quota utilization, from `api/oauth/usage`.
/// Percentages are 0.0..=100.0. Fields are `None` when the
/// corresponding bucket is absent from the API response.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SubscriptionUsage {
    /// Five-hour rolling block utilization (%).
    pub five_hour_pct: Option<f32>,
    /// Seven-day window utilization (%).
    pub week_pct: Option<f32>,
    /// When the five-hour window resets, UTC epoch seconds. `None` when the API
    /// omitted it / it was unparseable.
    pub five_hour_resets_at: Option<i64>,
    /// When the seven-day window resets, UTC epoch seconds.
    pub week_resets_at: Option<i64>,
}

/// A Claude Code Task-tool subagent in flight on a session, derived from the
/// transcript.
///
/// `kinds` are the `subagent_type`s of the latest parallel dispatch
/// in transcript order (`len >= 1`, upheld by the only constructor
/// [`crate::project_view::claude_code::parse_last_subagent`]). `description` is
/// the single subagent's short label — `Some` only when `kinds.len() == 1`; a
/// parallel dispatch shows the type list without descriptions, so it is `None`.
///
/// Claude Code only (local + SSH Claude). No `Default`: the `len >= 1` invariant
/// would be violated by an empty `kinds`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubagentActivity {
    pub kinds: Vec<String>,
    pub description: Option<String>,
}

/// Provider-neutral lifecycle state for one child agent attached to a parent
/// Agent Dock session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChildAgentStatus {
    Running,
    Completed,
    Interrupted,
}

impl ChildAgentStatus {
    #[must_use]
    pub const fn is_running(self) -> bool {
        matches!(self, Self::Running)
    }
}

/// One Claude Code or Codex child agent discovered from provider-owned session
/// records.
///
/// `id` is stable within the parent session; `name` is the compact
/// user-facing identity (Claude type or Codex nickname/path leaf).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChildAgentInfo {
    pub id: String,
    pub name: String,
    pub role: Option<String>,
    pub task: Option<String>,
    pub action: Option<String>,
    pub status: ChildAgentStatus,
    pub depth: u32,
    pub started_at_ms: Option<i64>,
    pub updated_at_ms: Option<i64>,
}

/// A short, human-facing description of what a session is working on. Each
/// field is independently optional.
///
/// `summary` is the session's name line. For Claude Code it is the title its
/// `/resume` list shows (the `/rename` title, else `ai-title`, read from the
/// transcript; ADR-0224), falling back to the manifest `name` until Claude has
/// written a title. For other tools it is the provider's session/thread name.
/// Available for local **and** SSH sessions.
/// `task` is the session subject (the latest user prompt, verbatim — no
/// translation, `/`-command lines skipped). `action` is the single most
/// recent tool call brought over raw as `"<ToolName> · <salient input>"`
/// (e.g. `"Edit · agent_dock.rs"`). `working` is Claude Code's live status
/// line scraped from the rendered grid (`"✳ Photosynthesizing… (3m 13s · ↓
/// 10.1k tokens)"`, leading spinner glyph kept), present only mid-turn.
/// `working_color` is the foreground colour that line's leading glyph is drawn
/// in on the grid, so the dock can mirror Claude Code's spinner colour instead
/// of a fixed theme accent (`None` → fall back to the theme accent). `task`/
/// `action` are local Claude only; `working`/`working_color` are scraped so
/// they cover local and SSH.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct AgentActivity {
    pub summary: Option<String>,
    pub task: Option<String>,
    pub action: Option<String>,
    /// A Task-tool subagent in flight (Claude only), present only while the
    /// latest `tool_use` in the transcript is a `Task`. The card renders this
    /// in place of the generic `Task · …` `action` line. `None` otherwise.
    pub subagent: Option<SubagentActivity>,
    /// Detailed child-agent records for Claude Code or Codex. The card prefers
    /// this list over the legacy coarse `subagent` line when non-empty.
    pub child_agents: Vec<ChildAgentInfo>,
    pub working: Option<String>,
    pub working_color: Option<crate::vt::Color>,
}

/// Per-session state for deciding whether a Claude Code manifest `name` is a
/// fresh session summary or a stale one carried over across `/clear`.
///
/// Claude Code retains the manifest `name` after `/clear` even though the
/// `sessionId` rotates (verified live: a freshly-cleared session's
/// `~/.claude/sessions/<pid>.json` still carries the *previous* conversation's
/// name until Claude generates a new one). So the raw `name` cannot be trusted
/// at face value the moment a session rotates. We remember the session id a name
/// belongs to and the value present at the last rotation, and only surface a
/// name once it is fresh for the current session. See [`reconcile_summary`].
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct SummaryTrack {
    /// The session id this state pertains to.
    pub session_id: String,
    /// A `name` known to be stale for `session_id` (the value carried over at
    /// the last `/clear` rotation), suppressed until the manifest's `name`
    /// changes away from it. `None` once a fresh name has been accepted.
    pub stale: Option<String>,
}

/// Reconcile a freshly-read manifest `(session_id, name)` against prior tracking
/// state, deciding the summary to display and the next [`SummaryTrack`].
///
/// - First observation (`prev` is `None`): accept `name` as-is — this covers
///   resuming a session that legitimately already has a name.
/// - Same `session_id`: display `name` unless it equals the known-stale value.
///   A `name` that differs from the stale value is a freshly generated summary
///   for this session → accept it (clearing `stale`).
/// - `session_id` changed (a `/clear` rotation): the current `name` is presumed
///   carried over from the previous conversation → record it as stale and
///   display nothing until the manifest's `name` changes.
/// - No manifest this tick (`session_id` is `None`): keep prior tracking and
///   surface nothing new (a transient unreadable read must not lose rotation
///   state).
///
/// `name` is `None` when the manifest has no (non-empty) `name`. Returns the
/// name to display (`None` = hide) and the next state. Pure and unit-testable.
#[must_use]
pub fn reconcile_summary(
    prev: Option<&SummaryTrack>,
    session_id: Option<&str>,
    name: Option<&str>,
) -> (Option<String>, Option<SummaryTrack>) {
    let Some(sid) = session_id else {
        return (None, prev.cloned());
    };
    let track = |stale: Option<&str>| SummaryTrack {
        session_id: sid.to_owned(),
        stale: stale.map(str::to_owned),
    };
    match prev {
        // First time we see this session: trust the name (resume case).
        None => (name.map(str::to_owned), Some(track(None))),
        // Same session: a name that differs from the stale carry-over is fresh.
        Some(t) if t.session_id == sid => match name {
            Some(n) if t.stale.as_deref() == Some(n) => (None, Some(t.clone())),
            Some(n) => (Some(n.to_owned()), Some(track(None))),
            None => (None, Some(t.clone())),
        },
        // Rotation (`/clear`): the carried-over name is stale; suppress it.
        Some(_) => (None, Some(track(name))),
    }
}

#[derive(Clone, Debug)]
pub struct AgentDockEntry {
    pub session_idx: usize,
    pub agent_kind: AgentKind,
    /// Which tool's icon to show. Distinguishes Codex from a plain shell
    /// (both are `AgentKind::Shell` at the adapter level).
    pub tool: ToolKind,
    pub status: AgentStatus,
    pub cwd: String,
    pub host: HostInfo,
    pub provider: Option<ProviderRef>,
    pub balance: Option<BalanceInfo>,
    /// Wall-clock time the session was created (for any uptime use).
    pub started_at: SystemTime,
    /// Wall-clock time of the session's last PTY output. The card's age
    /// readout tracks this, not `started_at`, so it shows "time since last
    /// activity" rather than ever-growing uptime.
    pub last_activity: SystemTime,
    pub git: Option<GitInfo>,
    pub usage: Option<SessionUsage>,
    /// Codex's live footer percentage, independent of rollout binding. Display
    /// only: it must not be converted into fabricated token counts or identity.
    pub context_used_percent: Option<u8>,
    /// Live Codex terminal count, independent of the current turn.
    pub background_terminals: Option<u32>,
    pub subscription: Option<SubscriptionUsage>,
    /// Task subject + last tool call. `Some` only for local Claude Code
    /// sessions; `None` for every other tool/host (deliberate follow-up).
    pub activity: Option<AgentActivity>,
    /// Resolved live model id for the session (e.g. `claude-opus-4-8`), used
    /// for the card's model line. `None` when unknown / non-Claude.
    pub model: Option<String>,
    /// Claude Code's global `effortLevel` (e.g. `xhigh`). Global, not
    /// per-session (the only per-session source is the un-scraped banner).
    /// `None` off the Claude path.
    pub effort: Option<String>,
    /// Live-session sharing state surfaced directly on the Dock card.
    pub live_share: Option<LiveShareStatus>,
    /// Session Connect state for the card's connection line (ADR-0267).
    /// `None` when the session has no connections.
    pub connections: Option<ConnectionLine>,
}

/// What an Agent Dock card shows about its Session Connect connections
/// (ADR-0267): the peers' names, how many items wait to be typed into this
/// session, and which connections are paused by the loop guard.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConnectionLine {
    /// Names of the connected peers, in connection order.
    pub peers: Vec<String>,
    /// Items (introductions, messages, notes) queued for this session.
    pub waiting: usize,
    /// Peers whose connection with this session is paused.
    pub paused: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LiveShareStatus {
    Connecting,
    Sharing {
        connected_viewers: usize,
        active_viewers: usize,
    },
    SharingEnded,
    RelayConnected,
    RelayEnded,
}

#[cfg(test)]
mod tests {
    use super::*;

    // -- SessionUsage::context_used_percent ---------------------------------

    #[test]
    fn context_used_percent_no_baseline_is_raw_ratio() {
        let u = SessionUsage {
            used_tokens: 45_200,
            limit_tokens: 200_000,
        };
        assert!((u.context_used_percent(0) - 22.6).abs() < 0.05);
    }

    #[test]
    fn context_used_percent_codex_baseline_matches_codex() {
        // Mirrors codex's percent_of_context_window_remaining, inverted:
        // effective = 258400-12000 = 246400; used = 30000-12000 = 18000;
        // remaining = 228400 → 92.7% left → 7.3% used.
        let u = SessionUsage {
            used_tokens: 30_000,
            limit_tokens: 258_400,
        };
        let used_pct = u.context_used_percent(12_000);
        assert!((used_pct - 7.305).abs() < 0.05, "got {used_pct}");
        // Sanity: the naive ratio (without baseline) is much smaller.
        assert!((u.context_used_percent(0) - 11.6).abs() < 0.1);
    }

    #[test]
    fn context_used_percent_below_baseline_is_zero() {
        // A turn smaller than the always-resident baseline reads 0% used.
        let u = SessionUsage {
            used_tokens: 8_000,
            limit_tokens: 258_400,
        };
        assert!(u.context_used_percent(12_000).abs() < 0.001);
    }

    #[test]
    fn context_used_percent_clamps_and_handles_zero_limit() {
        let over = SessionUsage {
            used_tokens: 300_000,
            limit_tokens: 200_000,
        };
        assert!((over.context_used_percent(0) - 100.0).abs() < 0.001);

        let no_limit = SessionUsage {
            used_tokens: 500,
            limit_tokens: 0,
        };
        assert!(no_limit.context_used_percent(12_000).abs() < 0.001);
    }

    #[test]
    fn context_used_percent_window_at_or_below_baseline_falls_back_to_raw() {
        // An implausibly small window (≤ baseline) must not pin to 100%.
        let u = SessionUsage {
            used_tokens: 4_000,
            limit_tokens: 10_000,
        };
        assert!((u.context_used_percent(12_000) - 40.0).abs() < 0.01);
    }

    // -- classify_api_error -------------------------------------------------

    #[test]
    fn classify_real_quota_errors() {
        // Real transcript samples (CJK quota messages).
        assert_eq!(
            classify_api_error("Please run /login · API Error: 403 令牌[xxx]额度不足"),
            (ErrorClass::Quota, Some(403))
        );
        assert_eq!(
            classify_api_error(
                "Please run /login · API Error: 401 该令牌额度已用尽 (request id: 123)"
            ),
            (ErrorClass::Quota, Some(401))
        );
    }

    #[test]
    fn classify_overloaded_and_server() {
        assert_eq!(
            classify_api_error("API Error: 529 overloaded_error"),
            (ErrorClass::Overloaded, Some(529))
        );
        assert_eq!(
            classify_api_error("API Error: 503 upstream unavailable"),
            (ErrorClass::Server, Some(503))
        );
        assert_eq!(
            classify_api_error("API Error: 429 rate limit"),
            (ErrorClass::Quota, Some(429))
        );
    }

    #[test]
    fn classify_keyword_wins_over_code() {
        // "overloaded" classifies as Overloaded even with a 500-class code.
        assert_eq!(
            classify_api_error("API Error: 500 server overloaded"),
            (ErrorClass::Overloaded, Some(500))
        );
    }

    #[test]
    fn classify_no_code() {
        let (class, code) = classify_api_error("API Error: network connection lost");
        assert_eq!(class, ErrorClass::Network);
        assert_eq!(code, None);
    }

    // -- derive_status ------------------------------------------------------

    fn transcript(
        last_event_ms: u64,
        error: Option<(ErrorClass, Option<u16>)>,
    ) -> TranscriptStatus {
        TranscriptStatus {
            last_event_ms,
            error,
        }
    }

    #[test]
    fn derive_running_when_recent_transcript() {
        // No hint → legacy recency path: recent transcript → Running.
        let now = 100_000;
        assert_eq!(
            derive_status(Some(transcript(now - 1_000, None)), None, false, false, now),
            AgentStatus::Running
        );
    }

    #[test]
    fn derive_idle_when_transcript_stale() {
        // No hint, stale transcript → Idle (loaded an old session).
        let now = 10_000_000;
        assert_eq!(
            derive_status(
                Some(transcript(now - 3_600_000, None)),
                None,
                false,
                false,
                now
            ),
            AgentStatus::Idle
        );
    }

    #[test]
    fn derive_opencode_recency_running_then_idle() {
        // OpenCode has no hint; a fresh time_updated (mapped into transcript
        // recency) reads Running, and decays to Idle after ACTIVE_WINDOW_MS.
        let now = 5_000_000;
        assert_eq!(
            derive_status(Some(transcript(now - 2_000, None)), None, false, false, now),
            AgentStatus::Running
        );
        assert_eq!(
            derive_status(
                Some(transcript(now - (ACTIVE_WINDOW_MS + 1_000), None)),
                None,
                false,
                false,
                now
            ),
            AgentStatus::Idle
        );
    }

    #[test]
    fn derive_hint_running_overrides_stale_transcript() {
        // Authoritative Running hint beats a stale transcript (the Whisking bug).
        let now = 10_000_000;
        assert_eq!(
            derive_status(
                Some(transcript(now - 3_600_000, None)),
                Some(StatusHint::Running),
                false,
                false,
                now
            ),
            AgentStatus::Running
        );
    }

    #[test]
    fn derive_hint_waiting_is_waiting() {
        let now = 100_000;
        // Codex "[ ! ] Action Required" → Waiting, even with a recent transcript.
        assert_eq!(
            derive_status(
                Some(transcript(now - 500, None)),
                Some(StatusHint::Waiting),
                false,
                false,
                now
            ),
            AgentStatus::WaitingForInput
        );
    }

    #[test]
    fn derive_plain_codex_title_is_idle() {
        // A freshly-entered Codex session shows a plain title (project name).
        // It has done nothing, so it must read as Idle — not Waiting.
        let hint = title_state::parse_codex_title_state("muxdock");
        assert_eq!(
            derive_status(None, hint, false, false, 100_000),
            AgentStatus::Idle
        );
    }

    #[test]
    fn derive_hint_idle_with_bel_is_waiting() {
        // Claude manifest idle + BEL (permission prompt) → Waiting.
        let now = 100_000;
        assert_eq!(
            derive_status(
                Some(transcript(now - 500, None)),
                Some(StatusHint::Idle),
                true,
                false,
                now
            ),
            AgentStatus::WaitingForInput
        );
    }

    #[test]
    fn derive_hint_idle_with_busy_screen_is_running() {
        // Hint idle but the interrupt hint is on screen (codex animations off,
        // or Claude mid-turn) → Running via the screen fallback.
        let now = 100_000;
        assert_eq!(
            derive_status(
                Some(transcript(now - 500, None)),
                Some(StatusHint::Idle),
                false,
                true,
                now
            ),
            AgentStatus::Running
        );
    }

    #[test]
    fn derive_hint_idle_is_idle() {
        // Authoritative idle, no BEL, no busy screen → Idle (even if the
        // transcript is recent — the hint is the truth).
        let now = 100_000;
        assert_eq!(
            derive_status(
                Some(transcript(now - 500, None)),
                Some(StatusHint::Idle),
                false,
                false,
                now
            ),
            AgentStatus::Idle
        );
    }

    #[test]
    fn derive_waiting_overrides_running() {
        // Legacy path (no hint): BEL → Waiting.
        let now = 100_000;
        assert_eq!(
            derive_status(Some(transcript(now - 500, None)), None, true, false, now),
            AgentStatus::WaitingForInput
        );
    }

    #[test]
    fn derive_busy_keeps_running_when_transcript_stale() {
        // Legacy path (no hint): on-screen interrupt hint → Running.
        let now = 10_000_000;
        assert_eq!(
            derive_status(
                Some(transcript(now - 3_600_000, None)),
                None,
                false,
                true,
                now
            ),
            AgentStatus::Running
        );
    }

    #[test]
    fn derive_error_when_last_entry_is_error() {
        let now = 100_000;
        // Error overrides everything — even a Running hint, BEL, busy screen.
        assert_eq!(
            derive_status(
                Some(transcript(
                    now - 500,
                    Some((ErrorClass::Overloaded, Some(529)))
                )),
                Some(StatusHint::Running),
                true,
                true,
                now
            ),
            AgentStatus::Error {
                class: ErrorClass::Overloaded,
                code: Some(529)
            }
        );
    }

    #[test]
    fn derive_idle_without_transcript() {
        // No transcript, no hint, nothing → Idle, never fake-Running.
        assert_eq!(
            derive_status(None, None, false, false, 100_000),
            AgentStatus::Idle
        );
    }

    #[test]
    fn status_detail_renders_class_and_code() {
        assert_eq!(
            AgentStatus::Error {
                class: ErrorClass::Overloaded,
                code: Some(529)
            }
            .detail()
            .as_deref(),
            Some("overloaded 529")
        );
        assert_eq!(
            AgentStatus::Error {
                class: ErrorClass::Network,
                code: None
            }
            .detail()
            .as_deref(),
            Some("network")
        );
        assert_eq!(AgentStatus::Running.detail(), None);
        assert_eq!(AgentStatus::Idle.label(), "Idle");
    }

    #[test]
    fn background_shells_refine_only_idle_status() {
        assert_eq!(
            with_background_shell_wait(AgentStatus::Idle, true),
            AgentStatus::WaitingForShell
        );
        assert_eq!(
            with_background_shell_wait(AgentStatus::Running, true),
            AgentStatus::Running
        );
        assert_eq!(
            with_background_shell_wait(AgentStatus::WaitingForInput, true),
            AgentStatus::WaitingForInput
        );
        assert_eq!(
            with_background_shell_wait(AgentStatus::Idle, false),
            AgentStatus::Idle
        );
        assert_eq!(AgentStatus::WaitingForShell.label(), "Waiting for Shell");
    }

    // -- reconcile_summary --------------------------------------------------

    #[test]
    fn summary_first_observation_is_trusted() {
        // Resuming a session that already has a name: show it.
        let (display, next) = reconcile_summary(None, Some("sid-a"), Some("fix-bug"));
        assert_eq!(display.as_deref(), Some("fix-bug"));
        assert_eq!(
            next,
            Some(SummaryTrack {
                session_id: "sid-a".into(),
                stale: None
            })
        );
    }

    #[test]
    fn summary_stable_session_keeps_showing_name() {
        let prev = SummaryTrack {
            session_id: "sid-a".into(),
            stale: None,
        };
        let (display, _) = reconcile_summary(Some(&prev), Some("sid-a"), Some("fix-bug"));
        assert_eq!(display.as_deref(), Some("fix-bug"));
    }

    #[test]
    fn summary_clear_rotation_suppresses_carried_over_name() {
        // /clear rotates the session id but the manifest keeps the old name.
        let prev = SummaryTrack {
            session_id: "sid-a".into(),
            stale: None,
        };
        let (display, next) = reconcile_summary(Some(&prev), Some("sid-b"), Some("fix-bug"));
        assert_eq!(display, None, "stale name must be hidden after /clear");
        assert_eq!(
            next,
            Some(SummaryTrack {
                session_id: "sid-b".into(),
                stale: Some("fix-bug".into())
            })
        );
    }

    #[test]
    fn summary_stays_suppressed_until_name_changes() {
        // After rotation, the same carried-over name keeps being hidden...
        let after_clear = SummaryTrack {
            session_id: "sid-b".into(),
            stale: Some("fix-bug".into()),
        };
        let (display, state) =
            reconcile_summary(Some(&after_clear), Some("sid-b"), Some("fix-bug"));
        assert_eq!(display, None);
        // ...but once Claude writes a fresh name for sid-b, it surfaces.
        let (display, next) = reconcile_summary(state.as_ref(), Some("sid-b"), Some("new-topic"));
        assert_eq!(display.as_deref(), Some("new-topic"));
        assert_eq!(next.and_then(|t| t.stale), None);
    }

    #[test]
    fn summary_rotation_into_empty_name_then_fresh() {
        // Rotation where the manifest has no name yet: nothing stale, and the
        // first real name that appears is genuinely fresh.
        let prev = SummaryTrack {
            session_id: "sid-a".into(),
            stale: None,
        };
        let (display, state) = reconcile_summary(Some(&prev), Some("sid-b"), None);
        assert_eq!(display, None);
        assert_eq!(state.as_ref().and_then(|t| t.stale.clone()), None);
        let (display, _) = reconcile_summary(state.as_ref(), Some("sid-b"), Some("brand-new"));
        assert_eq!(display.as_deref(), Some("brand-new"));
    }

    #[test]
    fn summary_missing_manifest_preserves_track() {
        // A transient unreadable manifest must not lose rotation state.
        let prev = SummaryTrack {
            session_id: "sid-b".into(),
            stale: Some("fix-bug".into()),
        };
        let (display, next) = reconcile_summary(Some(&prev), None, None);
        assert_eq!(display, None);
        assert_eq!(next.as_ref(), Some(&prev));
    }
}
