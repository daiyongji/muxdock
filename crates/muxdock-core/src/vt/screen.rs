//! Screen buffer: cell grid + cursor + mode state, fed by `VtParser`.
//!
//! T5 ships types only. The `ScreenBuffer` struct, `VtSink` impl, and
//! tests land in T6+.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};

use muxdock_share_proto::snapshot as wire;

use super::sgr;

/// Inclusive screen size in cells.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct ScreenSize {
    pub cols: u16,
    pub rows: u16,
}

/// Opaque position used to keep a scrolled-back viewport on the same logical
/// terminal content while committed history is rewrapped at a new width.
///
/// `scroll_back` is the public row offset used by the renderer. The private
/// cell offset remembers where the original top-row boundary fell inside its
/// logical soft-wrapped line, so repeated width changes do not progressively
/// drift the viewport toward either end of that line.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct ScrollbackViewportAnchor {
    scroll_back: u32,
    cell_offset_in_top_row: usize,
}

impl ScrollbackViewportAnchor {
    #[must_use]
    pub const fn new(scroll_back: u32) -> Self {
        Self {
            scroll_back,
            cell_offset_in_top_row: 0,
        }
    }

    #[must_use]
    pub const fn scroll_back(self) -> u32 {
        self.scroll_back
    }

    #[must_use]
    pub const fn with_scroll_back(self, scroll_back: u32) -> Self {
        Self {
            scroll_back,
            ..self
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
struct LogicalScrollbackAnchor {
    logical_lines_after: usize,
    cell_offset: usize,
    /// If reflow expands history past the retention cap and the anchored
    /// logical line is evicted, keep the user's physical position as the
    /// closest stable presentation instead of jumping to the new oldest row.
    fallback_scroll_back: u32,
    was_at_oldest: bool,
}

/// Mode state toggled by DECSET / DECRST.
///
/// Defaults follow xterm's documented startup values. The input layer
/// reads this to decide key encoding (`DECCKM`), paste wrapping
/// (`bracketed_paste`), and mouse encoding.
//
// Each field is an independent DEC mode (DECCKM, DECOM, etc.) — packing
// these into a bitset would lose self-documenting field names without
// any real footprint win for a struct that is rarely instantiated. The
// pedantic lint `struct_excessive_bools` doesn't fit a domain value type.
#[allow(clippy::struct_excessive_bools)]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct ModeState {
    pub cursor_keys_application: bool, // DECCKM   (?1)
    pub origin: bool,                  // DECOM    (?6)
    pub auto_wrap: bool,               // DECAWM   (?7) — defaults true
    pub alternate_scroll: bool,        // ?1007 — defaults true
    pub mouse_x10: bool,               // ?9
    pub mouse_normal: bool,            // ?1000
    pub mouse_button_event: bool,      // ?1002
    pub mouse_any_event: bool,         // ?1003
    pub focus_events: bool,            // ?1004
    pub mouse_sgr_encoding: bool,      // ?1006
    pub bracketed_paste: bool,         // ?2004
    pub synchronized_output: bool,     // ?2026
    pub win32_input_mode: bool,        // ?9001
}

impl Default for ModeState {
    fn default() -> Self {
        Self {
            cursor_keys_application: false,
            origin: false,
            auto_wrap: true,
            alternate_scroll: true,
            mouse_x10: false,
            mouse_normal: false,
            mouse_button_event: false,
            mouse_any_event: false,
            focus_events: false,
            mouse_sgr_encoding: false,
            bracketed_paste: false,
            synchronized_output: false,
            win32_input_mode: false,
        }
    }
}

/// Foreground or background colour. `Default` means "client choice".
/// `Palette` carries an xterm 0..=255 index. `Rgb` is 24-bit truecolor.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum Color {
    #[default]
    Default,
    Palette(u8),
    Rgb(u8, u8, u8),
}

/// Colours reported to terminal applications through OSC 4/10/11/12 queries.
///
/// Rendering remains theme-owned by the UI. This value only tells a child TUI
/// which palette the emulator is currently presenting so it can choose a
/// matching light/dark appearance. It is local runtime configuration and is
/// deliberately excluded from Live Share snapshots.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct TerminalColorPalette {
    pub foreground: [u8; 3],
    pub background: [u8; 3],
    pub cursor: [u8; 3],
    pub ansi: [[u8; 3]; 16],
}

impl Default for TerminalColorPalette {
    fn default() -> Self {
        let ansi = std::array::from_fn(|idx| {
            #[allow(clippy::cast_possible_truncation)]
            sgr::palette_256(idx as u8).into()
        });
        Self {
            // Preserve the historical Dark+ replies for standalone core users;
            // the application installs its active theme before reading output.
            foreground: [0xdc, 0xdc, 0xdc],
            background: [0x1e, 0x1e, 0x1e],
            cursor: [0xdc, 0xdc, 0xdc],
            ansi,
        }
    }
}

/// Style flag bits packed into a `u16`. Room left for OSC 8 hyperlink
/// id and DEC double-underline without another refactor.
///
/// SGR style for a cell.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct Attr {
    pub flags: u16,
    pub fg: Color,
    pub bg: Color,
}

/// One cell of the grid. ADR-0002 layout.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Cell {
    pub ch: char,
    pub attr: Attr,
    /// OSC 8 hyperlink id. 0 = no link. ID is monotonic per `ScreenBuffer`.
    pub link_id: u32,
    /// 2 = leading cell of a wide glyph. 0 = continuation cell (`ch == '\0'`).
    /// 1 otherwise. Renderers and copy logic must skip continuation cells.
    pub width: u8,
}

/// Lossless retained-row storage that removes the longest repeated tail.
///
/// Terminal output usually leaves most of a row filled with the same blank
/// cell. Keeping that tail as `(cell, count)` avoids paying 20 bytes for every
/// unused column while preserving non-default erase colours and attributes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CompactRow {
    prefix: Box<[Cell]>,
    tail: Cell,
    len: usize,
}

impl CompactRow {
    pub(crate) fn from_cells(mut cells: Vec<Cell>) -> Self {
        let len = cells.len();
        let tail = cells.last().copied().unwrap_or_default();
        let prefix_len = cells
            .iter()
            .rposition(|cell| *cell != tail)
            .map_or(0, |i| i + 1);
        cells.truncate(prefix_len);
        Self {
            prefix: cells.into_boxed_slice(),
            tail,
            len,
        }
    }

    fn get(&self, index: usize) -> Option<&Cell> {
        if index >= self.len {
            None
        } else if index < self.prefix.len() {
            self.prefix.get(index)
        } else {
            Some(&self.tail)
        }
    }

    pub(crate) fn to_vec(&self) -> Vec<Cell> {
        let mut cells = Vec::with_capacity(self.len);
        cells.extend_from_slice(&self.prefix);
        cells.resize(self.len, self.tail);
        cells
    }
}

/// Allocation-free read view over a logically dense compact scrollback row.
#[derive(Clone, Copy)]
pub struct ScrollbackRow<'a> {
    row: Option<&'a CompactRow>,
}

impl<'a> ScrollbackRow<'a> {
    #[must_use]
    pub fn len(self) -> usize {
        self.row.map_or(0, |row| row.len)
    }

    #[must_use]
    pub fn is_empty(self) -> bool {
        self.len() == 0
    }

    #[must_use]
    pub fn get(self, index: usize) -> Option<&'a Cell> {
        self.row.and_then(|row| row.get(index))
    }

    pub fn iter(self) -> impl Iterator<Item = &'a Cell> + Clone {
        let prefix = self.row.map_or(&[][..], |row| row.prefix.as_ref());
        let tail = self.row.map(|row| &row.tail);
        let tail_len = self
            .row
            .map_or(0, |row| row.len.saturating_sub(row.prefix.len()));
        prefix.iter().chain(tail.into_iter().cycle().take(tail_len))
    }

    #[must_use]
    pub fn first(self) -> Option<&'a Cell> {
        self.get(0)
    }

    #[must_use]
    pub fn to_vec(self) -> Vec<Cell> {
        self.row.map_or_else(Vec::new, CompactRow::to_vec)
    }
}

impl Default for Cell {
    fn default() -> Self {
        Self {
            ch: ' ',
            attr: Attr::default(),
            link_id: 0,
            width: 1,
        }
    }
}

/// Cursor style, set via `CSI Ps SP q` (DECSCUSR). Default follows the
/// modern terminal profile convention of a vertical caret.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum CursorStyle {
    BlinkingBlock, // also emitted as 1
    SteadyBlock,
    BlinkingUnder,
    SteadyUnder,
    #[default]
    BlinkingBar,
    SteadyBar,
}

/// OSC 133 shell-integration mark kind. Brackets prompt / command /
/// output regions; agents read these instead of guessing prose boundaries.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum PromptMarkKind {
    PromptStart,  // OSC 133;A
    CommandStart, // OSC 133;B
    OutputStart,  // OSC 133;C
    CommandEnd,   // OSC 133;D
}

/// One OSC 133 mark. Position is row/col at the time of emission.
/// `exit_code == None` for kinds without a terminal status; the C++
/// stores `-1` here, but `Option<i32>` is clearer in Rust.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct PromptMark {
    pub kind: PromptMarkKind,
    pub row: u16,
    pub col: u16,
    pub exit_code: Option<i32>,
}

/// Saved cursor state for DECSC/DECRC and the alt-screen 1049 dance.
/// (The `1049` save lives in `primary_.saved` so vim/tmux see their
/// pre-alt cursor on quit.)
#[derive(Copy, Clone, Debug, Default)]
#[allow(dead_code)]
struct SavedCursor {
    row: u16,
    col: u16,
    attr: Attr,
    pending_wrap: bool,
    /// 0 = ASCII, 1 = DEC Special Graphics.
    charset_g0: u8,
}

/// One half of the dual-screen state. Primary and alt each carry an
/// independent cursor, attr, scroll region, charset, and saved-cursor slot.
#[allow(dead_code)]
pub(crate) struct Screen {
    pub(crate) cells: Vec<Cell>,
    /// Parallel to a row of `cells`: one bool per grid row. `true` means
    /// "this row was filled to the right edge and the next character
    /// continued on the next row" (DECAWM soft wrap). Used by copy/find
    /// logic to collapse wrap chains into one logical line; renderer
    /// ignores it.
    pub(crate) wrapped: Vec<bool>,
    pub(crate) cur_row: u16,
    pub(crate) cur_col: u16,
    pub(crate) pending_wrap: bool,
    pub(crate) current_attr: Attr,
    saved: SavedCursor,
    pub(crate) top_margin: u16,    // inclusive
    pub(crate) bottom_margin: u16, // inclusive
    pub(crate) charset_g0: u8,
}

impl Screen {
    fn new(cols: u16, rows: u16) -> Self {
        Self {
            cells: vec![Cell::default(); cols as usize * rows as usize],
            wrapped: vec![false; rows as usize],
            cur_row: 0,
            cur_col: 0,
            pending_wrap: false,
            current_attr: Attr::default(),
            saved: SavedCursor::default(),
            top_margin: 0,
            bottom_margin: rows.saturating_sub(1),
            charset_g0: 0,
        }
    }

    /// Keep deferred cursor state and cell pairs valid after the grid changes.
    ///
    /// Resizing clears the active pending-wrap state, so the saved copy must
    /// not retain a wrap boundary from the old width. A simple column shrink
    /// can also cut the continuation cell off a wide glyph; preserve its lead
    /// glyph as a single cell and scrub any other orphan continuation.
    fn normalize_after_resize(&mut self, size: ScreenSize) {
        self.saved.pending_wrap = false;
        if size.cols == 0 || size.rows == 0 {
            self.saved.row = 0;
            self.saved.col = 0;
            return;
        }
        self.saved.row = self.saved.row.min(size.rows - 1);
        self.saved.col = self.saved.col.min(size.cols - 1);

        Self::normalize_wide_cells(&mut self.cells, size.cols);
    }

    /// A partial repaint can split a pair just as a column shrink can.
    /// Normalize each row independently so a pair never spans two rows.
    fn normalize_wide_cells(cells: &mut [Cell], cols: u16) {
        for row in cells.chunks_mut(usize::from(cols)) {
            let mut col = 0;
            while col < row.len() {
                match row[col].width {
                    2 => {
                        let lead = row[col];
                        let valid_pair = row.get(col + 1).is_some_and(|continuation| {
                            lead.ch != '\0'
                                && continuation.width == 0
                                && continuation.ch == '\0'
                                && continuation.link_id == 0
                                && continuation.attr == lead.attr
                        });
                        if valid_pair {
                            col += 2;
                        } else {
                            if lead.ch == '\0' {
                                row[col] = Cell::default();
                            } else {
                                row[col].width = 1;
                            }
                            col += 1;
                        }
                    }
                    1 if row[col].ch != '\0' => col += 1,
                    0 | 1 => {
                        row[col] = Cell::default();
                        col += 1;
                    }
                    _ => {
                        if row[col].ch == '\0' {
                            row[col] = Cell::default();
                        } else {
                            row[col].width = 1;
                        }
                        col += 1;
                    }
                }
            }
        }
    }
}

// DEC Special Graphics translation table. Maps ASCII 0x5F..=0x7E to
// box-drawing / scientific glyphs while G0 = DEC line drawing.
// Source: src/term/screen_buffer.cpp at 0ae5368, lines 16-52.
pub(crate) const fn translate_dec_graphics(ch: char) -> char {
    match ch {
        '_' => ' ',
        '`' => '◆',
        'a' => '▒',
        'b' => '\u{2409}', // ␉ HT
        'c' => '\u{240C}', // ␌ FF
        'd' => '\u{240D}', // ␍ CR
        'e' => '\u{240A}', // ␊ LF
        'f' => '°',
        'g' => '±',
        'h' => '\u{2424}', // ␤ NL
        'i' => '\u{240B}', // ␋ VT
        'j' => '┘',
        'k' => '┐',
        'l' => '┌',
        'm' => '└',
        'n' => '┼',
        'o' => '⎺',
        'p' => '⎻',
        'q' => '─',
        'r' => '⎼',
        's' => '⎽',
        't' => '├',
        'u' => '┤',
        'v' => '┴',
        'w' => '┬',
        'x' => '│',
        'y' => '≤',
        'z' => '≥',
        '{' => 'π',
        '|' => '≠',
        '}' => '£',
        '~' => '·',
        other => other,
    }
}

/// Return `params[idx]` if it exists AND is nonzero; otherwise `fallback`.
/// Matches xterm's "0 means default" behaviour for CSI parameters.
fn param_or(params: &[u16], idx: usize, fallback: u16) -> u16 {
    params
        .get(idx)
        .copied()
        .filter(|&p| p != 0)
        .unwrap_or(fallback)
}

/// Monotonic revisions for terminal state that can change the rendered grid
/// or surrounding terminal chrome.
///
/// The two counters are deliberately opaque. Callers only need to compare a
/// value captured before parsing with one captured afterwards; keeping the
/// counters separate lets animated OSC titles advance their raw value without
/// pretending the terminal grid changed.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct ScreenRevision {
    visual: u64,
    title: u64,
}

impl ScreenRevision {
    /// Monotonic revision of rendered grid/cursor state.
    #[must_use]
    pub const fn visual_revision(self) -> u64 {
        self.visual
    }

    /// Whether the rendered grid/cursor changed after `previous` was captured.
    #[must_use]
    pub const fn visual_changed_since(self, previous: Self) -> bool {
        self.visual != previous.visual
    }

    /// Whether the normalized semantic title/chrome changed after `previous`.
    #[must_use]
    pub const fn title_changed_since(self, previous: Self) -> bool {
        self.title != previous.title
    }
}

const fn is_title_spinner_frame(ch: char) -> bool {
    matches!(
        ch,
        // Codex terminal-title spinner.
        '⠋'
            | '⠙'
            | '⠹'
            | '⠸'
            | '⠼'
            | '⠴'
            | '⠦'
            | '⠧'
            | '⠇'
            | '⠏'
            // Claude Code's spoked-asterisk spinner family.
            | '✱'..='✽'
    )
}

/// Preserve ordinary title text while collapsing the phase-only pieces of
/// agent status titles. The raw title remains available through [`ScreenBuffer::title`].
fn title_repaint_key(title: &str) -> String {
    let mut normalized = title.to_owned();
    // Agent status surfaces put their animation in the first visible title
    // position. Be conservative here: a spinner-shaped glyph in ordinary
    // title text is content and must still advance the title revision.
    if let Some((byte_idx, spinner)) = title
        .char_indices()
        .find(|(_, ch)| !ch.is_whitespace())
        .filter(|(_, ch)| is_title_spinner_frame(*ch))
    {
        // One shared token: both spinner families mean Running.
        normalized.replace_range(byte_idx..byte_idx + spinner.len_utf8(), "⠋");
    }

    // Codex blinks the punctuation once per second while the leading status
    // segment remains Waiting. A matching phrase later in ordinary title text
    // is content and must not be normalized away.
    let waiting = "[ . ] Action Required";
    let leading_whitespace = normalized.len() - normalized.trim_start().len();
    if normalized[leading_whitespace..].starts_with(waiting) {
        normalized.replace_range(
            leading_whitespace..leading_whitespace + waiting.len(),
            "[ ! ] Action Required",
        );
    }
    normalized
}

/// Identifies the terminal screen affected by a retained scroll operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActiveScreen {
    /// The normal shell screen.
    Primary,
    /// The transient alternate screen used by full-screen applications.
    Alternate,
}

/// One terminal row-scroll operation that can be considered for retained
/// rendering. Negative deltas move content up; positive deltas move it down.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScrollDamage {
    /// Journal revision assigned to this operation.
    pub revision: u64,
    /// Screen that was active when the operation occurred.
    pub screen: ActiveScreen,
    /// First affected row, inclusive.
    pub top: u16,
    /// Row immediately after the affected region.
    pub bottom_exclusive: u16,
    /// Signed row displacement (negative is up, positive is down).
    pub delta_rows: i32,
}

/// Bounded, non-destructive view of recent terminal scroll operations.
///
/// A consumer whose last observed revision is less than `valid_after` must
/// discard its retained surface and rebuild it before applying newer events.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScrollDamageSnapshot {
    /// Latest journal revision, including invalidation barriers.
    pub revision: u64,
    /// Oldest consumer revision from which the retained events are complete.
    pub valid_after: u64,
    /// Recent scroll operations in revision order.
    pub events: Vec<ScrollDamage>,
}

/// Cell grid + cursor + mode state, fed by `VtParser`. Owns dual primary
/// and alt screens; the active screen is selected via the alt-screen
/// CSI modes (`?1049` / `?1047` / `?47`) — those wire up in T10.
///
/// T6 implements `print` + `execute` for ASCII text, wrap, scroll, tab,
/// backspace, and bell. CSI / ESC / OSC handling lands in T7+.
#[allow(clippy::type_complexity)]
// A VT screen buffer carries several independent mode flags (alt screen,
// cursor visibility, dirty, app-managed); they are not a state enum.
#[allow(clippy::struct_excessive_bools)]
pub struct ScreenBuffer {
    /// Process-global monotonic identity for renderer caches and native visual
    /// ownership. Unlike an allocation address, this cannot be reused after a
    /// session is destroyed and a later screen lands at the same address.
    render_identity: u64,
    pub(crate) size: ScreenSize,
    pub(crate) primary: Screen,
    pub(crate) alt: Screen,
    /// Which screen is currently active. Always `false` (= primary) in T6;
    /// alt selection wires up in T10. Stored as a bool to avoid lifetime
    /// gymnastics around a raw pointer to `Screen`.
    on_alt: bool,
    cursor_visible: bool,
    pub(crate) title: String,
    /// Normalized title used only to decide whether chrome needs repainting.
    /// It deliberately ignores agent spinner/blink phase changes.
    title_repaint_key: String,
    /// Monotonic visible-grid/cursor revision. It is independent of `dirty`,
    /// which is a renderer-owned level flag and is not cleared in every
    /// integration path.
    visual_revision: u64,
    /// Monotonic semantic/ordinary-title revision.
    title_revision: u64,
    modes: ModeState,
    cursor_style: CursorStyle,
    /// Last printable codepoint, for REP (CSI b) — wired in T8.
    last_printed: char,
    /// Dirty flag: set to `true` whenever the screen content changes.
    /// The renderer clears it after drawing. Used to skip redundant redraws.
    dirty: bool,
    /// Tab stops, `cols`-sized. `true` at column means "stop here".
    tab_stops: Vec<bool>,
    /// Reply channel for DSR / DA / windowops. Receives raw bytes that the
    /// integration must write back to the PTY's stdin. Unset = replies are
    /// dropped — acceptable for headless tests.
    reply_writer: Option<Box<dyn Fn(&str) + Send>>,
    /// Theme-derived colours advertised to child applications through OSC
    /// queries. Not part of semantic screen state or shared snapshots.
    pub(crate) reported_colors: TerminalColorPalette,
    /// Clipboard writer for OSC 52. Receives the decoded text. Unset = the
    /// paste is silently dropped (per ADR-0002 paranoid-off — never leak).
    clipboard_writer: Option<Box<dyn Fn(&str) + Send>>,
    /// Active OSC 8 link id. Cells take this on print. 0 = no link.
    pub(crate) current_link_id: u32,
    /// Hyperlink table indexed by `link_id - 1`. Entries with id= dedup are
    /// stored as `<id>\x01<uri>`; the `\x01` separator is stripped on
    /// lookup so callers see just the URI.
    pub(crate) hyperlink_uris: Vec<String>,
    /// Bell notifier for `BEL` (0x07). Unset = silently dropped.
    bell_notifier: Option<Box<dyn Fn() + Send>>,
    /// Primary-screen scrollback ring. Indexed 0 = oldest, len-1 = newest.
    /// Rows that scroll out of the PRIMARY screen via a top==0 region enter
    /// here; DECSTBM regions with a non-zero top margin bypass (matches
    /// xterm). Alt-screen scroll-out goes to `alt_scrollback` instead.
    pub(crate) scrollback: VecDeque<CompactRow>,
    pub(crate) scrollback_capacity: usize,
    /// Parallel to `scrollback`: one bool per scrollback row. Same meaning
    /// as `Screen::wrapped`. Pushed/popped in lockstep with `scrollback`.
    pub(crate) wrapped_scrollback: VecDeque<bool>,
    /// Alt-screen scrollback + its wrap bits. Populated by `top==0` scroll-out
    /// while `on_alt`; returned by the scrollback accessors when `on_alt`;
    /// CLEARED on every alt enter/exit. This lets a full-screen TUI's
    /// scrolled-off transcript be scrolled to / selected / copied while it
    /// runs, without ever polluting the primary (shell) scrollback. A
    /// deliberate departure from strict xterm (which discards it) — see
    /// ADR-0014. Capped by `scrollback_capacity`, same as the primary ring.
    pub(crate) alt_scrollback: VecDeque<CompactRow>,
    pub(crate) alt_wrapped_scrollback: VecDeque<bool>,
    /// Whether rows scrolled off the alternate screen are retained. Default
    /// `true` implements ADR-0014 for full-screen TUIs. Callers may disable it
    /// for apps such as Codex whose whole-frame repaint traffic would otherwise
    /// turn discarded frames into bogus scrollback (ADR-0022).
    pub(crate) retain_alt_scrollback: bool,
    /// Monotonic counter bumped every time a scrollback row is evicted
    /// (popped off the front to honour `scrollback_capacity`). UI code
    /// snapshots this when creating a selection so it can invalidate the
    /// selection when the underlying rows go away.
    pub(crate) eviction_counter: u64,
    /// Monotonic count of rows that actually entered retained scrollback via a
    /// terminal scroll operation. Reflow and window resize never change it.
    /// The UI uses this to pin a scrolled-up viewport without mistaking a
    /// narrower re-wrap for a burst of new output.
    pub(crate) scrollback_generation: u64,
    /// Independent renderer-facing journal of recent row-scroll operations.
    /// This is transient process state and is deliberately excluded from wire
    /// snapshots.
    scroll_damage_revision: u64,
    scroll_damage_valid_after: u64,
    scroll_damage_history: VecDeque<ScrollDamage>,
    /// OSC 133 prompt marks emitted so far. Indexed in emission order.
    pub(crate) prompt_marks: Vec<PromptMark>,
    /// When `true`, the running app repaints the primary screen itself (an
    /// agent TUI on the classic renderer, ADR-0015), so a cols-changing
    /// `resize` reflows only committed scrollback and resizes the live grid in
    /// place — never re-wrapping the live frame out from under the app. See
    /// [`Self::set_app_managed_screen`]. Default `false` (full reflow, for a
    /// streaming shell).
    pub(crate) app_managed_screen: bool,
}

