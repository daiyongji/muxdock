//! Visual wrapping for a Live Share relay pane zoomed past its fit (ADR-0237).
//!
//! The host program lays every line out at the host's width, so a viewer that
//! zooms in cannot reflow the text. Instead, a host row wider than the pane is
//! drawn as several pane rows, the way an editor wraps a long line. The host
//! grid and everything kept in host coordinates (selection, find, input) stay
//! as they are; only where a cell is drawn, and which host cell a pane cell
//! stands for, change.

/// One host cell as the layout needs it: the character and its width
/// (2 = first half of a wide character, 0 = its continuation).
pub type CellShape = (char, u8);

/// Horizontal rule characters. A row whose part past the pane edge is only
/// rule (Claude Code's input box borders) is cut at the edge, not wrapped, so
/// each border stays one row.
const RULE_CHARS: &[char] = &[
    '─', '━', '═', '-', '—', '╌', '╍', '┄', '┅', '┈', '┉', '▔', '▁',
];
/// Characters that may close a rule (corners, tees) without making it text.
const RULE_ENDS: &[char] = &['╮', '╯', '┐', '┘', '┤', '╗', '╝', '╣', '┃', '│', '║'];

/// Where the visible host rows of one frame are drawn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WrapLayout {
    /// Pane width in cells: each host row is cut into pieces this wide.
    cols: u16,
    /// Pane height in cells.
    rows: u16,
    host_cols: u16,
    /// Per visible host row (the viewport's visible-row index): where its
    /// pieces go, or `None` when none of them is in the pane.
    lines: Vec<Option<WrapLine>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct WrapLine {
    /// Pane row of the line's first pane row. Negative when its top rows are
    /// above the pane.
    first_row: i32,
    /// Pane rows the line takes.
    height: u16,
    /// Ordered by `start`. Host cells no piece covers (blanks at a break)
    /// are not drawn.
    pieces: Vec<Piece>,
}

/// Host columns `start..end` of a row, drawn from pane column `col` of the
/// line's pane row `row` (counted from its first row).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Piece {
    start: u16,
    end: u16,
    row: u16,
    col: u16,
}

/// A blank run at least this long separates a row's left and right text
/// (Claude Code's footer), not words.
const COLUMN_GAP: u16 = 4;
/// Right text ending this close to the host's edge counts as right-aligned.
const RIGHT_EDGE_SLACK: u16 = 4;
/// Blanks kept between left and right text that share a pane row.
const SHARED_ROW_GAP: u16 = 2;

/// What the layout is computed from.
pub struct WrapInput<'a> {
    pub host_cols: u16,
    pub host_rows: u16,
    /// Pane size in cells at the current zoom.
    pub pane_cols: u16,
    pub pane_rows: u16,
    /// Visible host row that must end at the bottom of the pane when the
    /// content does not fit: the last content row (the input line) at the live
    /// bottom, the last row while scrolled back (ADR-0219).
    pub anchor_row: u16,
    /// Visible host row and exclusive end column that must stay reachable:
    /// the cursor, extended by an IME composition. Its row wraps at least
    /// that far even where the cells are blank.
    pub keep: Option<(u16, u16)>,
    /// The host cell at a visible row and column.
    pub cell: &'a dyn Fn(u16, u16) -> CellShape,
}

