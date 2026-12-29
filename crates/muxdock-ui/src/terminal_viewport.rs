//! Presentation-only row mapping for a terminal pane.
//!
//! Codex's inline renderer can leave erased rows below its composer when a
//! popup shrinks. A recognized live composer may use those rows to show more
//! real history above it. A relay pane taller than its host's grid shows
//! history in the rows above that grid, so the grid's last row is the pane's
//! (ADR-0282). The PTY grid, cursor, DSR and stored cells stay intact.

use muxdock_core::vt::screen::Cell;
use muxdock_core::vt::{Color, ScreenBuffer};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TerminalViewport {
    scrollback_rows: u32,
    scroll_back: u32,
    bottom_padding: u16,
    top_rows: u16,
}

impl TerminalViewport {
    pub fn new(screen: &ScreenBuffer, scroll_back: u32, bottom_padding: u16) -> Self {
        Self {
            scrollback_rows: u32::try_from(screen.scrollback_rows()).unwrap_or(u32::MAX),
            scroll_back,
            bottom_padding,
            top_rows: 0,
        }
    }

    /// The same view with `rows` extra presented rows above the live grid,
    /// filled from history: a relay pane taller than its host's grid
    /// (ADR-0282). Visible rows then run to the grid's rows plus `rows`.
    #[must_use]
    pub const fn with_top_rows(mut self, rows: u16) -> Self {
        self.top_rows = rows;
        self
    }

    pub const fn bottom_padding(self) -> u16 {
        self.bottom_padding
    }

    pub const fn top_rows(self) -> u16 {
        self.top_rows
    }

    /// Presented rows for a live grid `screen_rows` tall.
    pub const fn visible_rows(self, screen_rows: u16) -> u16 {
        screen_rows.saturating_add(self.top_rows)
    }

    pub fn max_scroll(self) -> u32 {
        self.scrollback_rows
            .saturating_sub(u32::from(self.bottom_padding))
            .saturating_sub(u32::from(self.top_rows))
    }

    pub fn effective_scroll_back(self) -> u32 {
        self.scroll_back
            .saturating_add(u32::from(self.bottom_padding))
            .saturating_add(u32::from(self.top_rows))
    }

    /// Padding above a short history has no buffer row. Never saturate to row
    /// zero: that would repeat/copy the oldest line into every padding row.
    pub fn buffer_row(self, visible_row: u16) -> Option<u32> {
        self.scrollback_rows
            .checked_add(u32::from(visible_row))?
            .checked_sub(self.effective_scroll_back())
    }

    pub fn live_row(self, live_row: u16) -> Option<u16> {
        u16::try_from(u32::from(live_row).checked_add(self.effective_scroll_back())?).ok()
    }

    pub fn cell(self, screen: &ScreenBuffer, visible_row: u16, col: u16) -> Cell {
        let Some(row) = self.buffer_row(visible_row) else {
            return Cell::default();
        };
        if row < self.scrollback_rows {
            return screen
                .scrollback_row(row as usize)
                .get(usize::from(col))
                .copied()
                .unwrap_or_default();
        }
        let Ok(row) = u16::try_from(row - self.scrollback_rows) else {
            return Cell::default();
        };
        if row >= screen.size().rows || col >= screen.size().cols {
            return Cell::default();
        }
        *screen.cell(row, col)
    }
}

/// Conservative recognition, applied only after an explicit Codex opt-in.
/// Unknown/custom layouts, full-screen TUIs and terminal mouse applications
/// retain their original geometry. No model names or fixed footer height.
pub(crate) fn codex_inline_bottom_padding(screen: &ScreenBuffer) -> u16 {
    let size = screen.size();
    let modes = screen.modes();
    if screen.on_alt_screen()
        || !screen.cursor_visible()
        || modes.synchronized_output
        || modes.mouse_x10
        || modes.mouse_normal
        || modes.mouse_button_event
        || modes.mouse_any_event
        || modes.origin
        || screen.scroll_top() != 0
        || screen.scroll_bottom() != size.rows.saturating_sub(1)
        || size.cols < 3
    {
        return 0;
    }
    let Some(last) = (0..size.rows)
        .rev()
        .find(|&row| !row_is_erasable_blank(screen, row))
    else {
        return 0;
    };
    if last <= screen.cursor_row() || last == size.rows.saturating_sub(1) {
        return 0;
    }
    if !is_codex_footer(&screen.row_text(last)) || screen.cursor_col() < 2 {
        return 0;
    }
    let mut row = screen.cursor_row();
    loop {
        if screen.cell(row, 0).ch == '›' && screen.cell(row, 1).ch == ' ' {
            return size.rows.saturating_sub(last + 1);
        }
        // A wrapped/multiline composer keeps its two-column indentation.
        // Empty continuation lines are valid too; an unindented row is not.
        if row == 0 || screen.cell(row, 0).ch != ' ' || screen.cell(row, 1).ch != ' ' {
            return 0;
        }
        row -= 1;
    }
}