const TAB_WIDTH: u16 = 8;
const SCROLL_DAMAGE_HISTORY_CAPACITY: usize = 64;
static NEXT_RENDER_IDENTITY: AtomicU64 = AtomicU64::new(1);

fn next_render_identity() -> u64 {
    let identity = NEXT_RENDER_IDENTITY.fetch_add(1, Ordering::Relaxed);
    assert_ne!(identity, 0, "screen render identity space exhausted");
    identity
}

impl ScreenBuffer {
    /// Construct a fresh buffer with both screens cleared and tab stops
    /// every 8 columns starting at column 8.
    #[must_use]
    pub fn new(size: ScreenSize) -> Self {
        let mut sb = Self {
            render_identity: next_render_identity(),
            primary: Screen::new(size.cols, size.rows),
            alt: Screen::new(size.cols, size.rows),
            on_alt: false,
            cursor_visible: true,
            title: String::new(),
            title_repaint_key: String::new(),
            visual_revision: 1,
            title_revision: 0,
            modes: ModeState::default(),
            cursor_style: CursorStyle::default(),
            last_printed: '\0',
            dirty: true,
            tab_stops: Vec::new(),
            reply_writer: None,
            reported_colors: TerminalColorPalette::default(),
            clipboard_writer: None,
            current_link_id: 0,
            hyperlink_uris: Vec::new(),
            bell_notifier: None,
            scrollback: VecDeque::new(),
            scrollback_capacity: 10_000,
            wrapped_scrollback: VecDeque::new(),
            alt_scrollback: VecDeque::new(),
            alt_wrapped_scrollback: VecDeque::new(),
            retain_alt_scrollback: true,
            eviction_counter: 0,
            scrollback_generation: 0,
            scroll_damage_revision: 0,
            scroll_damage_valid_after: 0,
            scroll_damage_history: VecDeque::new(),
            prompt_marks: Vec::new(),
            app_managed_screen: false,
            size,
        };
        sb.reset_tab_stops();
        sb.clear_active();
        sb
    }

    /// Mark this buffer as driven by an app that repaints the primary screen
    /// itself (an agent TUI: Claude Code / Codex / `OpenCode` on the classic
    /// renderer, ADR-0015). When set, a cols-changing [`Self::resize`] reflows
    /// only committed scrollback and resizes the live grid in place, so the
    /// app's own in-place repaint (e.g. Ink's `eraseLines(prev_count)`) stays
    /// in sync and stale frames are not stranded in scrollback. A plain shell
    /// leaves this `false` so its live grid still rewraps on resize.
    pub fn set_app_managed_screen(&mut self, managed: bool) {
        self.app_managed_screen = managed;
    }

    /// Control whether rows scrolled off the alternate screen are retained.
    ///
    /// Disabling restores strict terminal alt-screen semantics. Any history
    /// already captured for the current alt-screen session is dropped.
    pub fn set_retain_alt_scrollback(&mut self, retain: bool) {
        self.retain_alt_scrollback = retain;
        if !retain {
            let cleared = u64::try_from(self.alt_scrollback.len()).unwrap_or(u64::MAX);
            self.alt_scrollback.clear();
            self.alt_wrapped_scrollback.clear();
            self.eviction_counter = self.eviction_counter.saturating_add(cleared);
        }
    }

    /// Install a reply writer. The buffer calls this on DSR / DA /
    /// windowops to send response strings back through the PTY.
    #[allow(clippy::needless_pass_by_value)]
    pub fn set_reply_writer<F>(&mut self, writer: F)
    where
        F: Fn(&str) + Send + 'static,
    {
        self.reply_writer = Some(Box::new(writer));
    }

    /// Set the palette returned by OSC 4/10/11/12 colour queries.
    pub fn set_reported_colors(&mut self, colors: TerminalColorPalette) {
        self.reported_colors = colors;
    }

    /// Returns `true` if the screen content has changed since the last
    /// call to [`Self::clear_dirty`]. Renderers should check this before
    /// redrawing.
    #[must_use]
    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// Clear the dirty flag. Call after rendering a frame.
    pub fn clear_dirty(&mut self) {
        self.dirty = false;
    }

    /// Mark the screen as dirty (content changed).
    fn mark_dirty(&mut self) {
        self.dirty = true;
        self.visual_revision = self.visual_revision.wrapping_add(1);
    }

    fn record_scroll_damage(&mut self, top: u16, bottom: u16, delta_rows: i32) {
        debug_assert_ne!(delta_rows, 0);
        self.scroll_damage_revision = self.scroll_damage_revision.saturating_add(1);
        self.scroll_damage_history.push_back(ScrollDamage {
            revision: self.scroll_damage_revision,
            screen: self.active_screen(),
            top,
            bottom_exclusive: bottom.saturating_add(1),
            delta_rows,
        });
        while self.scroll_damage_history.len() > SCROLL_DAMAGE_HISTORY_CAPACITY {
            if let Some(discarded) = self.scroll_damage_history.pop_front() {
                self.scroll_damage_valid_after =
                    self.scroll_damage_valid_after.max(discarded.revision);
            }
        }
    }

    fn scroll_damage_barrier(&mut self) {
        self.scroll_damage_revision = self.scroll_damage_revision.saturating_add(1);
        self.scroll_damage_history.clear();
        self.scroll_damage_valid_after = self.scroll_damage_revision;
    }

    /// Snapshot dispatch state that can affect the currently rendered cursor
    /// or active surface without changing cells. Future-only parser state
    /// (SGR, input modes, charsets, and tab stops) is deliberately excluded.
    fn visual_dispatch_state(&self) -> (bool, Option<(CursorStyle, u16, u16)>) {
        let rendered_cursor = (self.cursor_visible && !self.modes.synchronized_output).then(|| {
            (
                self.cursor_style,
                self.active().cur_row,
                self.active().cur_col,
            )
        });
        (self.on_alt, rendered_cursor)
    }

    fn finish_visual_dispatch(
        &mut self,
        before: (bool, Option<(CursorStyle, u16, u16)>),
        grid_changed: bool,
    ) {
        if grid_changed || self.visual_dispatch_state() != before {
            self.mark_dirty();
        }
    }

    /// Snapshot the terminal revisions used by the PTY reader to classify one
    /// parser feed without depending on renderer-owned dirty-flag clearing.
    #[must_use]
    pub const fn revision(&self) -> ScreenRevision {
        ScreenRevision {
            visual: self.visual_revision,
            title: self.title_revision,
        }
    }

    fn set_title(&mut self, title: &str) {
        if self.title == title {
            return;
        }

        let next_key = title_repaint_key(title);
        self.title.clear();
        self.title.push_str(title);
        if self.title_repaint_key != next_key {
            self.title_repaint_key = next_key;
            self.title_revision = self.title_revision.wrapping_add(1);
        }
    }

    /// Install a clipboard writer. The buffer calls this on OSC 52 with
    /// the decoded text. Unset = the paste is silently dropped (ADR-0002
    /// paranoid-off — never leak clipboard contents back through replies).
    #[allow(clippy::needless_pass_by_value)]
    pub fn set_clipboard_writer<F>(&mut self, writer: F)
    where
        F: Fn(&str) + Send + 'static,
    {
        self.clipboard_writer = Some(Box::new(writer));
    }

    pub(crate) fn reply(&self, s: &str) {
        if let Some(w) = &self.reply_writer {
            w(s);
        }
    }

    pub(crate) fn clipboard(&self, s: &str) {
        if let Some(w) = &self.clipboard_writer {
            w(s);
        }
    }

    /// Look up the URI of a hyperlink by its `link_id`. Returns `""` if the
    /// id is 0 or unknown. IDs are 1-based; the entry at `link_id - 1` may
    /// be stored as `<id-key>\x01<uri>` if it was registered with a `id=`
    /// param — the prefix is stripped on the way out.
    #[must_use]
    pub fn hyperlink_uri(&self, id: u32) -> &str {
        if id == 0 || (id as usize) > self.hyperlink_uris.len() {
            return "";
        }
        let s = &self.hyperlink_uris[id as usize - 1];
        match s.find('\x01') {
            Some(i) => &s[i + 1..],
            None => s,
        }
    }

    /// Count of distinct hyperlinks registered so far.
    #[must_use]
    pub fn hyperlink_count(&self) -> usize {
        self.hyperlink_uris.len()
    }

    /// Install a bell notifier. Fires once per `BEL` (0x07). Unset = silent.
    #[allow(clippy::needless_pass_by_value)]
    pub fn set_bell_notifier<F>(&mut self, notifier: F)
    where
        F: Fn() + Send + 'static,
    {
        self.bell_notifier = Some(Box::new(notifier));
    }

    /// Number of rows currently in scrollback. Indexed `0` = oldest,
    /// `scrollback_rows() - 1` = newest.
    #[must_use]
    pub fn scrollback_rows(&self) -> usize {
        self.active_scrollback().len()
    }

    /// Read a scrollback row by index. Returns an empty view if out of range.
    #[must_use]
    pub fn scrollback_row(&self, i: usize) -> ScrollbackRow<'_> {
        ScrollbackRow {
            row: self.active_scrollback().get(i),
        }
    }

    /// The scrollback ring for the active screen: `alt_scrollback` while on
    /// the alternate screen, the primary `scrollback` otherwise (ADR-0014).
    fn active_scrollback(&self) -> &VecDeque<CompactRow> {
        if self.on_alt {
            &self.alt_scrollback
        } else {
            &self.scrollback
        }
    }

    fn active_wrapped_scrollback(&self) -> &VecDeque<bool> {
        if self.on_alt {
            &self.alt_wrapped_scrollback
        } else {
            &self.wrapped_scrollback
        }
    }

    fn capture_logical_scrollback_anchor(
        &self,
        viewport: ScrollbackViewportAnchor,
    ) -> Option<LogicalScrollbackAnchor> {
        let rows = self.active_scrollback();
        let wrapped = self.active_wrapped_scrollback();
        let row_count = rows.len();
        let scroll_back = usize::try_from(viewport.scroll_back)
            .unwrap_or(usize::MAX)
            .min(row_count);
        if scroll_back == 0 || row_count == 0 {
            return None;
        }

        let top_row = row_count - scroll_back;
        let mut line_start = top_row;
        while line_start > 0 && wrapped.get(line_start - 1).copied().unwrap_or(false) {
            line_start -= 1;
        }

        let prior_cells = rows
            .iter()
            .skip(line_start)
            .take(top_row - line_start)
            .fold(0usize, |total, row| total.saturating_add(row.len));
        let top_row_len = rows.get(top_row).map_or(0, |row| row.len);
        let intra_row = viewport
            .cell_offset_in_top_row
            .min(top_row_len.saturating_sub(1));
        let cell_offset = prior_cells.saturating_add(intra_row);

        // Count complete logical-line boundaries after the anchored line.
        // Measuring from the newest edge survives capacity eviction at the
        // oldest edge and output appended before the resize is observed.
        let logical_lines_after = (line_start..row_count.saturating_sub(1))
            .filter(|&row| !wrapped.get(row).copied().unwrap_or(false))
            .count();

        Some(LogicalScrollbackAnchor {
            logical_lines_after,
            cell_offset,
            fallback_scroll_back: viewport.scroll_back,
            was_at_oldest: scroll_back == row_count,
        })
    }

    fn resolve_logical_scrollback_anchor(
        &self,
        anchor: LogicalScrollbackAnchor,
    ) -> ScrollbackViewportAnchor {
        let rows = self.active_scrollback();
        let wrapped = self.active_wrapped_scrollback();
        let row_count = rows.len();
        let max_scroll = u32::try_from(row_count).unwrap_or(u32::MAX);
        if row_count == 0 {
            return ScrollbackViewportAnchor::default();
        }

        let mut line_starts = Vec::with_capacity(row_count);
        line_starts.push(0usize);
        for row in 1..row_count {
            if !wrapped.get(row - 1).copied().unwrap_or(false) {
                line_starts.push(row);
            }
        }
        if anchor.logical_lines_after >= line_starts.len() {
            // The anchored logical line was evicted by capacity growth during
            // reflow. Preserve the user's prior relative position so a
            // sidebar/divider drag does not snap a mid-history view to the
            // top. A viewport that was already at the oldest row remains
            // pinned to the oldest row after the retention window changes.
            let fallback = if anchor.was_at_oldest {
                max_scroll
            } else {
                anchor.fallback_scroll_back.min(max_scroll)
            };
            return ScrollbackViewportAnchor::new(fallback);
        }

        let line_index = line_starts.len() - 1 - anchor.logical_lines_after;
        let line_start = line_starts[line_index];
        let line_end = line_starts
            .get(line_index + 1)
            .copied()
            .unwrap_or(row_count);

        let mut cells_before = 0usize;
        let mut target_row = line_start;
        let mut intra_row = 0usize;
        for row_index in line_start..line_end {
            let row_len = rows.get(row_index).map_or(0, |row| row.len).max(1);
            let cells_after = cells_before.saturating_add(row_len);
            let is_last = row_index + 1 == line_end;
            if anchor.cell_offset < cells_after || is_last {
                target_row = row_index;
                intra_row = anchor
                    .cell_offset
                    .saturating_sub(cells_before)
                    .min(row_len.saturating_sub(1));
                break;
            }
            cells_before = cells_after;
        }

        let scroll_back = u32::try_from(row_count.saturating_sub(target_row)).unwrap_or(u32::MAX);
        ScrollbackViewportAnchor {
            scroll_back,
            cell_offset_in_top_row: intra_row,
        }
    }

    /// Set the maximum number of rows kept in scrollback. Older rows are
    /// evicted when the cap is exceeded. Default 10 000.
    pub fn set_scrollback_capacity(&mut self, rows: usize) {
        self.scrollback_capacity = rows;
        let mut evicted = 0u64;
        for (sb, wsb) in [
            (&mut self.scrollback, &mut self.wrapped_scrollback),
            (&mut self.alt_scrollback, &mut self.alt_wrapped_scrollback),
        ] {
            while sb.len() > rows {
                sb.pop_front();
                wsb.pop_front();
                evicted += 1;
            }
        }
        self.eviction_counter = self.eviction_counter.saturating_add(evicted);
    }

    /// True if row `row` of the live screen was the source of a soft wrap
    /// (the next character continued on the next row).
    #[must_use]
    pub fn row_wrapped(&self, row: u16) -> bool {
        self.active()
            .wrapped
            .get(row as usize)
            .copied()
            .unwrap_or(false)
    }

    /// True if scrollback row `i` was the source of a soft wrap.
    /// Returns `false` if `i` is out of range.
    #[must_use]
    pub fn scrollback_row_wrapped(&self, i: usize) -> bool {
        let wsb = if self.on_alt {
            &self.alt_wrapped_scrollback
        } else {
            &self.wrapped_scrollback
        };
        wsb.get(i).copied().unwrap_or(false)
    }

    /// Monotonic count of scrollback evictions since this buffer was
    /// created. UI code uses this as a generation token: snapshot on
    /// selection start, drop the selection if the value advances.
    #[must_use]
    pub const fn eviction_counter(&self) -> u64 {
        self.eviction_counter
    }

    /// Monotonic count of rows admitted to retained scrollback by terminal
    /// scrolling. Unlike `scrollback_rows + eviction_counter`, this is stable
    /// across width-changing reflow.
    #[must_use]
    pub const fn scrollback_generation(&self) -> u64 {
        self.scrollback_generation
    }

    /// Snapshot recent row-scroll operations without consuming them.
    #[must_use]
    pub fn scroll_damage_snapshot(&self) -> ScrollDamageSnapshot {
        ScrollDamageSnapshot {
            revision: self.scroll_damage_revision,
            valid_after: self.scroll_damage_valid_after,
            events: self.scroll_damage_history.iter().copied().collect(),
        }
    }

    /// Drop all scrollback rows of the ACTIVE screen. `CSI 3 J` (ED 3) calls
    /// this — on the alt screen that's the per-session alt scrollback
    /// (ADR-0014), so clearing affects what the user is actually looking at.
    pub fn clear_scrollback(&mut self) {
        let (sb, wsb) = if self.on_alt {
            (&mut self.alt_scrollback, &mut self.alt_wrapped_scrollback)
        } else {
            (&mut self.scrollback, &mut self.wrapped_scrollback)
        };
        let cleared = u64::try_from(sb.len()).unwrap_or(u64::MAX);
        sb.clear();
        wsb.clear();
        self.eviction_counter = self.eviction_counter.saturating_add(cleared);
        self.mark_dirty();
    }

    /// OSC 133 prompt marks emitted so far, in emission order.
    #[must_use]
    pub fn prompt_marks(&self) -> &[PromptMark] {
        &self.prompt_marks
    }

    fn bell(&self) {
        if let Some(w) = &self.bell_notifier {
            w();
        }
    }

    fn reset_tab_stops(&mut self) {
        self.tab_stops = vec![false; self.size.cols as usize];
        let mut i = TAB_WIDTH as usize;
        while i < self.tab_stops.len() {
            self.tab_stops[i] = true;
            i += TAB_WIDTH as usize;
        }
    }

    #[allow(clippy::cast_possible_truncation)]
    fn next_tab_stop(&self, col: u16) -> u16 {
        if self.size.cols == 0 {
            return 0;
        }
        let mut i = col as usize + 1;
        while i < self.tab_stops.len() {
            if self.tab_stops[i] {
                return i as u16;
            }
            i += 1;
        }
        self.size.cols - 1
    }

    fn prev_tab_stop(&self, col: u16) -> u16 {
        if col == 0 {
            return 0;
        }
        let mut i = col as usize - 1;
        loop {
            if self.tab_stops[i] {
                // Safe: i is always < tab_stops.len() (initialized from col which is u16).
                #[allow(clippy::cast_possible_truncation)]
                return i as u16;
            }
            if i == 0 {
                break;
            }
            i -= 1;
        }
        0
    }

    pub(crate) fn active(&self) -> &Screen {
        if self.on_alt {
            &self.alt
        } else {
            &self.primary
        }
    }

    fn active_mut(&mut self) -> &mut Screen {
        if self.on_alt {
            &mut self.alt
        } else {
            &mut self.primary
        }
    }

    fn index(&self, row: u16, col: u16) -> usize {
        row as usize * self.size.cols as usize + col as usize
    }
}

impl ScreenBuffer {
    /// Stable process-local key for GPU caches and native-surface ownership.
    #[must_use]
    pub fn render_identity(&self) -> u64 {
        self.render_identity
    }

    #[must_use]
    pub fn size(&self) -> ScreenSize {
        self.size
    }

    /// Read a cell. Panics in debug if `row >= size.rows` or
    /// `col >= size.cols` — but in release returns whatever the bounds
    /// check produces; document and trust the caller.
    ///
    /// Out-of-bounds in production code is a logic bug; tests should
    /// not need this guard.
    #[must_use]
    pub fn cell(&self, row: u16, col: u16) -> &Cell {
        &self.active().cells[self.index(row, col)]
    }

    #[must_use]
    pub fn cursor_row(&self) -> u16 {
        self.active().cur_row
    }

    #[must_use]
    pub fn cursor_col(&self) -> u16 {
        self.active().cur_col
    }

    #[must_use]
    pub fn cursor_visible(&self) -> bool {
        self.cursor_visible
    }

    #[must_use]
    pub fn cursor_style(&self) -> CursorStyle {
        self.cursor_style
    }

    #[must_use]
    pub fn on_alt_screen(&self) -> bool {
        self.on_alt
    }

    /// Return the currently active primary or alternate screen.
    #[must_use]
    pub const fn active_screen(&self) -> ActiveScreen {
        if self.on_alt {
            ActiveScreen::Alternate
        } else {
            ActiveScreen::Primary
        }
    }

    #[must_use]
    pub fn title(&self) -> &str {
        &self.title
    }

    /// Stable identity for title-driven background subscriptions. Unlike
    /// [`Self::title`], this collapses cosmetic agent spinner/blink phases while
    /// preserving ordinary title text changes.
    #[must_use]
    pub fn title_repaint_key(&self) -> &str {
        &self.title_repaint_key
    }

    #[must_use]
    pub fn modes(&self) -> &ModeState {
        &self.modes
    }

    #[must_use]
    pub fn scroll_top(&self) -> u16 {
        self.active().top_margin
    }

    #[must_use]
    pub fn scroll_bottom(&self) -> u16 {
        self.active().bottom_margin
    }

    /// All printable codepoints on a row, joined as a String. Continuation
    /// cells (`width == 0`) are skipped. Trailing blanks ARE kept (they're
    /// content). Used by tests; renderers should iterate `cell()` directly.
    #[must_use]
    pub fn row_text(&self, row: u16) -> String {
        let s = self.active();
        let mut out = String::new();
        for col in 0..self.size.cols {
            let c = &s.cells[self.index(row, col)];
            if c.width == 0 {
                continue;
            }
            out.push(c.ch);
        }
        // Trim the trailing run of blanks so tests can assert exact short
        // strings (e.g. "hi" on a 10-wide row). The C++ implementation
        // does the same — `row_text` is documented as "the printable text
        // of this row," not "fixed-width padded".
        let trimmed_len = out.trim_end_matches(' ').len();
        out.truncate(trimmed_len);
        out
    }