impl WrapLayout {
    /// Lay out the visible host rows for a pane `pane_cols` × `pane_rows`.
    #[must_use]
    pub fn new(input: &WrapInput<'_>) -> Self {
        let cols = input.pane_cols.max(1);
        let rows = input.pane_rows;
        let pieces: Vec<Vec<Piece>> = (0..input.host_rows)
            .map(|row| {
                let mut used = used_cols(input, row);
                let keep_end = input
                    .keep
                    .filter(|&(keep_row, _)| keep_row == row)
                    .map(|(_, end)| end);
                if let Some(end) = keep_end {
                    used = used.max(end.min(input.host_cols));
                }
                // The input row is cut at fixed columns: the cursor may sit
                // on a typed blank, and a break that moved with the word
                // being typed would make the line jump.
                row_pieces(input, row, used, cols, keep_end.is_none())
            })
            .collect();
        let height = |pieces: &[Piece]| pieces.last().map_or(1, |piece| piece.row + 1);
        let mut lines = vec![None; usize::from(input.host_rows)];
        if input.host_rows == 0 || rows == 0 {
            return Self {
                cols,
                rows,
                host_cols: input.host_cols,
                lines,
            };
        }
        let anchor = usize::from(input.anchor_row.min(input.host_rows - 1));
        let through_anchor: usize = pieces[..=anchor]
            .iter()
            .map(|pieces| usize::from(height(pieces)))
            .sum();
        if through_anchor <= usize::from(rows) {
            // Everything up to the anchor fits: draw from the top, like an
            // unzoomed pane, and fill what is left with the rows below.
            let mut next = 0_i32;
            for (row, pieces) in pieces.into_iter().enumerate() {
                if next >= i32::from(rows) {
                    break;
                }
                let line_height = height(&pieces);
                lines[row] = Some(WrapLine {
                    first_row: next,
                    height: line_height,
                    pieces,
                });
                next = next.saturating_add(i32::from(line_height));
            }
        } else {
            // Keep the anchor row's last piece on the bottom pane row and
            // stack the rows above it until the pane is full.
            let mut end = i32::from(rows);
            for (row, pieces) in pieces.into_iter().enumerate().take(anchor + 1).rev() {
                if end <= 0 {
                    break;
                }
                let line_height = height(&pieces);
                let first_row = end - i32::from(line_height);
                lines[row] = Some(WrapLine {
                    first_row,
                    height: line_height,
                    pieces,
                });
                end = first_row;
            }
        }
        Self {
            cols,
            rows,
            host_cols: input.host_cols,
            lines,
        }
    }

    /// Pane width in cells.
    #[must_use]
    pub const fn cols(&self) -> u16 {
        self.cols
    }

    /// Pane cell (row, col) where host cell `col` of visible row `row` is
    /// drawn, or `None` when it is outside the pane.
    #[must_use]
    pub fn place(&self, row: u16, col: u16) -> Option<(u16, u16)> {
        let line = self.lines.get(usize::from(row))?.as_ref()?;
        let index = line
            .pieces
            .partition_point(|piece| piece.start <= col)
            .checked_sub(1)?;
        let piece = line.pieces[index];
        if col >= piece.end {
            return None;
        }
        let pane_row = line.first_row.checked_add(i32::from(piece.row))?;
        let pane_row = u16::try_from(pane_row).ok().filter(|&r| r < self.rows)?;
        let pane_col = u32::from(piece.col) + u32::from(col - piece.start);
        let pane_col = u16::try_from(pane_col).ok().filter(|&c| c < self.cols)?;
        Some((pane_row, pane_col))
    }

    /// Host (visible row, column) drawn at pane cell (`pane_row`,
    /// `pane_col`). A pane cell past the end of a piece, or below or above
    /// all content, maps to the nearest host cell, so selections and clicks
    /// in blank space still land on a row.
    #[must_use]
    pub fn host_cell(&self, pane_row: u16, pane_col: u16) -> Option<(u16, u16)> {
        let target = i32::from(pane_row);
        let mut nearest: Option<(u16, &WrapLine)> = None;
        for (row, line) in self.lines.iter().enumerate() {
            let Some(line) = line else { continue };
            let row = u16::try_from(row).ok()?;
            let end = line.first_row.saturating_add(i32::from(line.height));
            if (line.first_row..end).contains(&target) {
                let offset = u16::try_from(target - line.first_row).ok()?;
                return Some((row, self.host_col(line, offset, pane_col)));
            }
            if line.first_row <= target {
                nearest = Some((row, line));
            } else if nearest.is_none() {
                // Above all content: the first pane row of the first line.
                return Some((row, self.host_col(line, 0, pane_col)));
            }
        }
        // Below all content: the last pane row of the last line shown.
        let (row, line) = nearest?;
        Some((row, self.host_col(line, line.height - 1, pane_col)))
    }

