//! Render a [`Selection`] over a [`ScreenBuffer`] (plus its companion
//! wrap-bit arrays) into a plain-text string suitable for the clipboard.
//!
//! Linear selections collapse soft-wrapped runs into one logical line
//! (no `\n` between wrap segments) and trim trailing whitespace per
//! emitted line. Agent TUIs normally preserve one line per visual row because
//! their repaint wrap bits are not authoritative, but a selection spanning
//! only one logical soft-wrapped line is safe to rejoin (for example, copying
//! one long command). Alternate-screen selections remain fully WYSIWYG.
//! In agent panes a URL or path the TUI broke across rows is rejoined without
//! the continuation indent, and the margin every copied line shares is
//! removed (ADR-0229).
//! Block selections emit a rectangle, one line per visual row, no trimming.

use muxdock_core::vt::screen::{Cell, ScreenBuffer};

use crate::terminal_state::{LogicalLine, Selection, TerminalState};

/// A bounded keyboard edit that removes one terminal-owned visual selection.
///
/// `move_left` places the foreground editor's cursor immediately after the
/// selected text; `backspaces` then removes the selected display glyphs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SelectionEditPlan {
    pub move_left: usize,
    pub backspaces: usize,
}

/// Read the cells of buffer-space row `row` from either scrollback or
/// the live screen. Returns an empty `Vec` for out-of-range rows.
fn row_cells(screen: &ScreenBuffer, row: u32) -> Vec<Cell> {
    let scrollback = screen.scrollback_rows();
    let size = screen.size();
    if (row as usize) < scrollback {
        screen.scrollback_row(row as usize).to_vec()
    } else {
        let r = row as usize - scrollback;
        if r >= size.rows as usize {
            return Vec::new();
        }
        #[allow(clippy::cast_possible_truncation)]
        (0..size.cols).map(|c| *screen.cell(r as u16, c)).collect()
    }
}

fn matching_prefix_cols(cells: &[Cell], required_prefix: &str) -> Option<u16> {
    if required_prefix.is_empty() {
        return None;
    }

    let mut col = 0_usize;
    for ch in required_prefix.chars() {
        let cell = cells.get(col)?;
        if cell.width == 0 || cell.ch != ch {
            return None;
        }
        col = col.checked_add(usize::from(cell.width))?;
    }
    u16::try_from(col).ok()
}

fn display_glyph_count(cells: &[Cell], from: u16, to_exclusive: u16) -> Option<usize> {
    if from > to_exclusive {
        return None;
    }
    let slice = cells.get(usize::from(from)..usize::from(to_exclusive))?;
    Some(slice.iter().filter(|cell| cell.width != 0).count())
}

/// Build a safe single-row edit plan for a selection in a terminal composer.
///
/// Screen coordinates normally cannot prove that selected output is editable.
/// This helper therefore requires the selection to be on the visible live
/// cursor row, at the tail viewport, after an exact caller-supplied composer
/// prefix, and wholly before or at the real PTY cursor. It rejects block and
/// multi-row selections. Wide glyph continuation cells count as part of one
/// editor character, so Chinese text needs one Backspace per glyph rather than
/// one per terminal cell.
#[must_use]
pub fn cursor_adjacent_selection_edit_plan(
    screen: &ScreenBuffer,
    state: &TerminalState,
    required_prefix: &str,
) -> Option<SelectionEditPlan> {
    if state.scroll_back != 0
        || !screen.cursor_visible()
        || state.drag.is_some()
        || state.selection_on_alt != Some(screen.on_alt_screen())
    {
        return None;
    }

    let selection = state.selection.as_ref()?;
    let Selection::Linear { .. } = selection else {
        return None;
    };
    let (start, end) = selection.normalized();
    if start.row != end.row || start.col == end.col {
        return None;
    }

    let cursor_row = u32::try_from(screen.scrollback_rows())
        .ok()?
        .checked_add(u32::from(screen.cursor_row()))?;
    let cursor_col = screen.cursor_col();
    if start.row != cursor_row || end.row != cursor_row || end.col > cursor_col {
        return None;
    }

    let cells = row_cells(screen, cursor_row);
    let protected_cols = matching_prefix_cols(&cells, required_prefix)?;
    if start.col < protected_cols {
        return None;
    }

    let backspaces = display_glyph_count(&cells, start.col, end.col)?;
    if backspaces == 0 {
        return None;
    }
    let move_left = display_glyph_count(&cells, end.col, cursor_col)?;

    Some(SelectionEditPlan {
        move_left,
        backspaces,
    })
}