    /// True if `needle` appears (case-insensitively) on any row of the active
    /// (visible) screen.
    ///
    /// Scans row by row, so a match must lie within a single line — fine for
    /// short status markers like `esc to interrupt`. Continuation cells are
    /// skipped (as in [`Self::row_text`]), so wide glyphs don't split a match.
    /// Case-insensitive so one marker covers per-tool casing (Claude Code's
    /// "esc to interrupt" vs Codex's "Esc to interrupt"). A general-purpose
    /// primitive: status detection scrapes the rendered grid here because
    /// append-only transcripts go quiet mid-turn (Claude Code's "Whisking…"),
    /// and future features (search, prompt detection) can reuse it.
    #[must_use]
    pub fn visible_contains(&self, needle: &str) -> bool {
        if needle.is_empty() {
            return false;
        }
        let needle = needle.to_ascii_lowercase();
        (0..self.size.rows).any(|row| self.row_text(row).to_ascii_lowercase().contains(&needle))
    }

    /// The printable text of every row of the active (visible) screen, top to
    /// bottom (one `String` per row, via [`Self::row_text`]). For callers that
    /// must pattern-match a whole line rather than test a fixed needle — e.g.
    /// scraping a TUI's live status line ("Verb… (12s · ↓ 1.2k tokens)") whose
    /// exact text isn't known ahead of time. Same present-tense, single-line
    /// caveats as [`Self::visible_contains`].
    #[must_use]
    pub fn visible_rows(&self) -> Vec<String> {
        (0..self.size.rows).map(|row| self.row_text(row)).collect()
    }

    /// The foreground colour of the first printable cell on `row` — i.e. the
    /// colour the row's leading glyph is drawn in. Skips blank cells (`ch ==
    /// ' '`) and wide-glyph continuation cells (`width == 0`), mirroring
    /// [`Self::row_text`]. Returns `None` for a blank row or an out-of-range
    /// index.
    ///
    /// Used to mirror a TUI's coloured status line in chrome outside the grid
    /// (e.g. the Agent Dock's working line, painted in whatever colour Claude
    /// Code renders its spinner). A general-purpose primitive, sibling to
    /// [`Self::visible_rows`]/[`Self::visible_contains`].
    #[must_use]
    pub fn row_lead_fg(&self, row: u16) -> Option<Color> {
        if row >= self.size.rows {
            return None;
        }
        let s = self.active();
        (0..self.size.cols).find_map(|col| {
            let c = &s.cells[self.index(row, col)];
            (c.width != 0 && c.ch != ' ').then_some(c.attr.fg)
        })
    }
}

impl ScreenBuffer {
    fn clear_active(&mut self) {
        let blank = Cell {
            ch: ' ',
            attr: self.active().current_attr,
            link_id: 0,
            width: 1,
        };
        self.active_mut().cells.fill(blank);
        let s = self.active_mut();
        s.wrapped.fill(false);
    }

    fn clear_region(&mut self, from: usize, count: usize) {
        let blank = Cell {
            ch: ' ',
            attr: self.active().current_attr,
            link_id: 0,
            width: 1,
        };
        let cols = self.size.cols as usize;
        let s = self.active_mut();
        let end = (from + count).min(s.cells.len());
        for c in &mut s.cells[from..end] {
            *c = blank;
        }
        // A row stops being a soft-wrap source the moment its final cell (the
        // wrap point) is erased. TUIs repaint by erasing then redrawing, so
        // without this the autowrap `wrapped` bit goes stale and copy/find
        // collapse unrelated rows into one logical line.
        if cols > 0 && end > from {
            let first_row = from / cols;
            let last_row = (end - 1) / cols;
            for r in first_row..=last_row {
                let row_last_cell = r * cols + (cols - 1);
                if from <= row_last_cell
                    && row_last_cell < end
                    && let Some(slot) = s.wrapped.get_mut(r)
                {
                    *slot = false;
                }
            }
        }
    }

    /// Resize the grid. Cells in the overlap area are preserved. The
    /// cursor and scroll region are clamped. `pending_wrap` is cleared.
    pub fn resize(&mut self, new_size: ScreenSize) {
        let size_changed = self.size != new_size;
        let old_cols = self.size.cols;
        let new_cols = new_size.cols;
        let new_rows = new_size.rows;

        // Primary screen.
        if new_cols != old_cols && new_cols > 0 && old_cols > 0 {
            if self.app_managed_screen {
                // The app repaints its own primary frame (agent TUI, ADR-0015).
                // Reflow only committed scrollback; resize the live grid in
                // place so we never re-wrap the frame out from under the app's
                // in-place repaint (which would strand stale frames in
                // scrollback). See `set_app_managed_screen`.
                self.reflow_scrollback_only(new_cols);
                super::reflow::resize_screen_simple(&mut self.primary, old_cols, new_size);
            } else {
                // Streaming shell: full reflow (scrollback + live → re-wrap → split).
                self.reflow_primary(new_cols, new_rows);
            }
        } else {
            // Only row count changed — simple truncate/extend for primary.
            super::reflow::resize_screen_simple(&mut self.primary, old_cols, new_size);
        }

        // Alt screen: simple truncate/pad (transient content, no reflow).
        super::reflow::resize_screen_simple(&mut self.alt, old_cols, new_size);

        self.primary.normalize_after_resize(new_size);
        self.alt.normalize_after_resize(new_size);

        self.size = new_size;
        if size_changed {
            self.scroll_damage_barrier();
        }
        self.reset_tab_stops();
        self.mark_dirty();
    }

    /// Resize while preserving the logical content at the top of an
    /// app-managed terminal's scrolled-back viewport.
    ///
    /// Agent TUIs repaint their live primary grid, so their committed
    /// scrollback is the only part rewrapped on a column change. A raw
    /// `scroll_back` row count is not stable under that rewrap: the same
    /// logical lines can occupy a different number of physical rows. Capture
    /// the logical line plus its cell offset before resize and resolve it
    /// afterwards. Other screen modes retain the existing bounded row-offset
    /// behavior.
    pub fn resize_preserving_scrollback_view(
        &mut self,
        new_size: ScreenSize,
        viewport: ScrollbackViewportAnchor,
    ) -> ScrollbackViewportAnchor {
        let preserve_logical_anchor = self.app_managed_screen
            && !self.on_alt
            && new_size.cols != self.size.cols
            && viewport.scroll_back > 0;
        let logical_anchor = preserve_logical_anchor
            .then(|| self.capture_logical_scrollback_anchor(viewport))
            .flatten();

        self.resize(new_size);

        logical_anchor.map_or_else(
            || {
                let max_scroll = u32::try_from(self.scrollback_rows()).unwrap_or(u32::MAX);
                ScrollbackViewportAnchor {
                    scroll_back: viewport.scroll_back.min(max_scroll),
                    cell_offset_in_top_row: if viewport.scroll_back <= max_scroll {
                        viewport.cell_offset_in_top_row
                    } else {
                        0
                    },
                }
            },
            |anchor| self.resolve_logical_scrollback_anchor(anchor),
        )
    }
}

impl ScreenBuffer {
    fn carriage_return(&mut self) {
        self.active_mut().cur_col = 0;
    }

    fn backspace(&mut self) {
        let s = self.active_mut();
        if s.cur_col > 0 {
            s.cur_col -= 1;
        }
    }

    fn newline(&mut self) {
        let bottom = self.active().bottom_margin;
        let top = self.active().top_margin;
        if self.active().cur_row == bottom {
            self.scroll_region_up(top, bottom, 1);
        } else if self.active().cur_row + 1 < self.size.rows {
            self.active_mut().cur_row += 1;
        }
    }

    fn scroll_region_up(&mut self, top: u16, bottom: u16, n: u16) {
        // Move rows [top+n .. bottom] up by n; clear the bottom n rows
        // with the active attr. `bottom` is inclusive.
        if self.size.cols == 0 || self.size.rows == 0 || top > bottom {
            return;
        }
        let n = n.min(bottom - top + 1);
        if n == 0 {
            return;
        }
        let cols = self.size.cols as usize;

        // Push the rows about to ride off the top into the ACTIVE screen's
        // scrollback when the scroll spans the top of the grid (region
        // top_margin == 0): primary → the shell `scrollback`, alt → the
        // per-session `alt_scrollback` (ADR-0014, the departure from strict
        // xterm that lets a full-screen TUI's transcript be copied). DECSTBM
        // regions with a non-zero top margin still bypass — matches xterm.
        // Reading the active screen (not hardcoded `primary`) is what makes
        // alt capture correct.
        if top == 0 && (!self.on_alt || self.retain_alt_scrollback) {
            self.scrollback_generation = self.scrollback_generation.saturating_add(u64::from(n));
            let mut rows: Vec<Vec<Cell>> = Vec::with_capacity(n as usize);
            let mut wraps: Vec<bool> = Vec::with_capacity(n as usize);
            {
                let s = self.active();
                for r in 0..n as usize {
                    let row_start = r * cols;
                    rows.push(s.cells[row_start..row_start + cols].to_vec());
                    wraps.push(s.wrapped.get(r).copied().unwrap_or(false));
                }
            }
            let cap = self.scrollback_capacity;
            let on_alt = self.on_alt;
            let evicted = {
                let (sb, wsb) = if on_alt {
                    (&mut self.alt_scrollback, &mut self.alt_wrapped_scrollback)
                } else {
                    (&mut self.scrollback, &mut self.wrapped_scrollback)
                };
                for (row, w) in rows.into_iter().zip(wraps) {
                    sb.push_back(CompactRow::from_cells(row));
                    wsb.push_back(w);
                }
                let mut ev = 0u64;
                while sb.len() > cap {
                    sb.pop_front();
                    wsb.pop_front();
                    ev += 1;
                }
                ev
            };
            self.eviction_counter = self.eviction_counter.saturating_add(evicted);
        }

        // Drop prompt marks on rows that ride off the top of the region
        // and shift the rest up by n.
        if !self.on_alt && !self.prompt_marks.is_empty() {
            self.prompt_marks.retain(|m| {
                if m.row < top || m.row > bottom {
                    return true;
                }
                m.row >= top + n
            });
            for m in &mut self.prompt_marks {
                if m.row >= top + n && m.row <= bottom {
                    m.row -= n;
                }
            }
        }

        let blank = Cell {
            ch: ' ',
            attr: self.active().current_attr,
            link_id: 0,
            width: 1,
        };
        let s = self.active_mut();
        // Shift rows up only if there's anything left to keep (n < region_h).
        if n < bottom - top + 1 {
            for r in top..=bottom - n {
                let src = (r as usize + n as usize) * cols;
                let dst = r as usize * cols;
                s.cells.copy_within(src..src + cols, dst);
            }
        }
        // Clear the bottom n rows.
        for r in (bottom + 1).saturating_sub(n)..=bottom {
            let row_start = r as usize * cols;
            for c in &mut s.cells[row_start..row_start + cols] {
                *c = blank;
            }
        }
        // Shift wrap bits in lockstep with the cells.
        let s_wrapped = &mut self.active_mut().wrapped;
        if n < bottom - top + 1 {
            for r in top..=bottom - n {
                let src = r as usize + n as usize;
                if src < s_wrapped.len() && (r as usize) < s_wrapped.len() {
                    s_wrapped[r as usize] = s_wrapped[src];
                }
            }
        }
        // Clear wrap bits for the bottom n rows we just blanked.
        for r in (bottom + 1).saturating_sub(n)..=bottom {
            if let Some(slot) = s_wrapped.get_mut(r as usize) {
                *slot = false;
            }
        }
        self.record_scroll_damage(top, bottom, -i32::from(n));
    }

    fn scroll_region_down(&mut self, top: u16, bottom: u16, n: u16) {
        // Symmetric partner: shift rows [top..bottom-n] DOWN by n; clear
        // the top n rows. Rows that ride off the bottom are dropped.
        if self.size.cols == 0 || self.size.rows == 0 || top > bottom {
            return;
        }
        let region_h = bottom - top + 1;
        let n = n.min(region_h);
        if n == 0 {
            return;
        }
        let cols = self.size.cols as usize;
        let blank = Cell {
            ch: ' ',
            attr: self.active().current_attr,
            link_id: 0,
            width: 1,
        };
        let s = self.active_mut();
        if n < region_h {
            // Shift down: copy from highest source row to lowest, in reverse,
            // so we don't overwrite source rows we still need to read.
            let mut dst_row = bottom;
            loop {
                let src_row = dst_row - n;
                let src = src_row as usize * cols;
                let dst = dst_row as usize * cols;
                s.cells.copy_within(src..src + cols, dst);
                if src_row == top {
                    break;
                }
                dst_row -= 1;
            }
        }
        // Blank the top n rows of the region.
        for r in top..top + n {
            let row_start = r as usize * cols;
            for c in &mut s.cells[row_start..row_start + cols] {
                *c = blank;
            }
        }
        // Shift wrap bits in lockstep with the cells.
        let s_wrapped = &mut self.active_mut().wrapped;
        if n < region_h {
            let mut dst_row = bottom;
            loop {
                let src_row = dst_row - n;
                if (src_row as usize) < s_wrapped.len() && (dst_row as usize) < s_wrapped.len() {
                    s_wrapped[dst_row as usize] = s_wrapped[src_row as usize];
                }
                if src_row == top {
                    break;
                }
                dst_row -= 1;
            }
        }
        for r in top..top + n {
            if let Some(slot) = s_wrapped.get_mut(r as usize) {
                *slot = false;
            }
        }
        self.record_scroll_damage(top, bottom, i32::from(n));
    }

    fn insert_lines(&mut self, n: u16) {
        let s = self.active();
        if s.cur_row < s.top_margin || s.cur_row > s.bottom_margin {
            return;
        }
        let row = s.cur_row;
        let bottom = s.bottom_margin;
        self.scroll_region_down(row, bottom, n);
        let s = self.active_mut();
        s.cur_col = 0;
        s.pending_wrap = false;
    }

    fn delete_lines(&mut self, n: u16) {
        let s = self.active();
        if s.cur_row < s.top_margin || s.cur_row > s.bottom_margin {
            return;
        }
        let row = s.cur_row;
        let bottom = s.bottom_margin;
        self.scroll_region_up(row, bottom, n);
        let s = self.active_mut();
        s.cur_col = 0;
        s.pending_wrap = false;
    }

    fn insert_chars(&mut self, n: u16) {
        if self.size.cols == 0 {
            return;
        }
        let cur_col = self.active().cur_col;
        if cur_col >= self.size.cols {
            return;
        }
        let row_end = self.size.cols;
        let n = n.min(row_end - cur_col);
        if n == 0 {
            return;
        }
        let row = self.active().cur_row;
        let row_start = self.index(row, 0);
        let cur = cur_col as usize;
        let end = row_end as usize;
        let n_us = n as usize;
        // Shift cells [cur..end-n] right by n.
        let s = self.active_mut();
        s.cells.copy_within(
            row_start + cur..row_start + end - n_us,
            row_start + cur + n_us,
        );
        s.pending_wrap = false;
        // Blank the [cur..cur+n] window.
        let attr = self.active().current_attr;
        let blank = Cell {
            ch: ' ',
            attr,
            link_id: 0,
            width: 1,
        };
        let s = self.active_mut();
        for c in &mut s.cells[row_start + cur..row_start + cur + n_us] {
            *c = blank;
        }
    }

    fn delete_chars(&mut self, n: u16) {
        if self.size.cols == 0 {
            return;
        }
        let cur_col = self.active().cur_col;
        if cur_col >= self.size.cols {
            return;
        }
        let row_end = self.size.cols;
        let n = n.min(row_end - cur_col);
        if n == 0 {
            return;
        }
        let row = self.active().cur_row;
        let row_start = self.index(row, 0);
        let cur = cur_col as usize;
        let end = row_end as usize;
        let n_us = n as usize;
        // Shift cells [cur+n..end] left by n.
        let s = self.active_mut();
        s.cells
            .copy_within(row_start + cur + n_us..row_start + end, row_start + cur);
        s.pending_wrap = false;
        // Blank the trailing [end-n..end] window.
        let attr = self.active().current_attr;
        let blank = Cell {
            ch: ' ',
            attr,
            link_id: 0,
            width: 1,
        };
        let s = self.active_mut();
        for c in &mut s.cells[row_start + end - n_us..row_start + end] {
            *c = blank;
        }
    }

    fn erase_chars(&mut self, n: u16) {
        if self.size.cols == 0 {
            return;
        }
        let cur_col = self.active().cur_col;
        if cur_col >= self.size.cols {
            return;
        }
        let n = n.min(self.size.cols - cur_col);
        if n == 0 {
            return;
        }
        let row = self.active().cur_row;
        let from = self.index(row, cur_col);
        self.clear_region(from, n as usize);
        self.active_mut().pending_wrap = false;
    }
}

impl ScreenBuffer {
    fn print_cp(&mut self, cp: char) {
        if self.size.cols == 0 || self.size.rows == 0 {
            return;
        }

        // DEC Special Graphics translation — only for 7-bit ASCII printable
        // while G0 is line drawing. Non-ASCII passes through.
        let cp = if self.active().charset_g0 == 1 && (0x20..0x80).contains(&(cp as u32)) {
            translate_dec_graphics(cp)
        } else {
            cp
        };

        let w = crate::vt::cell_width(cp);
        if w == 0 {
            return;
        } // combining / zero-width: ignored in M2 grid model

        if self.active().pending_wrap {
            let leaving_row = self.active().cur_row as usize;
            let s = self.active_mut();
            s.pending_wrap = false;
            // Mark the row we're leaving as a soft-wrap source.
            if let Some(slot) = s.wrapped.get_mut(leaving_row) {
                *slot = true;
            }
            s.cur_col = 0;
            self.newline();
        }

        // Cache values before mutable borrow to avoid borrow checker conflicts.
        let size_cols = self.size.cols;
        let auto_wrap = self.modes.auto_wrap;

        // Wide glyph at the last column wraps before placement.
        if w == 2 && self.active().cur_col + 1 >= size_cols {
            let attr = self.active().current_attr;
            let row = self.active().cur_row;
            let col = self.active().cur_col;
            let idx = self.index(row, col);
            if auto_wrap {
                self.active_mut().cells[idx] = Cell {
                    ch: ' ',
                    attr,
                    link_id: 0,
                    width: 1,
                };
                let leaving_row = self.active().cur_row as usize;
                let s = self.active_mut();
                if let Some(slot) = s.wrapped.get_mut(leaving_row) {
                    *slot = true;
                }
                s.cur_col = 0;
                self.newline();
            } else {
                // Wrap off: truncate to a single-wide glyph at the last cell.
                let link_id = self.current_link_id;
                self.active_mut().cells[idx] = Cell {
                    ch: cp,
                    attr,
                    link_id,
                    width: 1,
                };
                return;
            }
        }

        let attr = self.active().current_attr;
        let row = self.active().cur_row;
        let col = self.active().cur_col;
        // Writing the first glyph of a row starts a fresh logical line there.
        // Clear any stale `wrapped` bit (left over from a prior autowrap that
        // the app has since repainted over); it is re-set below only if THIS
        // line actually overflows. Reached at col 0 both for genuine wraps and
        // for in-place TUI redraws — in the wrap case this clears the
        // continuation row, never the true source row above it.
        if col == 0
            && let Some(slot) = self.active_mut().wrapped.get_mut(row as usize)
        {
            *slot = false;
        }
        let idx = self.index(row, col);
        let link_id = self.current_link_id;
        self.active_mut().cells[idx] = Cell {
            ch: cp,
            attr,
            link_id,
            width: w,
        };
        self.last_printed = cp;
        if w == 2 {
            let cont_idx = self.index(row, col + 1);
            self.active_mut().cells[cont_idx] = Cell {
                ch: '\0',
                attr,
                link_id: 0,
                width: 0,
            };
        }

        let advance = u16::from(w);
        let s = self.active_mut();
        if s.cur_col + advance >= size_cols {
            s.cur_col = size_cols - 1;
            if auto_wrap {
                s.pending_wrap = true;
            }
        } else {
            s.cur_col += advance;
        }
    }

    /// Save the active screen's cursor / attr / `pending_wrap` / `charset_g0`
    /// into its own `saved` slot. Called by DECSC, ANSI SCP, and (later in
    /// T10) the alt-screen ?1049 enter handler.
    fn save_cursor(&mut self) {
        let s = self.active_mut();
        s.saved = SavedCursor {
            row: s.cur_row,
            col: s.cur_col,
            attr: s.current_attr,
            pending_wrap: s.pending_wrap,
            charset_g0: s.charset_g0,
        };
    }

    /// Restore the active screen's cursor / attr / `pending_wrap` / `charset_g0`
    /// from its `saved` slot, then clamp the cursor to the current size.
    /// Called by DECRC, ANSI RCP, and (T10) ?1049 exit.
    fn restore_cursor(&mut self) {
        let saved = self.active().saved;
        let cols = self.size.cols;
        let rows = self.size.rows;
        let s = self.active_mut();
        s.cur_row = saved.row;
        s.cur_col = saved.col;
        s.current_attr = saved.attr;
        s.pending_wrap = saved.pending_wrap;
        s.charset_g0 = saved.charset_g0;
        // Inline clamp (size already captured; no overlapping borrow):
        if cols == 0 || rows == 0 {
            s.cur_row = 0;
            s.cur_col = 0;
        } else {
            if s.cur_col >= cols {
                s.cur_col = cols - 1;
            }
            if s.cur_row >= rows {
                s.cur_row = rows - 1;
            }
            if s.bottom_margin >= rows {
                s.bottom_margin = rows - 1;
            }
            if s.top_margin > s.bottom_margin {
                s.top_margin = s.bottom_margin;
            }
        }
    }

    /// Switch the active screen to alt. No-op if already on alt.
    /// `save_cursor_first` saves the PRIMARY screen's cursor (not the
    /// active screen's) before the switch — matches xterm semantics for
    /// `?1049h`. `clear` blanks the alt buffer and resets its cursor.
    fn switch_to_alt(&mut self, clear: bool, save_cursor_first: bool) {
        if self.on_alt {
            return;
        }
        if save_cursor_first {
            let s = &mut self.primary;
            s.saved = SavedCursor {
                row: s.cur_row,
                col: s.cur_col,
                attr: s.current_attr,
                pending_wrap: s.pending_wrap,
                charset_g0: s.charset_g0,
            };
        }
        if clear {
            for c in &mut self.alt.cells {
                *c = Cell::default();
            }
            self.alt.cur_row = 0;
            self.alt.cur_col = 0;
            self.alt.pending_wrap = false;
            self.alt.current_attr = Attr::default();
        }
        self.alt.top_margin = 0;
        self.alt.bottom_margin = self.size.rows.saturating_sub(1);
        // Fresh alt scrollback for this TUI session (ADR-0014).
        self.alt_scrollback.clear();
        self.alt_wrapped_scrollback.clear();
        self.on_alt = true;
        self.scroll_damage_barrier();
    }

    /// Switch the active screen to primary. No-op if already on primary.
    /// `clear_alt` blanks the alt buffer on the way out so a future
    /// re-entry starts clean. `restore_cursor_after` calls
    /// `restore_cursor` AFTER the switch — operates on primary.
    fn switch_to_primary(&mut self, clear_alt: bool, restore_cursor_after: bool) {
        if !self.on_alt {
            return;
        }
        if clear_alt {
            for c in &mut self.alt.cells {
                *c = Cell::default();
            }
            self.alt.cur_row = 0;
            self.alt.cur_col = 0;
            self.alt.pending_wrap = false;
        }
        // Drop the alt scrollback on the way out — it must never bleed into the
        // primary (shell) scrollback (ADR-0014).
        self.alt_scrollback.clear();
        self.alt_wrapped_scrollback.clear();
        self.on_alt = false;
        self.scroll_damage_barrier();
        if restore_cursor_after {
            self.restore_cursor();
        }
    }

