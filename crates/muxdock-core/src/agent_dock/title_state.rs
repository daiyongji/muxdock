//! Parse Codex's OSC terminal title into a [`StatusHint`].
//!
//! Codex (default-on) writes its live state into the terminal title via
//! `OSC 0`: an animated braille spinner frame while a turn runs, the marker
//! `[ ! ] Action Required` (blinking with `[ . ] Action Required` every 1s)
//! while it waits for explicit input, and a plain title (project name) when
//! the composer is ready for the next prompt. Our VT parser already captures
//! this title in `ScreenBuffer::title`; this module turns it into a status
//! signal. Mirrors codex's `status_surfaces.rs` constants.

use super::StatusHint;

/// The braille dot-spinner frames Codex cycles through in the title while a
/// turn is running (codex `TERMINAL_TITLE_SPINNER_FRAMES`).
const SPINNER_FRAMES: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];

/// Substring Codex puts in the title when it needs user action. The blink
/// alternates the bracket glyph (`!` ↔ `.`), so we match the stable tail
/// "Action Required" rather than the exact bracket.
const ACTION_REQUIRED: &str = "Action Required";

/// Classify a Codex terminal title into a [`StatusHint`].
///
/// - Contains "Action Required" → [`StatusHint::Waiting`].
/// - Contains any spinner frame glyph → [`StatusHint::Running`].
/// - Non-empty otherwise (plain project title) → [`StatusHint::Idle`]: the
///   composer is at rest. A freshly-entered session shows this, so it must
///   read as Idle, not Waiting — Waiting is reserved for "Action Required".
/// - Empty / whitespace-only → `None` (no signal; let fallbacks decide).
#[must_use]
pub fn parse_codex_title_state(title: &str) -> Option<StatusHint> {
    if title.trim().is_empty() {
        return None;
    }
    if title.contains(ACTION_REQUIRED) {
        return Some(StatusHint::Waiting);
    }
    if title.chars().any(|c| SPINNER_FRAMES.contains(&c)) {
        return Some(StatusHint::Running);
    }
    Some(StatusHint::Idle)
}

/// Whether `title` shows Codex's running spinner.
///
/// A spinner is the evidence that this Codex publishes its run state in the
/// title. Codex leaves it out when `[tui] animations = false`, and its title
/// then stays plain through a whole turn (ADR-0274).
#[must_use]
pub fn codex_title_shows_spinner(title: &str) -> bool {
    title.chars().any(|c| SPINNER_FRAMES.contains(&c))
}

/// Whether a Codex title settles the session's status by itself.
///
/// The rendered `esc to interrupt` marker must not override such a title
/// (ADR-0103).
/// Running and Waiting titles always do. A plain title means Idle only after
/// the session has shown a spinner (`spinner_seen`). Without animations Codex
/// never draws one, the title stays plain while a turn runs, and the grid
/// marker is the only run signal left (ADR-0274).
#[must_use]
pub fn codex_title_is_authoritative(title: &str, spinner_seen: bool) -> bool {
    match parse_codex_title_state(title) {
        Some(StatusHint::Running | StatusHint::Waiting) => true,
        Some(StatusHint::Idle) => spinner_seen,
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spinner_frame_is_running() {
        assert_eq!(
            parse_codex_title_state("⠹ | myproject"),
            Some(StatusHint::Running)
        );
        assert_eq!(
            parse_codex_title_state("⠏ Working"),
            Some(StatusHint::Running)
        );
    }

    #[test]
    fn action_required_is_waiting() {
        // Both blink phases must read as Waiting.
        assert_eq!(
            parse_codex_title_state("[ ! ] Action Required | myproject"),
            Some(StatusHint::Waiting)
        );
        assert_eq!(
            parse_codex_title_state("[ . ] Action Required | myproject"),
            Some(StatusHint::Waiting)
        );
    }

    #[test]
    fn plain_title_is_idle() {
        assert_eq!(parse_codex_title_state("myproject"), Some(StatusHint::Idle));
        assert_eq!(
            parse_codex_title_state("codex | main"),
            Some(StatusHint::Idle)
        );
    }

    #[test]
    fn empty_title_is_none() {
        assert_eq!(parse_codex_title_state(""), None);
        assert_eq!(parse_codex_title_state("   "), None);
    }

    #[test]
    fn plain_title_is_authoritative_only_after_a_spinner() {
        // `[tui] animations = false`: Codex titles a running turn with the
        // thread name and no spinner, so a plain title proves nothing yet.
        let running_without_animations = "Run the shell command Start-Sleep... | codex-d";
        assert!(!codex_title_shows_spinner(running_without_animations));
        assert!(!codex_title_is_authoritative(
            running_without_animations,
            false
        ));
        assert!(codex_title_is_authoritative("codex-d", true));
    }

    #[test]
    fn running_and_waiting_titles_are_always_authoritative() {
        assert!(codex_title_shows_spinner(
            "⠇ Run delayed shell command | codex-d"
        ));
        assert!(codex_title_is_authoritative("⠇ codex-d", false));
        assert!(codex_title_is_authoritative(
            "[ . ] Action Required | codex-d",
            false
        ));
    }

    #[test]
    fn empty_title_is_never_authoritative() {
        assert!(!codex_title_is_authoritative("", true));
        assert!(!codex_title_is_authoritative("  ", false));
    }

    #[test]
    fn action_required_wins_over_incidental_spinner() {
        // If both appear, waiting takes priority.
        assert_eq!(
            parse_codex_title_state("⠹ [ ! ] Action Required"),
            Some(StatusHint::Waiting)
        );
    }
}