fn row_wrapped(screen: &ScreenBuffer, row: u32) -> bool {
    let scrollback = screen.scrollback_rows();
    if (row as usize) < scrollback {
        screen.scrollback_row_wrapped(row as usize)
    } else {
        #[allow(clippy::cast_possible_truncation)]
        let r = (row - scrollback as u32) as u16;
        screen.row_wrapped(r)
    }
}

/// Classic agent renderers can repaint a visual row after the terminal has
/// marked it as a soft-wrap source, which clears the wrap bit even though the
/// row is still visibly full and the next row continues its text. Keep a
/// conservative visual fallback for that case. It is only used by the
/// agent-specific WYSIWYG policy; plain shells continue to trust the parser's
/// explicit wrap bits.
fn looks_like_repainted_soft_wrap(screen: &ScreenBuffer, row: u32) -> bool {
    let cols = screen.size().cols as usize;
    if row_wrapped(screen, row) {
        return true;
    }
    if cols == 0 {
        return false;
    }

    let current = row_cells(screen, row);
    let next = row_cells(screen, row.saturating_add(1));
    current.len() >= cols
        && current[..cols]
            .iter()
            .all(|cell| cell.width != 0 && cell.ch != '\0')
        // A hard newline after a shorter, padded visual row is common in
        // agent output. Require the inferred wrap source to end in a visible
        // glyph so that those rows remain separate.
        && current[cols - 1].ch != ' '
        && current[cols - 1].ch != '\t'
        && next.first().is_some_and(|cell| cell.width != 0 && cell.ch != '\0')
}

fn push_visible_chars(out: &mut String, cells: &[Cell], from: u16, to_exclusive: u16) {
    let lo = (from as usize).min(cells.len());
    let hi = (to_exclusive as usize).min(cells.len());
    for c in &cells[lo..hi] {
        if c.width == 0 {
            continue;
        }
        if c.ch == '\0' {
            out.push(' ');
        } else {
            out.push(c.ch);
        }
    }
}

fn trim_trailing_ws(s: &mut String) {
    let trimmed_len = s.trim_end_matches([' ', '\t']).len();
    s.truncate(trimmed_len);
}

/// Collapse a trailing run of spaces/tabs to a single space. Used at a
/// soft-wrap join: a TUI word-wraps by padding the rest of the row with
/// spaces, so the wrap source row ends in pad. Collapsing to one space (not
/// zero) drops the pad blob while preserving the word boundary it stands for.
/// A row that wraps mid-token (no trailing space) is left untouched.
fn collapse_trailing_ws_to_space(s: &mut String) {
    let trimmed_len = s.trim_end_matches([' ', '\t']).len();
    if trimmed_len < s.len() {
        s.truncate(trimmed_len);
        s.push(' ');
    }
}

/// Top-level: render the selection over `screen` into a String.
///
/// `force_wysiwyg` makes a multi-logical-line selection emit one line per
/// visual row. A selection containing only soft-wrap boundaries is rejoined so
/// one long command copies as one line. Callers set the flag for agent TUIs
/// (Claude Code / Codex / `OpenCode`) — see
/// [`muxdock_core::tool::ToolKind::wysiwyg_copy`] — whose classic renderer repaints
/// the primary screen, leaving unreliable `wrapped` bits. It has no effect on a
/// block selection (already WYSIWYG) or when the alt screen is active.
#[must_use]
pub fn render_selection_to_string(
    screen: &ScreenBuffer,
    sel: &Selection,
    force_wysiwyg: bool,
) -> String {
    match sel {
        Selection::Linear { .. } => render_linear(screen, sel, force_wysiwyg),
        Selection::Block { .. } => render_block(screen, sel),
    }
}