    /// Host column for a pane column on pane row `offset` of a line: the
    /// piece drawn there, else the nearest piece to its left on that row,
    /// else the row's first piece.
    fn host_col(&self, line: &WrapLine, offset: u16, pane_col: u16) -> u16 {
        let on_row = || line.pieces.iter().filter(|piece| piece.row == offset);
        let Some(piece) = on_row()
            .rfind(|piece| piece.col <= pane_col)
            .or_else(|| on_row().next())
        else {
            return 0;
        };
        piece
            .start
            .saturating_add(pane_col.saturating_sub(piece.col))
            .min(piece.end.saturating_sub(1))
            .min(self.host_cols.saturating_sub(1))
    }
}

/// Columns a host row occupies: through its last visible character. Trailing
/// blanks, coloured or not, do not make a row wrap.
fn used_cols(input: &WrapInput<'_>, row: u16) -> u16 {
    (0..input.host_cols)
        .rev()
        .find_map(|col| {
            let (ch, width) = (input.cell)(row, col);
            (width != 0 && ch != ' ' && ch != '\0')
                .then(|| col.saturating_add(u16::from(width.max(1))))
        })
        .unwrap_or(0)
}

/// Where the pieces of a row `used` columns wide go.
fn row_pieces(input: &WrapInput<'_>, row: u16, used: u16, cols: u16, reflow: bool) -> Vec<Piece> {
    if reflow && let Some(pieces) = two_column_pieces(input, row, used, cols) {
        return pieces;
    }
    stacked(
        &piece_starts(input, row, 0, used, cols, reflow),
        input.host_cols,
        0,
    )
}

/// Pieces starting at `starts`, one per pane row from `first_row`, each
/// running to the next start; the last runs to `end`.
fn stacked(starts: &[u16], end: u16, first_row: u16) -> Vec<Piece> {
    starts
        .iter()
        .enumerate()
        .map(|(index, &start)| Piece {
            start,
            end: starts.get(index + 1).copied().unwrap_or(end),
            row: first_row.saturating_add(u16::try_from(index).unwrap_or(u16::MAX)),
            col: 0,
        })
        .collect()
}

/// A row of left text, one long blank run, and right text ending at the
/// host's right edge (Claude Code's footer), laid out the way the program
/// would lay it out at the pane's width: the right text stays right-aligned,
/// on the left text's last pane row when both fit there with a gap, else on
/// the next row. Right text wider than the pane wraps from column 0. `None`
/// for any other row, including tables with several long blank runs.
fn two_column_pieces(input: &WrapInput<'_>, row: u16, used: u16, cols: u16) -> Option<Vec<Piece>> {
    if used <= cols || used.saturating_add(RIGHT_EDGE_SLACK) < input.host_cols {
        return None;
    }
    let blank = |col: u16| {
        let (ch, width) = (input.cell)(row, col);
        width != 0 && (ch == ' ' || ch == '\0')
    };
    let mut col = (0..used).find(|&col| !blank(col))?;
    let mut gap: Option<(u16, u16)> = None;
    while col < used {
        if !blank(col) {
            col += 1;
            continue;
        }
        let run_start = col;
        while col < used && blank(col) {
            col += 1;
        }
        if col - run_start >= COLUMN_GAP {
            if gap.is_some() {
                return None;
            }
            gap = Some((run_start, col));
        }
    }
    let (left_end, right_start) = gap?;
    let right_width = used - right_start;
    let margin = input.host_cols - used;
    let mut pieces = stacked(
        &piece_starts(input, row, 0, left_end, cols, true),
        left_end,
        0,
    );
    let last = *pieces.last()?;
    if right_width > cols {
        pieces.extend(stacked(
            &piece_starts(input, row, right_start, used, cols, true),
            input.host_cols,
            last.row + 1,
        ));
        return Some(pieces);
    }
    let last_width = left_end - last.start;
    let (right_row, free) =
        if u32::from(last_width) + u32::from(SHARED_ROW_GAP) + u32::from(right_width)
            <= u32::from(cols)
        {
            (last.row, cols - last_width - SHARED_ROW_GAP - right_width)
        } else {
            (last.row + 1, cols - right_width)
        };
    pieces.push(Piece {
        start: right_start,
        end: input.host_cols,
        row: right_row,
        col: cols - right_width - margin.min(free),
    });
    Some(pieces)
}

