//! Detection constants for Codex's temporary model-capacity screen.
//!
//! The retry is deliberately keyed to the rendered, present-tense message.
//! A transcript/API error alone is not enough: quota, billing, and other
//! actionable failures must remain visible for the user to handle.
//!
//! The marker alone is also not enough: Codex retries a failed sampling
//! request **inside the running turn** (`Reconnecting... n/m`, with the
//! provider's "Selected model is at capacity" message as the status details)
//! while its working line still shows `esc to interrupt`. A `continue` + Return
//! typed then is not a retry — Codex steers it into the live turn as a user
//! message. Only a capacity error that **ended** the turn (working line gone,
//! composer idle) is ours to retry; see [`codex_turn_in_progress`].

use crate::tool::ToolKind;
use crate::vt::ScreenBuffer;

/// Stable text Codex renders when the selected model is temporarily full.
/// `ScreenBuffer::visible_contains` performs a case-insensitive match.
pub const CODEX_CAPACITY_RETRY_MARKER: &str = "selected model is at capacity";

/// Text Codex accepts to retry the interrupted turn.
pub const CODEX_CAPACITY_RETRY_TEXT: &[u8] = b"continue";

/// The separate Return key sent after the command has settled in Codex's
/// composer. Keeping it out of the same burst avoids paste-mode newline
/// suppression.
pub const CODEX_CAPACITY_RETRY_ENTER: &[u8] = b"\r";

/// Legacy single-burst spelling retained for downstream callers. `MuxDock`'s
/// automatic path now uses [`CODEX_CAPACITY_RETRY_TEXT`] and
/// [`CODEX_CAPACITY_RETRY_ENTER`] separately.
#[deprecated(note = "split the retry text and Return key into separate writes")]
pub const CODEX_CAPACITY_RETRY_INPUT: &[u8] = b"continue\r";

/// Per-session guard for the automatic capacity retry.
///
/// Once the user has started handling the visible capacity prompt, `MuxDock`
/// must leave that prompt alone. The guard is reset when the prompt goes away,
/// so a later, independent capacity failure can still be retried automatically.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CodexCapacityRetryState {
    user_input_seen: bool,
    attempted_marker_count: Option<usize>,
    pending_marker_count: Option<usize>,
    pending_text_written: bool,
    blocked_visible_episode: bool,
}

impl CodexCapacityRetryState {
    /// Record user input only while the capacity prompt is still visible.
    /// Input from an earlier, successful turn must not suppress a later retry.
    pub fn note_user_input(&mut self, marker_visible: bool) -> bool {
        if marker_visible {
            let cancel_staged_text = self.pending_text_written;
            self.user_input_seen = true;
            self.pending_marker_count = None;
            self.pending_text_written = false;
            return cancel_staged_text;
        }
        false
    }

    /// Mark the staged `continue` text as written. A later user edit can then
    /// clear that exact text before forwarding the user's own input.
    pub fn note_text_written(&mut self, marker_count: usize) -> bool {
        if self.pending_marker_count == Some(marker_count) && !self.user_input_seen {
            self.pending_text_written = true;
            true
        } else {
            false
        }
    }

    /// Claim the current visible capacity episode before writing its retry
    /// text. Repaint events can arrive several times before the delayed
    /// Return key is sent, so the claim is distinct from final submission.
    pub fn begin_automatic_attempt(&mut self, marker_count: usize) -> bool {
        if !self.should_retry(Some(marker_count)) {
            return false;
        }
        self.pending_marker_count = Some(marker_count);
        self.pending_text_written = false;
        true
    }

    /// Record that the current visible capacity error was already submitted.
    pub fn note_automatic_attempt(&mut self, marker_count: usize) {
        self.pending_marker_count = None;
        self.pending_text_written = false;
        self.attempted_marker_count = Some(marker_count);
    }