    /// RIS — full reset. Scrub both buffers, mode state, cursor style,
    /// title, hyperlinks, prompt marks, last-printed, tab stops. Used by
    /// `tput reset` and the literal `ESC c` sequence.
    fn reset_to_initial_state(&mut self) {
        let cols = self.size.cols;
        let rows = self.size.rows;
        let blank = Cell::default();
        for screen in [&mut self.primary, &mut self.alt] {
            screen.cells.fill(blank);
            screen.cur_row = 0;
            screen.cur_col = 0;
            screen.pending_wrap = false;
            screen.current_attr = Attr::default();
            screen.saved = SavedCursor::default();
            screen.top_margin = 0;
            screen.bottom_margin = rows.saturating_sub(1);
            screen.charset_g0 = 0;
        }
        // Don't worry about cols here — cells len is determined by the
        // existing primary/alt allocations, which match self.size.
        let _ = cols;
        self.on_alt = false;
        self.cursor_visible = true;
        self.set_title("");
        self.modes = ModeState::default();
        self.cursor_style = CursorStyle::default();
        self.last_printed = '\0';
        // Hyperlink table + prompt marks are introduced in T13–T14;
        // resetting them here is a future-friendly placeholder.
        self.hyperlink_uris.clear();
        self.current_link_id = 0;
        self.prompt_marks.clear();
        self.scrollback.clear();
        self.wrapped_scrollback.clear();
        self.alt_scrollback.clear();
        self.alt_wrapped_scrollback.clear();
        self.reset_tab_stops();
        self.scroll_damage_barrier();
    }
}

impl ScreenBuffer {
    pub(crate) fn export_snapshot_state(
        &self,
    ) -> Result<wire::ScreenBufferSnapshotV1, wire::SnapshotValidationError> {
        let size = wire::ScreenSizeV1 {
            cols: self.size.cols,
            rows: self.size.rows,
        };
        size.validate()?;
        let capacity_limit =
            usize::try_from(wire::SNAPSHOT_SCROLLBACK_CAPACITY_MAX).unwrap_or(usize::MAX);
        let scrollback_capacity = u32::try_from(self.scrollback_capacity.min(capacity_limit))
            .unwrap_or(wire::SNAPSHOT_SCROLLBACK_CAPACITY_MAX);
        let snapshot = wire::ScreenBufferSnapshotV1 {
            primary: export_screen(&self.primary, size.cols),
            alternate: export_screen(&self.alt, size.cols),
            active_screen: if self.on_alt {
                wire::ActiveScreenV1::Alternate
            } else {
                wire::ActiveScreenV1::Primary
            },
            primary_scrollback: export_scrollback(
                &self.scrollback,
                &self.wrapped_scrollback,
                size.cols,
            ),
            alternate_scrollback: export_scrollback(
                &self.alt_scrollback,
                &self.alt_wrapped_scrollback,
                size.cols,
            ),
            scrollback_capacity,
            modes: export_modes(self.modes),
            cursor_visible: self.cursor_visible,
            cursor_style: export_cursor_style(self.cursor_style),
            title: self.title.clone(),
            last_printed: self.last_printed,
            tab_stops: self.tab_stops.clone(),
            current_link_id: self.current_link_id,
            hyperlink_uris: self.hyperlink_uris.clone(),
            prompt_marks: export_prompt_marks(&self.prompt_marks, self.size),
            retain_alt_scrollback: self.retain_alt_scrollback,
            app_managed_screen: self.app_managed_screen,
        };
        snapshot.validate(size)?;
        Ok(snapshot)
    }

    pub(crate) fn import_snapshot_state(
        size: wire::ScreenSizeV1,
        snapshot: wire::ScreenBufferSnapshotV1,
    ) -> Result<Self, wire::SnapshotValidationError> {
        snapshot.validate(size)?;
        let wire::ScreenBufferSnapshotV1 {
            primary,
            alternate,
            active_screen,
            primary_scrollback,
            alternate_scrollback,
            scrollback_capacity,
            modes,
            cursor_visible,
            cursor_style,
            title,
            last_printed,
            tab_stops,
            current_link_id,
            hyperlink_uris,
            prompt_marks,
            retain_alt_scrollback,
            app_managed_screen,
        } = snapshot;
        let scrollback_capacity = usize::try_from(scrollback_capacity)
            .map_err(|_| wire::SnapshotValidationError::InvalidScrollbackCapacity)?;
        let (scrollback, wrapped_scrollback) = import_scrollback(primary_scrollback);
        let (alt_scrollback, alt_wrapped_scrollback) = import_scrollback(alternate_scrollback);
        let title_repaint_key = title_repaint_key(&title);

        Ok(Self {
            render_identity: next_render_identity(),
            size: ScreenSize {
                cols: size.cols,
                rows: size.rows,
            },
            primary: import_screen(primary),
            alt: import_screen(alternate),
            on_alt: matches!(active_screen, wire::ActiveScreenV1::Alternate),
            cursor_visible,
            title,
            title_repaint_key,
            visual_revision: 1,
            title_revision: 0,
            modes: import_modes(modes),
            cursor_style: import_cursor_style(cursor_style),
            last_printed,
            dirty: true,
            tab_stops,
            reply_writer: None,
            reported_colors: TerminalColorPalette::default(),
            clipboard_writer: None,
            current_link_id,
            hyperlink_uris,
            bell_notifier: None,
            scrollback,
            scrollback_capacity,
            wrapped_scrollback,
            alt_scrollback,
            alt_wrapped_scrollback,
            retain_alt_scrollback,
            eviction_counter: 0,
            scrollback_generation: 0,
            scroll_damage_revision: 0,
            scroll_damage_valid_after: 0,
            scroll_damage_history: VecDeque::new(),
            prompt_marks: prompt_marks.into_iter().map(import_prompt_mark).collect(),
            app_managed_screen,
        })
    }
}

fn export_screen(screen: &Screen, cols: u16) -> wire::ScreenStateV1 {
    // Repair only the exported copy. A peer can attach mid-repaint (ADR-0302).
    let mut cells = screen.cells.clone();
    Screen::normalize_wide_cells(&mut cells, cols);
    wire::ScreenStateV1 {
        cells: cells.into_iter().map(export_cell).collect(),
        wrapped_rows: screen.wrapped.clone(),
        cursor_row: screen.cur_row,
        cursor_col: screen.cur_col,
        pending_wrap: screen.pending_wrap,
        current_attr: export_attr(screen.current_attr),
        saved_cursor: wire::SavedCursorV1 {
            row: screen.saved.row,
            col: screen.saved.col,
            attr: export_attr(screen.saved.attr),
            pending_wrap: screen.saved.pending_wrap,
            charset_g0: screen.saved.charset_g0,
        },
        top_margin: screen.top_margin,
        bottom_margin: screen.bottom_margin,
        charset_g0: screen.charset_g0,
    }
}

fn import_screen(screen: wire::ScreenStateV1) -> Screen {
    Screen {
        cells: screen.cells.into_iter().map(import_cell).collect(),
        wrapped: screen.wrapped_rows,
        cur_row: screen.cursor_row,
        cur_col: screen.cursor_col,
        pending_wrap: screen.pending_wrap,
        current_attr: import_attr(screen.current_attr),
        saved: SavedCursor {
            row: screen.saved_cursor.row,
            col: screen.saved_cursor.col,
            attr: import_attr(screen.saved_cursor.attr),
            pending_wrap: screen.saved_cursor.pending_wrap,
            charset_g0: screen.saved_cursor.charset_g0,
        },
        top_margin: screen.top_margin,
        bottom_margin: screen.bottom_margin,
        charset_g0: screen.charset_g0,
    }
}

fn export_scrollback(
    rows: &VecDeque<CompactRow>,
    wrapped_rows: &VecDeque<bool>,
    cols: u16,
) -> wire::ScrollbackV1 {
    let skip = rows
        .len()
        .saturating_sub(wire::SNAPSHOT_SCROLLBACK_MAX_ROWS);
    wire::ScrollbackV1 {
        rows: rows
            .iter()
            .skip(skip)
            .map(|row| {
                // Alternate history keeps the width at which each row scrolled
                // out. The snapshot format requires today's grid width.
                let mut cells = row.to_vec();
                cells.resize(usize::from(cols), Cell::default());
                Screen::normalize_wide_cells(&mut cells, cols);
                cells.into_iter().map(export_cell).collect()
            })
            .collect(),
        wrapped_rows: wrapped_rows.iter().skip(skip).copied().collect(),
    }
}

fn import_scrollback(scrollback: wire::ScrollbackV1) -> (VecDeque<CompactRow>, VecDeque<bool>) {
    let rows = scrollback
        .rows
        .into_iter()
        .map(|row| CompactRow::from_cells(row.into_iter().map(import_cell).collect()))
        .collect();
    (rows, scrollback.wrapped_rows.into())
}

fn export_prompt_marks(marks: &[PromptMark], size: ScreenSize) -> Vec<wire::PromptMarkV1> {
    let mut exported: Vec<_> = marks
        .iter()
        .filter(|mark| mark.row < size.rows && mark.col < size.cols)
        .copied()
        .map(export_prompt_mark)
        .collect();
    let remove = exported
        .len()
        .saturating_sub(wire::SNAPSHOT_PROMPT_MARK_MAX_ENTRIES);
    exported.drain(..remove);
    exported
}

const fn export_color(color: Color) -> wire::ColorV1 {
    match color {
        Color::Default => wire::ColorV1::Default,
        Color::Palette(index) => wire::ColorV1::Palette(index),
        Color::Rgb(red, green, blue) => wire::ColorV1::Rgb { red, green, blue },
    }
}

const fn import_color(color: wire::ColorV1) -> Color {
    match color {
        wire::ColorV1::Default => Color::Default,
        wire::ColorV1::Palette(index) => Color::Palette(index),
        wire::ColorV1::Rgb { red, green, blue } => Color::Rgb(red, green, blue),
    }
}

const fn export_attr(attr: Attr) -> wire::AttrV1 {
    wire::AttrV1 {
        flags: attr.flags,
        foreground: export_color(attr.fg),
        background: export_color(attr.bg),
    }
}

const fn import_attr(attr: wire::AttrV1) -> Attr {
    Attr {
        flags: attr.flags,
        fg: import_color(attr.foreground),
        bg: import_color(attr.background),
    }
}

const fn export_cell(cell: Cell) -> wire::CellV1 {
    wire::CellV1 {
        ch: cell.ch,
        attr: export_attr(cell.attr),
        link_id: cell.link_id,
        width: cell.width,
    }
}

const fn import_cell(cell: wire::CellV1) -> Cell {
    Cell {
        ch: cell.ch,
        attr: import_attr(cell.attr),
        link_id: cell.link_id,
        width: cell.width,
    }
}

const fn export_cursor_style(style: CursorStyle) -> wire::CursorStyleV1 {
    match style {
        CursorStyle::BlinkingBlock => wire::CursorStyleV1::BlinkingBlock,
        CursorStyle::SteadyBlock => wire::CursorStyleV1::SteadyBlock,
        CursorStyle::BlinkingUnder => wire::CursorStyleV1::BlinkingUnderline,
        CursorStyle::SteadyUnder => wire::CursorStyleV1::SteadyUnderline,
        CursorStyle::BlinkingBar => wire::CursorStyleV1::BlinkingBar,
        CursorStyle::SteadyBar => wire::CursorStyleV1::SteadyBar,
    }
}

const fn import_cursor_style(style: wire::CursorStyleV1) -> CursorStyle {
    match style {
        wire::CursorStyleV1::BlinkingBlock => CursorStyle::BlinkingBlock,
        wire::CursorStyleV1::SteadyBlock => CursorStyle::SteadyBlock,
        wire::CursorStyleV1::BlinkingUnderline => CursorStyle::BlinkingUnder,
        wire::CursorStyleV1::SteadyUnderline => CursorStyle::SteadyUnder,
        wire::CursorStyleV1::BlinkingBar => CursorStyle::BlinkingBar,
        wire::CursorStyleV1::SteadyBar => CursorStyle::SteadyBar,
    }
}

const fn export_modes(modes: ModeState) -> wire::ModeStateV1 {
    wire::ModeStateV1 {
        cursor_keys_application: modes.cursor_keys_application,
        origin: modes.origin,
        auto_wrap: modes.auto_wrap,
        alternate_scroll: modes.alternate_scroll,
        mouse_x10: modes.mouse_x10,
        mouse_normal: modes.mouse_normal,
        mouse_button_event: modes.mouse_button_event,
        mouse_any_event: modes.mouse_any_event,
        focus_events: modes.focus_events,
        mouse_sgr_encoding: modes.mouse_sgr_encoding,
        bracketed_paste: modes.bracketed_paste,
        synchronized_output: modes.synchronized_output,
        win32_input_mode: modes.win32_input_mode,
    }
}

const fn import_modes(modes: wire::ModeStateV1) -> ModeState {
    ModeState {
        cursor_keys_application: modes.cursor_keys_application,
        origin: modes.origin,
        auto_wrap: modes.auto_wrap,
        alternate_scroll: modes.alternate_scroll,
        mouse_x10: modes.mouse_x10,
        mouse_normal: modes.mouse_normal,
        mouse_button_event: modes.mouse_button_event,
        mouse_any_event: modes.mouse_any_event,
        focus_events: modes.focus_events,
        mouse_sgr_encoding: modes.mouse_sgr_encoding,
        bracketed_paste: modes.bracketed_paste,
        synchronized_output: modes.synchronized_output,
        win32_input_mode: modes.win32_input_mode,
    }
}

const fn export_prompt_mark(mark: PromptMark) -> wire::PromptMarkV1 {
    wire::PromptMarkV1 {
        kind: match mark.kind {
            PromptMarkKind::PromptStart => wire::PromptMarkKindV1::PromptStart,
            PromptMarkKind::CommandStart => wire::PromptMarkKindV1::CommandStart,
            PromptMarkKind::OutputStart => wire::PromptMarkKindV1::OutputStart,
            PromptMarkKind::CommandEnd => wire::PromptMarkKindV1::CommandEnd,
        },
        row: mark.row,
        col: mark.col,
        exit_code: mark.exit_code,
    }
}

const fn import_prompt_mark(mark: wire::PromptMarkV1) -> PromptMark {
    PromptMark {
        kind: match mark.kind {
            wire::PromptMarkKindV1::PromptStart => PromptMarkKind::PromptStart,
            wire::PromptMarkKindV1::CommandStart => PromptMarkKind::CommandStart,
            wire::PromptMarkKindV1::OutputStart => PromptMarkKind::OutputStart,
            wire::PromptMarkKindV1::CommandEnd => PromptMarkKind::CommandEnd,
        },
        row: mark.row,
        col: mark.col,
        exit_code: mark.exit_code,
    }
}

impl crate::vt::VtSink for ScreenBuffer {
    fn print(&mut self, cp: char) {
        self.print_cp(cp);
        self.mark_dirty();
    }

    fn execute(&mut self, c0: u8) {
        // BEL (0x07) is silent in T6 but will diverge from the default arm
        // in T14 once bell_notifier is wired — keep it explicit so the
        // future change is a single-line edit rather than a control-flow
        // restructure.
        #[allow(clippy::match_same_arms)]
        match c0 {
            0x07 => {
                // BEL — fire bell_notifier if installed.
                self.bell();
                // BEL is an urgent out-of-band UI signal, but it does not
                // mutate the visible terminal grid.
                return;
            }
            0x08 => {
                // BS
                self.active_mut().pending_wrap = false;
                self.backspace();
            }
            0x09 => {
                // HT
                if self.size.cols == 0 {
                    return;
                }
                self.active_mut().pending_wrap = false;
                let stop = self.next_tab_stop(self.active().cur_col);
                self.active_mut().cur_col = stop;
            }
            0x0A..=0x0C => {
                // LF / VT / FF
                self.active_mut().pending_wrap = false;
                self.newline();
            }
            0x0D => {
                // CR
                self.active_mut().pending_wrap = false;
                self.carriage_return();
            }
            _ => {
                return;
            }
        }
        self.mark_dirty();
    }

    #[allow(clippy::too_many_lines)]
    fn csi_dispatch(&mut self, final_byte: u8, params: &[u16], intermediates: &[u8]) {
        let visual_before = self.visual_dispatch_state();
        let mut grid_changed = false;
        let is_private = !intermediates.is_empty() && intermediates[0] == b'?';

        if is_private && (final_byte == b'h' || final_byte == b'l') {
            let set = final_byte == b'h';
            for &mode in params {
                match mode {
                    1 => self.modes.cursor_keys_application = set,
                    6 => {
                        self.modes.origin = set;
                        let s = self.active_mut();
                        s.cur_row = if set { s.top_margin } else { 0 };
                        s.cur_col = 0;
                        s.pending_wrap = false;
                    }
                    7 => self.modes.auto_wrap = set,
                    9 => self.modes.mouse_x10 = set,
                    25 => self.cursor_visible = set,
                    47 => {
                        if set {
                            self.switch_to_alt(false, false);
                        } else {
                            self.switch_to_primary(false, false);
                        }
                    }
                    1047 => {
                        if set {
                            self.switch_to_alt(false, false);
                        } else {
                            self.switch_to_primary(true, false);
                        }
                    }
                    1048 => {
                        if set {
                            self.save_cursor();
                        } else {
                            self.restore_cursor();
                        }
                    }
                    1049 => {
                        if set {
                            self.switch_to_alt(true, true);
                        } else {
                            self.switch_to_primary(true, true);
                        }
                    }
                    1000 => self.modes.mouse_normal = set,
                    1002 => self.modes.mouse_button_event = set,
                    1003 => self.modes.mouse_any_event = set,
                    1004 => self.modes.focus_events = set,
                    1006 => self.modes.mouse_sgr_encoding = set,
                    1007 => self.modes.alternate_scroll = set,
                    2004 => self.modes.bracketed_paste = set,
                    2026 => self.modes.synchronized_output = set,
                    9001 => self.modes.win32_input_mode = set,
                    _ => {}
                }
            }
            self.finish_visual_dispatch(visual_before, false);
            return;
        }

        let supported_intermediate_csi = intermediates.is_empty()
            || (final_byte == b'c' && intermediates[0] == b'>')
            || (final_byte == b'q' && matches!(intermediates, [b' ']))
            || (final_byte == b'n' && is_private);
        if !supported_intermediate_csi {
            // Keyboard-protocol and terminal-private CSI families often reuse
            // final bytes like `u` and `m`; do not treat them as ANSI RCP/SGR.
            return;
        }

        let cols = self.size.cols;
        let rows = self.size.rows;

        match final_byte {
            b'H' | b'f' => {
                // CUP / HVP — cursor position. 1-based row;col with default 1,1.
                // In origin mode, row is region-relative; cursor is clamped to
                // [top_margin, bottom_margin].
                let row = params.first().copied().unwrap_or(0);
                let col = params.get(1).copied().unwrap_or(0);
                let mut abs_row = if row == 0 { 0 } else { row - 1 };
                let abs_col = if col == 0 { 0 } else { col - 1 };
                let max_col = cols.saturating_sub(1);
                let origin = self.modes.origin;
                let s = self.active_mut();
                let (min_row, max_row) = if origin {
                    abs_row = abs_row.saturating_add(s.top_margin);
                    (s.top_margin, s.bottom_margin)
                } else {
                    (0, rows.saturating_sub(1))
                };
                s.cur_row = abs_row.clamp(min_row, max_row);
                s.cur_col = abs_col.min(max_col);
                s.pending_wrap = false;
            }
            b'A' => {
                let n = param_or(params, 0, 1);
                let s = self.active_mut();
                s.pending_wrap = false;
                s.cur_row = s.cur_row.saturating_sub(n);
            }
            b'B' => {
                let n = param_or(params, 0, 1);
                let max_row = rows.saturating_sub(1);
                let s = self.active_mut();
                s.pending_wrap = false;
                s.cur_row = (s.cur_row + n).min(max_row);
            }
            b'C' => {
                let n = param_or(params, 0, 1);
                let max_col = cols.saturating_sub(1);
                let s = self.active_mut();
                s.pending_wrap = false;
                s.cur_col = (s.cur_col + n).min(max_col);
            }
            b'D' => {
                let n = param_or(params, 0, 1);
                let s = self.active_mut();
                s.pending_wrap = false;
                s.cur_col = s.cur_col.saturating_sub(n);
            }
            b'G' | b'`' => {
                // CHA / HPA — column to absolute (1-based, default 1).
                let col = param_or(params, 0, 1);
                let max_col = cols.saturating_sub(1);
                let s = self.active_mut();
                s.pending_wrap = false;
                s.cur_col = (col.saturating_sub(1)).min(max_col);
            }
            b'd' => {
                // VPA — row to absolute (1-based, default 1).
                let row = param_or(params, 0, 1);
                let max_row = rows.saturating_sub(1);
                let s = self.active_mut();
                s.pending_wrap = false;
                s.cur_row = (row.saturating_sub(1)).min(max_row);
            }
            b'E' => {
                // CNL — cursor next N lines (down + carriage return).
                let n = param_or(params, 0, 1);
                let max_row = rows.saturating_sub(1);
                let s = self.active_mut();
                s.pending_wrap = false;
                s.cur_row = (s.cur_row + n).min(max_row);
                s.cur_col = 0;
            }
            b'F' => {
                // CPL — cursor previous N lines (up + carriage return).
                let n = param_or(params, 0, 1);
                let s = self.active_mut();
                s.pending_wrap = false;
                s.cur_row = s.cur_row.saturating_sub(n);
                s.cur_col = 0;
            }
            b'I' => {
                // CHT — cursor horizontal forward tab.
                if cols == 0 {
                    return;
                }
                let mut n = param_or(params, 0, 1);
                self.active_mut().pending_wrap = false;
                while n > 0 {
                    let next = self.next_tab_stop(self.active().cur_col);
                    self.active_mut().cur_col = next;
                    n -= 1;
                }
            }
            b'Z' => {
                // CBT — cursor back-tab.
                if cols == 0 {
                    return;
                }
                let mut n = param_or(params, 0, 1);
                self.active_mut().pending_wrap = false;
                while n > 0 && self.active().cur_col > 0 {
                    let prev = self.prev_tab_stop(self.active().cur_col);
                    self.active_mut().cur_col = prev;
                    n -= 1;
                }
            }
            b'J' => {
                // ED — erase display. 0 = cursor to end, 1 = start to cursor, 2 = whole.
                let n = params.first().copied().unwrap_or(0);
                let cur_idx = self.index(self.active().cur_row, self.active().cur_col);
                let total = self.active().cells.len();
                match n {
                    0 => {
                        self.clear_region(cur_idx, total - cur_idx);
                        grid_changed = true;
                    }
                    1 => {
                        self.clear_region(0, cur_idx + 1);
                        grid_changed = true;
                    }
                    2 => {
                        self.clear_region(0, total);
                        grid_changed = true;
                    }
                    // xterm "erase saved lines": scrollback only, the grid
                    // stays. Codex's inline TUI sends `ESC[2J ESC[3J` on every
                    // resize and then reprints its whole transcript; ignoring
                    // this kept one more copy per resize (ADR-0227).
                    3 => {
                        self.clear_scrollback();
                        self.scroll_damage_barrier();
                    }
                    _ => {}
                }
                // Prompt-mark cleanup on the primary screen lands in T13 with OSC 133.
                // TODO(N1.vt-screen T13): drop stale prompt_marks on ED 0/1/2.
            }
            b'K' => {
                // EL — erase line. 0 = cursor to EOL, 1 = BOL to cursor, 2 = whole row.
                let n = params.first().copied().unwrap_or(0);
                let row = self.active().cur_row;
                let col = self.active().cur_col;
                let row_start = self.index(row, 0);
                let cur_idx = self.index(row, col);
                let cols_us = cols as usize;
                match n {
                    0 => {
                        self.clear_region(cur_idx, cols_us - col as usize);
                        grid_changed = true;
                    }
                    1 => {
                        self.clear_region(row_start, col as usize + 1);
                        grid_changed = true;
                    }
                    2 => {
                        self.clear_region(row_start, cols_us);
                        grid_changed = true;
                    }
                    _ => {}
                }
            }
            b'n' => {
                // DSR — Device Status Report.
                //   ?6n = report cursor position as ESC[Pr;PcR (1-based).
                //   ?5n = "OK" (ESC[0n).
                // T8 only implements ?6n (cursor pos).
                let mode = params.first().copied().unwrap_or(0);
                if mode == 6 {
                    let row = self.active().cur_row + 1; // 1-based
                    let col = self.active().cur_col + 1;
                    let response = format!("\x1b[{row};{col}R");
                    self.reply(&response);
                } else if mode == 5 {
                    self.reply("\x1b[0n");
                }
            }
            b'c' => {
                // DA — Device Attributes.
                //   Primary (no >): VT102 ident → ESC[?6c
                //   Secondary (> intermediate): ESC[>0;0;0c
                let secondary = !intermediates.is_empty() && intermediates[0] == b'>';
                if secondary {
                    self.reply("\x1b[>0;0;0c");
                } else {
                    self.reply("\x1b[?6c");
                }
            }
            b'q' if !intermediates.is_empty() && intermediates[0] == b' ' => {
                let n = params.first().copied().unwrap_or(0);
                self.cursor_style = match n {
                    0 | 1 => CursorStyle::BlinkingBlock,
                    2 => CursorStyle::SteadyBlock,
                    3 => CursorStyle::BlinkingUnder,
                    4 => CursorStyle::SteadyUnder,
                    5 => CursorStyle::BlinkingBar,
                    6 => CursorStyle::SteadyBar,
                    _ => self.cursor_style,
                };
            }
            b't' => {
                // Windowops. T8 implements only `CSI 18 t` (report text area
                // in cells). Other windowops silently ignored.
                let op = params.first().copied().unwrap_or(0);
                if op == 18 {
                    let response = format!("\x1b[8;{};{}t", self.size.rows, self.size.cols);
                    self.reply(&response);
                }
            }
            b'g' => {
                // TBC — Tab Clear. 0 = clear stop at cursor col; 3 = clear all.
                let n = params.first().copied().unwrap_or(0);
                let col = self.active().cur_col as usize;
                match n {
                    0 if col < self.tab_stops.len() => {
                        self.tab_stops[col] = false;
                    }
                    3 => {
                        self.tab_stops.fill(false);
                    }
                    _ => {}
                }
            }
            b'b' => {
                // REP — repeat last printed character. No-op if nothing has been
                // printed yet (last_printed == '\0').
                let n = param_or(params, 0, 1);
                if self.last_printed == '\0' {
                    return;
                }
                let cp = self.last_printed;
                for _ in 0..n {
                    self.print_cp(cp);
                }
                grid_changed = true;
            }
            b'm' => {
                // SGR — Select Graphic Rendition.
                sgr::apply_sgr(&mut self.active_mut().current_attr, params);
            }
            b'r' => {
                // DECSTBM — set top/bottom scroll margins. 1-based, inclusive.
                // Empty params reset to full screen. Cursor moves to home.
                let top = param_or(params, 0, 1);
                let bot = param_or(params, 1, rows);
                if top >= bot || bot > rows {
                    return;
                }
                // Hoist origin BEFORE active_mut() to avoid borrow conflict.
                let origin = self.modes.origin;
                let s = self.active_mut();
                s.top_margin = top - 1;
                s.bottom_margin = bot - 1;
                s.cur_row = if origin { s.top_margin } else { 0 };
                s.cur_col = 0;
                s.pending_wrap = false;
            }
            b's' => {
                // ANSI SCP — save cursor (alias of DECSC for many xterm-style hosts).
                self.save_cursor();
            }
            b'u' => {
                // ANSI RCP — restore cursor.
                self.restore_cursor();
            }
            b'L' => {
                // IL — Insert Lines.
                self.insert_lines(param_or(params, 0, 1));
                grid_changed = true;
            }
            b'M' => {
                // DL — Delete Lines.
                self.delete_lines(param_or(params, 0, 1));
                grid_changed = true;
            }
            b'@' => {
                // ICH — Insert Characters.
                self.insert_chars(param_or(params, 0, 1));
                grid_changed = true;
            }
            b'P' => {
                // DCH — Delete Characters.
                self.delete_chars(param_or(params, 0, 1));
                grid_changed = true;
            }
            b'X' => {
                // ECH — Erase Characters (in place; cursor stays).
                self.erase_chars(param_or(params, 0, 1));
                grid_changed = true;
            }
            b'S' => {
                // SU — Scroll Up. Scrolls the active region.
                let n = param_or(params, 0, 1);
                let top = self.active().top_margin;
                let bot = self.active().bottom_margin;
                self.scroll_region_up(top, bot, n);
                grid_changed = true;
            }
            b'T' => {
                // SD — Scroll Down.
                let n = param_or(params, 0, 1);
                let top = self.active().top_margin;
                let bot = self.active().bottom_margin;
                self.scroll_region_down(top, bot, n);
                grid_changed = true;
            }
            _ => {
                // T12+: p, e, a (DECRQM / VPR / HPR aliases).
            }
        }
        self.finish_visual_dispatch(visual_before, grid_changed);
    }

