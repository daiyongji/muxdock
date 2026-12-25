//! Per-terminal-pane interactive state: drag selection, find state,
//! scrollback view offset.
//!
//! Lives behind `Arc<Mutex<...>>` so both the shader widget (mutating on
//! mouse events) and the app's keyboard handler (reading for Ctrl+C) can
//! reach it.
//!
//! Pure logic — no iced, no GPU. All transitions take `&mut TerminalState`
//! and are unit-testable.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use muxdock_core::vt::ScreenBuffer;
use muxdock_core::vt::screen::{Cell, ScrollbackViewportAnchor};

use crate::terminal_viewport::{TerminalViewport, codex_inline_bottom_padding};

static NEXT_GESTURE_GENERATION: AtomicU64 = AtomicU64::new(1);

fn next_gesture_generation() -> u64 {
    NEXT_GESTURE_GENERATION.fetch_add(1, Ordering::Relaxed)
}

/// Buffer-space coordinate.
///
/// `row` is absolute over scrollback ++ live: row 0 is the oldest scrollback
/// row; row >= `scrollback_rows()` is a live row. Stable under append;
/// invalidated by scrollback eviction (tracked via
/// [`TerminalState::eviction_seen`]).
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Point {
    pub row: u32,
    pub col: u16,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum SelectMode {
    Char,
    Word,
    Line,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Selection {
    Linear {
        anchor: Point,
        head: Point,
        mode: SelectMode,
    },
    Block {
        anchor: Point,
        head: Point,
    },
}

impl Selection {
    /// `(start, end)` with `start <= end` row-major. Both inclusive of
    /// the leading cell, exclusive of the cell after `end.col`.
    #[must_use]
    pub fn normalized(&self) -> (Point, Point) {
        let (a, h) = match self {
            Self::Linear { anchor, head, .. } | Self::Block { anchor, head } => (*anchor, *head),
        };
        if (a.row, a.col) <= (h.row, h.col) {
            (a, h)
        } else {
            (h, a)
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ClickKind {
    Single,
    Double,
    Triple,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum AutoScrollDir {
    Up,
    Down,
}

#[derive(Clone, Debug)]
pub struct DragState {
    pub initiated_at: Point,
    pub click_kind: ClickKind,
    pub auto_scroll: Option<AutoScrollDir>,
    /// Column under the pointer while the drag is outside the viewport. The
    /// auto-scroll timer uses it to keep extending the selection even when no
    /// further `CursorMoved` event arrives at the pane edge.
    pub last_col: u16,
    pub moved: bool,
}

#[derive(Copy, Clone, Debug)]
struct ClickRecord {
    at: Instant,
    point: Point,
    count: u8,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MatchRange {
    pub start: Point,
    pub end: Point,
    /// All ranges with the same `logical_id` belong to one logical match
    /// that crossed a wrap boundary. Next/Prev navigation steps by
    /// `logical_id`, not by individual `MatchRange`.
    pub logical_id: u32,
}

/// Find-in-scrollback state.
///
/// `matches` are recomputed **eagerly** by every mutation path (open,
/// query change, case/regex toggle — see `mutate_find_and_recompute` in
/// the `muxdock` bin crate). The render path only reads this state. Matches
/// can go stale as new PTY output arrives; they refresh on the next find
/// mutation (longstanding behavior, predates this struct doc).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FindState {
    pub query: String,
    pub case_sensitive: bool,
    pub regex: bool,
    pub matches: Vec<MatchRange>,
    pub current: Option<usize>,
    pub regex_error: Option<String>,
}

/// In-progress IME composition string.
///
/// While `Some`, the terminal widget renders these characters with an
/// underline overlaid at the PTY cursor. On `Event::InputMethod::Commit`
/// the bytes are written to the PTY and this field returns to `None`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Preedit {
    pub content: String,
    /// Byte offset of the composition caret within `content`.
    pub caret: usize,
    /// PTY cursor captured when this composition started. Agent TUIs repaint
    /// and move their real cursor while a turn streams; keeping the first
    /// position prevents both the inline preedit and OS candidate window from
    /// jumping or flashing until this composition commits.
    pub anchor_row: u16,
    pub anchor_col: u16,
    /// The platform most recently reported `Preedit("", None)`.
    ///
    /// On Windows this is ambiguous: it can be a transient no-payload marker
    /// inside a live composition, but some IMEs can also leave it as the last
    /// event when cancelling. We retain the visible content to avoid a
    /// one-frame flash. Escape can release this stale-capable state and
    /// continue to the terminal; Escape also cancels a retained non-empty
    /// state so a missing platform close can never trap later presses.
    pub ambiguous_empty: bool,
    /// Bytes at the start of `content` that are typed or committed text
    /// waiting for the host's echo, or blanks for a predicted Backspace.
    /// They are drawn as plain text, without the composition's tint and
    /// underline: a typed character should look typed (ADR-0252).
    pub plain_len: usize,
}

/// How long committed IME text stays drawn while no echo arrives.
pub const PENDING_COMMIT_TTL: Duration = Duration::from_secs(5);

/// Characters a prompt draws before the input. A predicted Backspace never
/// erases one, nor a space, which may be the prompt's or an indent.
const PROMPT_GLYPHS: [char; 7] = ['❯', '>', '›', '»', '$', '#', '%'];

/// Characters a Backspace in a remote tab hid before the host's echo
/// (ADR-0252): `cells` columns ending at `col_end` on `row`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingErase {
    pub row: u16,
    /// The host's cursor when the erase began; the echo moves it left.
    pub col_end: u16,
    pub cells: u16,
    pub deadline: Instant,
}

/// How long a typed character stays drawn while no echo arrives (ADR-0252).
/// Shorter than an IME commit: a key a remote menu takes without echoing
/// (a digit choosing an option) should not linger.
pub const TYPED_PREDICTION_TTL: Duration = Duration::from_secs(2);

/// Committed IME text that the terminal has not echoed yet.
///
/// A Live Share or SSH session echoes the commit only after a network round
/// trip. Clearing the composition at commit made the text vanish for that
/// whole interval. It is drawn in place of the composition until
/// [`TerminalState::reconcile_pending_commit`] sees the echo or
/// [`PENDING_COMMIT_TTL`] passes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingCommit {
    pub text: String,
    pub anchor_row: u16,
    pub anchor_col: u16,
    /// Terminal cursor at the commit. The echo moves it.
    pub cursor: (u16, u16),
    /// Last screen revision searched for the text, so an unchanged grid is
    /// not scanned again on every event and frame.
    pub visual_revision: u64,
    pub deadline: Instant,
    /// The run holds characters typed into a remote tab (ADR-0252). Their
    /// echo arrives one by one, so each step the cursor takes to the right
    /// retires that much of the run instead of all of it.
    pub typed: bool,
}

impl PendingCommit {
    /// The column just after the committed text.
    fn end_col(&self) -> u16 {
        self.text.chars().fold(self.anchor_col, |col, ch| {
            col.saturating_add(u16::from(muxdock_core::vt::cell_width(ch).max(1)))
        })
    }
}

/// Who sizes a relay pane's host grid (ADR-0290).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum RelaySizing {
    /// The host keeps its own size; the pane fits it (a joined Live Share
    /// tab, or a shared-project tab without control). Owned panes too.
    #[default]
    HostOwnsSize,
    /// The host resizes to the pane's grid.
    HostFollowsPane,
}

#[derive(Clone, Debug, Default)]
pub struct TerminalState {
    pub selection: Option<Selection>,
    /// Text captured when the current selection was finalized.
    ///
    /// The live screen may keep changing after mouse-up. Context-menu actions
    /// consume this snapshot instead of re-reading the same coordinates from
    /// a buffer whose rows may have been repainted or evicted meanwhile.
    pub selection_snapshot: Option<String>,
    pub scroll_back: u32,
    /// Explicit session/provider opt-in; never inferred from terminal text.
    pub codex_inline_anchor: bool,
    /// Keep completed Codex frames during DEC 2026 independently of any
    /// presentation offset. Production Codex panes use the native grid.
    pub(crate) retain_synchronized_frames: bool,
    /// Presentation-only erased rows below a recognized Codex composer.
    inline_bottom_padding: u16,
    /// Last complete Codex frame. Other UI wakes may draw while a DEC 2026
    /// batch is open; retaining only its row offset still exposes erased or
    /// relocated cells from the in-flight repaint. Quads are bounded to one
    /// visible frame and share their allocation with the render primitive.
    pub(crate) committed_frame: Option<(u64, Arc<crate::terminal_shader::BuiltTerminalFrame>)>,
    pub eviction_seen: u64,
    /// Screen (primary/alternate) on which the current selection was made.
    pub selection_on_alt: Option<bool>,
    /// Last observed scrollback generation: rows that actually scrolled off
    /// the live grid into retained history. Width-changing reflow does not
    /// advance it.
    /// Used by [`TerminalState::pin_scrollback`] to keep a scrolled-up
    /// viewport (and its selection highlight) anchored to the same content
    /// as new output arrives. `0` until the first repaint observes it.
    pub scroll_baseline: u64,
    /// Logical-content anchor retained across successive width-changing
    /// resizes while the user remains on the same scrolled-back viewport.
    ///
    /// Direct user scrolling changes `scroll_back`; that mismatch lazily
    /// invalidates this private anchor before the next resize.
    resize_viewport_anchor: Option<ScrollbackViewportAnchor>,
    pub find: Option<FindState>,
    pub drag: Option<DragState>,
    /// Whether this session forwarded a left-button press to its PTY and has
    /// not yet forwarded the matching release.
    ///
    /// This must be session-owned: iced reuses one widget-tree slot when tabs
    /// change, so widget-local ownership can leak a held button into the next
    /// tab's PTY.
    pub reported_left_button: bool,
    /// Process-unique identity of this session's current/most-recent left gesture.
    ///
    /// Raw interaction releases can already be queued when iced removes their
    /// dynamic subscription. Incrementing on every press lets the app reject a
    /// delayed release from the previous gesture instead of cancelling a fast
    /// subsequent press.
    pub gesture_generation: u64,
    /// Last cell sent through terminal mouse reporting for this session.
    /// Used to synthesize a matching release when a window/tab lifecycle event
    /// ends the gesture before the physical release reaches the terminal.
    pub last_reported_mouse_point: Option<Point>,
    pub preedit: Option<Preedit>,
    pub pending_commit: Option<PendingCommit>,
    /// A Backspace drawn ahead of the host's echo (ADR-0252).
    pub pending_erase: Option<PendingErase>,
    /// Last grid this session reported through `BoundsChanged`.
    ///
    /// This belongs to the session, not iced's per-widget tree state: a leaf
    /// reuses the same widget slot when its active tab changes. Keeping the
    /// value on the widget made the newly activated session inherit the old
    /// tab's de-duplication state and miss its authoritative PTY resize.
    reported_grid: Option<(u16, u16)>,
    /// Live Share relay zoom, in steps of [`RELAY_ZOOM_STEP`] relative to the
    /// full-grid fit. It belongs to this pane only: relay zoom never changes
    /// the global terminal font, and a local font change never moves it
    /// (ADR-0216).
    relay_zoom_steps: i32,
    /// First host column shown while a zoomed relay pane is narrower than
    /// the host grid.
    relay_pan_col: u16,
    /// Host columns hidden to the left of a relay pane, as last laid out
    /// (the stored pan clamped to the current grid). The pan hint shows
    /// while this is non-zero (ADR-0228).
    relay_hidden_cols: u16,
    /// While set and not yet reached, keep the host cursor's column visible
    /// in a zoomed relay pane. Typing into the pane sets it.
    relay_reveal_cursor_until: Option<Instant>,
    /// Where the last frame drew each host row of a relay pane that wraps
    /// (ADR-0237). Mouse hits and the IME position read it so they match
    /// what is on screen.
    relay_wrap: Option<std::sync::Arc<crate::relay_wrap::WrapLayout>>,
    /// History rows a relay pane taller than its host's grid shows above
    /// that grid (ADR-0282), as last laid out. Every view of the pane maps
    /// rows through it.
    relay_top_rows: u16,
    /// Whether the source resizes to this relay pane's grid (a
    /// shared-project tab in control), so a host grid that differs from the
    /// pane is a resize still on its way (ADR-0290).
    relay_sizing: RelaySizing,
    stable_bar_cursor: Option<(u16, u16)>,
    bar_cursor_candidate: Option<(u16, u16)>,
    bar_cursor_candidate_since: Option<Instant>,
    last_click: Option<ClickRecord>,
}

/// Time within which two clicks at the same point are treated as a
/// double-click (and then triple-click).
const MULTI_CLICK_WINDOW: Duration = Duration::from_millis(400);

/// Relay zoom factor for one Ctrl+wheel notch or Ctrl+=/- chord.
pub const RELAY_ZOOM_STEP: f32 = 1.05;
/// Smallest relay zoom, about 0.38 of the fit.
pub const RELAY_ZOOM_MIN_STEPS: i32 = -20;
/// Largest relay zoom, about 4.3 times the fit.
pub const RELAY_ZOOM_MAX_STEPS: i32 = 30;
/// How long typing keeps the host cursor in view in a zoomed relay pane.
const RELAY_CURSOR_REVEAL_WINDOW: Duration = Duration::from_millis(1500);

impl TerminalState {
    /// Relay presentation scale relative to the full-grid fit: 1.0 shows the
    /// whole host grid, larger values zoom in and need panning (ADR-0216).
    #[must_use]
    pub fn relay_zoom(&self) -> f32 {
        RELAY_ZOOM_STEP.powi(self.relay_zoom_steps)
    }

    /// Whether the source resizes to this relay pane's grid (ADR-0290).
    #[must_use]
    pub const fn relay_host_follows_pane(&self) -> bool {
        matches!(self.relay_sizing, RelaySizing::HostFollowsPane)
    }

    /// Record whether the source resizes to this relay pane's grid. A pane
    /// that has just taken control reports its grid again, so the Host
    /// resizes to it instead of keeping the previous controller's size.
    pub const fn set_relay_host_follows_pane(&mut self, follows: bool) {
        if follows && !self.relay_host_follows_pane() {
            self.reported_grid = None;
        }
        self.relay_sizing = if follows {
            RelaySizing::HostFollowsPane
        } else {
            RelaySizing::HostOwnsSize
        };
    }

    /// Current relay zoom in steps; 0 is the fit.
    #[must_use]
    pub const fn relay_zoom_steps(&self) -> i32 {
        self.relay_zoom_steps
    }

    /// Zoom this relay pane by `steps` (positive = larger). The global
    /// terminal font is untouched. Returns `true` when the zoom changed.
    pub fn zoom_relay(&mut self, steps: i32) -> bool {
        let next = self
            .relay_zoom_steps
            .saturating_add(steps)
            .clamp(RELAY_ZOOM_MIN_STEPS, RELAY_ZOOM_MAX_STEPS);
        let changed = next != self.relay_zoom_steps;
        self.relay_zoom_steps = next;
        changed
    }

    /// Return the relay pane to the full-grid fit with no pan.
    pub fn reset_relay_view(&mut self) -> bool {
        let changed = self.relay_zoom_steps != 0 || self.relay_pan_col != 0;
        self.relay_zoom_steps = 0;
        self.relay_pan_col = 0;
        changed
    }

    /// First host column shown by a zoomed relay pane, as last stored. The
    /// renderer clamps it to the current grid.
    #[must_use]
    pub const fn relay_pan_col(&self) -> u16 {
        self.relay_pan_col
    }

    /// The wrap layout of the last frame, when this relay pane wraps
    /// (ADR-0237).
    #[must_use]
    pub const fn relay_wrap(&self) -> Option<&std::sync::Arc<crate::relay_wrap::WrapLayout>> {
        self.relay_wrap.as_ref()
    }

    /// Record the wrap layout the frame being built uses.
    pub fn set_relay_wrap(&mut self, wrap: Option<std::sync::Arc<crate::relay_wrap::WrapLayout>>) {
        self.relay_wrap = wrap;
    }

    /// Record the relay layout's history rows above the host grid; true when
    /// they changed, so a caller holding a viewport syncs it again.
    pub fn set_relay_top_rows(&mut self, rows: u16) -> bool {
        std::mem::replace(&mut self.relay_top_rows, rows) != rows
    }

    /// Host columns hidden to the left of this relay pane in its last layout;
    /// 0 when the pane shows host column 0 or is not a relay pane.
    #[must_use]
    pub const fn relay_hidden_cols(&self) -> u16 {
        self.relay_hidden_cols
    }

    /// Record the first host column the relay pane's layout shows. Returns
    /// `true` when it changed.
    pub fn note_relay_hidden_cols(&mut self, cols: u16) -> bool {
        let changed = cols != self.relay_hidden_cols;
        self.relay_hidden_cols = cols;
        changed
    }

    /// Pan a zoomed relay pane by `delta_cols` (negative = toward column 0),
    /// keeping the first visible column within `0..=max_origin`. Returns
    /// `true` when the pan changed.
    pub fn pan_relay(&mut self, delta_cols: i32, max_origin: u16) -> bool {
        let current = i32::from(self.relay_pan_col.min(max_origin));
        let next = current
            .saturating_add(delta_cols)
            .clamp(0, i32::from(max_origin));
        let next = u16::try_from(next).unwrap_or(max_origin);
        let changed = next != self.relay_pan_col;
        self.relay_pan_col = next;
        changed
    }

    /// Keep the host cursor in view for a short while after the user types,
    /// so the echo and the reply's first lines are not hidden by a pan.
    pub fn reveal_relay_cursor_after_input(&mut self, now: Instant) {
        self.relay_reveal_cursor_until = Some(now + RELAY_CURSOR_REVEAL_WINDOW);
    }

    /// While a reveal is active, keep `cursor_col` among the `visible_cols`
    /// shown. Output alone never pans, so a streaming reply does not drag the
    /// view away from where the user put it. Returns `true` when the pan
    /// changed.
    ///
    /// The view returns to host column 0 whenever the cursor fits there, so
    /// an input line starts at the left edge (ADR-0220). A cursor past
    /// either edge pans so that a quarter of the view stays ahead of it, so
    /// typing past the right edge moves the view in steps rather than one
    /// column per key.
    pub fn follow_relay_cursor(
        &mut self,
        cursor_col: u16,
        visible_cols: u16,
        max_origin: u16,
        now: Instant,
    ) -> bool {
        match self.relay_reveal_cursor_until {
            Some(until) if now <= until => {}
            Some(_) => {
                self.relay_reveal_cursor_until = None;
                return false;
            }
            None => return false,
        }
        let origin = self.relay_pan_col.min(max_origin);
        let visible = visible_cols.max(1);
        let lead = (visible / 4).min(visible - 1);
        let leftmost = cursor_col
            .saturating_add(1)
            .saturating_add(lead)
            .saturating_sub(visible)
            .min(max_origin);
        let outside = cursor_col < origin || cursor_col >= origin.saturating_add(visible);
        let next = if cursor_col < visible {
            0
        } else if outside {
            leftmost
        } else {
            origin
        };
        let changed = next != self.relay_pan_col;
        self.relay_pan_col = next;
        changed
    }

    /// Drop the pending commit once the terminal has taken its text.
    ///
    /// The overlay is only a stand-in for the echo, so it must not outlive it:
    /// left in place it covers the input line and, after a submit, stays behind
    /// as a ghost at the old anchor while the prompt moves on.
    ///
    /// A revision change alone is not an echo. Relay output such as a spinner
    /// tick can repaint before the committed text arrives, and treating that as
    /// the echo made commits flash out with remote Sogou/TSF composition. The
    /// echo is the cursor moving, or the text appearing on screen for TUIs that
    /// park their cursor away from the input.
    pub fn reconcile_pending_commit(&mut self, screen: &ScreenBuffer) {
        self.reconcile_pending_erase(screen);
        let Some(pending) = self.pending_commit.as_mut() else {
            return;
        };
        let visual_revision = screen.revision().visual_revision();
        if pending.typed {
            let cursor = (screen.cursor_row(), screen.cursor_col());
            pending.visual_revision = visual_revision;
            // Mid-repaint the cursor visits the status line and other rows;
            // judging then would drop the run before its echo. Wait for the
            // frame to finish and the cursor to come back.
            if cursor == pending.cursor
                || screen.modes().synchronized_output
                || !screen.cursor_visible()
            {
                return;
            }
            if cursor.0 == pending.anchor_row && cursor.1 > pending.anchor_col {
                // The host echoed this many cells of the run.
                let mut cells = cursor.1 - pending.anchor_col;
                let mut echoed = 0;
                for c in pending.text.chars() {
                    let width = u16::from(muxdock_core::vt::cell_width(c).max(1));
                    if width > cells {
                        break;
                    }
                    cells -= width;
                    echoed += c.len_utf8();
                }
                pending.text.drain(..echoed);
                pending.anchor_col = cursor.1;
                pending.cursor = cursor;
                if pending.text.is_empty() {
                    self.pending_commit = None;
                }
                return;
            }
            // The cursor went elsewhere: a newline, a repaint, a menu.
            self.pending_commit = None;
            return;
        }
        // A synchronized frame still being drawn moves the cursor around;
        // an IME commit dropped then looked like typing lag (orchard-1125,
        // 2026-11-30).
        if screen.modes().synchronized_output {
            return;
        }
        let echoed = (screen.cursor_row(), screen.cursor_col()) != pending.cursor
            || (visual_revision != pending.visual_revision
                && screen.visible_contains(&pending.text));
        pending.visual_revision = visual_revision;
        if echoed {
            self.pending_commit = None;
        }
    }

    /// Drop the pending commit once its deadline passed.
    /// Returns `true` when one was dropped.
    pub fn expire_pending_commit(&mut self, now: Instant) -> bool {
        let erase_expired = self
            .pending_erase
            .as_ref()
            .is_some_and(|erase| now >= erase.deadline);
        if erase_expired {
            self.pending_erase = None;
        }
        let expired = self
            .pending_commit
            .as_ref()
            .is_some_and(|pending| now >= pending.deadline);
        if expired {
            self.pending_commit = None;
        }
        expired || erase_expired
    }

    /// When the next drawn-ahead text or erase expires, for scheduling a
    /// redraw.
    #[must_use]
    pub fn prediction_deadline(&self) -> Option<Instant> {
        let commit = self.pending_commit.as_ref().map(|pending| pending.deadline);
        let erase = self.pending_erase.as_ref().map(|erase| erase.deadline);
        match (commit, erase) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// Backspace in a remote tab (ADR-0252). An unechoed typed character
    /// is taken back; otherwise the character before the cursor is hidden
    /// at once and the caret moves left until the echo arrives. A space, a
    /// prompt glyph, the line start or a live composition is left to the
    /// echo. Returns whether anything was drawn ahead.
    pub fn predict_erase(&mut self, screen: &ScreenBuffer, now: Instant) -> bool {
        if self.retract_typed() {
            return true;
        }
        if self.preedit.is_some() || self.pending_commit.is_some() {
            return false;
        }
        let (row, cursor_col) = (screen.cursor_row(), screen.cursor_col());
        let (col_end, cells) = match &self.pending_erase {
            Some(erase) if erase.row == row && erase.col_end == cursor_col => {
                (erase.col_end, erase.cells)
            }
            _ => (cursor_col, 0),
        };
        let caret = col_end.saturating_sub(cells);
        if caret == 0 || row >= screen.size().rows || caret > screen.size().cols {
            return false;
        }
        let mut start = caret - 1;
        let mut cell = screen.cell(row, start);
        // The second half of a wide character: erase the whole character.
        if cell.width == 0 && start > 0 {
            start -= 1;
            cell = screen.cell(row, start);
        }
        if cell.ch == ' ' || cell.ch == '\0' || PROMPT_GLYPHS.contains(&cell.ch) {
            return false;
        }
        self.pending_erase = Some(PendingErase {
            row,
            col_end,
            cells: cells + (caret - start),
            deadline: now + TYPED_PREDICTION_TTL,
        });
        true
    }

    /// The host's cursor moving left on the erase's row retires that many
    /// hidden cells; moving anywhere else drops the erase. A frame still
    /// being drawn, or a hidden cursor, is not judged.
    fn reconcile_pending_erase(&mut self, screen: &ScreenBuffer) {
        let Some(erase) = self.pending_erase.as_mut() else {
            return;
        };
        let cursor = (screen.cursor_row(), screen.cursor_col());
        if cursor == (erase.row, erase.col_end)
            || screen.modes().synchronized_output
            || !screen.cursor_visible()
        {
            return;
        }
        if cursor.0 == erase.row && cursor.1 < erase.col_end {
            erase.cells = erase.cells.saturating_sub(erase.col_end - cursor.1);
            erase.col_end = cursor.1;
            if erase.cells == 0 {
                self.pending_erase = None;
            }
            return;
        }
        self.pending_erase = None;
    }

    /// Where a new composition starts: after the pending commit while it is
    /// still drawn, else at the terminal cursor.
    pub fn composition_start(&mut self, cursor: (u16, u16), now: Instant) -> (u16, u16) {
        self.expire_pending_commit(now);
        self.pending_commit
            .as_ref()
            .map_or(cursor, |pending| (pending.anchor_row, pending.end_col()))
    }

    /// Where the IME candidate window belongs: the live composition's anchor,
    /// else where the next composition would start.
    pub fn ime_anchor(&mut self, cursor: (u16, u16), now: Instant) -> (u16, u16) {
        if let Some(preedit) = &self.preedit {
            return (preedit.anchor_row, preedit.anchor_col);
        }
        self.composition_start(cursor, now)
    }

    /// End the composition with committed text and keep that text drawn until
    /// the terminal echoes it. Consecutive commits before an echo join one
    /// pending run.
    pub fn commit_composition(
        &mut self,
        text: &str,
        cursor: (u16, u16),
        visual_revision: u64,
        now: Instant,
    ) {
        let start = self.composition_start(cursor, now);
        let live = self.preedit.take();
        if text.is_empty() {
            return;
        }
        let deadline = now + PENDING_COMMIT_TTL;
        if let Some(pending) = self.pending_commit.as_mut() {
            pending.text.push_str(text);
            pending.deadline = deadline;
            return;
        }
        let (anchor_row, anchor_col) =
            live.map_or(start, |preedit| (preedit.anchor_row, preedit.anchor_col));
        self.pending_commit = Some(PendingCommit {
            text: text.to_owned(),
            anchor_row,
            anchor_col,
            cursor,
            visual_revision,
            deadline,
            typed: false,
        });
    }

    /// Draw characters typed into a remote tab at the cursor until the host
    /// echoes them (ADR-0252). The keys still go to the host at once; only
    /// the wait for the echo is hidden. A live IME composition owns the
    /// display, so nothing is predicted while one runs.
    pub fn predict_typed(
        &mut self,
        text: &str,
        cursor: (u16, u16),
        visual_revision: u64,
        now: Instant,
    ) {
        // Typing while a Backspace waits for its echo would draw at the
        // wrong column; that character waits for its own echo instead.
        if text.is_empty() || self.preedit.is_some() || self.pending_erase.is_some() {
            return;
        }
        self.expire_pending_commit(now);
        let deadline = now + TYPED_PREDICTION_TTL;
        if let Some(pending) = self.pending_commit.as_mut() {
            pending.text.push_str(text);
            pending.deadline = pending.deadline.max(deadline);
            pending.typed = true;
            return;
        }
        self.pending_commit = Some(PendingCommit {
            text: text.to_owned(),
            anchor_row: cursor.0,
            anchor_col: cursor.1,
            cursor,
            visual_revision,
            deadline,
            typed: true,
        });
    }

    /// Backspace in a remote tab: drop the last drawn character the host
    /// has not echoed yet. The key itself still goes to the host. Returns
    /// whether one was dropped.
    pub fn retract_typed(&mut self) -> bool {
        let Some(pending) = self.pending_commit.as_mut().filter(|pending| pending.typed) else {
            return false;
        };
        pending.text.pop();
        if pending.text.is_empty() {
            self.pending_commit = None;
        }
        true
    }

    /// The composition to draw: the pending commit followed by the live
    /// preedit, either of which may be absent.
    pub fn displayed_preedit(&mut self, now: Instant) -> Option<Preedit> {
        self.expire_pending_commit(now);
        let Some(pending) = self.pending_commit.as_ref() else {
            // A predicted Backspace: blanks over the hidden characters with
            // the caret at their start.
            if self.preedit.is_none()
                && let Some(erase) = &self.pending_erase
            {
                let blanks = " ".repeat(usize::from(erase.cells));
                return Some(Preedit {
                    plain_len: blanks.len(),
                    content: blanks,
                    caret: 0,
                    anchor_row: erase.row,
                    anchor_col: erase.col_end.saturating_sub(erase.cells),
                    ambiguous_empty: false,
                });
            }
            return self.preedit.clone();
        };
        let (live_content, live_caret, ambiguous_empty) =
            self.preedit.as_ref().map_or(("", 0, false), |preedit| {
                (
                    preedit.content.as_str(),
                    preedit.caret,
                    preedit.ambiguous_empty,
                )
            });
        Some(Preedit {
            content: format!("{}{live_content}", pending.text),
            caret: pending.text.len() + live_caret,
            anchor_row: pending.anchor_row,
            anchor_col: pending.anchor_col,
            ambiguous_empty,
            plain_len: pending.text.len(),
        })
    }

    /// Start a process-unique left-gesture generation.
    ///
    /// Session arena slots and their state handles can be reused. A global ID
    /// prevents a queued release for the old occupant from matching the same
    /// per-session counter value in its replacement.
    pub fn begin_left_gesture(&mut self) {
        self.gesture_generation = next_gesture_generation();
    }

    /// Drop every part of the current selection gesture/value.
    pub fn clear_selection(&mut self) {
        self.selection = None;
        self.selection_snapshot = None;
        self.selection_on_alt = None;
        self.drag = None;
    }

    /// Relinquish MuxDock's copy selection before semantic user input reaches
    /// the foreground program.
    ///
    /// Agent TUIs can track the same mouse drag through terminal mouse reports
    /// and use it as an editable selection. MuxDock keeps a parallel selection
    /// only for copy/context-menu actions; retaining that local highlight after
    /// a key, paste, or IME commit makes successfully edited text look selected
    /// (and sometimes unchanged). Raw mouse-report writes deliberately do not
    /// call this method because they are what build the selection.
    pub fn clear_selection_for_user_input(&mut self) {
        self.clear_selection();
    }

    /// Return the original selection anchor for Shift/Ctrl-click extension.
    ///
    /// The anchor is intentionally the original mouse-down endpoint rather
    /// than the normalized start, so extending in either direction preserves
    /// the user's active end.
    #[must_use]
    pub fn selection_anchor(&self) -> Option<Point> {
        self.selection.as_ref().map(|selection| match selection {
            Selection::Linear { anchor, .. } | Selection::Block { anchor, .. } => *anchor,
        })
    }

    /// Move the active drag head to the viewport edge reached by auto-scroll.
    ///
    /// Pointer motion stops once the cursor is outside the pane, but the app's
    /// timer keeps moving the viewport. Updating the head in buffer coordinates
    /// here makes the newly revealed rows part of the copied selection in both
    /// directions.
    pub fn extend_drag_to_buffer_row(&mut self, row: u32) -> bool {
        let Some(drag) = self.drag.as_ref() else {
            return false;
        };
        let head = Point {
            row,
            col: drag.last_col,
        };
        let Some(selection) = self.selection.as_mut() else {
            return false;
        };
        let changed = match selection {
            Selection::Linear { head: current, .. } | Selection::Block { head: current, .. } => {
                let changed = *current != head;
                *current = head;
                changed
            }
        };
        if changed {
            self.selection_snapshot = None;
        }
        changed
    }

    /// User input is a live-session interaction. Follow the live tail before
    /// forwarding it so a message cannot be rendered into an older scrollback
    /// position after a prior wheel/resize/scrollbar gesture.
    pub fn return_to_live_output(&mut self) {
        self.scroll_back = 0;
        self.resize_viewport_anchor = None;
    }

    /// Record the buffer identity used by a newly-started selection.
    pub fn begin_selection(&mut self, eviction_counter: u64, on_alt: bool) {
        self.eviction_seen = eviction_counter;
        self.selection_on_alt = Some(on_alt);
        self.selection_snapshot = None;
    }

    /// Reconcile selection coordinates after the oldest scrollback rows are
    /// evicted. Returns `true` when the visible selection changed.
    ///
    /// Coordinates are relative to the oldest retained row. If all selected
    /// rows survived, shift them up by the eviction delta. If an endpoint was
    /// evicted (or the terminal switched primary/alternate screens), the
    /// highlight can no longer represent the captured text and is cleared.
    pub fn reconcile_selection(&mut self, current_eviction: u64, on_alt: bool) -> bool {
        let previous_eviction = self.eviction_seen;
        self.eviction_seen = current_eviction;

        let Some(selection) = self.selection.as_mut() else {
            self.selection_on_alt = Some(on_alt);
            return false;
        };

        if self.selection_on_alt != Some(on_alt) || current_eviction < previous_eviction {
            self.clear_selection();
            return true;
        }

        let delta = current_eviction - previous_eviction;
        if delta == 0 {
            return false;
        }
        let Ok(delta) = u32::try_from(delta) else {
            self.clear_selection();
            return true;
        };
        let (start, _) = selection.normalized();
        if start.row < delta {
            self.clear_selection();
        } else {
            let (anchor, head) = match selection {
                Selection::Linear { anchor, head, .. } | Selection::Block { anchor, head } => {
                    (anchor, head)
                }
            };
            anchor.row -= delta;
            head.row -= delta;
        }
        true
    }

    /// Record `grid`, returning `true` only when this session has not already
    /// reported it.
    pub fn report_grid_change(&mut self, grid: (u16, u16)) -> bool {
        if self.reported_grid == Some(grid) {
            return false;
        }
        self.reported_grid = Some(grid);
        true
    }

    pub fn settled_bar_cursor_position(
        &mut self,
        row: u16,
        col: u16,
        rows: u16,
        now: Instant,
        settle_for: Duration,
    ) -> Option<(u16, u16)> {
        if rows > 0 && row == rows.saturating_sub(1) && col == 0 {
            return self.stable_bar_cursor;
        }
        let pos = (row, col);

        if self.stable_bar_cursor.is_none() {
            self.stable_bar_cursor = Some(pos);
            self.bar_cursor_candidate = Some(pos);
            self.bar_cursor_candidate_since = Some(now);
            return self.stable_bar_cursor;
        }

        if self.stable_bar_cursor == Some(pos) {
            self.bar_cursor_candidate = Some(pos);
            self.bar_cursor_candidate_since = Some(now);
            return self.stable_bar_cursor;
        }

        if self.bar_cursor_candidate != Some(pos) {
            self.bar_cursor_candidate = Some(pos);
            self.bar_cursor_candidate_since = Some(now);
            if settle_for.is_zero() {
                self.stable_bar_cursor = Some(pos);
            }
            return self.stable_bar_cursor;
        }

        if self
            .bar_cursor_candidate_since
            .is_none_or(|since| now.saturating_duration_since(since) >= settle_for)
        {
            self.stable_bar_cursor = Some(pos);
        }

        self.stable_bar_cursor
    }

    /// Classify a click at `point` happening at `now` against the
    /// last recorded click. Updates `last_click` so subsequent clicks
    /// chain correctly. Returns the resulting `ClickKind`.
    pub fn classify_click(&mut self, now: Instant, point: Point) -> ClickKind {
        let kind = match self.last_click {
            Some(prev)
                if now.duration_since(prev.at) <= MULTI_CLICK_WINDOW && prev.point == point =>
            {
                match prev.count {
                    1 => ClickKind::Double,
                    _ => ClickKind::Triple,
                }
            }
            _ => ClickKind::Single,
        };
        let count = match kind {
            ClickKind::Single => 1,
            ClickKind::Double => 2,
            ClickKind::Triple => 3,
        };
        self.last_click = Some(ClickRecord {
            at: now,
            point,
            count,
        });
        kind
    }

    /// Keep a scrolled-up viewport pinned to the same buffer content as new
    /// rows scroll into scrollback.
    ///
    /// `scrollback_generation` is a monotonic count of rows actually scrolled
    /// off the live grid into retained history; `max_scroll` is the current
    /// `scrollback_rows`. Reflow may change `max_scroll`, but it deliberately
    /// does not change the generation.
    /// When the user is scrolled up (`scroll_back > 0`), the rendered view
    /// follows the live bottom — `visible_row = sel.row - scrollback_rows +
    /// scroll_back` — so each newly-scrolled row shifts the viewed content
    /// (and any selection highlight) up by one and eventually off the top.
    /// Bumping `scroll_back` by the same delta cancels that shift, holding
    /// the viewport (and selection) on the same rows. Clamped to `max_scroll`
    /// so once the pinned top reaches the oldest retained row, growth at
    /// capacity necessarily evicts content we can no longer hold.
    ///
    /// At `scroll_back == 0` the view is tailing live output and stays there;
    /// the baseline is still advanced so a later scroll-up starts from a
    /// current reference. Returns `true` if `scroll_back` changed.
    pub fn pin_scrollback(&mut self, scrollback_generation: u64, max_scroll: u32) -> bool {
        let prev = self.scroll_baseline;
        self.scroll_baseline = scrollback_generation;
        let before = self.scroll_back;
        let matching_resize_anchor = self
            .resize_viewport_anchor
            .filter(|anchor| anchor.scroll_back() == before);
        self.scroll_back = self.scroll_back.min(max_scroll);
        if self.scroll_back == 0 || scrollback_generation <= prev {
            self.resize_viewport_anchor = if self.scroll_back > 0
                && self.scroll_back == before
                && scrollback_generation == prev
            {
                matching_resize_anchor
            } else {
                None
            };
            return self.scroll_back != before;
        }
        let delta = u32::try_from(scrollback_generation - prev).unwrap_or(u32::MAX);
        let pinned = self.scroll_back.saturating_add(delta).min(max_scroll);
        self.scroll_back = pinned;
        self.resize_viewport_anchor = matching_resize_anchor.and_then(|anchor| {
            (before <= max_scroll && before.saturating_add(delta) <= max_scroll)
                .then(|| anchor.with_scroll_back(pinned))
        });
        self.scroll_back != before
    }

    /// Return the exact logical-content anchor to hand to a screen resize.
    ///
    /// A direct wheel, scrollbar or find jump changes `scroll_back` without
    /// touching the private anchor; the mismatch starts a fresh row-boundary
    /// anchor for that deliberate new viewport.
    #[must_use]
    pub fn scrollback_viewport_for_resize(&self) -> ScrollbackViewportAnchor {
        let effective = if self.scroll_back == 0 {
            0
        } else {
            self.scroll_back
                .saturating_add(u32::from(self.inline_bottom_padding))
        };
        self.resize_viewport_anchor
            .filter(|anchor| anchor.scroll_back() == self.scroll_back)
            .map_or_else(
                || ScrollbackViewportAnchor::new(effective),
                |anchor| anchor.with_scroll_back(effective),
            )
    }

    /// Publish the viewport resolved by a completed screen resize.
    pub fn apply_resized_scrollback_view(
        &mut self,
        viewport: ScrollbackViewportAnchor,
        screen: &ScreenBuffer,
    ) {
        // This anchor is already expressed in the resized buffer. Subtracting
        // the old padding can saturate a valid history position to zero before
        // sync_viewport sees the new geometry (and mistake it for live tail).
        // An incomplete synchronized frame uses a zero baseline here; keeping
        // the full effective offset lets the completed-frame sync remap it.
        self.inline_bottom_padding = if self.codex_inline_anchor {
            codex_inline_bottom_padding(screen)
        } else {
            0
        };
        self.scroll_back = viewport
            .scroll_back()
            .saturating_sub(u32::from(self.inline_bottom_padding));
        self.resize_viewport_anchor =
            (self.scroll_back > 0).then_some(viewport.with_scroll_back(self.scroll_back));
    }

    /// Synchronize the same view for drawing, IME, pointer input and scrollbars.
    /// When a scrolled-up view gains/loses its Codex tail padding, preserve the
    /// absolute content anchor instead of jumping with the current composer.
    pub fn sync_viewport(&mut self, screen: &ScreenBuffer) -> TerminalViewport {
        let retained = u32::try_from(screen.scrollback_rows()).unwrap_or(u32::MAX);
        self.pin_scrollback(screen.scrollback_generation(), retained);
        let padding = if !self.codex_inline_anchor || screen.on_alt_screen() {
            0
        } else if screen.modes().synchronized_output {
            // A partial synchronized update is not a completed layout.
            self.inline_bottom_padding
        } else {
            codex_inline_bottom_padding(screen)
        };
        if self.scroll_back > 0 && padding != self.inline_bottom_padding {
            let resize_anchor = self
                .resize_viewport_anchor
                .filter(|anchor| anchor.scroll_back() == self.scroll_back);
            self.scroll_back = self
                .scroll_back
                .saturating_add(u32::from(self.inline_bottom_padding))
                .saturating_sub(u32::from(padding));
            self.resize_viewport_anchor = resize_anchor.and_then(|anchor| {
                (self.scroll_back > 0).then(|| anchor.with_scroll_back(self.scroll_back))
            });
        }
        self.inline_bottom_padding = padding;
        let view = TerminalViewport::new(screen, self.scroll_back, padding)
            .with_top_rows(self.relay_top_rows);
        self.scroll_back = self.scroll_back.min(view.max_scroll());
        TerminalViewport::new(screen, self.scroll_back, padding).with_top_rows(self.relay_top_rows)
    }

    /// Scroll a find match to the top in the same presentation coordinate map.
    pub fn scroll_to_buffer_row(&mut self, screen: &ScreenBuffer, row: u32) {
        let view = self.sync_viewport(screen);
        let retained = u32::try_from(screen.scrollback_rows()).unwrap_or(u32::MAX);
        self.scroll_back = retained
            .saturating_sub(row)
            .saturating_sub(u32::from(view.bottom_padding()))
            .saturating_sub(u32::from(view.top_rows()))
            .min(view.max_scroll());
    }
}

/// Snap a buffer-space `Point` so it never lands on a continuation cell
/// of a wide glyph: if `cell_width(row, col)` is 0, decrement col until
/// we find the leading cell.
#[must_use]
pub fn snap_to_leading_cell<F>(point: Point, width_at: F) -> Point
where
    F: Fn(u32, u16) -> u8,
{
    let mut col = point.col;
    while col > 0 && width_at(point.row, col) == 0 {
        col -= 1;
    }
    Point {
        row: point.row,
        col,
    }
}

/// Compute the column range of the word containing `point`. A "word"
/// here is a maximal run of cells whose `ch` is alphanumeric or `_`,
/// matching xterm's default `WORD_CHARS`.
#[must_use]
pub fn word_range<F>(point: Point, row_cells: F, cols: u16) -> (u16, u16)
where
    F: Fn(u16) -> Cell,
{
    let is_word = |ch: char| ch.is_alphanumeric() || ch == '_';
    let here = row_cells(point.col).ch;
    if !is_word(here) {
        return (point.col, point.col + 1);
    }
    let mut start = point.col;
    while start > 0 && is_word(row_cells(start - 1).ch) {
        start -= 1;
    }
    let mut end = point.col + 1;
    while end < cols && is_word(row_cells(end).ch) {
        end += 1;
    }
    (start, end)
}

/// Cheap-to-clone handle the app passes into the shader widget.
pub type TerminalStateHandle = Arc<Mutex<TerminalState>>;

#[must_use]
pub fn new_state_handle() -> TerminalStateHandle {
    Arc::new(Mutex::new(TerminalState::default()))
}

/// Messages the terminal widget emits up to the app for actions it
/// can't perform itself (clipboard, PTY writes, context menu).
#[derive(Clone, Debug)]
pub enum TerminalEvent {
    Focus,
    CopyToClipboard(String),
    PasteFromClipboard,
    /// User-entered text that may need terminal-mode-specific encoding.
    WriteText(String),
    /// Already-encoded control, key, or mouse input.
    WriteToPty(Vec<u8>),
    /// Only pointer movement. Button edges and wheel steps stay ordered.
    MouseMotion(Vec<u8>),
    OpenContextMenu {
        x: f32,
        y: f32,
    },
    SelectAll,
    /// Inject text into the PTY honoring bracketed-paste mode, without a
    /// trailing newline (so a prompt lands in the input box un-submitted).
    InjectText(String),
    /// Re-lay-out the pane at the current width (resize nudge). Replaces the
    /// old `ClearScrollback`, which locked scrolling on classic-renderer TUIs.
    Reformat,
    OpenFind,
    CloseFind,
    FindQueryChanged(String),
    FindNext,
    FindPrev,
    FindToggleCase,
    FindToggleRegex,
    /// Published when the rendered canvas bounds yield a new (cols, rows)
    /// grid. Authoritative source of truth for PTY/screen size — the
    /// chrome-estimate path in the app cannot see pane-grid padding,
    /// per-leaf borders, or focus borders, so it drifts by a row near
    /// integer boundaries.
    BoundsChanged {
        cols: u16,
        rows: u16,
    },
    /// Ctrl + wheel terminal-font request. `steps` is the signed notch count:
    /// positive = larger (wheel up), negative = smaller (wheel down).
    /// The app maps this directly onto `apply_terminal_font_delta`.
    Zoom {
        steps: i32,
    },
    /// Ctrl/Cmd+click activated a path or URL. Carries the resolved open
    /// target; the app performs the actual open/download off-thread.
    OpenResolved {
        resolved: muxdock_core::pathlink::ResolvedOpen,
        search: Option<muxdock_core::pathfind::SearchHint>,
        /// Window-relative anchor (px) for a candidate menu, if a search runs.
        anchor: (f32, f32),
    },
    /// Ctrl/Cmd+Shift+click activated a path. Carries the resolved target plus
    /// the same search context as open, so a missing direct path can still use
    /// the project fallback before invoking the OS share UI.
    ShareResolved {
        resolved: muxdock_core::pathlink::ResolvedOpen,
        search: Option<muxdock_core::pathfind::SearchHint>,
        /// Window-relative anchor (px) for a candidate menu, if a search runs.
        anchor: (f32, f32),
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use muxdock_core::vt::{ScreenSize, VtParser};

    fn composing(content: &str, anchor: (u16, u16)) -> Preedit {
        Preedit {
            content: content.to_owned(),
            caret: content.len(),
            anchor_row: anchor.0,
            anchor_col: anchor.1,
            ambiguous_empty: false,
            plain_len: 0,
        }
    }

    fn pending_run(st: &TerminalState) -> Option<(&str, u16, u16)> {
        st.pending_commit.as_ref().map(|pending| {
            (
                pending.text.as_str(),
                pending.anchor_row,
                pending.anchor_col,
            )
        })
    }

    fn screen_at_prompt() -> VtParser<ScreenBuffer> {
        let mut parser = VtParser::new(ScreenBuffer::new(ScreenSize { cols: 40, rows: 6 }));
        parser.feed(b"\x1b[3;1H> ");
        parser
    }

    fn cursor_of(parser: &VtParser<ScreenBuffer>) -> (u16, u16) {
        (parser.sink().cursor_row(), parser.sink().cursor_col())
    }

    fn commit_at_cursor(st: &mut TerminalState, text: &str, parser: &VtParser<ScreenBuffer>) {
        let revision = parser.sink().revision().visual_revision();
        st.commit_composition(text, cursor_of(parser), revision, Instant::now());
    }

    fn predict(st: &mut TerminalState, text: &str, parser: &VtParser<ScreenBuffer>) {
        let revision = parser.sink().revision().visual_revision();
        st.predict_typed(text, cursor_of(parser), revision, Instant::now());
    }

    /// 2026-11-29: English typed into a remote tab appeared a network round
    /// trip late. Each character shows at once and leaves as its own echo
    /// arrives, so the rest stays put (ADR-0252).
    #[test]
    fn typed_characters_show_at_once_and_retire_as_they_echo() {
        let now = Instant::now();
        let mut parser = screen_at_prompt();
        let mut st = TerminalState::default();
        for c in ["h", "e", "l", "l", "o"] {
            predict(&mut st, c, &parser);
        }
        assert_eq!(pending_run(&st), Some(("hello", 2, 2)));
        assert_eq!(
            st.displayed_preedit(now).map(|preedit| preedit.content),
            Some("hello".to_owned())
        );

        parser.feed(b"he");
        st.reconcile_pending_commit(parser.sink());
        assert_eq!(
            pending_run(&st),
            Some(("llo", 2, 4)),
            "two echoed, three still drawn after them"
        );
        parser.feed(b"llo");
        st.reconcile_pending_commit(parser.sink());
        assert!(st.pending_commit.is_none());
    }

    /// A remote Claude repaints its status line mid-typing; the run must
    /// survive the cursor's trip there and retire only on the real echo.
    #[test]
    fn a_repaint_in_progress_does_not_drop_the_typed_run() {
        let mut parser = screen_at_prompt();
        let mut st = TerminalState::default();
        predict(&mut st, "ab", &parser);
        // Synchronized frame begins and the cursor visits row 6.
        parser.feed(b"\x1b[?2026h\x1b[6;1Hstatus");
        st.reconcile_pending_commit(parser.sink());
        assert_eq!(pending_run(&st), Some(("ab", 2, 2)));
        // A hidden cursor elsewhere is not an echo either.
        parser.feed(b"\x1b[?2026l\x1b[?25l\x1b[1;1H");
        st.reconcile_pending_commit(parser.sink());
        assert_eq!(pending_run(&st), Some(("ab", 2, 2)));
        // The frame ends with the echo of "a" and the cursor shown after it.
        parser.feed(b"\x1b[3;3Ha\x1b[?25h");
        st.reconcile_pending_commit(parser.sink());
        assert_eq!(pending_run(&st), Some(("b", 2, 3)));
    }

    #[test]
    fn an_ime_commit_survives_a_frame_in_progress() {
        let mut parser = screen_at_prompt();
        let mut st = TerminalState::default();
        commit_at_cursor(&mut st, "你好", &parser);
        parser.feed(b"\x1b[?2026h\x1b[6;1Hstatus");
        st.reconcile_pending_commit(parser.sink());
        assert_eq!(
            pending_run(&st),
            Some(("你好", 2, 2)),
            "not judged mid-frame"
        );
        parser.feed("\x1b[3;3H你好\x1b[?2026l".as_bytes());
        st.reconcile_pending_commit(parser.sink());
        assert!(st.pending_commit.is_none(), "the echo retires it");
    }

    /// 2026-11-30: Backspace felt the slowest of all, because a deleted
    /// character stayed until the echo. It now vanishes at once and the
    /// caret moves left; the echo retires the erase (ADR-0252).
    #[test]
    fn backspace_hides_the_character_at_once_and_the_echo_retires_it() {
        let now = Instant::now();
        let mut parser = screen_at_prompt();
        parser.feed(b"abc");
        let mut st = TerminalState::default();
        assert!(st.predict_erase(parser.sink(), now));
        assert!(st.predict_erase(parser.sink(), now));
        let shown = st.displayed_preedit(now).unwrap_or_default();
        assert_eq!((shown.content.as_str(), shown.caret), ("  ", 0));
        assert_eq!((shown.anchor_col, shown.plain_len), (3, 2));

        // The host deletes one character: one erase retires.
        parser.feed(b"\x08 \x08");
        st.reconcile_pending_commit(parser.sink());
        assert_eq!(
            st.pending_erase
                .as_ref()
                .map(|erase| (erase.col_end, erase.cells)),
            Some((4, 1)),
            "one left"
        );
        parser.feed(b"\x08 \x08");
        st.reconcile_pending_commit(parser.sink());
        assert!(st.pending_erase.is_none());
    }

    #[test]
    fn backspace_never_erases_the_prompt_or_a_space() {
        let now = Instant::now();
        let mut parser = screen_at_prompt();
        let mut st = TerminalState::default();
        assert!(!st.predict_erase(parser.sink(), now), "the prompt's space");
        parser.feed(b"a b");
        assert!(st.predict_erase(parser.sink(), now), "b");
        assert!(!st.predict_erase(parser.sink(), now), "the space before b");
    }

    #[test]
    fn backspace_erases_a_wide_character_whole() {
        let mut parser = screen_at_prompt();
        parser.feed("你".as_bytes());
        let mut st = TerminalState::default();
        assert!(st.predict_erase(parser.sink(), Instant::now()));
        assert_eq!(
            st.pending_erase
                .as_ref()
                .map(|erase| (erase.col_end, erase.cells)),
            Some((4, 2))
        );
    }

    #[test]
    fn backspace_takes_back_typing_first_and_typing_waits_for_an_erase() {
        let now = Instant::now();
        let mut parser = screen_at_prompt();
        parser.feed(b"ab");
        let mut st = TerminalState::default();
        predict(&mut st, "x", &parser);
        assert!(st.predict_erase(parser.sink(), now));
        assert!(st.pending_commit.is_none() && st.pending_erase.is_none());

        assert!(st.predict_erase(parser.sink(), now));
        predict(&mut st, "y", &parser);
        assert!(
            st.pending_commit.is_none(),
            "drawn at the wrong column otherwise"
        );
    }

    #[test]
    fn a_typed_run_is_drawn_plain_and_a_composition_after_it_is_not() {
        let now = Instant::now();
        let parser = screen_at_prompt();
        let mut st = TerminalState::default();
        predict(&mut st, "hi", &parser);
        assert_eq!(st.displayed_preedit(now).map(|p| p.plain_len), Some(2));
        st.preedit = Some(composing("ni", (2, 4)));
        let shown = st.displayed_preedit(now).unwrap_or_default();
        assert_eq!((shown.content.as_str(), shown.plain_len), ("hini", 2));
    }

    #[test]
    fn wide_typed_characters_retire_by_their_cells() {
        let mut parser = screen_at_prompt();
        let mut st = TerminalState::default();
        predict(&mut st, "你好", &parser);
        parser.feed("你".as_bytes());
        st.reconcile_pending_commit(parser.sink());
        assert_eq!(pending_run(&st), Some(("好", 2, 4)));
    }

    #[test]
    fn backspace_takes_back_an_unechoed_character_and_a_jump_clears_the_run() {
        let mut parser = screen_at_prompt();
        let mut st = TerminalState::default();
        predict(&mut st, "a", &parser);
        predict(&mut st, "b", &parser);
        assert!(st.retract_typed());
        assert_eq!(pending_run(&st), Some(("a", 2, 2)));
        assert!(st.retract_typed());
        assert!(st.pending_commit.is_none());
        assert!(!st.retract_typed(), "nothing left to take back");

        predict(&mut st, "x", &parser);
        // Enter moved the host's cursor to the next line.
        parser.feed(b"\r\n");
        st.reconcile_pending_commit(parser.sink());
        assert!(st.pending_commit.is_none());
    }

    #[test]
    fn a_typed_character_without_an_echo_goes_away_soon() {
        let now = Instant::now();
        let parser = screen_at_prompt();
        let mut st = TerminalState::default();
        predict(&mut st, "1", &parser);
        assert!(!st.expire_pending_commit(now + TYPED_PREDICTION_TTL / 2));
        assert!(st.expire_pending_commit(now + TYPED_PREDICTION_TTL + Duration::from_millis(50)));
    }

    #[test]
    fn nothing_is_predicted_while_an_ime_composition_runs() {
        let parser = screen_at_prompt();
        let mut st = TerminalState {
            preedit: Some(composing("ni", (2, 2))),
            ..TerminalState::default()
        };
        predict(&mut st, "a", &parser);
        assert!(st.pending_commit.is_none());
    }

    #[test]
    fn committed_text_stays_drawn_until_the_echo_arrives() {
        let now = Instant::now();
        let mut parser = screen_at_prompt();
        let mut st = TerminalState {
            preedit: Some(composing("nihao", (2, 2))),
            ..TerminalState::default()
        };

        commit_at_cursor(&mut st, "你好", &parser);
        st.reconcile_pending_commit(parser.sink());
        assert!(st.preedit.is_none());
        assert_eq!(
            st.displayed_preedit(now),
            Some(Preedit {
                plain_len: "你好".len(),
                ..composing("你好", (2, 2))
            }),
            "the commit stays drawn, as plain text, at the composition anchor"
        );

        parser.feed("你好".as_bytes());
        st.reconcile_pending_commit(parser.sink());
        assert_eq!(st.displayed_preedit(now), None, "echo arrived");
        assert!(st.pending_commit.is_none());
    }

    #[test]
    fn relay_repaint_without_the_echo_keeps_the_commit_drawn() {
        let now = Instant::now();
        let mut parser = screen_at_prompt();
        let before = parser.sink().revision().visual_revision();
        let mut st = TerminalState::default();
        commit_at_cursor(&mut st, "你好", &parser);

        // A spinner tick repaints elsewhere and restores the cursor.
        parser.feed(b"\x1b7\x1b[1;1Hworking\x1b8");
        assert_ne!(parser.sink().revision().visual_revision(), before);
        st.reconcile_pending_commit(parser.sink());

        assert!(
            st.displayed_preedit(now).is_some(),
            "a repaint that does not carry the text must not erase the commit"
        );
    }

    #[test]
    fn submitted_commit_leaves_no_ghost_at_the_old_anchor() {
        let now = Instant::now();
        let mut parser = screen_at_prompt();
        let mut st = TerminalState::default();
        commit_at_cursor(&mut st, "再看看", &parser);

        // The prompt repaints one row lower with the input emptied and the
        // submitted text in the transcript above it.
        parser.feed("\x1b[3;1H\x1b[2K> 再看看\x1b[4;1H> ".as_bytes());
        st.reconcile_pending_commit(parser.sink());

        assert_eq!(st.displayed_preedit(now), None);
        assert_eq!(st.composition_start(cursor_of(&parser), now), (3, 2));
    }

    #[test]
    fn echo_away_from_a_parked_cursor_is_detected_by_its_text() {
        let now = Instant::now();
        let mut parser = screen_at_prompt();
        let mut st = TerminalState::default();
        commit_at_cursor(&mut st, "你好", &parser);

        parser.feed("\x1b7\x1b[5;3H你好\x1b8".as_bytes());
        st.reconcile_pending_commit(parser.sink());

        assert_eq!(st.displayed_preedit(now), None);
    }

    #[test]
    fn committed_text_expires_without_an_echo() {
        let now = Instant::now();
        let mut st = TerminalState::default();
        st.commit_composition("好", (0, 0), 1, now);

        assert!(st.displayed_preedit(now + PENDING_COMMIT_TTL / 2).is_some());
        assert!(st.expire_pending_commit(now + PENDING_COMMIT_TTL));
        assert_eq!(st.displayed_preedit(now + PENDING_COMMIT_TTL), None);
    }

    #[test]
    fn next_composition_follows_unechoed_text_and_is_drawn_after_it() {
        let now = Instant::now();
        let mut st = TerminalState {
            preedit: Some(composing("ni", (2, 10))),
            ..TerminalState::default()
        };
        st.commit_composition("你", (2, 10), 5, now);

        // The cursor has not moved yet: the echo is still in flight.
        let start = st.composition_start((2, 10), now);
        assert_eq!(start, (2, 12), "a wide glyph occupies two cells");
        st.preedit = Some(composing("hao", start));

        assert_eq!(
            st.displayed_preedit(now),
            Some(Preedit {
                plain_len: "你".len(),
                ..composing("你hao", (2, 10))
            }),
            "both drawn as one run; only the composition is underlined"
        );

        // A second commit before the echo extends the same pending run.
        st.commit_composition("好", (2, 10), 5, now);
        assert_eq!(pending_run(&st), Some(("你好", 2, 10)));
    }

    #[test]
    fn commit_without_a_composition_anchors_at_the_cursor() {
        let now = Instant::now();
        let mut st = TerminalState::default();
        st.commit_composition("。", (1, 6), 2, now);
        assert_eq!(pending_run(&st), Some(("。", 1, 6)));

        let mut empty = TerminalState::default();
        empty.commit_composition("", (1, 6), 2, now);
        assert!(empty.pending_commit.is_none());
    }

    #[test]
    fn gesture_generations_are_process_unique_across_session_states() {
        let mut first = TerminalState::default();
        let mut second = TerminalState::default();

        first.begin_left_gesture();
        let first_generation = first.gesture_generation;
        second.begin_left_gesture();
        let second_generation = second.gesture_generation;
        first.begin_left_gesture();

        assert!(first_generation < second_generation);
        assert!(second_generation < first.gesture_generation);
    }

    fn p(row: u32, col: u16) -> Point {
        Point { row, col }
    }

    fn cell_char(ch: char) -> Cell {
        Cell {
            ch,
            ..Cell::default()
        }
    }

    #[test]
    fn grid_reporting_is_deduplicated_per_session_state() {
        let mut first = TerminalState::default();
        let mut second = TerminalState::default();

        assert!(first.report_grid_change((120, 40)));
        assert!(!first.report_grid_change((120, 40)));
        assert!(second.report_grid_change((120, 40)));
        assert!(first.report_grid_change((100, 32)));
    }

    #[test]
    fn classify_click_starts_single() {
        let mut st = TerminalState::default();
        let now = Instant::now();
        assert_eq!(st.classify_click(now, p(0, 0)), ClickKind::Single);
    }

    #[test]
    fn classify_click_chains_to_double_and_triple() {
        let mut st = TerminalState::default();
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_millis(200);
        let t2 = t1 + Duration::from_millis(200);
        assert_eq!(st.classify_click(t0, p(2, 3)), ClickKind::Single);
        assert_eq!(st.classify_click(t1, p(2, 3)), ClickKind::Double);
        assert_eq!(st.classify_click(t2, p(2, 3)), ClickKind::Triple);
    }

    #[test]
    fn classify_click_resets_on_position_change() {
        let mut st = TerminalState::default();
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_millis(100);
        assert_eq!(st.classify_click(t0, p(0, 0)), ClickKind::Single);
        assert_eq!(st.classify_click(t1, p(0, 5)), ClickKind::Single);
    }

    #[test]
    fn classify_click_resets_after_timeout() {
        let mut st = TerminalState::default();
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_millis(500);
        assert_eq!(st.classify_click(t0, p(1, 1)), ClickKind::Single);
        assert_eq!(st.classify_click(t1, p(1, 1)), ClickKind::Single);
    }

    #[test]
    fn stable_bar_cursor_keeps_previous_position_when_pty_parks_at_bottom_left() {
        let mut st = TerminalState::default();
        let now = Instant::now();
        let settle = Duration::from_millis(120);

        assert_eq!(
            st.settled_bar_cursor_position(1, 4, 3, now, settle),
            Some((1, 4))
        );
        assert_eq!(
            st.settled_bar_cursor_position(2, 0, 3, now + Duration::from_millis(20), settle),
            Some((1, 4))
        );
    }

    #[test]
    fn stable_bar_cursor_hides_when_first_position_is_bottom_left_park() {
        let mut st = TerminalState::default();
        let now = Instant::now();

        assert_eq!(
            st.settled_bar_cursor_position(2, 0, 3, now, Duration::from_millis(120)),
            None
        );
    }

    #[test]
    fn share_resolved_carries_search_context_for_fallback() {
        let event = TerminalEvent::ShareResolved {
            resolved: muxdock_core::pathlink::ResolvedOpen::RemotePath {
                host_arg: "nova".into(),
                port: None,
                remote_abs: "/git/app/report.docx".into(),
            },
            search: Some(muxdock_core::pathfind::SearchHint {
                captured: "report.docx".into(),
                hint: "report.docx".into(),
            }),
            anchor: (12.0, 34.0),
        };

        let TerminalEvent::ShareResolved { search, anchor, .. } = event else {
            return;
        };
        assert_eq!(
            search.as_ref().map(|hint| hint.captured.as_str()),
            Some("report.docx")
        );
        assert_eq!(anchor, (12.0, 34.0));
    }

    #[test]
    fn stable_bar_cursor_accepts_new_position_only_after_settle_delay() {
        let mut st = TerminalState::default();
        let now = Instant::now();
        let settle = Duration::from_millis(120);

        assert_eq!(
            st.settled_bar_cursor_position(1, 4, 3, now, settle),
            Some((1, 4))
        );
        assert_eq!(
            st.settled_bar_cursor_position(1, 6, 3, now + Duration::from_millis(20), settle),
            Some((1, 4))
        );
        assert_eq!(
            st.settled_bar_cursor_position(1, 6, 3, now + Duration::from_millis(141), settle),
            Some((1, 6))
        );
    }

    #[test]
    fn stable_bar_cursor_accepts_ordinary_ime_commit_moves_immediately() {
        let mut st = TerminalState::default();
        let now = Instant::now();

        assert_eq!(
            st.settled_bar_cursor_position(1, 4, 3, now, Duration::ZERO),
            Some((1, 4))
        );
        // A punctuation commit followed immediately by a space composition
        // must place the caret after the committed glyph in the same frame.
        assert_eq!(
            st.settled_bar_cursor_position(
                1,
                5,
                3,
                now + Duration::from_millis(1),
                Duration::ZERO,
            ),
            Some((1, 5))
        );
    }

    #[test]
    fn selection_normalized_handles_reverse_drag() {
        let s = Selection::Linear {
            anchor: p(5, 3),
            head: p(2, 7),
            mode: SelectMode::Char,
        };
        let (a, b) = s.normalized();
        assert_eq!(a, p(2, 7));
        assert_eq!(b, p(5, 3));
    }

    #[test]
    fn snap_to_leading_cell_walks_back_over_continuation() {
        // width pattern: col 3 = 2 (wide), col 4 = 0 (continuation).
        let widths = |_r: u32, c: u16| match c {
            3 => 2u8,
            4 => 0u8,
            _ => 1u8,
        };
        let snapped = snap_to_leading_cell(p(0, 4), widths);
        assert_eq!(snapped.col, 3);
    }

    #[test]
    fn word_range_on_hello_world() {
        let row = "hello world".chars().collect::<Vec<_>>();
        #[allow(clippy::unwrap_used)]
        let read = |c: u16| cell_char(row.get(c as usize).copied().unwrap_or(' '));
        #[allow(clippy::cast_possible_truncation)]
        let (s, e) = word_range(p(0, 7), read, row.len() as u16);
        assert_eq!((s, e), (6, 11));
    }

    #[test]
    fn word_range_on_non_word_char_is_single_cell() {
        let row: Vec<_> = "a b".chars().collect();
        #[allow(clippy::unwrap_used)]
        let read = |c: u16| cell_char(row.get(c as usize).copied().unwrap_or(' '));
        #[allow(clippy::cast_possible_truncation)]
        let (s, e) = word_range(p(0, 1), read, row.len() as u16);
        assert_eq!((s, e), (1, 2));
    }

    #[test]
    fn reconcile_selection_shifts_surviving_coordinates_after_eviction() {
        let mut st = TerminalState {
            selection: Some(Selection::Linear {
                anchor: p(12, 3),
                head: p(8, 1),
                mode: SelectMode::Char,
            }),
            selection_snapshot: Some("stable text".into()),
            eviction_seen: 20,
            selection_on_alt: Some(false),
            ..TerminalState::default()
        };

        assert!(st.reconcile_selection(25, false));
        assert_eq!(
            st.selection,
            Some(Selection::Linear {
                anchor: p(7, 3),
                head: p(3, 1),
                mode: SelectMode::Char,
            })
        );
        assert_eq!(st.selection_snapshot.as_deref(), Some("stable text"));
    }

    #[test]
    fn reconcile_selection_clears_when_selected_content_was_evicted() {
        let mut st = TerminalState {
            selection: Some(Selection::Block {
                anchor: p(3, 0),
                head: p(9, 4),
            }),
            selection_snapshot: Some("no longer highlightable".into()),
            eviction_seen: 10,
            selection_on_alt: Some(false),
            ..TerminalState::default()
        };

        assert!(st.reconcile_selection(14, false));
        assert!(st.selection.is_none());
        assert!(st.selection_snapshot.is_none());
    }

    #[test]
    fn reconcile_selection_clears_across_primary_alt_screen_switch() {
        let mut st = TerminalState {
            selection: Some(Selection::Linear {
                anchor: p(2, 0),
                head: p(2, 4),
                mode: SelectMode::Char,
            }),
            selection_snapshot: Some("primary".into()),
            eviction_seen: 7,
            selection_on_alt: Some(false),
            ..TerminalState::default()
        };

        assert!(st.reconcile_selection(7, true));
        assert!(st.selection.is_none());
        assert!(st.selection_snapshot.is_none());
    }

    #[test]
    fn selection_extension_keeps_original_anchor_and_updates_drag_head() {
        let anchor = p(42, 3);
        let mut st = TerminalState {
            selection: Some(Selection::Linear {
                anchor,
                head: p(48, 9),
                mode: SelectMode::Char,
            }),
            selection_snapshot: Some("old".into()),
            drag: Some(DragState {
                initiated_at: anchor,
                click_kind: ClickKind::Single,
                auto_scroll: Some(AutoScrollDir::Up),
                last_col: 7,
                moved: true,
            }),
            ..TerminalState::default()
        };

        assert_eq!(st.selection_anchor(), Some(anchor));
        assert!(st.extend_drag_to_buffer_row(35));
        assert_eq!(
            st.selection,
            Some(Selection::Linear {
                anchor,
                head: p(35, 7),
                mode: SelectMode::Char,
            })
        );
        assert!(st.selection_snapshot.is_none());
    }

    #[test]
    fn user_input_relinquishes_the_parallel_copy_selection() {
        let mut st = TerminalState {
            selection: Some(Selection::Linear {
                anchor: p(2, 1),
                head: p(4, 7),
                mode: SelectMode::Char,
            }),
            selection_snapshot: Some("editable prompt tail".into()),
            selection_on_alt: Some(false),
            scroll_back: 3,
            ..TerminalState::default()
        };

        st.clear_selection_for_user_input();

        assert!(st.selection.is_none());
        assert!(st.selection_snapshot.is_none());
        assert!(st.selection_on_alt.is_none());
        assert_eq!(st.scroll_back, 3, "input must not move the viewport");
    }

    #[test]
    fn pin_scrollback_holds_view_when_scrolled_up() {
        // Mirrors the confirmed repro: scrolled up (scroll_back=18) while
        // scrollback grows 118 -> 130 -> 138. The view must follow the
        // content, so scroll_back tracks the growth and the selection's
        // visible row (sel.row - scrollback_rows + scroll_back) stays put.
        let mut st = TerminalState {
            scroll_back: 18,
            scroll_baseline: 118,
            ..TerminalState::default()
        };
        // sel anchored at absolute row 107; visible row at baseline:
        // 107 - 118 + 18 = 7.
        let visible = |sb_rows: i64, scroll_back: u32| 107_i64 - sb_rows + i64::from(scroll_back);
        assert_eq!(visible(118, st.scroll_back), 7);

        assert!(st.pin_scrollback(130, 130));
        assert_eq!(st.scroll_back, 30);
        assert_eq!(visible(130, st.scroll_back), 7, "view held after +12");

        assert!(st.pin_scrollback(138, 138));
        assert_eq!(st.scroll_back, 38);
        assert_eq!(visible(138, st.scroll_back), 7, "view held after +20 total");
    }

    #[test]
    fn pin_scrollback_tailing_view_stays_at_bottom() {
        // scroll_back == 0 means "follow live output"; pinning must not move
        // it off the bottom, but the baseline still advances.
        let mut st = TerminalState {
            scroll_back: 0,
            scroll_baseline: 50,
            ..TerminalState::default()
        };
        assert!(!st.pin_scrollback(80, 80));
        assert_eq!(st.scroll_back, 0);
        assert_eq!(st.scroll_baseline, 80, "baseline advances even at bottom");
    }

    #[test]
    fn pin_scrollback_clamps_at_capacity_and_no_growth_is_noop() {
        let mut st = TerminalState {
            scroll_back: 95,
            scroll_baseline: 100,
            ..TerminalState::default()
        };
        // At capacity scrollback_rows stays 100 while eviction grows total to
        // 110; scroll_back can't exceed max_scroll (100).
        assert!(st.pin_scrollback(110, 100));
        assert_eq!(st.scroll_back, 100);
        // No further growth -> no change, but a stale total never rewinds it.
        assert!(!st.pin_scrollback(110, 100));
        assert_eq!(st.scroll_back, 100);
    }

    #[test]
    fn pin_scrollback_ignores_reflow_only_depth_changes() {
        let mut st = TerminalState {
            scroll_back: 5,
            scroll_baseline: 20,
            ..TerminalState::default()
        };
        assert!(!st.pin_scrollback(20, 200));
        assert_eq!(st.scroll_back, 5);
        assert!(!st.pin_scrollback(20, 50));
        assert_eq!(st.scroll_back, 5);
    }

    #[test]
    fn pin_scrollback_clamps_stale_offset_when_history_shrinks() {
        let mut st = TerminalState {
            scroll_back: 80,
            scroll_baseline: 20,
            ..TerminalState::default()
        };
        assert!(st.pin_scrollback(20, 12));
        assert_eq!(st.scroll_back, 12);
    }

    #[test]
    fn user_input_returns_a_scrolled_view_to_the_live_tail() {
        let mut st = TerminalState {
            scroll_back: 18,
            resize_viewport_anchor: Some(ScrollbackViewportAnchor::new(24)),
            ..TerminalState::default()
        };
        st.return_to_live_output();
        assert_eq!(st.scroll_back, 0);
        assert!(st.resize_viewport_anchor.is_none());
    }

    #[test]
    fn relay_zoom_starts_at_the_fit_and_stays_in_range() {
        let mut st = TerminalState::default();
        assert_eq!(st.relay_zoom_steps(), 0);
        assert!((st.relay_zoom() - 1.0).abs() < f32::EPSILON);

        // Zoom-in past the fit is allowed now: panning reaches the rest.
        assert!(st.zoom_relay(3));
        assert!(st.relay_zoom() > 1.15);
        assert!(st.zoom_relay(-5));
        assert!(st.relay_zoom() < 1.0);

        assert!(st.zoom_relay(i32::MAX));
        assert_eq!(st.relay_zoom_steps(), RELAY_ZOOM_MAX_STEPS);
        assert!(!st.zoom_relay(1));
        assert!(st.zoom_relay(i32::MIN));
        assert_eq!(st.relay_zoom_steps(), RELAY_ZOOM_MIN_STEPS);
        assert!(!st.zoom_relay(-1));
    }

    #[test]
    fn relay_hidden_cols_reports_only_changes() {
        let mut st = TerminalState::default();
        assert_eq!(st.relay_hidden_cols(), 0);
        assert!(!st.note_relay_hidden_cols(0));
        assert!(st.note_relay_hidden_cols(12));
        assert_eq!(st.relay_hidden_cols(), 12);
        assert!(!st.note_relay_hidden_cols(12));
        assert!(st.note_relay_hidden_cols(0));
    }

    #[test]
    fn relay_pan_stays_inside_the_host_grid() {
        let mut st = TerminalState::default();
        assert!(!st.pan_relay(-5, 40));
        assert_eq!(st.relay_pan_col(), 0);
        assert!(st.pan_relay(25, 40));
        assert_eq!(st.relay_pan_col(), 25);
        assert!(st.pan_relay(100, 40));
        assert_eq!(st.relay_pan_col(), 40);
        // A zoom-out shrinks the overflow; panning measures from the clamp.
        assert!(st.pan_relay(-1, 10));
        assert_eq!(st.relay_pan_col(), 9);
    }

    #[test]
    fn reset_relay_view_returns_to_the_unpanned_fit() {
        let mut st = TerminalState::default();
        assert!(!st.reset_relay_view());
        st.zoom_relay(4);
        st.pan_relay(12, 40);
        assert!(st.reset_relay_view());
        assert_eq!(st.relay_zoom_steps(), 0);
        assert_eq!(st.relay_pan_col(), 0);
    }

    #[test]
    fn relay_cursor_follow_only_runs_after_typing() {
        let now = Instant::now();
        let mut st = TerminalState::default();
        // Output alone moves the cursor without moving the view.
        assert!(!st.follow_relay_cursor(90, 40, 80, now));
        assert_eq!(st.relay_pan_col(), 0);

        st.reveal_relay_cursor_after_input(now);
        // The cursor past the right edge pans so a quarter of the 40 visible
        // columns stays ahead of it.
        assert!(st.follow_relay_cursor(90, 40, 80, now));
        assert_eq!(st.relay_pan_col(), 61);
        // Typing on within that quarter does not move the view.
        for col in 91..=100 {
            assert!(!st.follow_relay_cursor(col, 40, 80, now));
        }
        // Enter returns the cursor to column 0: pan back to the left edge.
        assert!(st.follow_relay_cursor(0, 40, 80, now));
        assert_eq!(st.relay_pan_col(), 0);

        // After the reveal window the view stays where the user put it.
        st.pan_relay(30, 80);
        let later = now + RELAY_CURSOR_REVEAL_WINDOW + Duration::from_millis(1);
        assert!(!st.follow_relay_cursor(0, 40, 80, later));
        assert_eq!(st.relay_pan_col(), 30);
    }

    /// The bug behind ADR-0220: a TUI's cursor visits the far-right column
    /// while it draws, which panned the view to the right edge; the cursor
    /// then returned to the input but stayed in view, so the pane kept
    /// hiding host column 0 and the start of every line.
    #[test]
    fn relay_cursor_follow_returns_to_the_left_edge_when_the_cursor_fits() {
        let now = Instant::now();
        let mut st = TerminalState::default();
        st.reveal_relay_cursor_after_input(now);
        assert!(st.follow_relay_cursor(119, 80, 40, now));
        assert_eq!(st.relay_pan_col(), 40);
        // The input caret at column 30 fits with column 0 on screen.
        assert!(st.follow_relay_cursor(30, 80, 40, now));
        assert_eq!(st.relay_pan_col(), 0);
        // Even a caret close to the right edge goes back to column 0 if it fits.
        st.pan_relay(20, 40);
        assert!(st.follow_relay_cursor(79, 80, 40, now));
        assert_eq!(st.relay_pan_col(), 0);
        // A caret that cannot share the view with column 0 keeps the pan.
        st.pan_relay(20, 40);
        assert!(!st.follow_relay_cursor(90, 80, 40, now));
        assert_eq!(st.relay_pan_col(), 20);
    }

    #[test]
    fn resize_anchor_tracks_pinned_output_and_resets_after_user_scroll() {
        let mut st = TerminalState {
            scroll_back: 10,
            scroll_baseline: 100,
            ..TerminalState::default()
        };
        st.apply_resized_scrollback_view(
            ScrollbackViewportAnchor::new(10),
            &ScreenBuffer::new(muxdock_core::vt::ScreenSize { cols: 80, rows: 20 }),
        );

        assert!(st.pin_scrollback(105, 100));
        assert_eq!(st.scroll_back, 15);
        assert_eq!(
            st.scrollback_viewport_for_resize(),
            ScrollbackViewportAnchor::new(15)
        );

        // Wheel/scrollbar/find paths deliberately write scroll_back directly.
        // The mismatch must discard the old logical anchor.
        st.scroll_back = 7;
        assert_eq!(
            st.scrollback_viewport_for_resize(),
            ScrollbackViewportAnchor::new(7)
        );
    }
}

/// A single logical line, already wrap-joined.
///
/// `row_starts` is the buffer-space row of each visual segment, in order;
/// `seg_lengths` holds the number of visible chars per segment, parallel to
/// `row_starts`. Together they let us map a byte offset within `text`
/// back to a `(row, col)` Point.
#[derive(Clone, Debug)]
pub struct LogicalLine {
    pub text: String,
    pub row_starts: Vec<u32>,
    pub seg_lengths: Vec<u16>,
    /// Physical cell width of each char in `text`, in order. Populated from
    /// `Cell.width` so the find layer maps char offsets back to the same
    /// columns the renderer draws.
    pub char_widths: Vec<u8>,
}

/// Compute matches over logical lines for Find.
///
/// For each logical match, push one or more `MatchRange`s — one per visual
/// row it spans — each tagged with the same `logical_id` so Next/Prev
/// navigation steps by logical match.
pub fn recompute_matches(state: &mut FindState, logical_lines: &[LogicalLine]) {
    state.matches.clear();
    state.regex_error = None;
    if state.query.is_empty() {
        state.current = None;
        return;
    }

    let mut logical_id: u32 = 0;
    if state.regex {
        let mut builder = regex::RegexBuilder::new(&state.query);
        builder.case_insensitive(!state.case_sensitive);
        let re = match builder.build() {
            Ok(r) => r,
            Err(e) => {
                state.regex_error = Some(e.to_string());
                state.current = None;
                return;
            }
        };
        for line in logical_lines {
            for m in re.find_iter(&line.text) {
                push_logical_match(&mut state.matches, line, m.start(), m.end(), logical_id);
                logical_id += 1;
            }
        }
    } else {
        let needle = state.query.clone();
        for line in logical_lines {
            let hay = if state.case_sensitive {
                std::borrow::Cow::Borrowed(line.text.as_str())
            } else {
                std::borrow::Cow::Owned(line.text.to_lowercase())
            };
            let needle_cow: std::borrow::Cow<'_, str> = if state.case_sensitive {
                std::borrow::Cow::Borrowed(needle.as_str())
            } else {
                std::borrow::Cow::Owned(needle.to_lowercase())
            };
            let mut start = 0usize;
            while let Some(pos) = hay[start..].find(needle_cow.as_ref()) {
                let from = start + pos;
                let to = from + needle_cow.len();
                push_logical_match(&mut state.matches, line, from, to, logical_id);
                logical_id += 1;
                start = to.max(start + 1);
            }
        }
    }

    state.current = if state.matches.is_empty() {
        None
    } else {
        Some(0)
    };
}

fn push_logical_match(
    out: &mut Vec<MatchRange>,
    line: &LogicalLine,
    byte_from: usize,
    byte_to: usize,
    logical_id: u32,
) {
    // Convert byte offsets to char offsets within `line.text`.
    let char_from = line.text[..byte_from].chars().count();
    let char_to = line.text[..byte_to].chars().count();

    // Walk segments. Each segment covers however many leading chars of
    // `char_widths` sum to `seg_lengths[i]` physical columns. Using the
    // stored widths (populated from `Cell.width`) guarantees we agree with
    // the renderer — no second width table to drift out of sync.
    let mut char_cursor = 0usize;
    for (seg_idx, &seg_phys_len) in line.seg_lengths.iter().enumerate() {
        // Find the chars belonging to this segment.
        let seg_first_char = char_cursor;
        let mut phys_used: u16 = 0;
        while char_cursor < line.char_widths.len() {
            let w = u16::from(line.char_widths[char_cursor]);
            if phys_used.saturating_add(w) > seg_phys_len {
                break;
            }
            phys_used = phys_used.saturating_add(w);
            char_cursor += 1;
        }
        let seg_last_char = char_cursor;

        // No overlap with the match? Skip this segment.
        if char_to <= seg_first_char || char_from >= seg_last_char {
            continue;
        }

        // Compute physical column of `char_from` and `char_to`, clamped to segment.
        let from_in_seg = char_from.max(seg_first_char);
        let to_in_seg = char_to.min(seg_last_char);
        let mut start_col: u16 = 0;
        for &width in &line.char_widths[seg_first_char..from_in_seg] {
            start_col = start_col.saturating_add(u16::from(width));
        }
        let mut end_col = start_col;
        for &width in &line.char_widths[from_in_seg..to_in_seg] {
            end_col = end_col.saturating_add(u16::from(width));
        }

        out.push(MatchRange {
            start: Point {
                row: line.row_starts[seg_idx],
                col: start_col,
            },
            end: Point {
                row: line.row_starts[seg_idx],
                col: end_col,
            },
            logical_id,
        });
        if char_to <= seg_last_char {
            break;
        }
    }
}

#[cfg(test)]
mod find_tests {
    use super::*;

    fn line(text: &str, row_starts: Vec<u32>, seg_lengths: Vec<u16>) -> LogicalLine {
        // Treat every char as width 1; matches ASCII-only fixtures.
        let char_widths = text.chars().map(|_| 1u8).collect();
        LogicalLine {
            text: text.into(),
            row_starts,
            seg_lengths,
            char_widths,
        }
    }

    fn line_with_widths(
        text: &str,
        row_starts: Vec<u32>,
        seg_lengths: Vec<u16>,
        char_widths: Vec<u8>,
    ) -> LogicalLine {
        LogicalLine {
            text: text.into(),
            row_starts,
            seg_lengths,
            char_widths,
        }
    }

    #[test]
    fn substring_case_insensitive_finds_match() {
        let mut st = FindState {
            query: "WORLD".into(),
            case_sensitive: false,
            regex: false,
            ..FindState::default()
        };
        let lines = vec![line("hello world", vec![0], vec![11])];
        recompute_matches(&mut st, &lines);
        assert_eq!(st.matches.len(), 1);
        assert_eq!(st.matches[0].start.col, 6);
        assert_eq!(st.matches[0].end.col, 11);
        assert_eq!(st.current, Some(0));
    }

    #[test]
    fn substring_case_sensitive_misses() {
        let mut st = FindState {
            query: "WORLD".into(),
            case_sensitive: true,
            regex: false,
            ..FindState::default()
        };
        let lines = vec![line("hello world", vec![0], vec![11])];
        recompute_matches(&mut st, &lines);
        assert!(st.matches.is_empty());
        assert!(st.regex_error.is_none());
    }

    #[test]
    fn regex_valid_pattern() {
        let mut st = FindState {
            query: r"\d+".into(),
            case_sensitive: false,
            regex: true,
            ..FindState::default()
        };
        let lines = vec![line("abc 123 def 456", vec![5], vec![15])];
        recompute_matches(&mut st, &lines);
        assert_eq!(st.matches.len(), 2);
        assert_eq!(st.matches[0].start, Point { row: 5, col: 4 });
        assert_eq!(st.matches[1].start, Point { row: 5, col: 12 });
    }

    #[test]
    fn regex_invalid_sets_error_and_no_matches() {
        let mut st = FindState {
            query: "(unclosed".into(),
            regex: true,
            ..FindState::default()
        };
        let lines = vec![line("anything", vec![0], vec![8])];
        recompute_matches(&mut st, &lines);
        assert!(st.matches.is_empty());
        assert!(st.regex_error.is_some());
    }

    #[test]
    fn match_across_wrap_emits_two_ranges_same_logical_id() {
        let mut st = FindState {
            query: "DE".into(),
            ..FindState::default()
        };
        let lines = vec![line("ABCDEF", vec![3, 4], vec![4, 2])];
        recompute_matches(&mut st, &lines);
        assert_eq!(st.matches.len(), 2);
        assert_eq!(st.matches[0].logical_id, st.matches[1].logical_id);
        assert_eq!(st.matches[0].start, Point { row: 3, col: 3 });
        assert_eq!(st.matches[0].end, Point { row: 3, col: 4 });
        assert_eq!(st.matches[1].start, Point { row: 4, col: 0 });
        assert_eq!(st.matches[1].end, Point { row: 4, col: 1 });
    }

    #[test]
    fn cjk_prefix_shifts_match_columns_by_cell_width() {
        // "因为ease" — 因为 are 2-wide each, taking cols 0..4, then "ease" at 4..8.
        // Searching "ease" should land at physical cols 4..8 on the same row.
        let mut st = FindState {
            query: "ease".into(),
            ..FindState::default()
        };
        let lines = vec![line_with_widths(
            "因为ease",
            vec![7],
            vec![8],
            vec![2, 2, 1, 1, 1, 1],
        )];
        recompute_matches(&mut st, &lines);
        assert_eq!(st.matches.len(), 1);
        assert_eq!(st.matches[0].start, Point { row: 7, col: 4 });
        assert_eq!(st.matches[0].end, Point { row: 7, col: 8 });
    }

    #[test]
    fn match_inside_cjk_run_uses_stored_widths() {
        // Match the second wide char "为" inside "因为因".
        let mut st = FindState {
            query: "为".into(),
            ..FindState::default()
        };
        let lines = vec![line_with_widths("因为因", vec![0], vec![6], vec![2, 2, 2])];
        recompute_matches(&mut st, &lines);
        assert_eq!(st.matches.len(), 1);
        assert_eq!(st.matches[0].start, Point { row: 0, col: 2 });
        assert_eq!(st.matches[0].end, Point { row: 0, col: 4 });
    }
}

#[cfg(test)]
mod inline_viewport_tests {
    use muxdock_core::vt::{ScreenBuffer, ScreenSize, VtParser};

    use super::TerminalState;

    fn parser_with_history() -> VtParser<ScreenBuffer> {
        let mut parser = VtParser::new(ScreenBuffer::new(ScreenSize { cols: 80, rows: 20 }));
        for n in 0..100 {
            parser.feed(format!("history {n}\r\n").as_bytes());
        }
        parser.feed(
            "\x1b[2J\x1b[12;1H› draft\x1b[14;1H  model · project · ready\x1b[12;4H".as_bytes(),
        );
        parser
    }

    fn wrapped_history_for_resize() -> VtParser<ScreenBuffer> {
        let mut parser = VtParser::new(ScreenBuffer::new(ScreenSize { cols: 80, rows: 40 }));
        parser.sink_mut().set_app_managed_screen(true);
        for n in 0..100 {
            parser.feed(format!("{n:03}:{}\r\n", "x".repeat(100)).as_bytes());
        }
        parser
            .feed("\x1b[2J\x1b[8;1H› draft\x1b[10;1H  model · project · ready\x1b[8;4H".as_bytes());
        parser
    }

    #[test]
    fn only_explicit_codex_session_opt_in_changes_the_viewport() {
        let parser = parser_with_history();
        let mut state = TerminalState::default();
        assert_eq!(state.sync_viewport(parser.sink()).bottom_padding(), 0);
        state.codex_inline_anchor = true;
        assert_eq!(state.sync_viewport(parser.sink()).bottom_padding(), 6);
    }

    #[test]
    fn scrolled_history_stays_on_same_buffer_row_when_composer_shrinks() {
        let mut parser = parser_with_history();
        let mut state = TerminalState {
            codex_inline_anchor: true,
            ..TerminalState::default()
        };
        state.sync_viewport(parser.sink());
        state.scroll_back = 30;
        let before = state.sync_viewport(parser.sink()).buffer_row(0);
        parser.feed(
            "\x1b[2J\x1b[5;1H› Ask Codex to do anything\x1b[7;1H  model · project · ready\x1b[5;3H"
                .as_bytes(),
        );
        let after = state.sync_viewport(parser.sink());
        assert_eq!(after.bottom_padding(), 13);
        assert_eq!(state.scroll_back, 23);
        assert_eq!(after.buffer_row(0), before);
        state.scroll_to_buffer_row(parser.sink(), 8);
        assert_eq!(state.sync_viewport(parser.sink()).buffer_row(0), Some(8));
        state.scroll_back = u32::MAX;
        let oldest = state.sync_viewport(parser.sink());
        assert_eq!(oldest.buffer_row(0), Some(0));
        assert_eq!(state.scroll_back, oldest.max_scroll());
    }

    #[test]
    fn resize_anchor_uses_real_content_coordinates_but_tail_stays_tail() {
        let parser = parser_with_history();
        let mut state = TerminalState {
            codex_inline_anchor: true,
            ..TerminalState::default()
        };
        state.sync_viewport(parser.sink());
        assert_eq!(state.scrollback_viewport_for_resize().scroll_back(), 0);
        state.scroll_back = 10;
        let anchor = state.scrollback_viewport_for_resize();
        assert_eq!(anchor.scroll_back(), 16);
        state.apply_resized_scrollback_view(anchor, parser.sink());
        assert_eq!(state.scroll_back, 10);
    }

    #[test]
    fn reflow_and_smaller_padding_do_not_saturate_a_history_anchor_to_live_tail() {
        for partial_frame in [false, true] {
            let mut parser = wrapped_history_for_resize();
            let mut state = TerminalState {
                codex_inline_anchor: true,
                ..TerminalState::default()
            };
            assert_eq!(state.sync_viewport(parser.sink()).bottom_padding(), 30);
            state.scroll_back = 10;
            let before = state.scrollback_viewport_for_resize();
            assert_eq!(before.scroll_back(), 40);
            if partial_frame {
                parser.feed(b"\x1b[?2026h");
            }
            let resized = parser.sink_mut().resize_preserving_scrollback_view(
                ScreenSize {
                    cols: 160,
                    rows: 20,
                },
                before,
            );
            assert!(
                resized.scroll_back() < 30,
                "real reflow reduced the effective offset below old padding"
            );
            assert!(
                resized.scroll_back() > 10,
                "the anchored history remains above the new live tail"
            );
            state.apply_resized_scrollback_view(resized, parser.sink());
            if partial_frame {
                assert_eq!(
                    state.scroll_back,
                    resized.scroll_back(),
                    "partial layout retains the full effective offset"
                );
                parser.feed(b"\x1b[?2026l");
            }
            let view = state.sync_viewport(parser.sink());
            assert_eq!(view.bottom_padding(), 10);
            assert_eq!(state.scroll_back, resized.scroll_back() - 10);
            assert_eq!(view.effective_scroll_back(), resized.scroll_back());
            assert_eq!(
                state.scrollback_viewport_for_resize(),
                resized,
                "opaque reflow cell anchor survives the display remap"
            );
        }
    }

    #[test]
    fn reflow_and_smaller_padding_preserve_explicit_live_tail() {
        let mut parser = wrapped_history_for_resize();
        let mut state = TerminalState {
            codex_inline_anchor: true,
            ..TerminalState::default()
        };
        assert_eq!(state.sync_viewport(parser.sink()).bottom_padding(), 30);
        let resized = parser.sink_mut().resize_preserving_scrollback_view(
            ScreenSize {
                cols: 160,
                rows: 20,
            },
            state.scrollback_viewport_for_resize(),
        );
        assert_eq!(resized.scroll_back(), 0);
        state.apply_resized_scrollback_view(resized, parser.sink());
        let view = state.sync_viewport(parser.sink());
        assert_eq!(state.scroll_back, 0);
        assert_eq!(view.bottom_padding(), 10);
        assert_eq!(view.live_row(9), Some(19));
        assert_eq!(state.scrollback_viewport_for_resize().scroll_back(), 0);
    }

    #[test]
    fn synchronized_partial_frame_does_not_reset_previous_anchor() {
        let mut parser = parser_with_history();
        let mut state = TerminalState {
            codex_inline_anchor: true,
            ..TerminalState::default()
        };
        assert_eq!(state.sync_viewport(parser.sink()).bottom_padding(), 6);
        parser.feed(b"\x1b[?2026h\x1b[2J");
        assert_eq!(state.sync_viewport(parser.sink()).bottom_padding(), 6);
        parser.feed(b"\x1b[?2026l");
        assert_eq!(state.sync_viewport(parser.sink()).bottom_padding(), 0);
    }
}