/// Characters that can continue a URL or path broken across rows: printable
/// ASCII without the space.
const fn is_token_char(ch: char) -> bool {
    ch.is_ascii_graphic()
}

/// Agent TUIs wrap their own output and indent every continuation row, so a
/// long URL or path is cut into pieces with layout spaces between them
/// (ADR-0229). True when `row` ends inside such a token and `row + 1` holds
/// the rest:
///
/// - the line so far ends in an ASCII token that looks like a URL or path
///   (`://`, `/` or `\`);
/// - the next row, after its indent, starts with token characters;
/// - that piece would not have fit after the token on `row`. Had it fit,
///   the TUI would have printed it there, so the row break is not a line
///   the app started on purpose.
fn continues_wrapped_token(screen: &ScreenBuffer, row: u32, line_so_far: &str) -> bool {
    let cols = usize::from(screen.size().cols);
    let tail = line_so_far
        .trim_end_matches([' ', '\t'])
        .rsplit([' ', '\t'])
        .next()
        .unwrap_or("");
    if tail.is_empty()
        || !tail.chars().all(is_token_char)
        || !(tail.contains("://") || tail.contains('/') || tail.contains('\\'))
    {
        return false;
    }
    let current = row_cells(screen, row);
    let Some(last) = current
        .iter()
        .rposition(|cell| cell.width != 0 && cell.ch != ' ' && cell.ch != '\0')
    else {
        return false;
    };
    let used = last + 1;
    let next = row_cells(screen, row.saturating_add(1));
    let piece = next
        .iter()
        .skip_while(|cell| cell.width != 0 && cell.ch == ' ')
        .take_while(|cell| cell.width == 1 && is_token_char(cell.ch))
        .count();
    piece > 0 && used + piece > cols
}

/// Remove the indentation every copied line shares. Agent TUIs indent their
/// whole message by a margin, and pasting it back should not carry that
/// margin; relative indentation (code blocks, nested lists) stays. The first
/// line starts at `first_col` of its row, so a selection that starts after
/// the margin counts as already past it.
fn dedent_lines(lines: &mut [String], first_col: u16) {
    let indent = |line: &str| line.len() - line.trim_start_matches(' ').len();
    let first_col = usize::from(first_col);
    let Some(common) = lines
        .iter()
        .enumerate()
        .filter(|(_, line)| !line.trim().is_empty())
        .map(|(i, line)| {
            if i == 0 {
                indent(line) + first_col
            } else {
                indent(line)
            }
        })
        .min()
    else {
        return;
    };
    for (i, line) in lines.iter_mut().enumerate() {
        let strip = if i == 0 {
            common.saturating_sub(first_col)
        } else {
            common
        };
        let remove = indent(line).min(strip);
        line.drain(..remove);
    }
}