/// Host columns where the pieces of host columns `from..used` of a row
/// start.
///
/// With `reflow`, a row wraps the way an editor wraps text:
/// - a continuation starts at its first visible character, and the first
///   piece does too when the pane width holds nothing but blanks. Claude
///   Code's footer rows are "left text, a run of blanks, right text"; cut at
///   a fixed width, the run became blank pane rows and left the right text
///   floating on a row of its own;
/// - a word crossing the pane edge moves to the next row whole, when a blank
///   in the second half of the piece allows it. Only narrow letters, digits
///   and punctuation form words; CJK text breaks anywhere, as before.
fn piece_starts(
    input: &WrapInput<'_>,
    row: u16,
    from: u16,
    used: u16,
    cols: u16,
    reflow: bool,
) -> Vec<u16> {
    let blank = |col: u16| {
        let (ch, width) = (input.cell)(row, col);
        width != 0 && (ch == ' ' || ch == '\0')
    };
    let word = |col: u16| {
        let (ch, width) = (input.cell)(row, col);
        width == 1 && (ch.is_alphanumeric() || ch.is_ascii_punctuation())
    };
    let skip = |mut col: u16| {
        if reflow {
            while col < used && blank(col) {
                col += 1;
            }
        }
        col
    };
    let mut start = if used.saturating_sub(from) > cols && reflow && (from..from + cols).all(blank)
    {
        skip(from + cols)
    } else {
        from
    };
    let mut starts = vec![start];
    if used.saturating_sub(start) <= cols || (from == 0 && is_rule_tail(input, row, used, cols)) {
        return starts;
    }
    while used - start > cols {
        let mut next = start + cols;
        // Never split a wide character: end the piece before its first half.
        if next > start + 1 && (input.cell)(row, next).1 == 0 {
            next -= 1;
        }
        if reflow
            && word(next)
            && word(next - 1)
            && let Some(blank_col) = (start + cols / 2..next).rev().find(|&col| blank(col))
        {
            next = blank_col + 1;
        }
        next = skip(next);
        if next >= used {
            break;
        }
        starts.push(next);
        start = next;
    }
    starts
}

