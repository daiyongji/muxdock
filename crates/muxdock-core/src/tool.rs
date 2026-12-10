//! `ToolKind`: the single "which tool / what icon" identity the UI consumes.
//!
//! Three enums each describe a tool today (`profile::AgentKind`,
//! `project_view::AgentTool`, `agent::AgentAdapter`) and none covers every
//! case the icon sites need. `ToolKind` unifies the first two via `From`
//! impls; `AgentAdapter` carries no tool identity beyond its `AgentKind`, so
//! no conversion from it is needed. `ToolKind` lets tabs, the agent dock,
//! and the sessions panel render a consistent tool mark — including telling
//! Codex (which runs via the `Shell` adapter) apart from a plain shell.
//!
//! See `docs/superpowers/specs/2026-06-01-tool-icons-and-icon-tabs-design.md`.

use crate::profile::AgentKind;
use crate::project_view::AgentTool;

/// Which tool a session/tab/card represents, for icon selection.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum ToolKind {
    ClaudeCode,
    Codex,
    OpenCode,
    Shell,
}

impl ToolKind {
    /// Every tool, in Settings order.
    pub const ALL: [Self; 4] = [Self::ClaudeCode, Self::Codex, Self::OpenCode, Self::Shell];

    /// Human-facing name, used where the card/header label must match the icon.
    #[must_use]
    pub fn display_name(self) -> &'static str {
        match self {
            Self::ClaudeCode => "Claude Code",
            Self::Codex => "Codex",
            Self::OpenCode => "OpenCode",
            Self::Shell => "Shell",
        }
    }

    /// On-screen text this tool shows while a turn is actively running.
    ///
    /// The append-only transcript goes quiet mid-turn (Claude Code's
    /// "Whisking…" thinking/tool phase writes nothing for many seconds), so
    /// transcript recency alone falsely decays to Idle. These markers are the
    /// reliable "still working" signal: the CLI prints an interrupt hint for
    /// the whole turn and clears it the instant the turn ends. Matched against
    /// the rendered grid via `ScreenBuffer::visible_contains`. Empty slice =
    /// no scrape signal (plain shell), which leaves status to the transcript.
    #[must_use]
    pub fn busy_markers(self) -> &'static [&'static str] {
        match self {
            // Claude Code: "(esc to interrupt)". Codex: "Esc to interrupt".
            Self::ClaudeCode | Self::Codex => &["esc to interrupt"],
            // OpenCode keeps "esc interrupt" (or "esc again to interrupt") in
            // its prompt footer for the full non-idle phase.
            Self::OpenCode => &["esc interrupt"],
            Self::Shell => &[],
        }
    }

    /// Tokens always resident in the context window (system prompt + tool
    /// schemas) that this tool carves out of *both* the used count and the
    /// window before computing the context percentage it shows in its own UI.
    ///
    /// Codex subtracts a fixed 12 000-token baseline
    /// (`BASELINE_TOKENS` in `codex-rs/tui/src/token_usage.rs`), so the dock
    /// must do the same to match the figure Codex prints. Claude Code and
    /// `OpenCode` report the raw `used / window` ratio, so they return `0`.
    /// Fed to [`crate::agent_dock::SessionUsage::context_used_percent`].
    #[must_use]
    pub fn context_baseline_tokens(self) -> u64 {
        match self {
            Self::Codex => 12_000,
            Self::ClaudeCode | Self::OpenCode | Self::Shell => 0,
        }
    }

    /// Whether a selection copied from this tool's output needs the agent
    /// WYSIWYG policy. Multi-logical-line selections keep one line per visual
    /// row; a single logical line may still rejoin its soft wraps.
    ///
    /// Agent TUIs (Claude Code, Codex, `OpenCode`) repaint the screen with
    /// explicit cursor positioning, so their per-row `wrapped` bits are
    /// unreliable repaint artifacts: rejoining them on copy collapses distinct
    /// on-screen lines (the "selected dozens of rows, pasted 9 lines" bug).
    /// This used to be guarded by `on_alt_screen()` alone, but ADR-0015 launches
    /// Claude Code in its classic renderer on the *primary* screen, where that
    /// guard no longer fires — so the tool identity carries the signal instead.
    /// A plain `Shell` streams output, where soft-wrap rejoin is correct (a
    /// wrapped command pastes back as one line), so it returns `false`.
    #[must_use]
    pub fn wysiwyg_copy(self) -> bool {
        // Same property as `repaints_own_screen`: an agent TUI manages the
        // primary screen, so its wrap bits aren't authoritative for copy.
        self.repaints_own_screen()
    }

    /// Whether clipboard/injected horizontal tabs should be expanded to
    /// spaces before reaching the terminal program.
    ///
    /// Agent TUI input editors commonly interpret HT as focus/completion or a
    /// layout command even inside a multi-line paste. Expanding it preserves
    /// tabular clipboard data as rows and columns. A plain shell retains the
    /// original byte because bracketed-paste-aware readline can accept it and
    /// callers may intentionally need a literal tab.
    #[must_use]
    pub fn normalizes_paste_tabs(self) -> bool {
        !matches!(self, Self::Shell)
    }

    /// True if this tool runs a full-screen TUI that **repaints the primary
    /// screen itself** (Claude Code / Codex / `OpenCode` via Ink, ADR-0015's
    /// classic renderer), as opposed to a plain `Shell` that streams output.
    ///
    /// Such apps track their own rendered line counts and repaint in place on
    /// resize (e.g. Ink's `eraseLines(prev_count)`). The terminal must NOT
    /// reflow the live grid out from under them on resize, or the app's erase
    /// count desyncs from the on-screen rows and stale frames get stranded in
    /// scrollback (see `ScreenBuffer::set_app_managed_screen`). A `Shell`
    /// streams, so reflowing its live grid is correct and wanted.
    #[must_use]
    pub fn repaints_own_screen(self) -> bool {
        match self {
            Self::ClaudeCode | Self::Codex | Self::OpenCode => true,
            Self::Shell => false,
        }
    }
}