    /// Whether the delayed Return key still belongs to this visible episode.
    #[must_use]
    pub fn should_submit(&self, expected_marker_count: usize, marker_count: Option<usize>) -> bool {
        marker_count.is_some_and(|count| {
            count == expected_marker_count
                && self.pending_marker_count == Some(expected_marker_count)
                && !self.user_input_seen
        })
    }

    /// Cancel only the delayed Return. The current error stays consumed until
    /// it disappears, so toggling Settings cannot duplicate `continue`.
    pub fn cancel_pending(&mut self) {
        self.pending_marker_count = None;
        self.pending_text_written = false;
    }

    /// Release a claimed retry because Codex's turn is running again (its own
    /// in-turn reconnect is handling the error). Returns whether staged
    /// `continue` text must be withdrawn from the composer. Unlike user input,
    /// this sets no latch: if the turn later ends on the same error, that
    /// error is still eligible for one automatic retry.
    pub fn yield_to_running_turn(&mut self) -> bool {
        let withdraw = self.pending_text_written;
        self.cancel_pending();
        withdraw
    }

    /// Clear ownership after the marker disappears. Historical capacity rows
    /// remain visible in Codex's inline transcript, so an increased marker
    /// count is not sufficient evidence of a fresh episode; treating it as
    /// one would keep sending `continue` while the provider is unavailable.
    pub fn refresh(&mut self, marker_count: Option<usize>) {
        match marker_count {
            None => {
                self.user_input_seen = false;
                self.attempted_marker_count = None;
                self.pending_marker_count = None;
                self.pending_text_written = false;
                self.blocked_visible_episode = false;
            }
            Some(count)
                if self
                    .pending_marker_count
                    .is_some_and(|pending| pending != count) =>
            {
                self.pending_marker_count = None;
                self.pending_text_written = false;
                self.blocked_visible_episode = true;
            }
            Some(_) => {}
        }
    }

    /// Whether a newly observed capacity episode may be claimed for retry.
    #[must_use]
    pub fn should_retry(&self, marker_count: Option<usize>) -> bool {
        marker_count.is_some()
            && !self.user_input_seen
            && self.pending_marker_count.is_none()
            && self.attempted_marker_count.is_none()
            && !self.blocked_visible_episode
    }
}

/// Whether the active Codex screen is waiting on a temporary capacity retry.
#[must_use]
pub fn codex_capacity_retry_needed(screen: &ScreenBuffer) -> bool {
    screen.visible_contains(CODEX_CAPACITY_RETRY_MARKER)
}

/// Count the capacity marker lines currently visible in the terminal grid.
///
/// The count lets the UI distinguish a new capacity failure from the same
/// historical error that remains visible after a successful retry.
#[must_use]
pub fn codex_capacity_retry_marker_count(screen: &ScreenBuffer) -> Option<usize> {
    let count = screen
        .visible_rows()
        .into_iter()
        .filter(|row| {
            row.to_ascii_lowercase()
                .contains(CODEX_CAPACITY_RETRY_MARKER)
        })
        .count();
    (count > 0).then_some(count)
}

/// Whether Codex is still running a turn (its live working line, e.g.
/// `• Reconnecting... 2/5 (1m 03s • esc to interrupt)`, is on screen).
///
/// A visible capacity marker during a running turn is Codex's own retry in
/// progress, not a stalled composer. Uses the same present-tense signal as the
/// Agent Dock's Codex busy state ([`ToolKind::busy_markers`]).
#[must_use]
pub fn codex_turn_in_progress(screen: &ScreenBuffer) -> bool {
    ToolKind::Codex
        .busy_markers()
        .iter()
        .any(|marker| screen.visible_contains(marker))
}