    fn esc_dispatch(&mut self, final_byte: u8, intermediates: &[u8]) {
        let visual_before = self.visual_dispatch_state();
        let mut grid_changed = false;
        // Charset designation: ESC ( X (G0) / ESC ) X (G1). xterm also
        // supports '*' (G2) and '+' (G3), but those are reachable only via
        // SS2/SS3 and LS2/LS3, which we don't implement yet.
        if !intermediates.is_empty() {
            let im = intermediates[0];
            if im == b'(' || im == b')' {
                let set: u8 = u8::from(final_byte == b'0');
                if im == b'(' {
                    self.active_mut().charset_g0 = set;
                }
                // G1 is tracked but not yet used.
                return;
            }
        }
        match final_byte {
            b'H' => {
                // HTS — Horizontal Tab Set. Place a tab stop at the cursor's
                // current column.
                let col = self.active().cur_col as usize;
                if col < self.tab_stops.len() {
                    self.tab_stops[col] = true;
                }
            }
            b'7' => {
                // DECSC — Save Cursor.
                self.save_cursor();
            }
            b'8' => {
                // DECRC — Restore Cursor.
                self.restore_cursor();
            }
            b'M' => {
                // RI — Reverse Index. Move cursor up; at top margin, scroll
                // the region down by 1.
                let s = self.active();
                let top = s.top_margin;
                let bottom = s.bottom_margin;
                let cur_row = s.cur_row;
                if cur_row == top {
                    self.scroll_region_down(top, bottom, 1);
                    grid_changed = true;
                } else if cur_row > 0 {
                    self.active_mut().cur_row -= 1;
                }
            }
            b'c' => {
                // RIS — Reset to Initial State. Scrubs both buffers, mode
                // state, cursor style, title, hyperlinks, last-printed,
                // tab stops, and prompt marks (T13–T14).
                self.reset_to_initial_state();
                grid_changed = true;
            }
            _ => {
                // No further ESC dispatches in N1.
            }
        }
        self.finish_visual_dispatch(visual_before, grid_changed);
    }