fn render_linear(screen: &ScreenBuffer, sel: &Selection, force_wysiwyg: bool) -> String {
    let (start, end) = sel.normalized();
    let cols = screen.size().cols;
    // Soft-wrap rejoin only applies to streaming output on the PRIMARY screen.
    // On the ALTERNATE screen a full-screen TUI (less, vim, …) positions every
    // visual row explicitly, and its per-row `wrapped` bits are unreliable
    // repaint artifacts — a scrolled-up pager leaves stale bits. `force_wysiwyg`
    // extends that same rule to agent TUIs (Claude Code, Codex, OpenCode) which
    // repaint the *primary* screen via their classic renderer (ADR-0015), where
    // `on_alt_screen()` is false. Honoring stale bits collapsed distinct
    // on-screen lines (and ate blank rows) on copy — the "selected dozens of
    // rows, pasted 9 lines" bug. Such multi-logical-line copy must be WYSIWYG.
    // A selection with no hard boundary is one logical line, however, so its
    // visual wrapping is safe and desirable to rejoin (copying one command
    // must not introduce a newline and indentation at the wrap point).
    let has_hard_boundary = (start.row..end.row).any(|row| {
        if force_wysiwyg {
            !looks_like_repainted_soft_wrap(screen, row)
        } else {
            !row_wrapped(screen, row)
        }
    });
    let join_wraps = !screen.on_alt_screen() && (!force_wysiwyg || !has_hard_boundary);
    let mut lines: Vec<String> = Vec::new();
    let mut current_line = String::new();
    let mut continuing = false;

    for row in start.row..=end.row {
        let cells = row_cells(screen, row);
        #[allow(clippy::cast_possible_truncation)]
        let row_cols = cells.len().min(cols as usize) as u16;
        let from = if row == start.row { start.col } else { 0 };
        let to = if row == end.row {
            end.col.min(row_cols)
        } else {
            row_cols
        };

        let mut segment = String::new();
        push_visible_chars(&mut segment, &cells, from, to);
        if force_wysiwyg && continuing {
            // An agent TUI indents the rows it wraps itself; that indent is
            // layout, not text (ADR-0229).
            current_line.push_str(segment.trim_start_matches(' '));
        } else {
            current_line.push_str(&segment);
        }

        // Decide whether to break the line here. On the alt screen every row is
        // its own line (`join_wraps` false); otherwise a soft-wrap source row
        // keeps accumulating into the current logical line.
        let last_row = row == end.row;
        let wrapped = join_wraps
            && (row_wrapped(screen, row)
                || (force_wysiwyg && looks_like_repainted_soft_wrap(screen, row)));
        let broken_token =
            force_wysiwyg && !last_row && continues_wrapped_token(screen, row, &current_line);
        if last_row || !(wrapped || broken_token) {
            trim_trailing_ws(&mut current_line);
            lines.push(std::mem::take(&mut current_line));
            continuing = false;
        } else {
            // This row was a soft-wrap source → keep accumulating into
            // current_line; the next row continues it. Collapse this
            // segment's trailing pad to a single space so a wrap-point blob
            // never lands in the middle of the joined logical line. A token
            // broken mid-way has no pad and continues with no space.
            if broken_token && !wrapped {
                trim_trailing_ws(&mut current_line);
            } else {
                collapse_trailing_ws_to_space(&mut current_line);
            }
            continuing = true;
        }
    }

    if force_wysiwyg {
        dedent_lines(&mut lines, start.col);
    }
    lines.join("\n")
}

fn render_block(screen: &ScreenBuffer, sel: &Selection) -> String {
    let (start, end) = sel.normalized();
    let min_col = start.col.min(end.col);
    let max_col = start.col.max(end.col).saturating_add(1); // exclusive
    let cols = screen.size().cols;
    let mut out = String::new();
    for row in start.row..=end.row {
        let cells = row_cells(screen, row);
        #[allow(clippy::cast_possible_truncation)]
        let row_cols = cells.len().min(cols as usize) as u16;
        let to = max_col.min(row_cols);
        let mut line = String::new();
        push_visible_chars(&mut line, &cells, min_col, to);
        if row != start.row {
            out.push('\n');
        }
        out.push_str(&line);
    }
    out
}