/// Whether the automatic retry may act on the current visible screen.
///
/// A missing per-session state means this is the first observation, not that
/// the session is eligible unconditionally. The present-tense capacity
/// marker must be visible, and Codex's turn must have ended, before any
/// synthetic input is allowed.
#[must_use]
pub fn codex_capacity_retry_allowed(
    marker_count: Option<usize>,
    turn_in_progress: bool,
    state: Option<&CodexCapacityRetryState>,
) -> bool {
    marker_count.is_some()
        && !turn_in_progress
        && state.is_none_or(|state| state.should_retry(marker_count))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vt::{ScreenSize, VtParser};

    #[test]
    fn detects_capacity_message_case_insensitively() {
        let mut parser = VtParser::new(ScreenBuffer::new(ScreenSize { cols: 80, rows: 4 }));
        parser.feed(b"Selected model is at capacity. Please try a different model.");
        assert!(codex_capacity_retry_needed(parser.sink()));
        assert_eq!(codex_capacity_retry_marker_count(parser.sink()), Some(1));
    }

    #[test]
    fn marker_count_tracks_multiple_visible_capacity_errors() {
        let mut parser = VtParser::new(ScreenBuffer::new(ScreenSize { cols: 80, rows: 4 }));
        parser.feed(b"Selected model is at capacity.\nSelected model is at capacity.");
        assert_eq!(codex_capacity_retry_marker_count(parser.sink()), Some(2));
    }

    #[test]
    fn ignores_other_error_text() {
        let mut parser = VtParser::new(ScreenBuffer::new(ScreenSize { cols: 80, rows: 4 }));
        parser.feed(b"The request failed. Please try again later.");
        assert!(!codex_capacity_retry_needed(parser.sink()));
    }

    #[test]
    fn user_input_blocks_retry_until_capacity_prompt_resolves() {
        let mut state = CodexCapacityRetryState::default();
        assert!(state.should_retry(Some(1)));

        state.note_user_input(true);
        assert!(!state.should_retry(Some(1)));

        state.refresh(None);
        assert!(state.should_retry(Some(1)));
    }

    #[test]
    fn input_before_capacity_prompt_does_not_block_a_later_retry() {
        let mut state = CodexCapacityRetryState::default();
        state.note_user_input(false);
        assert!(state.should_retry(Some(1)));
    }

    #[test]
    fn visible_prompt_keeps_user_latch_until_it_resolves() {
        let mut state = CodexCapacityRetryState::default();
        state.note_user_input(true);
        state.refresh(Some(1));
        assert!(!state.should_retry(Some(1)));
    }

    #[test]
    fn retry_requires_a_visible_capacity_prompt() {
        let state = CodexCapacityRetryState::default();
        assert!(!state.should_retry(None));
    }

    #[test]
    fn automatic_attempt_waits_for_marker_resolution() {
        let mut state = CodexCapacityRetryState::default();
        state.note_automatic_attempt(1);
        assert!(!state.should_retry(Some(1)));
        state.refresh(Some(2));
        assert!(!state.should_retry(Some(2)));
        state.refresh(None);
        assert!(state.should_retry(Some(1)));
    }

    #[test]
    fn additional_historical_capacity_rows_do_not_trigger_another_retry() {
        let mut state = CodexCapacityRetryState::default();
        state.note_automatic_attempt(1);

        // The first error remains visible when Codex renders another one. The
        // extra row may be historical evidence of the same provider outage.
        state.refresh(Some(2));
        assert!(!state.begin_automatic_attempt(2));
    }

    #[test]
    fn automatic_attempt_is_claimed_once_before_delayed_submit() {
        let mut state = CodexCapacityRetryState::default();
        assert!(state.begin_automatic_attempt(1));
        assert!(!state.begin_automatic_attempt(1));
        assert!(state.should_submit(1, Some(1)));

        state.note_automatic_attempt(1);
        assert!(!state.should_submit(1, Some(1)));
        assert!(!state.should_retry(Some(1)));

        state.refresh(None);
        assert!(state.begin_automatic_attempt(1));
    }

    #[test]
    fn user_input_cancels_a_pending_automatic_submit() {
        let mut state = CodexCapacityRetryState::default();
        assert!(state.begin_automatic_attempt(1));
        state.note_user_input(true);
        assert!(!state.should_submit(1, Some(1)));
        assert!(!state.should_retry(Some(1)));
    }

    #[test]
    fn stale_submit_cannot_consume_a_new_marker_episode() {
        let mut state = CodexCapacityRetryState::default();
        assert!(state.begin_automatic_attempt(1));
        state.refresh(Some(2));
        assert!(!state.begin_automatic_attempt(2));
        assert!(!state.should_submit(1, Some(2)));
        assert!(!state.should_submit(2, Some(2)));
    }

    #[test]
    fn user_input_cancels_staged_retry_text_before_it_can_join_the_draft() {
        let mut state = CodexCapacityRetryState::default();
        assert!(state.begin_automatic_attempt(1));
        assert!(state.note_text_written(1));
        assert!(state.note_user_input(true));
        assert!(!state.should_submit(1, Some(1)));
        assert!(!state.note_user_input(true));
    }

    #[test]
    fn missing_capacity_marker_never_allows_an_uninitialized_retry() {
        assert!(!codex_capacity_retry_allowed(None, false, None));
        assert!(!codex_capacity_retry_allowed(
            None,
            false,
            Some(&CodexCapacityRetryState::default())
        ));
        assert!(codex_capacity_retry_allowed(Some(1), false, None));
    }

    /// Codex 0.166 retries a capacity failure inside the running turn: the
    /// provider message sits under a `Reconnecting...` working line. Typing
    /// `continue` + Return then steers a user message into the live turn
    /// (seen as injected `continue` items sharing the running `turn_id` in a
    /// homebox rollout, 2026-11-05). Only an ended turn may be retried.
    #[test]
    fn capacity_marker_during_codex_in_turn_reconnect_is_not_retried() {
        let mut parser = VtParser::new(ScreenBuffer::new(ScreenSize { cols: 80, rows: 6 }));
        parser.feed(
            "\u{2022} Reconnecting... 2/5 (1m 03s \u{2022} esc to interrupt)\r\n  \u{2514} Selected model is at capacity. Please try a different model.\r\n\r\n\u{203a} "
                .as_bytes(),
        );
        let marker_count = codex_capacity_retry_marker_count(parser.sink());
        assert_eq!(marker_count, Some(1));
        assert!(codex_turn_in_progress(parser.sink()));
        assert!(!codex_capacity_retry_allowed(
            marker_count,
            codex_turn_in_progress(parser.sink()),
            Some(&CodexCapacityRetryState::default())
        ));
    }

    #[test]
    fn capacity_error_that_ended_the_turn_is_retried() {
        let mut parser = VtParser::new(ScreenBuffer::new(ScreenSize { cols: 80, rows: 6 }));
        parser.feed(
            "\u{25a0} Selected model is at capacity. Please try a different model.\r\n\r\n\u{203a} \r\n  ? for shortcuts"
                .as_bytes(),
        );
        let marker_count = codex_capacity_retry_marker_count(parser.sink());
        assert!(!codex_turn_in_progress(parser.sink()));
        assert!(codex_capacity_retry_allowed(
            marker_count,
            codex_turn_in_progress(parser.sink()),
            Some(&CodexCapacityRetryState::default())
        ));
    }

    #[test]
    fn yielding_to_a_running_turn_keeps_the_episode_retryable() {
        let mut state = CodexCapacityRetryState::default();
        assert!(state.begin_automatic_attempt(1));
        assert!(!state.yield_to_running_turn());
        assert!(state.should_retry(Some(1)));

        assert!(state.begin_automatic_attempt(1));
        assert!(state.note_text_written(1));
        assert!(state.yield_to_running_turn());
        assert!(!state.should_submit(1, Some(1)));
        assert!(state.should_retry(Some(1)));
    }
}