/// Whether everything past the pane edge is the rule that reaches the edge.
fn is_rule_tail(input: &WrapInput<'_>, row: u16, used: u16, cols: u16) -> bool {
    let (edge, _) = (input.cell)(row, cols - 1);
    RULE_CHARS.contains(&edge)
        && (cols..used).all(|col| {
            let (ch, width) = (input.cell)(row, col);
            width == 0 || ch == edge || ch == ' ' || RULE_ENDS.contains(&ch)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A host grid from text rows; CJK characters take two cells.
    fn grid(rows: &[&str], cols: u16) -> Vec<Vec<CellShape>> {
        rows.iter()
            .map(|text| {
                let mut cells = Vec::new();
                for ch in text.chars() {
                    if ch.len_utf8() > 1 && !RULE_CHARS.contains(&ch) {
                        cells.push((ch, 2));
                        cells.push(('\0', 0));
                    } else {
                        cells.push((ch, 1));
                    }
                }
                cells.resize(usize::from(cols), (' ', 1));
                cells
            })
            .collect()
    }

    fn layout(
        rows: &[&str],
        host_cols: u16,
        pane: (u16, u16),
        anchor_row: u16,
        keep: Option<(u16, u16)>,
    ) -> WrapLayout {
        let cells = grid(rows, host_cols);
        let cell = |row: u16, col: u16| cells[usize::from(row)][usize::from(col)];
        WrapLayout::new(&WrapInput {
            host_cols,
            host_rows: u16::try_from(rows.len()).unwrap_or(u16::MAX),
            pane_cols: pane.0,
            pane_rows: pane.1,
            anchor_row,
            keep,
            cell: &cell,
        })
    }

    #[test]
    fn a_long_row_continues_on_the_next_pane_rows() {
        let wrap = layout(&["abcdefghij", "xy"], 12, (4, 10), 1, None);
        assert_eq!(wrap.place(0, 0), Some((0, 0)));
        assert_eq!(wrap.place(0, 3), Some((0, 3)));
        assert_eq!(wrap.place(0, 4), Some((1, 0)));
        assert_eq!(wrap.place(0, 9), Some((2, 1)));
        assert_eq!(wrap.place(1, 1), Some((3, 1)), "the next row starts below");
        assert_eq!(wrap.place(1, 5), None, "blank tail past the pane edge");
    }

    #[test]
    fn short_rows_and_trailing_blanks_do_not_wrap() {
        let wrap = layout(&["abc   ", "de"], 12, (4, 10), 1, None);
        assert_eq!(wrap.place(0, 2), Some((0, 2)));
        assert_eq!(wrap.place(1, 0), Some((1, 0)));
    }

    #[test]
    fn a_wide_character_is_never_split() {
        // 'a' then three wide characters: cells a 中 中 文 文 字 字.
        let wrap = layout(&["a中文字"], 8, (4, 10), 0, None);
        assert_eq!(wrap.place(0, 2), Some((0, 2)), "中's continuation");
        assert_eq!(wrap.place(0, 3), Some((1, 0)), "文 moves down whole");
        assert_eq!(wrap.place(0, 5), Some((1, 2)), "字 follows it");
    }

    #[test]
    fn a_rule_wider_than_the_pane_is_cut_not_wrapped() {
        let wrap = layout(&["────────────", "> hi"], 12, (5, 10), 1, None);
        assert_eq!(wrap.place(0, 4), Some((0, 4)));
        assert_eq!(wrap.place(0, 5), None, "the rest of the rule is cut");
        assert_eq!(wrap.place(1, 0), Some((1, 0)), "no extra row for the rule");
        let text = layout(&["──── title ──"], 13, (5, 10), 0, None);
        assert_eq!(text.place(0, 5), Some((1, 0)), "a rule with text wraps");
    }

    #[test]
    fn content_taller_than_the_pane_keeps_the_input_line_at_the_bottom() {
        let rows = ["first row is long", "second", "> in"];
        let wrap = layout(&rows, 20, (6, 3), 2, None);
        assert_eq!(wrap.place(2, 0), Some((2, 0)), "input line on the last row");
        assert_eq!(wrap.place(1, 0), Some((1, 0)));
        assert_eq!(
            wrap.place(0, 13),
            Some((0, 0)),
            "last piece of the first row, from 'long'"
        );
        assert_eq!(
            wrap.place(0, 0),
            None,
            "its first pieces are above the pane"
        );
    }

    #[test]
    fn the_cursor_row_wraps_far_enough_to_show_the_cursor() {
        // The cursor sits after "abcdef" plus two typed spaces.
        let wrap = layout(&["abcdef"], 12, (4, 10), 0, Some((0, 9)));
        assert_eq!(wrap.place(0, 8), Some((2, 0)));
        let plain = layout(&["abcdef"], 12, (4, 10), 0, None);
        assert_eq!(plain.place(0, 8), None);
    }

    #[test]
    fn a_footer_row_keeps_its_right_text_right_aligned() {
        // Claude Code's footer: left text, a run of blanks, right text that
        // ends one column before the host's edge.
        let footer = format!(">> auto mode on{}~118k uncached", " ".repeat(30));
        assert_eq!(footer.len(), 59);
        let rows = [footer.as_str(), "> in"];

        // Both fit on one pane row: the right text ends one column before
        // the pane's edge, as it did before the host's.
        let wide = layout(&rows, 60, (40, 10), 1, Some((1, 4)));
        assert_eq!(wide.place(0, 14), Some((0, 14)), "the 'n' of 'on'");
        assert_eq!(wide.place(0, 45), Some((0, 25)), "'~' on the same row");
        assert_eq!(wide.place(0, 58), Some((0, 38)));
        assert_eq!(wide.place(0, 30), None, "the gap is not drawn");
        assert_eq!(wide.place(1, 0), Some((1, 0)), "the next row follows");
        assert_eq!(wide.host_cell(0, 25), Some((0, 45)));
        assert_eq!(wide.host_cell(0, 20), Some((0, 14)), "the gap maps left");

        // Too narrow for both: the right text moves to its own row and
        // stays right-aligned.
        let narrow = layout(&rows, 60, (24, 10), 1, Some((1, 4)));
        assert_eq!(narrow.place(0, 0), Some((0, 0)));
        assert_eq!(narrow.place(0, 45), Some((1, 9)), "'~' right-aligned below");
        assert_eq!(narrow.place(1, 0), Some((2, 0)), "no blank row in between");

        // Right text wider than the pane wraps from column 0, by words.
        let tiny = layout(&rows, 60, (10, 10), 1, Some((1, 4)));
        assert_eq!(tiny.place(0, 8), Some((1, 0)), "'mode' moves down whole");
        assert_eq!(tiny.place(0, 45), Some((2, 0)), "'~118k' starts a row");
        assert_eq!(
            tiny.place(0, 51),
            Some((3, 0)),
            "'uncached' starts the next"
        );
        assert_eq!(tiny.place(1, 0), Some((4, 0)));
    }

    #[test]
    fn rows_that_are_not_left_and_right_text_wrap_as_text() {
        // Two long blank runs: a table row, not a footer.
        let table = format!("name{}size{}date", " ".repeat(20), " ".repeat(26));
        let wrap = layout(&[table.as_str()], 60, (20, 10), 0, None);
        assert_eq!(
            wrap.place(0, 24),
            Some((1, 0)),
            "'size' starts the next row"
        );
        assert_eq!(wrap.place(0, 54), Some((2, 0)), "'date' the one after");
        // Right text that stops well short of the host's edge.
        let short = format!("left{}right", " ".repeat(20));
        let wrap = layout(&[short.as_str()], 60, (20, 10), 0, None);
        assert_eq!(wrap.place(0, 24), Some((1, 0)));
    }

    #[test]
    fn a_footer_row_wraps_its_right_text_to_the_row_start_without_blank_rows() {
        // Left text, blanks, and text that is not at the host's right edge.
        let footer = format!(">> auto mode on{}~118k uncached", " ".repeat(25));
        let wrap = layout(&[footer.as_str(), "> in"], 60, (16, 10), 1, Some((1, 4)));
        assert_eq!(wrap.place(0, 0), Some((0, 0)));
        assert_eq!(wrap.place(0, 14), Some((0, 14)), "the 'n' of 'on'");
        assert_eq!(wrap.place(0, 40), Some((1, 0)), "'~' starts the next row");
        assert_eq!(wrap.place(0, 53), Some((1, 13)), "the rest follows it");
        for col in 16..40 {
            assert_eq!(wrap.place(0, col), None, "blank {col} is not drawn");
        }
        assert_eq!(wrap.place(1, 0), Some((2, 0)), "no blank row in between");
    }

    #[test]
    fn a_right_aligned_row_starts_at_its_text() {
        let row = " ".repeat(34) + "Auto-update failed";
        let wrap = layout(&[row.as_str(), "> in"], 60, (16, 10), 1, None);
        assert_eq!(wrap.place(0, 34), Some((0, 0)), "'A' at the row start");
        assert_eq!(wrap.place(0, 44), Some((0, 10)), "end of 'Auto-update'");
        assert_eq!(wrap.place(0, 46), Some((1, 0)), "'failed' moves down whole");
        assert_eq!(wrap.place(0, 0), None, "leading blanks are not drawn");
        assert_eq!(wrap.place(1, 0), Some((2, 0)));
        assert_eq!(
            wrap.host_cell(0, 0),
            Some((0, 34)),
            "clicks map to the text"
        );
        let short = layout(&["    indented"], 60, (16, 10), 0, None);
        assert_eq!(
            short.place(0, 4),
            Some((0, 4)),
            "indent inside the pane stays"
        );
    }

    #[test]
    fn a_word_crossing_the_edge_moves_down_whole() {
        let wrap = layout(&["see the tokens here"], 20, (12, 10), 0, None);
        assert_eq!(wrap.place(0, 6), Some((0, 6)), "'the' stays");
        assert_eq!(wrap.place(0, 8), Some((1, 0)), "'tokens' starts the row");
        assert_eq!(wrap.place(0, 18), Some((1, 10)));
        // No blank in the second half: cut at the edge as before.
        let long = layout(&["a https://example.com/x"], 23, (12, 10), 0, None);
        assert_eq!(long.place(0, 11), Some((0, 11)));
        assert_eq!(long.place(0, 12), Some((1, 0)));
        // CJK text breaks anywhere: 中 stays after the blank.
        let cjk = layout(&["abcde 中文字"], 20, (8, 10), 0, None);
        assert_eq!(cjk.place(0, 6), Some((0, 6)), "中 stays on the first row");
        assert_eq!(cjk.place(0, 8), Some((1, 0)), "文 starts the next row");
        // The input row is cut at fixed columns.
        let input = layout(&["see the tokens here"], 20, (12, 10), 0, Some((0, 19)));
        assert_eq!(input.place(0, 12), Some((1, 0)));
    }

    #[test]
    fn the_input_row_keeps_its_blanks_where_the_cursor_may_be() {
        // "abcd" then typed blanks; the cursor sits after them.
        let wrap = layout(&["abcd    efgh"], 12, (4, 10), 0, Some((0, 12)));
        assert_eq!(wrap.place(0, 5), Some((1, 1)), "typed blanks stay");
        assert_eq!(wrap.place(0, 8), Some((2, 0)));
        let other = layout(&["abcd    efgh"], 12, (4, 10), 0, None);
        assert_eq!(other.place(0, 8), Some((1, 0)), "elsewhere the gap goes");
        assert_eq!(other.place(0, 5), None);
    }

    #[test]
    fn pane_cells_map_back_to_the_host_cells_drawn_there() {
        let wrap = layout(&["abcdefghij", "xy"], 12, (4, 10), 1, None);
        for (row, col) in [(0, 0), (0, 5), (0, 9), (1, 1)] {
            let (pane_row, pane_col) = wrap.place(row, col).unwrap_or_default();
            assert_eq!(wrap.host_cell(pane_row, pane_col), Some((row, col)));
        }
        assert_eq!(wrap.host_cell(1, 3), Some((0, 7)));
        assert_eq!(
            wrap.host_cell(2, 3),
            Some((0, 11)),
            "past the end of the last piece"
        );
        assert_eq!(wrap.host_cell(8, 2), Some((1, 2)), "below all content");
    }
}