impl From<AgentTool> for ToolKind {
    fn from(tool: AgentTool) -> Self {
        // `AgentTool` has no `Shell` variant, so that arm is unreachable here.
        match tool {
            AgentTool::ClaudeCode => Self::ClaudeCode,
            AgentTool::Codex => Self::Codex,
            AgentTool::OpenCode => Self::OpenCode,
        }
    }
}

impl From<AgentKind> for ToolKind {
    fn from(kind: AgentKind) -> Self {
        // Aider/Custom have no icon yet, so they read as Shell. `AgentKind` has
        // no Codex variant — Codex only arrives via `AgentTool`.
        match kind {
            AgentKind::ClaudeCode => Self::ClaudeCode,
            AgentKind::OpenCode => Self::OpenCode,
            AgentKind::Aider | AgentKind::Shell | AgentKind::Custom => Self::Shell,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_agent_tool_maps_every_variant() {
        assert_eq!(ToolKind::from(AgentTool::ClaudeCode), ToolKind::ClaudeCode);
        assert_eq!(ToolKind::from(AgentTool::Codex), ToolKind::Codex);
        assert_eq!(ToolKind::from(AgentTool::OpenCode), ToolKind::OpenCode);
    }

    #[test]
    fn from_agent_kind_maps_every_variant() {
        assert_eq!(ToolKind::from(AgentKind::ClaudeCode), ToolKind::ClaudeCode);
        assert_eq!(ToolKind::from(AgentKind::OpenCode), ToolKind::OpenCode);
        assert_eq!(ToolKind::from(AgentKind::Aider), ToolKind::Shell);
        assert_eq!(ToolKind::from(AgentKind::Shell), ToolKind::Shell);
        assert_eq!(ToolKind::from(AgentKind::Custom), ToolKind::Shell);
    }

    #[test]
    fn display_name_covers_all_variants() {
        assert_eq!(ToolKind::ClaudeCode.display_name(), "Claude Code");
        assert_eq!(ToolKind::Codex.display_name(), "Codex");
        assert_eq!(ToolKind::OpenCode.display_name(), "OpenCode");
        assert_eq!(ToolKind::Shell.display_name(), "Shell");
    }

    #[test]
    fn context_baseline_only_codex_carves_out() {
        // Codex's status line subtracts a 12k baseline; nobody else does.
        assert_eq!(ToolKind::Codex.context_baseline_tokens(), 12_000);
        assert_eq!(ToolKind::ClaudeCode.context_baseline_tokens(), 0);
        assert_eq!(ToolKind::OpenCode.context_baseline_tokens(), 0);
        assert_eq!(ToolKind::Shell.context_baseline_tokens(), 0);
    }

    #[test]
    fn opencode_has_its_upstream_interrupt_busy_marker() {
        assert_eq!(ToolKind::OpenCode.busy_markers(), &["esc interrupt"]);
        assert!(ToolKind::Shell.busy_markers().is_empty());
    }

    #[test]
    fn agent_tools_request_wysiwyg_copy_policy() {
        // Agent TUIs repaint the primary screen → unreliable wrap bits → copy
        // must be WYSIWYG. Only a plain Shell streams output, where soft-wrap
        // rejoin is correct.
        assert!(ToolKind::ClaudeCode.wysiwyg_copy());
        assert!(ToolKind::Codex.wysiwyg_copy());
        assert!(ToolKind::OpenCode.wysiwyg_copy());
        assert!(!ToolKind::Shell.wysiwyg_copy());
    }

    #[test]
    fn paste_tabs_are_normalized_only_for_agent_editors() {
        assert!(ToolKind::ClaudeCode.normalizes_paste_tabs());
        assert!(ToolKind::Codex.normalizes_paste_tabs());
        assert!(ToolKind::OpenCode.normalizes_paste_tabs());
        assert!(!ToolKind::Shell.normalizes_paste_tabs());
    }

    #[test]
    fn repaints_own_screen_only_agents_and_stays_in_lockstep_with_wysiwyg() {
        // Agent TUIs repaint the primary screen themselves; a plain Shell
        // streams. The reflow gate and the copy gate are the same property, so
        // they must never diverge.
        for t in [
            ToolKind::ClaudeCode,
            ToolKind::Codex,
            ToolKind::OpenCode,
            ToolKind::Shell,
        ] {
            assert_eq!(t.repaints_own_screen(), t.wysiwyg_copy(), "{t:?}");
        }
        assert!(ToolKind::ClaudeCode.repaints_own_screen());
        assert!(!ToolKind::Shell.repaints_own_screen());
    }
}