/// Build the logical-line view of the entire (scrollback ++ live) buffer
/// for Find. Soft-wrapped rows are joined into one logical line.
#[must_use]
pub fn build_logical_lines(screen: &ScreenBuffer) -> Vec<LogicalLine> {
    let scrollback = screen.scrollback_rows();
    let size = screen.size();
    let total = scrollback + size.rows as usize;
    let mut out: Vec<LogicalLine> = Vec::new();
    let mut current: Option<LogicalLine> = None;
    #[allow(clippy::cast_possible_truncation)]
    for row in 0..total as u32 {
        let cells = row_cells(screen, row);
        let wrapped = row_wrapped(screen, row);
        let mut text = String::new();
        let mut widths: Vec<u8> = Vec::new();
        let mut len: u16 = 0;
        for c in &cells {
            if c.width == 0 {
                continue;
            }
            if c.ch == '\0' {
                text.push(' ');
            } else {
                text.push(c.ch);
            }
            widths.push(c.width);
            len = len.saturating_add(u16::from(c.width));
        }
        if let Some(ref mut line) = current {
            line.text.push_str(&text);
            line.char_widths.extend_from_slice(&widths);
            line.row_starts.push(row);
            line.seg_lengths.push(len);
        } else {
            current = Some(LogicalLine {
                text,
                row_starts: vec![row],
                seg_lengths: vec![len],
                char_widths: widths,
            });
        }
        if !wrapped && let Some(line) = current.take() {
            out.push(line);
        }
    }
    if let Some(line) = current {
        out.push(line);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal_state::{Point, SelectMode, Selection};
    use muxdock_core::vt::{ScreenBuffer, ScreenSize, VtParser};

    fn make(cols: u16, rows: u16, text: &str) -> ScreenBuffer {
        let sb = ScreenBuffer::new(ScreenSize { cols, rows });
        let mut p = VtParser::new(sb);
        p.feed(text.as_bytes());
        p.into_sink()
    }

    fn lin(a: (u32, u16), b: (u32, u16)) -> Selection {
        Selection::Linear {
            anchor: Point { row: a.0, col: a.1 },
            head: Point { row: b.0, col: b.1 },
            mode: SelectMode::Char,
        }
    }

    #[test]
    fn linear_single_row_mid_to_mid() {
        let sb = make(12, 2, "hello world");
        // "hello world" is 11 chars; select cols 6..11 (exclusive) = "world"
        let s = render_selection_to_string(&sb, &lin((0, 6), (0, 11)), false);
        assert_eq!(s, "world");
    }

    #[test]
    fn linear_soft_wrap_collapses_to_one_line() {
        // 4-wide: "ABCD" wraps "EFG" → "ABCD\nEFG" but wrapped bit set,
        // so the selection text should join them.
        let sb = make(4, 3, "ABCDEFG");
        // Select cols 0..3 on row 0, then row 1 cols 0..3 (== "EFG ").
        let s = render_selection_to_string(&sb, &lin((0, 0), (1, 3)), false);
        assert_eq!(s, "ABCDEFG");
    }

    #[test]
    fn primary_agent_single_logical_line_rejoins_soft_wrap() {
        // A single long command in an agent response is one logical line even
        // when it occupies multiple visual rows. Copying it must not inject a
        // newline at the terminal-width boundary.
        let sb = make(4, 3, "ABCDEFG");
        assert!(!sb.on_alt_screen(), "precondition: primary screen");
        let s = render_selection_to_string(&sb, &lin((0, 0), (1, 3)), true);
        assert_eq!(s, "ABCDEFG");
    }

    #[test]
    fn primary_agent_rejoins_a_repainted_soft_wrap() {
        // A classic renderer may home to the first visual row and repaint it,
        // clearing the parser's wrap bit even though the next row still holds
        // the continuation. The full row plus continuation is still one
        // visual command and must copy without an inserted newline.
        let sb = make(4, 3, "ABCDEFG\x1b[HABCD");
        assert!(!sb.row_wrapped(0), "repaint clears the stale wrap bit");
        let s = render_selection_to_string(&sb, &lin((0, 0), (1, 3)), true);
        assert_eq!(s, "ABCDEFG");
    }

    #[test]
    fn force_wysiwyg_preserves_every_row_of_a_multi_wrap_selection() {
        // Closer to the live bug: several long lines each autowrap on the
        // primary screen. Without the flag they collapse to one logical line;
        // with it every visual row survives because the selection contains a
        // hard line boundary, so dozens of selected rows do not collapse.
        // 4-wide: "AAAA" wraps "aa", "BBBB" wraps "bb" → 4 visual rows.
        let sb = make(4, 5, "AAAAaa\r\nBBBBbb");
        assert!(!sb.on_alt_screen());
        let joined = render_selection_to_string(&sb, &lin((0, 0), (3, 2)), false);
        assert_eq!(joined, "AAAAaa\nBBBBbb", "shell rejoins each wrapped line");
        let wysiwyg = render_selection_to_string(&sb, &lin((0, 0), (3, 2)), true);
        assert_eq!(
            wysiwyg, "AAAA\naa\nBBBB\nbb",
            "agent copy keeps all four visual rows"
        );
    }

    /// Claude Code's reply with an invite link, as the user copied it on
    /// 2026-11-25 (shortened): a 2-column margin, the link cut at the last
    /// column twice, each continuation indented by the same margin.
    const CLAUDE_LINK_REPLY: &str = "  see below:\r\n\r\n  https://ex.com/a#b\r\n  cdefghijklmnopqrst\r\n  uvwxyz\r\n\r\n  then run it";

    #[test]
    fn agent_copy_rejoins_a_link_the_tui_cut_across_rows() {
        let sb = make(20, 8, CLAUDE_LINK_REPLY);
        let s = render_selection_to_string(&sb, &lin((0, 0), (6, 20)), true);
        assert_eq!(
            s,
            "see below:\n\nhttps://ex.com/a#bcdefghijklmnopqrstuvwxyz\n\nthen run it"
        );
    }

    #[test]
    fn agent_copy_of_only_the_link_has_no_spaces() {
        let sb = make(20, 8, CLAUDE_LINK_REPLY);
        let link = "https://ex.com/a#bcdefghijklmnopqrstuvwxyz";
        let from_margin = render_selection_to_string(&sb, &lin((2, 0), (4, 8)), true);
        assert_eq!(from_margin, link);
        let from_link = render_selection_to_string(&sb, &lin((2, 2), (4, 8)), true);
        assert_eq!(from_link, link);
    }

    #[test]
    fn agent_copy_rejoins_a_path_broken_after_a_slash() {
        // Codex breaks at a slash, leaving the row short of the edge:
        // `"$HOME/log/` + `xcom_cron.log"` would not have fit in 30 columns.
        let sb = make(30, 3, "  run >> \"$HOME/log/\r\n  xcom_cron.log\" 2>&1");
        let s = render_selection_to_string(&sb, &lin((0, 0), (1, 30)), true);
        assert_eq!(s, "run >> \"$HOME/log/xcom_cron.log\" 2>&1");
    }

    #[test]
    fn agent_copy_keeps_separate_paths_and_relative_indent() {
        // Each path would have fit after the other, so the rows are lines the
        // app printed on purpose.
        let sb = make(30, 3, "  /usr/bin/\r\n  /usr/lib/");
        let paths = render_selection_to_string(&sb, &lin((0, 0), (1, 30)), true);
        assert_eq!(paths, "/usr/bin/\n/usr/lib/");

        let sb = make(30, 3, "  def f():\r\n      return 1");
        let code = render_selection_to_string(&sb, &lin((0, 0), (1, 30)), true);
        assert_eq!(code, "def f():\n    return 1");
    }

    #[test]
    fn shell_copy_keeps_indent_and_row_breaks() {
        let sb = make(20, 8, CLAUDE_LINK_REPLY);
        let s = render_selection_to_string(&sb, &lin((2, 0), (4, 8)), false);
        assert_eq!(s, "  https://ex.com/a#b\n  cdefghijklmnopqrst\n  uvwxyz");
    }

    #[test]
    fn alt_screen_keeps_soft_wrapped_rows_as_separate_lines() {
        // On the ALTERNATE screen a TUI (Claude Code, Codex, …) positions each
        // visual row explicitly, and its `wrapped` bits are unreliable repaint
        // artifacts — a scrolled-up pager leaves stale wrap bits that the copy
        // logic was rejoining, collapsing distinct on-screen lines (and eating
        // blank rows) on Ctrl+C / drag-copy. This is the reported bug: a 17-row
        // selection copied as 7 lines. Copy from the alt screen must be WYSIWYG:
        // one line per visual row, NO soft-wrap rejoin.
        //
        // Same input as `linear_soft_wrap_collapses_to_one_line`, but on the alt
        // screen (`?1049h`): "ABCDEFG" autowraps → row0 "ABCD" (wrapped bit set),
        // row1 "EFG". Primary collapses to "ABCDEFG"; alt must stay split.
        let sb = make(4, 3, "\x1b[?1049hABCDEFG");
        assert!(
            sb.on_alt_screen(),
            "precondition: buffer is on the alt screen"
        );
        let s = render_selection_to_string(&sb, &lin((0, 0), (1, 3)), false);
        assert_eq!(s, "ABCD\nEFG", "alt-screen rows must not be rejoined");
    }

    #[test]
    fn copy_spans_alt_screen_scrollback() {
        // End-to-end of ADR-0014: once the alt screen retains its scroll-out,
        // a selection reaching up into the alt scrollback copies the
        // scrolled-off transcript, not just the visible window.
        // 4×2 alt screen, print 4 lines: "AA","BB" ride into the alt
        // scrollback, "CC","DD" stay visible (buffer rows 0,1 = scrollback,
        // 2,3 = live). Selecting all four must copy every line.
        let sb = make(4, 2, "\x1b[?1049hAA\r\nBB\r\nCC\r\nDD");
        assert!(sb.on_alt_screen());
        assert_eq!(
            sb.scrollback_rows(),
            2,
            "two rows rode into the alt scrollback"
        );
        let s = render_selection_to_string(&sb, &lin((0, 0), (3, 4)), false);
        assert_eq!(
            s, "AA\nBB\nCC\nDD",
            "copy reaches the retained alt scrollback"
        );
    }

    #[test]
    fn linear_soft_wrap_collapses_trailing_pad_at_join() {
        // A TUI (Claude Code) word-wraps by padding the rest of the row with
        // spaces, so the wrap source row ends in a run of spaces. Joining must
        // collapse that run to a SINGLE space, else a pad blob lands mid-line
        // (the reported bug). Collapsing to one — not zero — preserves the
        // word boundary the pad stands in for.
        // 8-wide: "AB" + 6 pad spaces fills row 0 (wrapped), "CD" on row 1.
        let sb = make(8, 3, "AB      CD");
        let s = render_selection_to_string(&sb, &lin((0, 0), (1, 2)), false);
        assert_eq!(s, "AB CD", "trailing pad run must collapse to one space");
    }

    #[test]
    fn linear_soft_wrap_collapses_pad_across_multiple_wraps() {
        // A real paragraph wraps many times; the collapse must hold across the
        // whole accumulation, not just the first join.
        // 8-wide: "aa"+pad | "bb"+pad | "cc" → "aa bb cc".
        let sb = make(8, 4, "aa      bb      cc");
        let s = render_selection_to_string(&sb, &lin((0, 0), (2, 2)), false);
        assert_eq!(s, "aa bb cc");
    }

    #[test]
    fn linear_soft_wrap_preserves_single_boundary_space() {
        // The collapse must keep a genuine word-boundary space at the wrap:
        // 6-wide "Hello world" → row 0 "Hello " (space at col 5) wraps to
        // "world". Joining must yield "Hello world", never "Helloworld".
        let sb = make(6, 3, "Hello world");
        let s = render_selection_to_string(&sb, &lin((0, 0), (1, 5)), false);
        assert_eq!(s, "Hello world");
    }

    #[test]
    fn linear_hard_newline_preserved() {
        let sb = make(8, 3, "AB\r\nCD");
        let s = render_selection_to_string(&sb, &lin((0, 0), (1, 2)), false);
        assert_eq!(s, "AB\nCD");
    }

    #[test]
    fn linear_trims_trailing_whitespace_per_line() {
        let sb = make(10, 3, "AB   \r\nCD   ");
        let s = render_selection_to_string(&sb, &lin((0, 0), (1, 10)), false);
        assert_eq!(s, "AB\nCD");
    }

    #[test]
    fn block_three_rows_joined_by_newlines() {
        let sb = make(10, 4, "ABCDE\r\nABCDE\r\nABCDE");
        let s = render_selection_to_string(
            &sb,
            &Selection::Block {
                anchor: Point { row: 0, col: 1 },
                head: Point { row: 2, col: 3 },
            },
            false,
        );
        assert_eq!(s, "BCD\nBCD\nBCD");
    }

    #[test]
    fn repaint_does_not_join_rewritten_lines() {
        // Reproduces the dock/Claude-Code copy bug: a TUI repaints rows that
        // had previously autowrapped, leaving stale `wrapped` bits. Copying a
        // selection over them must NOT collapse the rows into one logical line.
        //
        // Sequence on a 4-wide grid:
        //   "ABCDE"      → row 0 "ABCD" autowraps (wrapped=true), 'E' on row 1
        //   home + ED    → erase screen (under the bug, wrapped[0] survives)
        //   "XY\r\nZW"   → two distinct short lines
        let sb = make(4, 3, "ABCDE\x1b[H\x1b[JXY\x1b[2;1HZW");
        // Select rows 0..=1 fully.
        let s = render_selection_to_string(&sb, &lin((0, 0), (1, 4)), false);
        assert_eq!(s, "XY\nZW", "rewritten rows must stay separate lines");
    }

    #[test]
    fn cjk_wide_chars_emit_leading_only() {
        let sb = make(10, 2, "你好world");
        // Cols: 你=2-wide at 0..2, 好=2-wide at 2..4, w..d at 4..9.
        let s = render_selection_to_string(&sb, &lin((0, 0), (0, 9)), false);
        assert_eq!(s, "你好world");
    }

    fn edit_state(selection: Selection) -> TerminalState {
        let mut state = TerminalState::default();
        state.selection = Some(selection);
        state.selection_on_alt = Some(false);
        state
    }

    #[test]
    fn cursor_adjacent_ascii_selection_builds_a_bounded_edit_plan() {
        let sb = make(20, 2, "› abcdef");
        let state = edit_state(lin((0, 4), (0, 6))); // "cd", with "ef" after it.

        assert_eq!(
            cursor_adjacent_selection_edit_plan(&sb, &state, "› "),
            Some(SelectionEditPlan {
                move_left: 2,
                backspaces: 2,
            })
        );
    }

    #[test]
    fn cursor_adjacent_cjk_selection_counts_glyphs_not_cells() {
        let sb = make(20, 2, "› 甲乙丙丁");
        // 乙丙 occupy cells 4..8; 丁 occupies cells 8..10. Each wide glyph
        // is one foreground-editor movement/deletion despite using two cells.
        let state = edit_state(lin((0, 4), (0, 8)));

        assert_eq!(
            cursor_adjacent_selection_edit_plan(&sb, &state, "› "),
            Some(SelectionEditPlan {
                move_left: 1,
                backspaces: 2,
            })
        );
    }

    #[test]
    fn cursor_adjacent_edit_rejects_non_composer_geometry() {
        let sb = make(20, 2, "› abcdef");

        let prefix = edit_state(lin((0, 0), (0, 3)));
        assert_eq!(
            cursor_adjacent_selection_edit_plan(&sb, &prefix, "› "),
            None,
            "the protected composer prefix is immutable"
        );

        let mut scrolled = edit_state(lin((0, 4), (0, 6)));
        scrolled.scroll_back = 1;
        assert_eq!(
            cursor_adjacent_selection_edit_plan(&sb, &scrolled, "› "),
            None,
            "scrollback coordinates are not an editable composer"
        );

        let wrong_prefix = edit_state(lin((0, 4), (0, 6)));
        assert_eq!(
            cursor_adjacent_selection_edit_plan(&sb, &wrong_prefix, "❯ "),
            None,
            "the live row must carry the caller's exact composer prefix"
        );

        let multiline = edit_state(lin((0, 4), (1, 2)));
        assert_eq!(
            cursor_adjacent_selection_edit_plan(&sb, &multiline, "› "),
            None,
            "multi-row screen selections remain copy-only"
        );
    }
}