/// Rows from the top of the presented live grid through its lowest content:
/// the last row that is not erasable blank, or the visible cursor's row when
/// that is lower. Codex's bottom padding moves presented rows down, so it adds
/// to the count. A blank grid counts every row.
///
/// A zoomed relay pane crops rows from the top only down to this point. A
/// short session such as a freshly started agent then keeps its input line in
/// view instead of showing the blank rows under it (ADR-0219, as the browser
/// viewer does in ADR-0203).
pub(crate) fn rows_through_content(screen: &ScreenBuffer, bottom_padding: u16) -> u16 {
    let rows = screen.size().rows;
    let last_content = (0..rows)
        .rev()
        .find(|&row| !row_is_erasable_blank(screen, row));
    let cursor = screen.cursor_visible().then(|| screen.cursor_row());
    last_content.max(cursor).map_or(rows, |row| {
        row.saturating_add(1)
            .saturating_add(bottom_padding)
            .min(rows)
    })
}

fn row_is_erasable_blank(screen: &ScreenBuffer, row: u16) -> bool {
    (0..screen.size().cols).all(|col| {
        let cell = screen.cell(row, col);
        matches!(cell.ch, ' ' | '\0')
            && cell.attr.bg == Color::Default
            && cell.attr.flags & muxdock_core::vt::sgr::attr_flag::REVERSE == 0
            && cell.link_id == 0
    })
}

/// Recognize the current Codex input and footer for appearance only. Cursor
/// hiding does not remove the surface; no terminal coordinate is changed.
pub(crate) fn codex_composer_rows(screen: &ScreenBuffer) -> Option<(u16, u16)> {
    let modes = screen.modes();
    if screen.on_alt_screen()
        || modes.synchronized_output
        || modes.origin
        || modes.mouse_x10
        || modes.mouse_normal
        || modes.mouse_button_event
        || modes.mouse_any_event
    {
        return None;
    }
    live_codex_prompt(screen)
}

/// Shared Codex also uses the alternate screen and mouse reporting. Only
/// trim two solid, empty padding rows around the active, footer-backed prompt.
pub(crate) fn codex_project_padding(screen: &ScreenBuffer) -> Option<(u16, u16)> {
    let (prompt, footer) = live_codex_prompt(screen)?;
    let top = prompt.checked_sub(1)?;
    let bg = screen.cell(prompt, 0).attr.bg;
    // An empty draft can add a shortcuts line below the status line.
    // Skip only a recognized second footer row outside the input background.
    let mut bottom = footer.checked_sub(1)?;
    if screen.cell(bottom, 0).attr.bg != bg && is_codex_footer(&screen.row_text(bottom)) {
        bottom = bottom.checked_sub(1)?;
    }
    if bottom <= screen.cursor_row() {
        return None;
    }
    let blank_band = |row| {
        (0..screen.size().cols).all(|col| {
            let cell = screen.cell(row, col);
            cell.attr.bg == bg
                && matches!(cell.ch, ' ' | '\0')
                && cell.attr.flags == 0
                && cell.link_id == 0
        })
    };
    (bg != Color::Default
        && blank_band(top)
        && blank_band(bottom)
        && (prompt..bottom).all(|row| screen.cell(row, 0).attr.bg == bg))
    .then_some((top, bottom))
}

/// Accept configured status fields and built-in hints only with a live prompt.
fn is_codex_footer(footer: &str) -> bool {
    footer.starts_with("  ")
        && (footer.contains(" for agents")
            || footer.contains(" for shortcuts")
            || footer.contains("% context left")
            || footer.contains("esc to edit")
            || footer.contains("tab to queue")
            || footer.contains("f2 to view")
            || footer.matches(" · ").count() >= 2
            || (footer.contains(" · ") && footer.ends_with('…')))
}