    fn osc_dispatch(&mut self, data: &str, _bel_terminated: bool) {
        // OSC `0;<title>` / `2;<title>` (and `1` icon name) collapse onto a
        // single title slot. OSC 4 / 8 / 10 / 11 / 52 implemented here;
        // OSC 133 (prompt marks) lands in T14.
        let Some(semi) = data.find(';') else {
            return;
        };
        let code_str = &data[..semi];
        let payload = &data[semi + 1..];
        let Ok(code) = code_str.parse::<u32>() else {
            return;
        };
        match code {
            0..=2 => {
                self.set_title(payload);
            }
            4 => self.osc4_palette_query(payload),
            8 => self.osc8_hyperlink(payload),
            10..=12 => self.osc_fg_bg_cursor_query(code, payload),
            52 => self.osc52_clipboard(payload),
            133 => self.osc133_prompt_mark(payload),
            _ => {
                // Other codes silently dropped.
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vt::attr_flag;

    #[test]
    fn render_identity_is_globally_monotonic_across_screen_instances() {
        let first = ScreenBuffer::new(ScreenSize { cols: 1, rows: 1 });
        let second = ScreenBuffer::new(ScreenSize { cols: 1, rows: 1 });

        assert_ne!(first.render_identity(), second.render_identity());
        assert!(second.render_identity() > first.render_identity());
    }

    #[test]
    fn cell_default_is_blank_width_one() {
        let c = Cell::default();
        assert_eq!(c.ch, ' ');
        assert_eq!(c.width, 1);
        assert_eq!(c.link_id, 0);
        assert_eq!(c.attr, Attr::default());
    }

    #[test]
    fn compact_row_removes_repeated_blank_tail_losslessly() {
        let mut cells = vec![Cell::default(); 160];
        cells[0].ch = 'h';
        cells[1].ch = 'i';

        let row = CompactRow::from_cells(cells.clone());

        assert_eq!(row.len, 160);
        assert_eq!(row.prefix.len(), 2);
        assert_eq!(row.to_vec(), cells);
    }

    #[test]
    fn compact_row_preserves_non_default_repeated_tail() {
        let tail = Cell {
            ch: ' ',
            attr: Attr {
                flags: attr_flag::BOLD,
                fg: Color::Palette(3),
                bg: Color::Rgb(1, 2, 3),
            },
            link_id: 17,
            width: 1,
        };
        let mut cells = vec![tail; 80];
        cells[0] = Cell::default();

        let row = CompactRow::from_cells(cells.clone());

        assert_eq!(row.prefix.len(), 1);
        assert_eq!(row.get(79), Some(&tail));
        assert_eq!(row.to_vec(), cells);
    }

    #[test]
    fn compact_row_keeps_a_non_repeating_row_exact() {
        let cells: Vec<_> = (0_u8..32)
            .map(|i| Cell {
                ch: char::from(b'!' + i),
                ..Cell::default()
            })
            .collect();

        let row = CompactRow::from_cells(cells.clone());

        assert_eq!(row.prefix.len(), cells.len().saturating_sub(1));
        assert_eq!(row.to_vec(), cells);
    }

    #[test]
    fn modestate_default_has_auto_wrap_on() {
        let m = ModeState::default();
        assert!(m.auto_wrap);
        assert!(m.alternate_scroll);
        assert!(!m.cursor_keys_application);
        assert!(!m.bracketed_paste);
    }

    #[test]
    fn decset_1007_toggles_alternate_scroll() {
        let mut p = driver(10, 3);
        assert!(p.sink().modes().alternate_scroll);

        feed_str(&mut p, "\x1b[?1007l");
        assert!(!p.sink().modes().alternate_scroll);

        feed_str(&mut p, "\x1b[?1007h");
        assert!(p.sink().modes().alternate_scroll);
    }

    #[test]
    fn dec_graphics_translates_box_corners() {
        assert_eq!(translate_dec_graphics('j'), '┘');
        assert_eq!(translate_dec_graphics('k'), '┐');
        assert_eq!(translate_dec_graphics('l'), '┌');
        assert_eq!(translate_dec_graphics('m'), '└');
        assert_eq!(translate_dec_graphics('n'), '┼');
    }

    #[test]
    fn dec_graphics_passes_through_unknown_chars() {
        assert_eq!(translate_dec_graphics('A'), 'A');
        assert_eq!(translate_dec_graphics(' '), ' ');
    }

    use crate::vt::VtParser;

    fn driver(cols: u16, rows: u16) -> VtParser<ScreenBuffer> {
        VtParser::new(ScreenBuffer::new(ScreenSize { cols, rows }))
    }

    fn feed_str<S: crate::vt::VtSink>(p: &mut VtParser<S>, s: &str) {
        p.feed(s.as_bytes());
    }

    #[test]
    fn prints_land_at_cursor_and_advance_it() {
        let mut p = driver(10, 3);
        feed_str(&mut p, "hi");
        let sb = p.sink();
        assert_eq!(sb.cursor_row(), 0);
        assert_eq!(sb.cursor_col(), 2);
        assert_eq!(sb.row_text(0), "hi");
    }

    #[test]
    fn visible_contains_matches_case_insensitively_across_rows() {
        let mut p = driver(40, 3);
        // Second row carries the marker with Codex-style capital "Esc".
        feed_str(&mut p, "working\r\n  Esc to interrupt  \r\n");
        let sb = p.sink();
        // Claude-style lowercase needle still matches the capital-E line.
        assert!(sb.visible_contains("esc to interrupt"));
        assert!(!sb.visible_contains("whisking"));
        assert!(!sb.visible_contains("")); // empty needle never matches
    }

    #[test]
    fn private_remote_pid_osc_is_invisible() {
        let mut p = driver(40, 2);
        let before = p.sink().revision();
        feed_str(
            &mut p,
            &format!("\x1b]777;{}4242\x1b\\", crate::agent::REMOTE_PID_MARKER),
        );

        assert_eq!(p.sink().row_text(0), "");
        assert!(p.sink().title().is_empty());
        assert_eq!(p.sink().revision(), before);
    }

    #[test]
    fn metadata_query_and_unknown_controls_do_not_advance_visual_revision() {
        let mut p = driver(40, 4);
        let cases = [
            ("DSR", "\x1b[6n"),
            ("primary DA", "\x1b[c"),
            ("secondary DA", "\x1b[>c"),
            ("window query", "\x1b[18t"),
            ("SGR", "\x1b[1;38;5;202m"),
            ("G0 charset", "\x1b(0"),
            ("G0 ASCII", "\x1b(B"),
            ("application keypad", "\x1b="),
            ("normal keypad", "\x1b>"),
            (
                "private input modes",
                "\x1b[?1;7;9;1000;1002;1003;1004;1006;1007;2004;9001h",
            ),
            ("tab stop metadata", "\x1bH\x1b[3g"),
            ("save cursor metadata", "\x1b7\x1b[s"),
            ("keyboard protocol", "\x1b[>1u"),
            ("unknown CSI", "\x1b[123z"),
            ("unknown ESC", "\x1bF"),
        ];

        for (label, sequence) in cases {
            let before = p.sink().revision();
            feed_str(&mut p, sequence);
            assert_eq!(
                p.sink().revision(),
                before,
                "{label} must not claim a visible change"
            );
        }
    }

    #[test]
    fn screen_revision_classifies_visual_and_title_changes_independently() {
        let mut p = driver(40, 4);
        let initial = p.sink().revision();

        feed_str(&mut p, "x");
        let after_grid = p.sink().revision();
        assert!(after_grid.visual_changed_since(initial));
        assert!(!after_grid.title_changed_since(initial));

        feed_str(&mut p, "\x1b]0;plain project-title\x07");
        let after_title = p.sink().revision();
        assert!(!after_title.visual_changed_since(after_grid));
        assert!(after_title.title_changed_since(after_grid));
    }

    #[test]
    fn visual_controls_advance_revision_only_when_presentation_changes() {
        let mut p = driver(10, 4);

        let initial = p.sink().revision();
        feed_str(&mut p, "\x1b[2;3H");
        let moved = p.sink().revision();
        assert_ne!(moved, initial, "a real cursor move must repaint");
        feed_str(&mut p, "\x1b[2;3H");
        assert_eq!(
            p.sink().revision(),
            moved,
            "repeating the same cursor position is a presentation no-op"
        );

        feed_str(&mut p, "\x1b[2 q");
        let styled = p.sink().revision();
        assert_ne!(styled, moved, "a cursor-style change must repaint");
        feed_str(&mut p, "\x1b[2 q");
        assert_eq!(p.sink().revision(), styled);

        feed_str(&mut p, "\x1b[?25l");
        let hidden = p.sink().revision();
        assert_ne!(hidden, styled, "cursor visibility is presentation state");
        feed_str(&mut p, "\x1b[?25l");
        assert_eq!(p.sink().revision(), hidden);

        feed_str(&mut p, "\x1b[4;8H\x1b[6 q");
        assert_eq!(
            p.sink().revision(),
            hidden,
            "moving or restyling a hidden cursor must stay presentation-silent"
        );
        feed_str(&mut p, "\x1b[?25h");
        let shown = p.sink().revision();
        assert_ne!(
            shown, hidden,
            "showing the cursor publishes its final state"
        );

        feed_str(&mut p, "\x1b[?2026h");
        let synchronized = p.sink().revision();
        assert_ne!(
            synchronized, shown,
            "synchronized output suppresses the effective rendered cursor"
        );
        feed_str(&mut p, "\x1b[?2026h");
        assert_eq!(p.sink().revision(), synchronized);
        feed_str(&mut p, "\x1b[?2026l");
        let released = p.sink().revision();
        assert_ne!(
            released, synchronized,
            "releasing synchronized output restores the effective cursor"
        );
        feed_str(&mut p, "\x1b[?2026l");
        assert_eq!(p.sink().revision(), released);

        feed_str(&mut p, "X");
        let printed = p.sink().revision();
        assert_ne!(printed, released, "grid writes must repaint");
        feed_str(&mut p, "\x1b[2K");
        let erased = p.sink().revision();
        assert_ne!(erased, printed, "grid erases must repaint");

        feed_str(&mut p, "\x1b[?1049h");
        let alternate = p.sink().revision();
        assert_ne!(alternate, erased, "active-screen switches must repaint");
        feed_str(&mut p, "\x1b[?1049h");
        assert_eq!(
            p.sink().revision(),
            alternate,
            "re-entering the active alternate screen is a no-op"
        );

        feed_str(&mut p, "\x1bc");
        assert_ne!(
            p.sink().revision(),
            alternate,
            "RIS must publish the reset grid and cursor"
        );
    }

    #[test]
    fn title_spinner_phase_updates_raw_title_without_repaint_revision() {
        let mut p = driver(40, 2);

        let initial = p.sink().revision();
        feed_str(&mut p, "\x1b]0;⠋ Working | project\x07");
        let running = p.sink().revision();
        let running_key = p.sink().title_repaint_key().to_owned();
        assert_ne!(running, initial, "first semantic title must repaint");

        feed_str(&mut p, "\x1b]0;⠙ Working | project\x07");
        assert_eq!(p.sink().title(), "⠙ Working | project");
        assert_eq!(p.sink().title_repaint_key(), running_key);
        assert_eq!(
            p.sink().revision(),
            running,
            "Codex spinner phase alone must not repaint"
        );

        feed_str(&mut p, "\x1b]0;✶ Working | project\x07");
        assert_eq!(p.sink().title(), "✶ Working | project");
        assert_eq!(p.sink().title_repaint_key(), running_key);
        assert_eq!(
            p.sink().revision(),
            running,
            "Claude/Codex spinner families share Running semantics"
        );
    }

    #[test]
    fn spinner_shaped_glyph_inside_ordinary_title_is_not_suppressed() {
        let mut p = driver(40, 2);
        feed_str(&mut p, "\x1b]0;build ✱ docs\x07");
        let first = p.sink().revision();

        feed_str(&mut p, "\x1b]0;build ✽ docs\x07");
        assert_ne!(
            p.sink().revision(),
            first,
            "ordinary title content must not be treated as an agent spinner"
        );
    }

    #[test]
    fn waiting_blink_is_stable_but_real_title_text_changes_revision() {
        let mut p = driver(40, 2);
        feed_str(&mut p, "\x1b]0;[ ! ] Action Required | project-a\x07");
        let waiting = p.sink().revision();

        feed_str(&mut p, "\x1b]0;[ . ] Action Required | project-a\x07");
        assert_eq!(p.sink().revision(), waiting);
        assert_eq!(p.sink().title(), "[ . ] Action Required | project-a");

        feed_str(&mut p, "\x1b]0;[ . ] Action Required | project-b\x07");
        assert_ne!(
            p.sink().revision(),
            waiting,
            "ordinary title text still drives tab/chrome updates"
        );
    }

    #[test]
    fn waiting_phrase_inside_ordinary_title_is_not_suppressed() {
        let mut p = driver(48, 2);
        feed_str(&mut p, "\x1b]0;docs [ . ] Action Required\x07");
        let first = p.sink().revision();

        feed_str(&mut p, "\x1b]0;docs [ ! ] Action Required\x07");
        assert_ne!(
            p.sink().revision(),
            first,
            "ordinary title punctuation must remain visible content"
        );
    }

    #[test]
    fn row_lead_fg_returns_first_glyph_color_skipping_blanks() {
        let mut p = driver(40, 2);
        // Row 0: two leading spaces, then a coral glyph (truecolor), then plain.
        feed_str(&mut p, "  \x1b[38;2;217;119;87m* \x1b[0mMoseying\r\n");
        let sb = p.sink();
        // The leading spaces are skipped; the first printable cell is the
        // coloured spinner glyph.
        assert_eq!(sb.row_lead_fg(0), Some(Color::Rgb(217, 119, 87)));
        // A blank row yields None.
        assert_eq!(sb.row_lead_fg(1), None);
        // Out-of-range row yields None, not a panic.
        assert_eq!(sb.row_lead_fg(99), None);
    }

    #[test]
    fn cr_lf_advances_row_and_resets_column() {
        let mut p = driver(10, 3);
        feed_str(&mut p, "a\r\nb");
        let sb = p.sink();
        assert_eq!(sb.cursor_row(), 1);
        assert_eq!(sb.cursor_col(), 1);
        assert_eq!(sb.row_text(0), "a");
        assert_eq!(sb.row_text(1), "b");
    }

    #[test]
    fn auto_wrap_at_column_limit_moves_to_next_row() {
        let mut p = driver(3, 3);
        feed_str(&mut p, "abcd");
        let sb = p.sink();
        assert_eq!(sb.row_text(0), "abc");
        assert_eq!(sb.row_text(1), "d");
        assert_eq!(sb.cursor_row(), 1);
        assert_eq!(sb.cursor_col(), 1);
    }

    #[test]
    fn lf_at_bottom_row_scrolls_up() {
        let mut p = driver(5, 2);
        feed_str(&mut p, "line1\r\nline2\r\nline3");
        let sb = p.sink();
        assert_eq!(sb.row_text(0), "line2");
        assert_eq!(sb.row_text(1), "line3");
        assert_eq!(sb.cursor_row(), 1);
    }

    #[test]
    fn backspace_moves_cursor_left() {
        let mut p = driver(10, 1);
        feed_str(&mut p, "abc\x08");
        let sb = p.sink();
        assert_eq!(sb.cursor_col(), 2);
        assert_eq!(sb.row_text(0), "abc");
    }

    #[test]
    fn tab_advances_to_next_multiple_of_8() {
        let mut p = driver(20, 1);
        feed_str(&mut p, "ab\tX");
        let sb = p.sink();
        assert_eq!(sb.cursor_col(), 9);
        assert_eq!(sb.cell(0, 8).ch, 'X');
    }

    #[test]
    fn resize_preserves_overlapping_content_and_clamps_cursor() {
        // Three unwrapped lines on a 5×3 grid; resize to 3×2.
        // Each line reflows: "AAAAA" → "AAA" (wrapped) + "AA" (final),
        // same for BBBBB and CCCCC. The most recent content stays on the
        // live screen (last two rows) and the rest goes to scrollback.
        let mut p = driver(5, 3);
        feed_str(&mut p, "AAAAA\r\nBBBBB\r\nCCCCC");
        assert_eq!(p.sink().cursor_row(), 2);
        p.sink_mut().resize(ScreenSize { cols: 3, rows: 2 });
        let sb = p.sink();
        // Live screen should show the tail of "CCCCC" reflow.
        assert_eq!(sb.row_text(0), "CCC");
        assert_eq!(sb.row_text(1), "CC");
        // Earlier reflowed rows ("AAA"/"AA"/"BBB"/"BB") landed in scrollback.
        assert!(sb.scrollback_rows() >= 4);
        // Cursor was at row 2 col 4 (end of "CCCCC") before resize; after
        // reflow it should be on the "CC" row (live row 1).
        assert_eq!(sb.cursor_row(), 1);
        assert!(sb.cursor_col() <= 2);
    }

    #[test]
    fn resize_narrower_rewraps_unwrapped_scrollback_line() {
        // 8 cols × 2 rows: print "hello" then enough newlines to push it
        // into scrollback. "hello" stays on a single non-wrapped row.
        let mut p = driver(8, 2);
        feed_str(&mut p, "hello\r\n\r\n\r\n");
        assert!(p.sink().scrollback_rows() >= 1);

        // Resize narrower (3 cols). The "hello" line should reflow into
        // two rows: "hel" (wrapped) and "lo" (not wrapped).
        p.sink_mut().resize(ScreenSize { cols: 3, rows: 2 });

        let sb = p.sink();
        // Find the "hel" row in scrollback.
        let mut found_hel = false;
        let mut found_lo = false;
        for i in 0..sb.scrollback_rows() {
            let row = sb.scrollback_row(i);
            let text: String = row.iter().take(3).map(|c| c.ch).collect();
            if text == "hel" && sb.scrollback_row_wrapped(i) {
                found_hel = true;
            }
            if text.starts_with("lo") {
                found_lo = true;
            }
        }
        assert!(
            found_hel,
            "narrowed scrollback should contain a wrapped 'hel' row"
        );
        assert!(
            found_lo,
            "narrowed scrollback should contain the 'lo' continuation"
        );
    }

    #[test]
    fn resize_wider_joins_wrapped_scrollback_line() {
        // 3 cols × 2 rows: print "hello" — wraps to "hel" + "lo", then
        // newlines to push both rows into scrollback.
        let mut p = driver(3, 2);
        feed_str(&mut p, "hello\r\n\r\n\r\n");
        assert!(p.sink().scrollback_rows() >= 2);

        // Resize wider (8 cols). "hel" + "lo" should join back into "hello".
        p.sink_mut().resize(ScreenSize { cols: 8, rows: 2 });

        let sb = p.sink();
        let mut found_hello = false;
        for i in 0..sb.scrollback_rows() {
            let row = sb.scrollback_row(i);
            let text: String = row.iter().take(5).map(|c| c.ch).collect();
            if text == "hello" && !sb.scrollback_row_wrapped(i) {
                found_hello = true;
            }
        }
        assert!(
            found_hello,
            "widened scrollback should rejoin 'hello' onto one row"
        );
    }

    /// Reproduces the reported zoom bug: an inline TUI (Claude Code / Ink,
    /// ADR-0015) repaints the primary screen in place via `eraseLines(n)`,
    /// where `n` is the row count it computed at the PREVIOUS width. When the
    /// terminal reflows the live grid on a cols-changing resize, the frame now
    /// occupies a different row count, the erase clears the wrong number of
    /// rows, and the leftover frame-top is stranded in scrollback — one extra
    /// banner per zoom. With `app_managed_screen` set, the live grid is NOT
    /// reflowed, so the erase stays in sync and nothing is stranded.
    fn run_ink_zoom_repro(app_managed: bool) -> usize {
        // 30 chars: one row at 40 cols, two rows at 20/24 cols. Kept short so
        // the frame (banner + BODY) always fits the grid, isolating the
        // wrap-count mismatch that is the actual bug from incidental overflow.
        const BANNER: &str = "BANNER-Claude-Code-v2.1.196xxx";
        const BODY: u16 = 2;

        let blen = u16::try_from(BANNER.len()).unwrap_or(u16::MAX);
        let banner_rows = |cols: u16| blen.div_ceil(cols) + BODY;
        let erase_lines = |p: &mut VtParser<ScreenBuffer>, n: u16| {
            feed_str(p, "\x1b[2K");
            for _ in 1..n {
                feed_str(p, "\x1b[1A\x1b[2K");
            }
            feed_str(p, "\r");
        };
        let draw = |p: &mut VtParser<ScreenBuffer>| {
            feed_str(p, BANNER);
            for r in 0..BODY {
                feed_str(p, &format!("\r\nbody{r}"));
            }
        };
        let banner_count = |sb: &ScreenBuffer| -> usize {
            let mut n = 0;
            for i in 0..sb.scrollback_rows() {
                let t: String = sb.scrollback_row(i).iter().map(|c| c.ch).collect();
                if t.starts_with("BANNER") {
                    n += 1;
                }
            }
            for r in 0..sb.size().rows {
                let t: String = (0..sb.size().cols).map(|c| sb.cell(r, c).ch).collect();
                if t.starts_with("BANNER") {
                    n += 1;
                }
            }
            n
        };

        let mut cols: u16 = 40;
        let mut p = driver(cols, 8);
        p.sink_mut().set_app_managed_screen(app_managed);
        draw(&mut p);
        let mut prev = banner_rows(cols);

        // User zooms in/out a handful of times; real zoom changes both axes.
        // Cols vary so the banner's wrap count changes (1 row @40, 2 @20/24);
        // rows stay >= 6 so the <=4-row frame always fits.
        for (nc, nr) in [(20, 6), (40, 8), (24, 7), (40, 8), (20, 6), (40, 8)] {
            p.sink_mut().resize(ScreenSize { cols: nc, rows: nr });
            cols = nc;
            erase_lines(&mut p, prev.min(nr)); // Ink erases its stale count.
            draw(&mut p);
            prev = banner_rows(cols);
        }
        banner_count(p.sink())
    }

    #[test]
    fn app_managed_zoom_does_not_strand_inline_tui_frame() {
        // The fix: with the app managing its own screen, the banner appears
        // exactly once (the live frame). No stranded copies in scrollback.
        assert_eq!(run_ink_zoom_repro(true), 1);
    }

    #[test]
    fn unmanaged_zoom_strands_frames_documenting_the_bug() {
        // Without the flag (the old/shell path), reflowing the live grid out
        // from under Ink's stale-count erase duplicates the banner. This
        // documents WHY agent sessions need `app_managed_screen`.
        assert!(
            run_ink_zoom_repro(false) > 1,
            "expected duplication without app_managed_screen"
        );
    }

    #[test]
    fn app_managed_resize_keeps_live_frame_off_scrollback() {
        // A frame that fits on the live grid must NOT spill into scrollback on
        // a cols-changing resize when the app manages its own screen — the app
        // owns and repaints the live grid.
        let mut p = driver(20, 6);
        p.sink_mut().set_app_managed_screen(true);
        feed_str(&mut p, "HEADER\r\nrow1\r\nrow2"); // 3 short rows, no wrap
        assert_eq!(p.sink().scrollback_rows(), 0);
        p.sink_mut().resize(ScreenSize { cols: 12, rows: 4 });
        assert_eq!(
            p.sink().scrollback_rows(),
            0,
            "live frame must not be pushed to scrollback under app_managed_screen"
        );
        // The header is still on the live grid (truncated/padded in place).
        assert_eq!(&p.sink().row_text(0)[..6], "HEADER");
    }

    #[test]
    fn app_managed_resize_still_rewraps_committed_scrollback() {
        // Committed history must still rewrap so copy/find stay correct — only
        // the LIVE grid is exempt. Print "hello" then push it into scrollback,
        // then narrow under app_managed_screen.
        let mut p = driver(8, 2);
        p.sink_mut().set_app_managed_screen(true);
        feed_str(&mut p, "hello\r\n\r\n\r\n");
        assert!(p.sink().scrollback_rows() >= 1);
        p.sink_mut().resize(ScreenSize { cols: 3, rows: 2 });
        let sb = p.sink();
        let mut found_hel = false;
        let mut found_lo = false;
        for i in 0..sb.scrollback_rows() {
            let row = sb.scrollback_row(i);
            // Every reflowed scrollback row has the new width.
            assert_eq!(row.len(), 3, "scrollback row {i} not rewrapped to 3 cols");
            let text: String = row.iter().map(|c| c.ch).collect();
            if text.starts_with("hel") && sb.scrollback_row_wrapped(i) {
                found_hel = true;
            }
            if text.starts_with("lo") {
                found_lo = true;
            }
        }
        assert!(
            found_hel && found_lo,
            "scrollback 'hello' must rewrap to 'hel'+'lo'"
        );
    }

    #[test]
    fn app_managed_resize_keeps_scrolled_view_on_the_same_logical_content() {
        fn compact(text: &str) -> CompactRow {
            let cells = text
                .chars()
                .map(|ch| Cell {
                    ch,
                    ..Cell::default()
                })
                .collect::<Vec<_>>();
            assert_eq!(cells.len(), 6);
            CompactRow::from_cells(cells)
        }

        let mut screen = ScreenBuffer::new(ScreenSize { cols: 6, rows: 3 });
        screen.set_app_managed_screen(true);
        // Three logical lines: A occupies 3 old rows, B and C occupy 2 each.
        // The viewport starts on A's second row ("GHIJKL"). Narrowing to
        // four columns adds physical rows after A; preserving only the old
        // scroll_back=6 would jump the top into B.
        screen.scrollback = [
            "ABCDEF", "GHIJKL", "MNOPQR", "STUVWX", "YZ1234", "567890", "abcdef",
        ]
        .into_iter()
        .map(compact)
        .collect();
        screen.wrapped_scrollback = [true, true, false, true, false, true, false].into();

        let narrowed = screen.resize_preserving_scrollback_view(
            ScreenSize { cols: 4, rows: 3 },
            ScrollbackViewportAnchor::new(6),
        );
        assert_eq!(narrowed.scroll_back(), 10);
        let narrowed_top = screen.scrollback_rows() - narrowed.scroll_back() as usize;
        let narrowed_text: String = screen
            .scrollback_row(narrowed_top)
            .iter()
            .map(|cell| cell.ch)
            .collect();
        assert_eq!(narrowed_text, "EFGH");

        // The hidden two-cell bias retains the original logical offset.
        // Widening again must round-trip to the exact old top row instead of
        // progressively drifting toward the start of A.
        let widened =
            screen.resize_preserving_scrollback_view(ScreenSize { cols: 6, rows: 3 }, narrowed);
        assert_eq!(widened.scroll_back(), 6);
        let widened_top = screen.scrollback_rows() - widened.scroll_back() as usize;
        let widened_text: String = screen
            .scrollback_row(widened_top)
            .iter()
            .map(|cell| cell.ch)
            .collect();
        assert_eq!(widened_text, "GHIJKL");
    }

    #[test]
    fn app_managed_resize_keeps_relative_view_when_reflow_evicts_anchor() {
        fn compact(text: &str, cols: usize) -> CompactRow {
            let mut cells: Vec<Cell> = text
                .chars()
                .map(|ch| Cell {
                    ch,
                    ..Cell::default()
                })
                .collect();
            cells.resize(cols, Cell::default());
            CompactRow::from_cells(cells)
        }

        let mut screen = ScreenBuffer::new(ScreenSize {
            cols: 120,
            rows: 24,
        });
        screen.set_app_managed_screen(true);
        screen.scrollback_capacity = 10_000;
        // Each logical line occupies two rows at 120 columns but five rows at
        // 40 columns. Narrowing therefore evicts the oldest half of history.
        for line in 0usize..5_000 {
            let text: String = (0usize..180)
                .map(|offset| {
                    char::from(b'a' + u8::try_from((line + offset) % 26).unwrap_or_default())
                })
                .collect();
            screen.scrollback.push_back(compact(&text[..120], 120));
            screen.wrapped_scrollback.push_back(true);
            screen.scrollback.push_back(compact(&text[120..], 120));
            screen.wrapped_scrollback.push_back(false);
        }
        assert_eq!(screen.scrollback_rows(), 10_000);

        let viewport = screen.resize_preserving_scrollback_view(
            ScreenSize { cols: 40, rows: 24 },
            ScrollbackViewportAnchor::new(4_980),
        );

        assert_eq!(screen.scrollback_rows(), 10_000);
        assert_eq!(
            viewport.scroll_back(),
            4_980,
            "an evicted mid-history anchor must not jump to the oldest row"
        );
    }

    #[test]
    fn app_managed_resize_keeps_oldest_view_at_oldest_row_after_eviction() {
        fn compact(text: &str) -> CompactRow {
            CompactRow::from_cells(
                text.chars()
                    .map(|ch| Cell {
                        ch,
                        ..Cell::default()
                    })
                    .collect(),
            )
        }

        let mut screen = ScreenBuffer::new(ScreenSize { cols: 6, rows: 3 });
        screen.set_app_managed_screen(true);
        screen.scrollback_capacity = 10;
        for _ in 0..10 {
            screen.scrollback.push_back(compact("abcdef"));
            screen.wrapped_scrollback.push_back(false);
        }

        let viewport = screen.resize_preserving_scrollback_view(
            ScreenSize { cols: 3, rows: 3 },
            ScrollbackViewportAnchor::new(10),
        );

        assert_eq!(screen.scrollback_rows(), 10);
        assert_eq!(viewport.scroll_back(), 10);
    }

    #[test]
    fn csi_h_moves_cursor() {
        // CSI 3;4H — 1-based, so row=2 col=3 in 0-based.
        let mut p = driver(10, 5);
        feed_str(&mut p, "\x1b[3;4H");
        let sb = p.sink();
        assert_eq!(sb.cursor_row(), 2);
        assert_eq!(sb.cursor_col(), 3);
        // CSI H with no params homes the cursor.
        feed_str(&mut p, "\x1b[H");
        let sb = p.sink();
        assert_eq!(sb.cursor_row(), 0);
        assert_eq!(sb.cursor_col(), 0);
    }

    #[test]
    fn csi_abcd_move_cursor() {
        let mut p = driver(10, 5);
        // Position at (2, 4) via CUP, then walk in a + pattern.
        feed_str(&mut p, "\x1b[3;5H");
        feed_str(&mut p, "\x1b[A"); // up 1 → (1, 4)
        assert_eq!(p.sink().cursor_row(), 1);
        assert_eq!(p.sink().cursor_col(), 4);
        feed_str(&mut p, "\x1b[2B"); // down 2 → (3, 4)
        assert_eq!(p.sink().cursor_row(), 3);
        feed_str(&mut p, "\x1b[3D"); // left 3 → (3, 1)
        assert_eq!(p.sink().cursor_col(), 1);
        feed_str(&mut p, "\x1b[2C"); // right 2 → (3, 3)
        assert_eq!(p.sink().cursor_col(), 3);
    }

    #[test]
    fn csi_keyboard_protocol_u_does_not_restore_cursor() {
        let mut p = driver(10, 5);
        feed_str(&mut p, "\x1b[3;5H");

        // Kitty keyboard protocol / terminal capability probes use private
        // CSI forms such as CSI < u and CSI > Ps u. They are not ANSI RCP.
        feed_str(&mut p, "\x1b[<u\x1b[>1u");

        let sb = p.sink();
        assert_eq!(sb.cursor_row(), 2);
        assert_eq!(sb.cursor_col(), 4);
    }

    #[test]
    fn csi_private_m_does_not_apply_sgr() {
        let mut p = driver(10, 1);

        // CSI > 4;2 m belongs to a private keyboard protocol family, not SGR.
        feed_str(&mut p, "\x1b[>4;2mX");

        let cell = p.sink().cell(0, 0);
        assert_eq!(cell.ch, 'X');
        assert_eq!(cell.attr, Attr::default());
    }

    #[test]
    fn csi_2j_clears_screen() {
        let mut p = driver(5, 2);
        feed_str(&mut p, "abcde\r\nfghij");
        feed_str(&mut p, "\x1b[2J");
        let sb = p.sink();
        assert_eq!(sb.row_text(0), "");
        assert_eq!(sb.row_text(1), "");
    }

    #[test]
    fn csi_k_erases_to_eol() {
        let mut p = driver(10, 1);
        feed_str(&mut p, "abcdefghij");
        feed_str(&mut p, "\x1b[5G"); // CHA → col 4 (1-based 5).
        feed_str(&mut p, "\x1b[K"); // EL 0 (default) erases cursor → end.
        let sb = p.sink();
        // First 4 chars survive, the rest become blanks (which row_text trims).
        assert_eq!(sb.row_text(0), "abcd");
    }

    #[test]
    fn decset_25_toggles_cursor_visibility() {
        let mut p = driver(5, 1);
        assert!(p.sink().cursor_visible());
        feed_str(&mut p, "\x1b[?25l"); // hide
        assert!(!p.sink().cursor_visible());
        feed_str(&mut p, "\x1b[?25h"); // show
        assert!(p.sink().cursor_visible());
    }

    #[test]
    fn decset_multi_param_sets_all_modes() {
        let mut p = driver(10, 5);
        feed_str(&mut p, "\x1b[?25l");
        assert!(!p.sink().cursor_visible());
        assert!(!p.sink().modes().bracketed_paste);
        // Multi-param: set cursor visible AND bracketed paste in one sequence.
        feed_str(&mut p, "\x1b[?25;2004h");
        assert!(p.sink().cursor_visible());
        assert!(p.sink().modes().bracketed_paste);
        // Multi-param reset.
        feed_str(&mut p, "\x1b[?25;2004l");
        assert!(!p.sink().cursor_visible());
        assert!(!p.sink().modes().bracketed_paste);
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn dsr_6_reports_cursor_position() {
        use std::sync::{Arc, Mutex};
        let mut p = driver(10, 5);
        let captured: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
        let cap2 = captured.clone();
        #[allow(clippy::redundant_clone)]
        p.sink_mut()
            .set_reply_writer(move |s| cap2.lock().unwrap().push_str(s));
        feed_str(&mut p, "\x1b[3;5H"); // cursor → row=2 col=4 (0-based)
        feed_str(&mut p, "\x1b[6n");
        let reply = captured.lock().unwrap().clone();
        assert_eq!(reply, "\x1b[3;5R"); // 1-based echo
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn primary_da_replies_with_vt102_identifier() {
        use std::sync::{Arc, Mutex};
        let mut p = driver(10, 5);
        let captured: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
        let cap2 = captured.clone();
        #[allow(clippy::redundant_clone)]
        p.sink_mut()
            .set_reply_writer(move |s| cap2.lock().unwrap().push_str(s));
        feed_str(&mut p, "\x1b[c");
        let reply = captured.lock().unwrap().clone();
        assert_eq!(reply, "\x1b[?6c");
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn secondary_da_replies_with_terminal_identity() {
        use std::sync::{Arc, Mutex};
        let mut p = driver(10, 5);
        let captured: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
        let cap2 = captured.clone();
        #[allow(clippy::redundant_clone)]
        p.sink_mut()
            .set_reply_writer(move |s| cap2.lock().unwrap().push_str(s));
        feed_str(&mut p, "\x1b[>c");
        let reply = captured.lock().unwrap().clone();
        assert_eq!(reply, "\x1b[>0;0;0c");
    }

    #[test]
    fn decscusr_sets_cursor_style() {
        let mut p = driver(5, 1);
        assert_eq!(p.sink().cursor_style(), CursorStyle::BlinkingBar);
        feed_str(&mut p, "\x1b[1 q"); // BlinkingBlock
        assert_eq!(p.sink().cursor_style(), CursorStyle::BlinkingBlock);
        feed_str(&mut p, "\x1b[2 q"); // SteadyBlock
        assert_eq!(p.sink().cursor_style(), CursorStyle::SteadyBlock);
        feed_str(&mut p, "\x1b[5 q"); // BlinkingBar
        assert_eq!(p.sink().cursor_style(), CursorStyle::BlinkingBar);
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn csi_18t_reports_text_area_size() {
        use std::sync::{Arc, Mutex};
        let mut p = driver(80, 24);
        let captured: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
        let cap2 = captured.clone();
        #[allow(clippy::redundant_clone)]
        p.sink_mut()
            .set_reply_writer(move |s| cap2.lock().unwrap().push_str(s));
        feed_str(&mut p, "\x1b[18t");
        let reply = captured.lock().unwrap().clone();
        assert_eq!(reply, "\x1b[8;24;80t");
    }

    #[test]
    fn hts_and_tbc_combined() {
        let mut p = driver(20, 1);
        feed_str(&mut p, "\x1b[3g"); // TBC 3: clear all stops
        feed_str(&mut p, "\x1b[5G"); // CHA → col 4 (1-based 5)
        feed_str(&mut p, "\x1bH"); // HTS at col 4
        feed_str(&mut p, "\x1b[1G"); // CHA → col 0
        feed_str(&mut p, "\t"); // HT walks to next stop = col 4
        assert_eq!(p.sink().cursor_col(), 4);
        feed_str(&mut p, "\t"); // HT after col 4 with no further stops = end-of-row
        assert_eq!(p.sink().cursor_col(), 19);
    }

    #[test]
    fn rep_repeats_last_printed_character_and_is_noop_before_print() {
        let mut p = driver(10, 1);
        // No print yet — REP is a no-op.
        feed_str(&mut p, "\x1b[3b");
        assert_eq!(p.sink().cursor_col(), 0);
        assert_eq!(p.sink().row_text(0), "");
        // Print one char, then REP 3 — should land 4 of them total.
        feed_str(&mut p, "x\x1b[3b");
        assert_eq!(p.sink().row_text(0), "xxxx");
    }

    #[test]
    fn sgr_bold_fg_retained() {
        let mut p = driver(10, 1);
        feed_str(&mut p, "\x1b[1;31mX\x1b[0mY");
        let sb = p.sink();
        let x = sb.cell(0, 0);
        let y = sb.cell(0, 1);
        assert_eq!(x.ch, 'X');
        assert!(x.attr.flags & attr_flag::BOLD != 0);
        assert_eq!(x.attr.fg, Color::Palette(1));
        assert_eq!(y.ch, 'Y');
        assert_eq!(y.attr.flags, 0);
        assert_eq!(y.attr.fg, Color::default());
    }

    #[test]
    fn sgr_38_5_palette_fg() {
        let mut p = driver(3, 1);
        feed_str(&mut p, "\x1b[38;5;202mO");
        assert_eq!(p.sink().cell(0, 0).attr.fg, Color::Palette(202));
    }

    #[test]
    fn sgr_38_2_truecolor_fg_and_48_2_bg() {
        let mut p = driver(3, 1);
        feed_str(&mut p, "\x1b[38;2;10;20;30;48;2;200;100;50mZ");
        let c = p.sink().cell(0, 0);
        assert_eq!(c.attr.fg, Color::Rgb(10, 20, 30));
        assert_eq!(c.attr.bg, Color::Rgb(200, 100, 50));
    }

    #[test]
    fn sgr_3_4_9_set_italic_underline_strikethrough() {
        let mut p = driver(3, 1);
        feed_str(&mut p, "\x1b[3;4;9mA");
        let f = p.sink().cell(0, 0).attr.flags;
        assert!(f & attr_flag::ITALIC != 0);
        assert!(f & attr_flag::UNDERLINE != 0);
        assert!(f & attr_flag::STRIKETHROUGH != 0);
    }

    #[test]
    fn decsc_decrc_save_and_restore_cursor_and_attr() {
        let mut p = driver(10, 3);
        feed_str(&mut p, "\x1b[2;3H"); // CUP → (1, 2) 0-based
        feed_str(&mut p, "\x1b[1;31m"); // bold + red fg
        feed_str(&mut p, "\x1b7"); // DECSC
        feed_str(&mut p, "\x1b[0m"); // reset attrs
        feed_str(&mut p, "\x1b[1;1H"); // CUP → home
        feed_str(&mut p, "\x1b8"); // DECRC
        {
            let sb = p.sink();
            assert_eq!(sb.cursor_row(), 1);
            assert_eq!(sb.cursor_col(), 2);
        }
        // Print after restore should land with the restored attr.
        feed_str(&mut p, "X");
        let cell = p.sink().cell(1, 2);
        assert_eq!(cell.ch, 'X');
        assert!(cell.attr.flags & attr_flag::BOLD != 0);
        assert_eq!(cell.attr.fg, Color::Palette(1));
    }

    #[test]
    fn decstbm_limits_lf_scroll_to_region() {
        let mut p = driver(5, 5);
        feed_str(&mut p, "row0\r\nrow1\r\nrow2\r\nrow3\r\nrow4");
        feed_str(&mut p, "\x1b[3;4r"); // DECSTBM rows 3..=4 (1-based) → margins 2..=3
        {
            let sb = p.sink();
            assert_eq!(sb.scroll_top(), 2);
            assert_eq!(sb.scroll_bottom(), 3);
            assert_eq!(sb.cursor_row(), 0); // home is absolute (0,0) without DECOM
        }
        feed_str(&mut p, "\x1b[4;1H"); // CUP → row 3 col 0 (region bottom)
        feed_str(&mut p, "\nnew3"); // LF at region bottom scrolls region only
        let sb = p.sink();
        assert_eq!(sb.row_text(0), "row0");
        assert_eq!(sb.row_text(1), "row1");
        assert_eq!(sb.row_text(2), "row3");
        assert_eq!(sb.row_text(3), "new3");
        assert_eq!(sb.row_text(4), "row4");
    }

    #[test]
    fn alt_screen_1049_separate_then_restored() {
        let mut p = driver(10, 3);
        feed_str(&mut p, "hello");
        {
            let sb = p.sink();
            assert!(!sb.on_alt_screen());
            assert_eq!(sb.row_text(0), "hello");
        }
        feed_str(&mut p, "\x1b[?1049h");
        {
            let sb = p.sink();
            assert!(sb.on_alt_screen());
            assert!(sb.row_text(0).is_empty()); // alt starts blank
        }
        feed_str(&mut p, "alt");
        assert_eq!(p.sink().row_text(0), "alt");
        feed_str(&mut p, "\x1b[?1049l");
        let sb = p.sink();
        assert!(!sb.on_alt_screen());
        assert_eq!(sb.row_text(0), "hello");
    }

    #[test]
    fn input_and_wrapping_modes_toggle() {
        let mut p = driver(10, 2);
        {
            let m = p.sink().modes();
            assert!(!m.cursor_keys_application);
            assert!(m.auto_wrap);
            assert!(!m.bracketed_paste);
            assert!(!m.win32_input_mode);
        }
        feed_str(&mut p, "\x1b[?1h\x1b[?2004h\x1b[?7l\x1b[?9001h");
        {
            let m = p.sink().modes();
            assert!(m.cursor_keys_application);
            assert!(m.bracketed_paste);
            assert!(!m.auto_wrap);
            assert!(m.win32_input_mode);
        }
        feed_str(&mut p, "\x1b[?1l\x1b[?2004l\x1b[?7h\x1b[?9001l");
        let m = p.sink().modes();
        assert!(!m.cursor_keys_application);
        assert!(!m.bracketed_paste);
        assert!(m.auto_wrap);
        assert!(!m.win32_input_mode);
    }

    #[test]
    fn decawm_off_pins_writes_at_last_column() {
        let mut p = driver(3, 2);
        feed_str(&mut p, "\x1b[?7l"); // disable auto-wrap
        feed_str(&mut p, "abcdef"); // first 3 land; subsequent overwrite col-2
        let sb = p.sink();
        assert_eq!(sb.row_text(0), "abf");
        assert_eq!(sb.cursor_row(), 0);
        assert_eq!(sb.cursor_col(), 2);
        assert!(sb.row_text(1).is_empty());
    }

    #[test]
    fn decom_origin_cup_region_relative_and_clamped() {
        let mut p = driver(10, 6);
        feed_str(&mut p, "\x1b[3;5r"); // scrolling region rows 3..5 (0-based 2..4)
        feed_str(&mut p, "\x1b[?6h"); // DECOM on — homes cursor at region top
        {
            let sb = p.sink();
            assert_eq!(sb.cursor_row(), 2);
            assert_eq!(sb.cursor_col(), 0);
        }
        // CUP 1;1 in origin mode is region-top — row 2 absolute.
        feed_str(&mut p, "\x1b[1;1H");
        assert_eq!(p.sink().cursor_row(), 2);
        // CUP 2;3 → row 2+1 = 3, col 2.
        feed_str(&mut p, "\x1b[2;3H");
        {
            let sb = p.sink();
            assert_eq!(sb.cursor_row(), 3);
            assert_eq!(sb.cursor_col(), 2);
        }
        // CUP 99;1 clamps to region bottom (row 4 absolute), NOT screen bottom.
        feed_str(&mut p, "\x1b[99;1H");
        assert_eq!(p.sink().cursor_row(), 4);
        // Turning origin mode off also homes to (0,0); future CUPs are absolute.
        feed_str(&mut p, "\x1b[?6l");
        assert_eq!(p.sink().cursor_row(), 0);
        feed_str(&mut p, "\x1b[99;1H");
        assert_eq!(p.sink().cursor_row(), 5); // screen bottom
    }

    #[test]
    fn decset_1049_saves_cursor_clears_alt_restores_on_reset() {
        let mut p = driver(10, 3);
        feed_str(&mut p, "\x1b[2;5H"); // cursor → (1, 4) absolute
        {
            let sb = p.sink();
            assert_eq!(sb.cursor_row(), 1);
            assert_eq!(sb.cursor_col(), 4);
        }
        feed_str(&mut p, "\x1b[?1049h"); // enter alt: save, switch, clear
        assert!(p.sink().on_alt_screen());
        feed_str(&mut p, "\x1b[HXXX");
        assert_eq!(p.sink().row_text(0), "XXX");
        feed_str(&mut p, "\x1b[?1049l"); // leave alt: clear, switch, restore
        let sb = p.sink();
        assert!(!sb.on_alt_screen());
        assert_eq!(sb.cursor_row(), 1);
        assert_eq!(sb.cursor_col(), 4);
    }

    #[test]
    fn decset_1048_is_cursor_save_restore_only() {
        let mut p = driver(10, 3);
        feed_str(&mut p, "\x1b[2;5H\x1b[?1048h"); // save
        feed_str(&mut p, "\x1b[H"); // move to origin
        {
            let sb = p.sink();
            assert_eq!(sb.cursor_row(), 0);
            assert!(!sb.on_alt_screen()); // NEVER switches buffer
        }
        feed_str(&mut p, "\x1b[?1048l"); // restore
        let sb = p.sink();
        assert_eq!(sb.cursor_row(), 1);
        assert_eq!(sb.cursor_col(), 4);
        assert!(!sb.on_alt_screen());
    }

    #[test]
    fn il_dl_insert_and_delete_lines_within_region() {
        let mut p = driver(5, 4);
        feed_str(&mut p, "aaaa\r\nbbbb\r\ncccc\r\ndddd");
        feed_str(&mut p, "\x1b[2;1H"); // row 1 (0-based)
        feed_str(&mut p, "\x1b[L"); // IL 1 at row 1
        {
            let sb = p.sink();
            assert_eq!(sb.row_text(0), "aaaa");
            assert!(sb.row_text(1).is_empty());
            assert_eq!(sb.row_text(2), "bbbb");
            assert_eq!(sb.row_text(3), "cccc");
        }
        feed_str(&mut p, "\x1b[M"); // DL 1 at row 1
        let sb = p.sink();
        assert_eq!(sb.row_text(0), "aaaa");
        assert_eq!(sb.row_text(1), "bbbb");
        assert_eq!(sb.row_text(2), "cccc");
        assert!(sb.row_text(3).is_empty());
    }

    #[test]
    fn ich_dch_insert_and_delete_chars_on_current_row() {
        let mut p = driver(8, 1);
        feed_str(&mut p, "ABCDEFGH");
        feed_str(&mut p, "\x1b[1;3H"); // col 3 (0-based 2)
        feed_str(&mut p, "\x1b[2@"); // ICH 2 — insert 2 blanks at cursor
        assert_eq!(p.sink().row_text(0), "AB  CDEF");

        // Reset and test DCH on a fresh buffer.
        let mut p2 = driver(8, 1);
        feed_str(&mut p2, "ABCDEFGH");
        feed_str(&mut p2, "\x1b[1;3H");
        feed_str(&mut p2, "\x1b[2P"); // DCH 2
        assert_eq!(p2.sink().row_text(0), "ABEFGH");
    }

    #[test]
    fn ech_erases_chars_in_place_without_moving_cursor() {
        let mut p = driver(8, 1);
        feed_str(&mut p, "ABCDEFGH");
        feed_str(&mut p, "\x1b[1;3H");
        feed_str(&mut p, "\x1b[3X"); // ECH 3 — erase 3 cells starting at col 3
        let sb = p.sink();
        assert_eq!(sb.row_text(0), "AB   FGH");
        assert_eq!(sb.cursor_col(), 2);
    }

    #[test]
    fn ri_scrolls_region_down_when_at_top_margin() {
        let mut p = driver(5, 3);
        feed_str(&mut p, "one\r\ntwo\r\nthr");
        feed_str(&mut p, "\x1b[1;1H"); // home (row 0 = top margin)
        feed_str(&mut p, "\x1bM"); // RI — at top, scrolls region down
        let sb = p.sink();
        assert!(sb.row_text(0).is_empty());
        assert_eq!(sb.row_text(1), "one");
        assert_eq!(sb.row_text(2), "two");
    }

    #[test]
    fn su_sd_scroll_region() {
        // Safety net: SU (CSI S) and SD (CSI T) operate on the active region.
        let mut p = driver(5, 4);
        feed_str(&mut p, "aaaa\r\nbbbb\r\ncccc\r\ndddd");
        feed_str(&mut p, "\x1b[S"); // SU 1 — scroll up by 1
        {
            let sb = p.sink();
            assert_eq!(sb.row_text(0), "bbbb");
            assert_eq!(sb.row_text(1), "cccc");
            assert_eq!(sb.row_text(2), "dddd");
            assert!(sb.row_text(3).is_empty());
        }
        feed_str(&mut p, "\x1b[2T"); // SD 2 — scroll down by 2
        let sb = p.sink();
        assert!(sb.row_text(0).is_empty());
        assert!(sb.row_text(1).is_empty());
        assert_eq!(sb.row_text(2), "bbbb");
        assert_eq!(sb.row_text(3), "cccc");
    }

    #[test]
    fn dec_special_graphics_translates_box_corners() {
        let mut p = driver(6, 1);
        // ESC ( 0 — designate G0 to DEC Special Graphics.
        feed_str(&mut p, "\x1b(0lqqqk"); // ┌───┐
        {
            let sb = p.sink();
            assert_eq!(sb.cell(0, 0).ch, '┌');
            assert_eq!(sb.cell(0, 1).ch, '─');
            assert_eq!(sb.cell(0, 2).ch, '─');
            assert_eq!(sb.cell(0, 3).ch, '─');
            assert_eq!(sb.cell(0, 4).ch, '┐');
        }
        // Switch back to ASCII.
        feed_str(&mut p, "\x1b(BA");
        assert_eq!(p.sink().cell(0, 5).ch, 'A');
    }

    #[test]
    fn dec_charset_state_saved_and_restored_with_decsc_decrc() {
        let mut p = driver(8, 1);
        feed_str(&mut p, "\x1b(0"); // enter line-drawing
        feed_str(&mut p, "\x1b7"); // DECSC (saves charset too)
        feed_str(&mut p, "\x1b(B"); // back to ASCII
        feed_str(&mut p, "\x1b8"); // DECRC — restores line-drawing
        feed_str(&mut p, "q"); // q under G0=1 maps to ─
        assert_eq!(p.sink().cell(0, 0).ch, '─');
    }

    #[test]
    fn ris_resets_modes_style_title() {
        // RIS test simplified for T12 — hyperlinks (T13) and prompt_marks
        // (T14) reset paths are TODO-flagged in reset_to_initial_state.
        let mut p = driver(10, 3);
        feed_str(&mut p, "\x1b]0;Hello\x07");
        feed_str(&mut p, "\x1b[?1000h\x1b[?1004h\x1b[?2004h"); // mouse + focus + paste
        feed_str(&mut p, "\x1b[4 q"); // DECSCUSR steady underline
        {
            let sb = p.sink();
            assert_eq!(sb.title(), "Hello");
            assert!(sb.modes().mouse_normal);
            assert!(sb.modes().focus_events);
            assert!(sb.modes().bracketed_paste);
            assert_eq!(sb.cursor_style(), CursorStyle::SteadyUnder);
        }
        feed_str(&mut p, "\x1bc"); // RIS
        let sb = p.sink();
        assert!(sb.title().is_empty());
        assert!(!sb.modes().mouse_normal);
        assert!(!sb.modes().focus_events);
        assert!(!sb.modes().bracketed_paste);
        assert_eq!(sb.cursor_style(), CursorStyle::BlinkingBar);
    }

    #[test]
    fn osc52_decodes_base64_and_pushes_to_clipboard_writer() {
        use std::sync::{Arc, Mutex};
        let mut p = driver(10, 1);
        let pasted: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
        let cap = pasted.clone();
        #[allow(clippy::unwrap_used)]
        p.sink_mut()
            .set_clipboard_writer(move |s| cap.lock().unwrap().push_str(s));
        // "hello" → aGVsbG8=
        feed_str(&mut p, "\x1b]52;c;aGVsbG8=\x07");
        #[allow(clippy::unwrap_used)]
        let got = pasted.lock().unwrap().clone();
        assert_eq!(got, "hello");
    }

    #[test]
    fn osc52_read_request_replies_empty_never_leaks() {
        use std::sync::{Arc, Mutex};
        let mut p = driver(10, 1);
        let reply: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
        let cap_r = reply.clone();
        let pasted: Arc<Mutex<String>> = Arc::new(Mutex::new(String::from("should-not-be-sent")));
        let cap_p = pasted.clone();
        #[allow(clippy::unwrap_used)]
        p.sink_mut()
            .set_reply_writer(move |s| cap_r.lock().unwrap().push_str(s));
        #[allow(clippy::unwrap_used)]
        p.sink_mut().set_clipboard_writer(move |s| {
            *cap_p.lock().unwrap() = s.to_string();
        });
        feed_str(&mut p, "\x1b]52;c;?\x07");
        #[allow(clippy::unwrap_used)]
        let got_reply = reply.lock().unwrap().clone();
        assert_eq!(got_reply, "\x1b]52;;\x1b\\");
        // Clipboard writer was never called.
        #[allow(clippy::unwrap_used)]
        let got_pasted = pasted.lock().unwrap().clone();
        assert_eq!(got_pasted, "should-not-be-sent");
    }

    #[test]
    fn osc8_stamps_link_id_onto_printed_cells() {
        let mut p = driver(20, 1);
        feed_str(
            &mut p,
            "pre\x1b]8;;https://example.com\x07LINK\x1b]8;;\x07post",
        );
        let sb = p.sink();
        assert_eq!(sb.cell(0, 0).link_id, 0); // p
        assert_eq!(sb.cell(0, 2).link_id, 0); // e
        let link = sb.cell(0, 3).link_id;
        assert_ne!(link, 0);
        assert_eq!(sb.cell(0, 6).link_id, link); // K
        assert_eq!(sb.cell(0, 7).link_id, 0); // p (post)
        assert_eq!(sb.hyperlink_uri(link), "https://example.com");
    }

    #[test]
    fn osc8_with_id_populates_hyperlinks() {
        let mut p = driver(20, 1);
        feed_str(&mut p, "\x1b]8;id=x;https://a\x07A");
        let sb = p.sink();
        assert_eq!(sb.hyperlink_count(), 1);
        assert_eq!(sb.hyperlink_uri(1), "https://a");
    }

    #[test]
    fn osc8_id_dedups_same_uri_to_one_link_id() {
        let mut p = driver(20, 1);
        feed_str(&mut p, "\x1b]8;id=x;https://a\x07A\x1b]8;;\x07 ");
        feed_str(&mut p, "\x1b]8;id=x;https://a\x07B\x1b]8;;\x07");
        let sb = p.sink();
        let a = sb.cell(0, 0).link_id;
        let b = sb.cell(0, 2).link_id;
        assert_ne!(a, 0);
        assert_eq!(a, b);
        assert_eq!(sb.hyperlink_count(), 1);
    }

    #[test]
    fn osc8_unkeyed_links_are_bounded() {
        let mut sb = ScreenBuffer::new(ScreenSize { cols: 1, rows: 1 });
        for i in 0..5000 {
            sb.osc8_hyperlink(&format!(";https://example.com/{i}"));
        }

        assert_eq!(sb.hyperlink_count(), 4096);
        assert_eq!(sb.current_link_id, 0);
    }

    #[test]
    fn osc_color_queries_reply_with_the_configured_terminal_palette() {
        use std::sync::{Arc, Mutex};
        let mut p = driver(10, 1);
        let reply: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
        let cap = reply.clone();
        #[allow(clippy::unwrap_used)]
        p.sink_mut()
            .set_reply_writer(move |s| cap.lock().unwrap().push_str(s));
        let mut colors = TerminalColorPalette {
            foreground: [0x12, 0x34, 0x56],
            background: [0xfa, 0xfb, 0xfc],
            cursor: [0x00, 0x78, 0xd4],
            ..TerminalColorPalette::default()
        };
        colors.ansi[0] = [0x21, 0x43, 0x65];
        p.sink_mut().set_reported_colors(colors);

        feed_str(&mut p, "\x1b]10;?\x1b\\");
        #[allow(clippy::unwrap_used)]
        let got = reply.lock().unwrap().clone();
        assert_eq!(got, "\x1b]10;rgb:1212/3434/5656\x1b\\");
        #[allow(clippy::unwrap_used)]
        reply.lock().unwrap().clear();

        feed_str(&mut p, "\x1b]11;?\x07");
        #[allow(clippy::unwrap_used)]
        let got = reply.lock().unwrap().clone();
        assert_eq!(got, "\x1b]11;rgb:fafa/fbfb/fcfc\x1b\\");
        #[allow(clippy::unwrap_used)]
        reply.lock().unwrap().clear();

        feed_str(&mut p, "\x1b]12;?\x1b\\");
        #[allow(clippy::unwrap_used)]
        let got = reply.lock().unwrap().clone();
        assert_eq!(got, "\x1b]12;rgb:0000/7878/d4d4\x1b\\");
        #[allow(clippy::unwrap_used)]
        reply.lock().unwrap().clear();

        feed_str(&mut p, "\x1b]4;0;?\x1b\\");
        #[allow(clippy::unwrap_used)]
        let got = reply.lock().unwrap().clone();
        assert_eq!(got, "\x1b]4;0;rgb:2121/4343/6565\x1b\\");
    }

    #[test]
    fn osc4_palette_query_replies_with_xterm_rgb_spec() {
        use std::sync::{Arc, Mutex};
        let mut p = driver(10, 1);
        let reply: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
        let cap = reply.clone();
        #[allow(clippy::unwrap_used)]
        p.sink_mut()
            .set_reply_writer(move |s| cap.lock().unwrap().push_str(s));

        // Index 0 → (30, 30, 30) → 1e1e/1e1e/1e1e
        feed_str(&mut p, "\x1b]4;0;?\x1b\\");
        #[allow(clippy::unwrap_used)]
        let got = reply.lock().unwrap().clone();
        assert!(got.contains("\x1b]4;0;rgb:1e1e/1e1e/1e1e"), "got: {got:?}");

        // Cube colour — index 196 = (255, 0, 0).
        #[allow(clippy::unwrap_used)]
        reply.lock().unwrap().clear();
        feed_str(&mut p, "\x1b]4;196;?\x1b\\");
        #[allow(clippy::unwrap_used)]
        let got = reply.lock().unwrap().clone();
        assert!(
            got.contains("\x1b]4;196;rgb:ffff/0000/0000"),
            "got: {got:?}"
        );

        // Grayscale ramp — index 232 = (0x08, 0x08, 0x08).
        #[allow(clippy::unwrap_used)]
        reply.lock().unwrap().clear();
        feed_str(&mut p, "\x1b]4;232;?\x1b\\");
        #[allow(clippy::unwrap_used)]
        let got = reply.lock().unwrap().clone();
        assert!(
            got.contains("\x1b]4;232;rgb:0808/0808/0808"),
            "got: {got:?}"
        );

        // Two indices in one OSC → two replies.
        #[allow(clippy::unwrap_used)]
        reply.lock().unwrap().clear();
        feed_str(&mut p, "\x1b]4;1;?;2;?\x1b\\");
        #[allow(clippy::unwrap_used)]
        let got = reply.lock().unwrap().clone();
        assert!(got.contains("\x1b]4;1;rgb:"), "got: {got:?}");
        assert!(got.contains("\x1b]4;2;rgb:"), "got: {got:?}");

        // Set form silently ignored — no reply.
        #[allow(clippy::unwrap_used)]
        reply.lock().unwrap().clear();
        feed_str(&mut p, "\x1b]4;0;rgb:ffff/0000/0000\x1b\\");
        #[allow(clippy::unwrap_used)]
        let got = reply.lock().unwrap().clone();
        assert!(got.is_empty(), "got: {got:?}");
    }

    #[test]
    fn bel_fires_notifier_once_per_byte() {
        use std::sync::{Arc, Mutex};
        let mut p = driver(5, 1);
        let count = Arc::new(Mutex::new(0u32));
        let c = count.clone();
        #[allow(clippy::unwrap_used)]
        p.sink_mut().set_bell_notifier(move || {
            *c.lock().unwrap() += 1;
        });
        let before_bel = p.sink().revision();
        feed_str(&mut p, "\x07");
        assert_eq!(
            p.sink().revision(),
            before_bel,
            "BEL is urgent but not a visual grid change"
        );
        feed_str(&mut p, "a\x07\x07");
        #[allow(clippy::unwrap_used)]
        let n = *count.lock().unwrap();
        assert_eq!(n, 3);
    }

    #[test]
    fn rows_scrolled_off_top_enter_scrollback_primary_only() {
        let mut p = driver(5, 2);
        feed_str(&mut p, "row0\r\nrow1\r\nrow2\r\nrow3");
        // Two rows scrolled off the top of a 2-row primary screen.
        let sb = p.sink();
        assert_eq!(sb.scrollback_rows(), 2);
        let r0: String = sb
            .scrollback_row(0)
            .iter()
            .filter(|c| c.width != 0)
            .map(|c| c.ch)
            .collect::<String>()
            .trim_end_matches(' ')
            .to_string();
        assert_eq!(r0, "row0");
        assert_eq!(sb.row_text(0), "row2");
        assert_eq!(sb.row_text(1), "row3");
    }

    #[test]
    fn alt_screen_scroll_out_is_retained_in_alt_scrollback() {
        // A full-screen TUI (Claude Code fullscreen, less, …) scrolls its
        // transcript off the top of a top==0 region on the alt screen. muxdock
        // used to discard those rows (strict xterm), so only the visible window
        // was selectable/copyable. They now ride into a SEPARATE alt scrollback
        // so they can be scrolled to, selected, and copied. (ADR-0014.)
        let mut p = driver(5, 2);
        feed_str(&mut p, "\x1b[?1049h"); // enter alt
        feed_str(&mut p, "a\r\nb\r\nc\r\nd"); // "a","b" ride off; "c","d" visible
        let sb = p.sink();
        assert_eq!(sb.scrollback_rows(), 2, "alt scroll-out retained");
        assert_eq!(sb.scrollback_row(0).first().map(|c| c.ch), Some('a'));
        assert_eq!(sb.scrollback_row(1).first().map(|c| c.ch), Some('b'));
    }

    #[test]
    fn alt_screen_scroll_out_can_be_discarded_for_repainting_tuis() {
        let mut p = driver(5, 2);
        p.sink_mut().set_retain_alt_scrollback(false);
        feed_str(&mut p, "\x1b[?1049h");
        feed_str(&mut p, "a\r\nb\r\nc\r\nd");

        assert_eq!(
            p.sink().scrollback_rows(),
            0,
            "strict alt-screen mode must discard whole-frame repaint scroll-out"
        );
        assert_eq!(p.sink().row_text(0), "c");
        assert_eq!(p.sink().row_text(1), "d");
    }

    #[test]
    fn leaving_alt_screen_drops_alt_scrollback_and_keeps_primary() {
        // The alt scrollback is per-session: it must not pollute the primary
        // (shell) scrollback, and it's dropped when the alt screen is left.
        let mut p = driver(5, 2);
        feed_str(&mut p, "P0\r\nP1\r\nP2"); // build primary scrollback
        let primary_sb = p.sink().scrollback_rows();
        assert!(
            primary_sb >= 1,
            "precondition: primary scrollback, got {primary_sb}"
        );
        feed_str(&mut p, "\x1b[?1049h"); // enter alt
        assert_eq!(
            p.sink().scrollback_rows(),
            0,
            "alt session starts with empty scrollback"
        );
        feed_str(&mut p, "a\r\nb\r\nc\r\nd"); // scroll on alt
        assert_eq!(
            p.sink().scrollback_rows(),
            2,
            "alt scroll-out retained on alt"
        );
        feed_str(&mut p, "\x1b[?1049l"); // leave alt
        assert_eq!(
            p.sink().scrollback_rows(),
            primary_sb,
            "primary scrollback intact; alt scrollback dropped on exit"
        );
    }

    #[test]
    fn scrollback_capacity_caps_history() {
        let mut p = driver(3, 1);
        p.sink_mut().set_scrollback_capacity(3);
        feed_str(&mut p, "a\r\nb\r\nc\r\nd\r\ne\r\nf");
        // 5 rows scrolled off the 1-row primary; only the most recent 3 stay.
        assert_eq!(p.sink().scrollback_rows(), 3);
    }

    #[test]
    fn osc_133_collects_prompt_marks_with_position_and_exit_code() {
        let mut p = driver(20, 5);
        feed_str(&mut p, "\x1b]133;A\x07$ "); // prompt at (0,0)
        feed_str(&mut p, "\x1b]133;B\x07ls\r\n"); // command input at (0,2)
        feed_str(&mut p, "\x1b]133;C\x07file1 file2\r\n"); // output start (1,0)
        feed_str(&mut p, "\x1b]133;D;0\x07"); // exit 0
        let sb = p.sink();
        let m = sb.prompt_marks();
        assert_eq!(m.len(), 4);
        assert_eq!(m[0].kind, PromptMarkKind::PromptStart);
        assert_eq!(m[0].row, 0);
        assert_eq!(m[0].col, 0);
        assert_eq!(m[1].kind, PromptMarkKind::CommandStart);
        assert_eq!(m[1].col, 2);
        assert_eq!(m[2].kind, PromptMarkKind::OutputStart);
        assert_eq!(m[2].row, 1);
        assert_eq!(m[3].kind, PromptMarkKind::CommandEnd);
        assert_eq!(m[3].exit_code, Some(0));
    }

    #[test]
    fn osc_133_d_parses_negative_and_multi_digit_exit_codes() {
        let mut p = driver(10, 1);
        feed_str(&mut p, "\x1b]133;D;127\x07");
        feed_str(&mut p, "\x1b]133;D;-1\x07");
        feed_str(&mut p, "\x1b]133;D\x07");
        let m = p.sink().prompt_marks();
        assert_eq!(m.len(), 3);
        assert_eq!(m[0].exit_code, Some(127));
        assert_eq!(m[1].exit_code, Some(-1));
        assert_eq!(m[2].exit_code, None);
    }

    #[test]
    fn ris_clears_hyperlinks_and_prompt_marks_and_scrollback() {
        let mut p = driver(5, 3);
        // Move cursor to the bottom row before emitting the prompt mark so
        // a single LF won't scroll it off (which would drop the mark via
        // scroll_region_up's retain).
        feed_str(&mut p, "\x1b]8;;https://x\x07A\x1b]8;;\x07"); // 1 hyperlink
        feed_str(&mut p, "\x1b[3;1H"); // CUP → row 2 col 0
        feed_str(&mut p, "\x1b]133;A\x07"); // PromptStart at (2, 0)
        feed_str(&mut p, "x\r\ny\r\nz"); // 2 LFs at bottom force 2 rows into scrollback
        {
            let sb = p.sink();
            assert_eq!(sb.hyperlink_count(), 1);
            assert!(sb.scrollback_rows() >= 1);
            // The mark might have been adjusted by the scrolls but stays
            // present until it scrolls off entirely. row=2 → after 2 scrolls
            // it'd be gone, after 1 it'd be at row=1.
        }
        feed_str(&mut p, "\x1bc"); // RIS
        let sb = p.sink();
        assert_eq!(sb.hyperlink_count(), 0);
        assert_eq!(sb.prompt_marks().len(), 0);
        assert_eq!(sb.scrollback_rows(), 0);
    }

    fn scrollback_texts(sb: &ScreenBuffer) -> Vec<String> {
        (0..sb.scrollback_rows())
            .map(|i| {
                sb.scrollback_row(i)
                    .iter()
                    .map(|cell| cell.ch)
                    .collect::<String>()
                    .trim_end()
                    .to_string()
            })
            .collect()
    }

    #[test]
    fn ed3_erases_scrollback_and_keeps_the_screen() {
        let mut p = driver(8, 3);
        feed_str(&mut p, "a\r\nb\r\nc\r\nd\r\ne");
        assert_eq!(p.sink().scrollback_rows(), 2);
        let evicted = p.sink().eviction_counter();
        let generation = p.sink().scrollback_generation();

        feed_str(&mut p, "\x1b[3J");

        let sb = p.sink();
        assert_eq!(sb.scrollback_rows(), 0);
        assert_eq!(
            (sb.row_text(0), sb.row_text(1), sb.row_text(2)),
            ("c".into(), "d".into(), "e".into()),
            "ED 3 must not touch the visible grid"
        );
        assert_eq!(sb.eviction_counter(), evicted + 2);
        assert_eq!(sb.scrollback_generation(), generation);
    }

    #[test]
    fn ed3_on_the_alt_screen_clears_only_its_own_scrollback() {
        let mut p = driver(8, 2);
        feed_str(&mut p, "p1\r\np2\r\np3");
        let primary = p.sink().scrollback_rows();
        assert!(primary > 0);
        feed_str(&mut p, "\x1b[?1049h\x1b[Ha1\r\na2\r\na3");
        assert!(p.sink().scrollback_rows() > 0);

        feed_str(&mut p, "\x1b[3J");
        assert_eq!(p.sink().scrollback_rows(), 0);
        feed_str(&mut p, "\x1b[?1049l");
        assert_eq!(p.sink().scrollback_rows(), primary);
    }

    #[test]
    fn codex_resize_reprint_leaves_one_copy_of_the_transcript() {
        // Codex 0.171 inline mode (`--no-alt-screen`) answers every resize
        // with `ESC[H ESC[2J ESC[3J`, then reprints the whole transcript from
        // the top (bytes captured through ConPTY, 2026-11-24).
        let transcript =
            "OpenAI Codex\r\n\u{2022} Ran rg\r\n\u{2022} answer\r\n\u{203a} continue\r\n";
        let mut p = driver(20, 3);
        feed_str(&mut p, transcript);
        feed_str(&mut p, "composer");
        for _ in 0..3 {
            feed_str(&mut p, "\x1b[?25l\x1b[H\x1b[?25h\x1b[2J\x1b[3J");
            feed_str(&mut p, transcript);
            feed_str(&mut p, "composer");
        }

        let sb = p.sink();
        let mut lines = scrollback_texts(sb);
        lines.extend((0..3).map(|row| sb.row_text(row)));
        let banners = lines.iter().filter(|line| *line == "OpenAI Codex").count();
        assert_eq!(banners, 1, "transcript duplicated: {lines:?}");
    }

    #[test]
    fn soft_wrap_sets_wrapped_bit_on_source_row() {
        let mut p = driver(5, 3);
        feed_str(&mut p, "ABCDEF"); // 6 chars in 5-wide → wraps
        // Row 0 was filled to col 4 then 'F' wrapped to row 1.
        assert!(p.sink().row_wrapped(0), "row 0 should be marked wrapped");
        assert!(
            !p.sink().row_wrapped(1),
            "row 1 (no wrap yet) should not be"
        );
    }

    #[test]
    fn hard_newline_does_not_set_wrapped_bit() {
        let mut p = driver(8, 3);
        feed_str(&mut p, "AB\nCD");
        assert!(!p.sink().row_wrapped(0));
        assert!(!p.sink().row_wrapped(1));
    }

    #[test]
    fn erase_line_clears_stale_wrapped_bit() {
        // A TUI repaint: row 0 first autowraps (sets wrapped=true), then the
        // app homes the cursor and erases the line (EL 2) to redraw it. The
        // stale wrapped bit must be cleared, else copy/find over-joins.
        let mut p = driver(4, 3);
        feed_str(&mut p, "ABCDE"); // row 0 "ABCD" wraps, 'E' on row 1
        assert!(p.sink().row_wrapped(0), "precondition: row 0 wrapped");
        feed_str(&mut p, "\x1b[H\x1b[2K"); // home + erase whole line 0
        assert!(
            !p.sink().row_wrapped(0),
            "EL must clear the row's wrapped bit"
        );
    }

    #[test]
    fn reprinting_a_row_from_col0_clears_stale_wrapped_bit() {
        // Same repaint, but the app overwrites row 0 in place (no EL) by
        // homing and printing a fresh, shorter line. Writing the first glyph
        // at column 0 must clear the stale wrapped bit.
        let mut p = driver(4, 3);
        feed_str(&mut p, "ABCDE"); // row 0 "ABCD" wraps
        assert!(p.sink().row_wrapped(0), "precondition: row 0 wrapped");
        feed_str(&mut p, "\x1b[H"); // home, no erase
        feed_str(&mut p, "XY"); // fresh shorter content
        assert!(
            !p.sink().row_wrapped(0),
            "a fresh col-0 print must clear the stale wrapped bit"
        );
    }

    #[test]
    fn wrapped_bit_travels_into_scrollback() {
        let mut p = driver(4, 2);
        // "ABCD" fills row 0; 'E' triggers the pending wrap → row 0 gets
        // wrapped=true and 'E' lands on row 1. The LF at the bottom margin
        // scrolls row 0 off the top into scrollback.
        feed_str(&mut p, "ABCDE\n");
        assert_eq!(p.sink().scrollback_rows(), 1);
        assert!(
            p.sink().scrollback_row_wrapped(0),
            "first scrollback row was a wrap source"
        );
    }

    #[test]
    fn eviction_counter_bumps_on_scrollback_pop() {
        let mut p = driver(4, 2);
        p.sink_mut().set_scrollback_capacity(1);
        // Push three rows out the top → only 1 keeps; 2 evictions.
        feed_str(&mut p, "A\nB\nC\nD\n");
        assert!(
            p.sink().eviction_counter() >= 2,
            "got {}",
            p.sink().eviction_counter()
        );
    }

    #[test]
    fn scrollback_generation_ignores_resize_reflow() {
        let mut p = driver(20, 3);
        feed_str(&mut p, "ABCDEFGHIJKLMNOPQRST\r\n");
        feed_str(&mut p, "one\r\ntwo\r\nthree\r\n");
        let before = p.sink().scrollback_generation();
        assert!(before > 0);

        p.sink_mut().resize(ScreenSize { cols: 8, rows: 3 });
        assert_eq!(p.sink().scrollback_generation(), before);
        p.sink_mut().resize(ScreenSize { cols: 30, rows: 3 });
        assert_eq!(p.sink().scrollback_generation(), before);

        feed_str(&mut p, "more\r\n");
        assert!(p.sink().scrollback_generation() > before);
    }

    #[test]
    fn scroll_damage_records_full_region_up_and_down() {
        let mut screen = ScreenBuffer::new(ScreenSize { cols: 4, rows: 3 });
        assert_eq!(
            screen.scroll_damage_snapshot(),
            ScrollDamageSnapshot {
                revision: 0,
                valid_after: 0,
                events: Vec::new(),
            }
        );

        screen.scroll_region_up(0, 2, 2);
        screen.scroll_region_down(0, 2, 1);

        let snapshot = screen.scroll_damage_snapshot();
        assert_eq!(snapshot.revision, 2);
        assert_eq!(snapshot.valid_after, 0);
        assert_eq!(
            snapshot.events,
            vec![
                ScrollDamage {
                    revision: 1,
                    screen: ActiveScreen::Primary,
                    top: 0,
                    bottom_exclusive: 3,
                    delta_rows: -2,
                },
                ScrollDamage {
                    revision: 2,
                    screen: ActiveScreen::Primary,
                    top: 0,
                    bottom_exclusive: 3,
                    delta_rows: 1,
                },
            ]
        );
    }

    #[test]
    fn scroll_damage_preserves_decstbm_region_and_clamped_count() {
        let mut screen = ScreenBuffer::new(ScreenSize { cols: 4, rows: 5 });

        screen.scroll_region_up(1, 3, u16::MAX);

        assert_eq!(
            screen.scroll_damage_snapshot().events,
            vec![ScrollDamage {
                revision: 1,
                screen: ActiveScreen::Primary,
                top: 1,
                bottom_exclusive: 4,
                delta_rows: -3,
            }]
        );
    }

    #[test]
    fn scroll_damage_overflow_and_resize_barrier_require_rebuild() {
        let mut screen = ScreenBuffer::new(ScreenSize { cols: 2, rows: 2 });
        for _ in 0..=SCROLL_DAMAGE_HISTORY_CAPACITY {
            screen.scroll_region_down(0, 1, 1);
        }

        let overflowed = screen.scroll_damage_snapshot();
        assert_eq!(overflowed.revision, 65);
        assert_eq!(overflowed.valid_after, 1);
        assert_eq!(overflowed.events.len(), SCROLL_DAMAGE_HISTORY_CAPACITY);
        assert_eq!(overflowed.events[0].revision, 2);

        screen.resize(ScreenSize { cols: 2, rows: 2 });
        assert_eq!(screen.scroll_damage_snapshot(), overflowed);

        screen.resize(ScreenSize { cols: 3, rows: 2 });
        let resized = screen.scroll_damage_snapshot();
        assert_eq!(resized.revision, 66);
        assert_eq!(resized.valid_after, 66);
        assert!(resized.events.is_empty());
    }

    #[test]
    fn scroll_damage_alt_switch_barrier_is_not_repeated_and_unretained_alt_records() {
        let mut screen = ScreenBuffer::new(ScreenSize { cols: 3, rows: 2 });

        screen.switch_to_alt(false, false);
        let entered = screen.scroll_damage_snapshot();
        assert_eq!(screen.active_screen(), ActiveScreen::Alternate);
        assert_eq!(entered.revision, 1);
        assert_eq!(entered.valid_after, 1);
        assert!(entered.events.is_empty());

        screen.switch_to_alt(true, true);
        assert_eq!(screen.scroll_damage_snapshot(), entered);

        screen.set_retain_alt_scrollback(false);
        let generation = screen.scrollback_generation();
        screen.scroll_region_up(0, 1, 1);
        let scrolled = screen.scroll_damage_snapshot();
        assert_eq!(screen.scrollback_generation(), generation);
        assert_eq!(
            scrolled.events,
            vec![ScrollDamage {
                revision: 2,
                screen: ActiveScreen::Alternate,
                top: 0,
                bottom_exclusive: 2,
                delta_rows: -1,
            }]
        );

        screen.switch_to_primary(false, false);
        let exited = screen.scroll_damage_snapshot();
        assert_eq!(screen.active_screen(), ActiveScreen::Primary);
        assert_eq!(exited.revision, 3);
        assert_eq!(exited.valid_after, 3);
        assert!(exited.events.is_empty());
    }

    #[test]
    fn ris_sets_scroll_damage_barrier() {
        let mut parser = driver(3, 2);
        parser.sink_mut().scroll_region_down(0, 1, 1);
        assert_eq!(parser.sink().scroll_damage_snapshot().revision, 1);

        feed_str(&mut parser, "\x1bc");

        let reset = parser.sink().scroll_damage_snapshot();
        assert_eq!(reset.revision, 2);
        assert_eq!(reset.valid_after, 2);
        assert!(reset.events.is_empty());
        assert_eq!(parser.sink().active_screen(), ActiveScreen::Primary);
    }

    #[test]
    fn imported_snapshot_starts_with_an_empty_scroll_damage_journal()
    -> Result<(), wire::SnapshotValidationError> {
        let size = ScreenSize { cols: 3, rows: 2 };
        let mut screen = ScreenBuffer::new(size);
        screen.scroll_region_up(0, 1, 1);
        let wire_size = wire::ScreenSizeV1 {
            cols: size.cols,
            rows: size.rows,
        };
        let wire_snapshot = screen.export_snapshot_state()?;

        let imported = ScreenBuffer::import_snapshot_state(wire_size, wire_snapshot)?;

        assert_eq!(
            imported.scroll_damage_snapshot(),
            ScrollDamageSnapshot {
                revision: 0,
                valid_after: 0,
                events: Vec::new(),
            }
        );
        Ok(())
    }

    #[test]
    fn reflow_scrollback_rows_all_have_new_width() {
        // Start 10 cols × 3 rows. Print lines long enough to wrap,
        // scroll several into scrollback, then resize wider (20 cols).
        let mut p = driver(10, 3);
        // Print 6 lines of 10 chars each. Since grid is 3 rows tall,
        // the first 3 will scroll into scrollback.
        for _ in 0..6 {
            feed_str(&mut p, "ABCDEFGHIJ\r\n");
        }
        let sb_before = p.sink().scrollback_rows();
        assert!(sb_before >= 3, "need scrollback: got {sb_before}");

        // Now resize wider.
        p.sink_mut().resize(ScreenSize { cols: 20, rows: 3 });
        let sb = p.sink();
        let new_cols = sb.size().cols as usize;
        assert_eq!(new_cols, 20);

        // ALL scrollback rows must have exactly new_cols cells.
        for i in 0..sb.scrollback_rows() {
            let row = sb.scrollback_row(i);
            assert_eq!(
                row.len(),
                new_cols,
                "scrollback row {i} has len {} but expected {new_cols}",
                row.len()
            );
        }
    }

    #[test]
    fn reflow_narrower_scrollback_rows_have_new_width() {
        // Start 20 cols × 3 rows. Print long line, scroll into scrollback,
        // resize narrower to 10 cols.
        let mut p = driver(20, 3);
        feed_str(&mut p, "ABCDEFGHIJKLMNOPQRST\r\n");
        feed_str(&mut p, "12345678901234567890\r\n");
        feed_str(&mut p, "\r\n\r\n\r\n");
        let sb_before = p.sink().scrollback_rows();
        assert!(sb_before >= 1, "need scrollback: got {sb_before}");

        // Now resize narrower.
        p.sink_mut().resize(ScreenSize { cols: 10, rows: 3 });
        let sb = p.sink();
        let new_cols = sb.size().cols as usize;
        assert_eq!(new_cols, 10);

        // ALL scrollback rows must have exactly new_cols cells.
        for i in 0..sb.scrollback_rows() {
            let row = sb.scrollback_row(i);
            assert_eq!(
                row.len(),
                new_cols,
                "scrollback row {i} has len {} but expected {new_cols}",
                row.len()
            );
        }
        // The 20-char line "ABCDEFGHIJKLMNOPQRST" should now be split into
        // two scrollback rows: "ABCDEFGHIJ" (wrapped) and "KLMNOPQRST" (not wrapped).
        let mut found_first_half = false;
        for i in 0..sb.scrollback_rows() {
            let row = sb.scrollback_row(i);
            let text: String = row.iter().take(10).map(|c| c.ch).collect();
            if text == "ABCDEFGHIJ" && sb.scrollback_row_wrapped(i) {
                found_first_half = true;
            }
        }
        assert!(
            found_first_half,
            "expected 'ABCDEFGHIJ' as a wrapped scrollback row"
        );
    }
}