fn live_codex_prompt(screen: &ScreenBuffer) -> Option<(u16, u16)> {
    let size = screen.size();
    if screen.scroll_top() != 0
        || screen.scroll_bottom() != size.rows.saturating_sub(1)
        || size.cols < 3
        || screen.cursor_col() < 2
    {
        return None;
    }
    let last = (0..size.rows)
        .rev()
        .find(|&row| !row_is_erasable_blank(screen, row))?;
    if last <= screen.cursor_row() {
        return None;
    }
    if !is_codex_footer(&screen.row_text(last)) {
        return None;
    }
    let mut row = screen.cursor_row();
    loop {
        if screen.cell(row, 0).ch == '›' && screen.cell(row, 1).ch == ' ' {
            return Some((row, last));
        }
        if row == 0 || screen.cell(row, 0).ch != ' ' || screen.cell(row, 1).ch != ' ' {
            return None;
        }
        row -= 1;
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use muxdock_core::vt::{ScreenSize, VtParser};

    use super::*;

    fn screen(bytes: &str) -> ScreenBuffer {
        let mut parser = VtParser::new(ScreenBuffer::new(ScreenSize { cols: 80, rows: 12 }));
        parser.feed(bytes.as_bytes());
        parser.into_sink()
    }

    fn composer() -> ScreenBuffer {
        screen("history\x1b[5;1H› Ask Codex to do anything\x1b[7;1H  model · cwd · title\x1b[5;3H")
    }

    #[test]
    fn project_padding_requires_empty_edges_and_an_active_prompt() {
        let mut parser = VtParser::new(ScreenBuffer::new(ScreenSize { cols: 40, rows: 8 }));
        parser.feed(
            concat!(
                "\x1b[4;1H\x1b[48;5;237m\x1b[2K\x1b[5;1H\x1b[2K› draft",
                "\x1b[6;1H\x1b[2K  second line\x1b[7;1H\x1b[2K",
                "\x1b[0m\x1b[8;1H  ? for shortcuts\x1b[6;5H"
            )
            .as_bytes(),
        );
        assert_eq!(codex_project_padding(parser.sink()), Some((3, 6)));
        parser.feed(b"\x1b[2;3H");
        assert_eq!(codex_project_padding(parser.sink()), None);
        parser.feed(b"\x1b[7;9Hx\x1b[6;5H");
        assert_eq!(codex_project_padding(parser.sink()), None);
        assert_eq!(codex_project_padding(&composer()), None);
    }

    #[test]
    fn project_padding_skips_only_a_recognized_status_line_below_a_multiline_draft() {
        let mut parser = VtParser::new(ScreenBuffer::new(ScreenSize { cols: 40, rows: 10 }));
        parser.feed(
            concat!(
                "\x1b[4;1H\x1b[48;5;237m\x1b[2K\x1b[5;1H\x1b[2K› draft",
                "\x1b[6;1H\x1b[2K  second line\x1b[7;1H\x1b[2K",
                "\x1b[0m\x1b[8;1H  model · project · ready\x1b[9;1H  ? for shortcuts\x1b[6;5H"
            )
            .as_bytes(),
        );
        assert_eq!(codex_project_padding(parser.sink()), Some((3, 6)));
        parser.feed(b"\x1b[8;1H\x1b[2K  unrelated output\x1b[6;5H");
        assert_eq!(codex_project_padding(parser.sink()), None);
        parser.feed(b"\x1b[8;1H\x1b[48;5;237m\x1b[2K  ? for shortcuts\x1b[6;5H");
        assert_eq!(codex_project_padding(parser.sink()), None);
    }

    #[test]
    fn input_surface_recognition_is_stable_when_the_native_cursor_hides() {
        let original = composer();
        assert_eq!(codex_composer_rows(&original), Some((4, 6)));
        let mut parser = VtParser::new(original);
        parser.feed(b"\x1b[?25l");
        assert_eq!(codex_composer_rows(parser.sink()), Some((4, 6)));
        parser.feed(b"\x1b[?1049h");
        assert_eq!(codex_composer_rows(parser.sink()), None);
    }

    #[test]
    fn rows_through_content_stops_at_the_last_content_row_or_visible_cursor() {
        // A freshly started agent: banner and input box in the top rows,
        // nothing below. The cursor is hidden, so only the content counts.
        let fresh = screen("banner\r\n\r\n╭──╮\r\n│ >│\r\n╰──╯\r\n  ? for shortcuts\x1b[?25l");
        assert_eq!(rows_through_content(&fresh, 0), 6);

        // A visible cursor on a blank row below the content keeps that row.
        let shell = screen("$ cargo build\r\n\r\n");
        assert_eq!(shell.cursor_row(), 2);
        assert_eq!(rows_through_content(&shell, 0), 3);

        // A full grid, a blank grid and an overlong padding all keep every row.
        let full = screen(&format!("{}x", "x\r\n".repeat(11)));
        assert_eq!(rows_through_content(&full, 0), 12);
        assert_eq!(rows_through_content(&screen("\x1b[?25l"), 0), 12);
        assert_eq!(rows_through_content(&fresh, 40), 12);
    }

    /// ADR-0282: a relay pane taller than its host's grid presents history
    /// above the grid, so the grid's last row lands on the pane's last row.
    #[test]
    fn top_rows_present_history_above_the_live_grid() {
        let lines: Vec<String> = (0..20).map(|n| format!("line{n}")).collect();
        let screen = screen(&lines.join("\r\n"));
        assert_eq!(screen.scrollback_rows(), 8);
        let row_text = |view: TerminalViewport, row: u16| {
            (0..6)
                .map(|col| view.cell(&screen, row, col).ch)
                .filter(|ch| !matches!(ch, ' ' | '\0'))
                .collect::<String>()
        };

        let view = TerminalViewport::new(&screen, 0, 0).with_top_rows(3);
        assert_eq!(view.visible_rows(12), 15);
        assert_eq!(row_text(view, 0), "line5");
        assert_eq!(row_text(view, 3), "line8");
        assert_eq!(row_text(view, 14), "line19");
        assert_eq!(view.live_row(0), Some(3));
        assert_eq!(view.buffer_row(3), Some(8));
        // The rows already shown above the grid are not scrolled to again.
        assert_eq!(view.max_scroll(), 5);

        // More top rows than history: the rows above the oldest line are empty.
        let short = TerminalViewport::new(&screen, 0, 0).with_top_rows(10);
        assert_eq!(short.buffer_row(1), None);
        assert_eq!(row_text(short, 2), "line0");
        assert_eq!(short.max_scroll(), 0);
    }

    #[test]
    fn rows_through_content_counts_codex_bottom_padding() {
        // Codex's padding moves its footer to the grid bottom, so the
        // presented content reaches the last row.
        let screen = composer();
        let padding = codex_inline_bottom_padding(&screen);
        assert_eq!(padding, 5);
        assert_eq!(rows_through_content(&screen, padding), 12);
    }

    #[test]
    fn input_surface_recognizes_a_footer_at_the_native_grid_bottom() {
        let mut parser = VtParser::new(composer());
        parser.feed("\x1b[7;1H\x1b[2K\x1b[12;1H  model · cwd · title\x1b[5;3H".as_bytes());
        assert_eq!(codex_composer_rows(parser.sink()), Some((4, 11)));
        assert_eq!(codex_inline_bottom_padding(parser.sink()), 0);
    }

    #[test]
    fn closed_popup_footer_moves_to_bottom_without_changing_terminal() {
        let screen = composer();
        let before = screen.visible_rows();
        let padding = codex_inline_bottom_padding(&screen);
        assert_eq!(padding, 5);
        let view = TerminalViewport::new(&screen, 0, padding);
        assert_eq!(view.live_row(6), Some(11));
        assert_eq!(view.live_row(screen.cursor_row()), Some(9));
        assert_eq!(view.cell(&screen, 9, 0).ch, '›');
        assert_eq!(view.buffer_row(0), None);
        assert_eq!(view.cell(&screen, 0, 0).ch, ' ');
        assert_eq!(view.buffer_row(5), Some(0));
        assert_eq!(screen.visible_rows(), before);
        assert_eq!((screen.cursor_row(), screen.cursor_col()), (4, 2));
    }

    #[test]
    fn all_retained_history_is_reachable_without_top_padding_duplicates() {
        let mut parser = VtParser::new(composer());
        parser.feed(b"\x1b[12;1H\r\n\r\n\r\n\r\n\r\n\r\n\r\n\r\n\r\n\r\n");
        parser.feed("\x1b[2J\x1b[5;1H› draft\x1b[7;1H  ? for shortcuts\x1b[5;4H".as_bytes());
        let screen = parser.into_sink();
        let padding = codex_inline_bottom_padding(&screen);
        let tail = TerminalViewport::new(&screen, 0, padding);
        assert_eq!(tail.max_scroll(), 5);
        let oldest = TerminalViewport::new(&screen, tail.max_scroll(), padding);
        assert_eq!(oldest.buffer_row(0), Some(0));
        let rows: std::collections::BTreeSet<_> = (0..=tail.max_scroll())
            .flat_map(|scroll| {
                let view = TerminalViewport::new(&screen, scroll, padding);
                (0..screen.size().rows).filter_map(move |row| view.buffer_row(row))
            })
            .collect();
        assert!((0..17).all(|row| rows.contains(&row)));
    }

    #[test]
    fn unknown_footer_history_prompt_and_colored_blank_are_not_cropped() {
        for bytes in [
            "\x1b[5;1H› input\x1b[7;1H  ordinary output\x1b[5;3H",
            "\x1b[5;1H> shell\x1b[7;1H  ? for shortcuts\x1b[5;3H",
            "\x1b[5;1H› old message\x1b[7;1H  ? for shortcuts\x1b[9;1Hnew output",
            "\x1b[5;1H› input\x1b[7;1H  ? for shortcuts\x1b[12;1H\x1b[44m \x1b[0m\x1b[5;3H",
        ] {
            assert_eq!(codex_inline_bottom_padding(&screen(bytes)), 0, "{bytes:?}");
        }
    }

    #[test]
    fn alt_mouse_hidden_cursor_and_partial_scroll_regions_keep_original_grid() {
        for mode in [
            "\x1b[?1049h",
            "\x1b[?1000h",
            "\x1b[?1002h",
            "\x1b[?1003h",
            "\x1b[?25l",
            "\x1b[2;11r",
        ] {
            let mut parser = VtParser::new(composer());
            parser.feed(mode.as_bytes());
            assert_eq!(codex_inline_bottom_padding(parser.sink()), 0, "{mode:?}");
        }
    }

    #[test]
    fn multiline_cursor_maps_back_to_original_buffer_row() {
        let screen =
            screen("\x1b[4;1H› line one\x1b[5;1H  line two\x1b[7;1H  ? for shortcuts\x1b[5;5H");
        let padding = codex_inline_bottom_padding(&screen);
        assert_eq!(padding, 5);
        let view = TerminalViewport::new(&screen, 0, padding);
        assert_eq!(view.buffer_row(view.live_row(4).unwrap()), Some(4));
    }

    #[test]
    fn actual_codex_conpty_popup_close_keeps_caret_at_same_display_row_and_dsr_real() {
        use std::sync::{Arc, Mutex};

        let bytes = include_bytes!("../tests/fixtures/codex-inline-0.163-conpty.ansi");
        let clear = b"\x1b[?2026h\x1b[6;1H\x1b[J";
        let split = bytes
            .windows(clear.len())
            .rposition(|part| part == clear)
            .unwrap();
        let mut parser = VtParser::new(ScreenBuffer::new(ScreenSize {
            cols: 140,
            rows: 40,
        }));
        parser.feed(&bytes[..split]);
        let before = parser.sink();
        assert_eq!((before.cursor_row(), before.cursor_col()), (24, 100));
        let popup_padding = codex_inline_bottom_padding(before);
        assert_eq!(popup_padding, 13);
        assert_eq!(
            TerminalViewport::new(before, 0, popup_padding).live_row(24),
            Some(37)
        );
        parser.feed(&bytes[split..]);
        let after = parser.sink();
        assert_eq!((after.cursor_row(), after.cursor_col()), (7, 2));
        let padding = codex_inline_bottom_padding(after);
        assert_eq!(padding, 30);
        let view = TerminalViewport::new(after, 0, padding);
        assert_eq!(view.live_row(7), Some(37));
        assert_eq!(view.live_row(9), Some(39));
        assert_eq!(view.cell(after, 37, 0).ch, '›');
        assert_eq!(
            after.size(),
            ScreenSize {
                cols: 140,
                rows: 40
            }
        );
        if let Some(directory) = std::env::var_os("MUXDOCK_VIEWPORT_ARTIFACT_DIR") {
            write_fixture_preview(after, view, std::path::Path::new(&directory));
        }

        let replies = Arc::new(Mutex::new(String::new()));
        let captured = Arc::clone(&replies);
        parser
            .sink_mut()
            .set_reply_writer(move |reply| captured.lock().unwrap().push_str(reply));
        parser.feed(b"\x1b[6n");
        assert_eq!(
            &*replies.lock().unwrap(),
            "\x1b[8;3R",
            "DSR reports the real PTY cursor, never display row 38"
        );
    }

    #[test]
    fn actual_narrow_conpty_wrapped_composer_and_truncated_footer_stay_aligned() {
        let bytes = include_bytes!("../tests/fixtures/codex-inline-0.163-conpty-80.ansi");
        let clear = b"\x1b[?2026h\x1b[6;1H\x1b[J";
        let split = bytes
            .windows(clear.len())
            .rposition(|part| part == clear)
            .unwrap();
        let mut parser = VtParser::new(ScreenBuffer::new(ScreenSize { cols: 80, rows: 40 }));
        parser.feed(&bytes[..split]);
        let before = parser.sink();
        assert_eq!((before.cursor_row(), before.cursor_col()), (25, 29));
        let padding = codex_inline_bottom_padding(before);
        assert_eq!(padding, 12);
        let view = TerminalViewport::new(before, 0, padding);
        assert_eq!(view.live_row(25), Some(37));
        // The captured startup writes five newlines inside DECSTBM 1;5,
        // retaining one row before Mentions opens. Pointer/selection mapping
        // returns an absolute buffer row, not the live-grid cursor row.
        assert_eq!(before.scrollback_rows(), 1);
        let cursor_buffer_row =
            u32::try_from(before.scrollback_rows()).unwrap() + u32::from(before.cursor_row());
        assert_eq!(view.buffer_row(37), Some(cursor_buffer_row));
        assert_eq!(view.cell(before, 36, 0).ch, '›');
        parser.feed(&bytes[split..]);
        let after = parser.sink();
        let padding = codex_inline_bottom_padding(after);
        assert_eq!(padding, 30);
        assert_eq!(
            TerminalViewport::new(after, 0, padding).live_row(after.cursor_row()),
            Some(37)
        );
    }

    /// Optional inspection artifact from the real VT replay and production
    /// coordinate map. This is a cell-layout preview, not GPU/IME acceptance.
    fn write_fixture_preview(
        screen: &ScreenBuffer,
        anchored: TerminalViewport,
        directory: &std::path::Path,
    ) {
        use std::fmt::Write;

        let raw = TerminalViewport::new(screen, 0, 0);
        let mut svg = String::from(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"2272\" height=\"704\" viewBox=\"0 0 2272 704\"><rect width=\"2272\" height=\"704\" fill=\"#181818\"/><g font-family=\"Consolas,monospace\" font-size=\"13\" fill=\"#dcdcdc\">",
        );
        for (view, left, label) in [
            (raw, 16, "Captured Codex PTY after Ctrl+U"),
            (
                anchored,
                1152,
                "MuxDock mapped view: same buffer, caret and footer at bottom",
            ),
        ] {
            write!(
                svg,
                "<text x=\"{left}\" y=\"24\" fill=\"#57c7ff\">{label}</text>"
            )
            .unwrap();
            for row in 0..screen.size().rows {
                for col in 0..screen.size().cols {
                    let cell = view.cell(screen, row, col);
                    if cell.width == 0 || matches!(cell.ch, ' ' | '\0') {
                        continue;
                    }
                    let text = match cell.ch {
                        '&' => "&amp;".into(),
                        '<' => "&lt;".into(),
                        '>' => "&gt;".into(),
                        ch => ch.to_string(),
                    };
                    write!(
                        svg,
                        "<text x=\"{}\" y=\"{}\">{text}</text>",
                        left + u32::from(col) * 8,
                        52 + u32::from(row) * 16
                    )
                    .unwrap();
                }
            }
            let y = 40 + u32::from(view.live_row(screen.cursor_row()).unwrap()) * 16;
            write!(
                svg,
                "<rect x=\"{}\" y=\"{y}\" width=\"2\" height=\"16\" fill=\"#32baff\"/>",
                left + u32::from(screen.cursor_col()) * 8
            )
            .unwrap();
        }
        svg.push_str("</g></svg>");
        std::fs::create_dir_all(directory).unwrap();
        std::fs::write(directory.join("codex-inline-ctrl-u-before-after.svg"), svg).unwrap();
    }
}
