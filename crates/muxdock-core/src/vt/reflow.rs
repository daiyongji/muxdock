use std::collections::VecDeque;

use super::screen::{Cell, CompactRow, Screen, ScreenBuffer, ScreenSize};

pub(super) fn resize_screen_simple(screen: &mut Screen, old_cols: u16, new_size: ScreenSize) {
    let mut next = vec![Cell::default(); new_size.cols as usize * new_size.rows as usize];
    let copy_rows = screen
        .cells
        .len()
        .saturating_div(old_cols.max(1) as usize)
        .min(new_size.rows as usize);
    let copy_cols = old_cols.min(new_size.cols);
    for r in 0..copy_rows {
        for c in 0..copy_cols as usize {
            next[r * new_size.cols as usize + c] = screen.cells[r * old_cols as usize + c];
        }
    }
    screen.cells = next;
    screen.pending_wrap = false;
    screen.top_margin = 0;
    screen.bottom_margin = new_size.rows.saturating_sub(1);
    if screen.cur_row >= new_size.rows {
        screen.cur_row = new_size.rows.saturating_sub(1);
    }
    if screen.cur_col >= new_size.cols {
        screen.cur_col = new_size.cols.saturating_sub(1);
    }
    screen.wrapped.resize(new_size.rows as usize, false);
}

impl ScreenBuffer {
    /// Reflow scrollback + primary screen at a new column width, then split
    /// the result back into scrollback and a fresh primary grid.
    #[allow(clippy::too_many_lines)]
    pub(crate) fn reflow_primary(&mut self, new_cols: u16, new_rows: u16) {
        let old_cols = self.size.cols as usize;
        let old_rows = self.size.rows as usize;

        // --- 1. Build a unified row buffer: scrollback ++ primary rows ---
        // Each entry: (Vec<Cell>, wrapped: bool).
        let sb_len = self.scrollback.len();
        let total_input_rows = sb_len + old_rows;
        let mut all_rows: Vec<(Vec<Cell>, bool)> = Vec::with_capacity(total_input_rows);

        let old_scrollback = std::mem::take(&mut self.scrollback);
        for (i, row) in old_scrollback.into_iter().enumerate() {
            let row = row.to_vec();
            let w = self.wrapped_scrollback[i];
            all_rows.push((row, w));
        }
        for r in 0..old_rows {
            let start = r * old_cols;
            let end = start + old_cols;
            let row = self.primary.cells[start..end].to_vec();
            let w = self.primary.wrapped.get(r).copied().unwrap_or(false);
            all_rows.push((row, w));
        }

        // Track cursor's absolute row position so we can find it after reflow.
        let cursor_abs_row = sb_len + self.primary.cur_row as usize;
        let cursor_col = self.primary.cur_col as usize;

        // --- 2. Join into logical lines, then re-wrap at new_cols ---
        let cols = new_cols as usize;
        let mut reflowed: Vec<(Vec<Cell>, bool)> = Vec::new();
        let mut new_cursor_out_row: Option<usize> = None;
        let mut new_cursor_out_col: Option<u16> = None;

        let mut i = 0;
        while i < all_rows.len() {
            let first_input_row = i;
            // Collect one logical line, recording each input row's start offset.
            let mut logical: Vec<Cell> = Vec::new();
            let mut input_offsets: Vec<usize> = Vec::new();
            loop {
                input_offsets.push(logical.len());
                logical.extend_from_slice(&all_rows[i].0);
                let was_wrapped = all_rows[i].1;
                i += 1;
                if !was_wrapped || i >= all_rows.len() {
                    break;
                }
            }

            // Cursor's position within this logical line, if it falls here.
            let cursor_logical_offset: Option<usize> =
                if cursor_abs_row >= first_input_row && cursor_abs_row < i {
                    let idx = cursor_abs_row - first_input_row;
                    Some(input_offsets[idx] + cursor_col)
                } else {
                    None
                };

            // Trim trailing default cells, but never below the cursor's offset.
            let must_keep = cursor_logical_offset.unwrap_or(0);
            while logical.len() > must_keep && logical.last() == Some(&Cell::default()) {
                logical.pop();
            }

            if logical.is_empty() {
                if cursor_logical_offset.is_some() {
                    new_cursor_out_row = Some(reflowed.len());
                    new_cursor_out_col = Some(0);
                }
                reflowed.push((vec![Cell::default(); cols], false));
                continue;
            }

            let mut pos = 0;
            while pos < logical.len() {
                let row_start_pos = pos;
                let mut row = Vec::with_capacity(cols);
                let mut col: usize = 0;
                while col < cols && pos < logical.len() {
                    let cell = logical[pos];
                    let w = cell.width.max(1) as usize;
                    if w == 2 && col + 2 > cols {
                        break;
                    }
                    row.push(cell);
                    col += w;
                    pos += 1;
                    while pos < logical.len() && logical[pos].width == 0 {
                        row.push(logical[pos]);
                        pos += 1;
                    }
                }
                // If cursor falls inside this output row, locate its column.
                if let Some(target) = cursor_logical_offset {
                    let landed_here = (target >= row_start_pos && target < pos)
                        || (target == pos && pos == logical.len());
                    if landed_here && new_cursor_out_row.is_none() {
                        let mut walked_col: usize = 0;
                        let mut p = row_start_pos;
                        while p < target.min(logical.len()) {
                            walked_col += logical[p].width.max(1) as usize;
                            p += 1;
                        }
                        new_cursor_out_row = Some(reflowed.len());
                        #[allow(clippy::cast_possible_truncation)]
                        let c = walked_col.min(cols.saturating_sub(1)) as u16;
                        new_cursor_out_col = Some(c);
                    }
                }
                while row.len() < cols {
                    row.push(Cell::default());
                }
                let is_wrapped = pos < logical.len();
                reflowed.push((row, is_wrapped));
            }
        }

        // --- 3. Locate cursor in the reflowed buffer ---
        let new_cursor_out_row =
            new_cursor_out_row.unwrap_or_else(|| reflowed.len().saturating_sub(1));
        let new_cursor_col = new_cursor_out_col
            .unwrap_or(0)
            .min(new_cols.saturating_sub(1));

        // --- 4. Split reflowed into scrollback + primary ---
        let nr = new_rows as usize;
        let split_point = reflowed.len().saturating_sub(nr);
        // If cursor row is above the split, walk split up so cursor stays on
        // the live screen.
        let split_point = split_point.min(new_cursor_out_row);

        // Scrollback = everything before split_point.
        let mut new_sb: VecDeque<CompactRow> = VecDeque::with_capacity(split_point);
        let mut new_wrapped_sb: VecDeque<bool> = VecDeque::with_capacity(split_point);
        for (row, w) in reflowed.drain(..split_point) {
            new_sb.push_back(CompactRow::from_cells(row));
            new_wrapped_sb.push_back(w);
        }

        // Enforce scrollback capacity.
        while new_sb.len() > self.scrollback_capacity {
            new_sb.pop_front();
            new_wrapped_sb.pop_front();
            self.eviction_counter += 1;
        }

        self.scrollback = new_sb;
        self.wrapped_scrollback = new_wrapped_sb;

        // Primary screen = remaining rows (up to new_rows).
        let mut new_cells = vec![Cell::default(); cols * nr];
        let mut new_wrapped_flags = vec![false; nr];
        for (r, (row, w)) in reflowed.into_iter().enumerate().take(nr) {
            for (c, cell) in row.into_iter().enumerate().take(cols) {
                new_cells[r * cols + c] = cell;
            }
            new_wrapped_flags[r] = w;
        }

        self.primary.cells = new_cells;
        self.primary.wrapped = new_wrapped_flags;
        self.primary.pending_wrap = false;
        self.primary.top_margin = 0;
        self.primary.bottom_margin = new_rows.saturating_sub(1);
        #[allow(clippy::cast_possible_truncation)]
        let cur_row =
            (new_cursor_out_row - split_point).min((new_rows as usize).saturating_sub(1)) as u16;
        self.primary.cur_row = cur_row;
        self.primary.cur_col = new_cursor_col;
    }

    /// Re-wrap ONLY the committed scrollback at a new column width, leaving the
    /// live primary grid untouched for the caller to resize in place.
    ///
    /// Used for sessions whose app repaints its own primary screen (see
    /// [`ScreenBuffer::set_app_managed_screen`]). Reflowing the live grid out
    /// from under such an app desyncs its in-place repaint (e.g. Ink's
    /// `eraseLines(prev_count)`) and strands stale frames in scrollback. So the
    /// live grid is resized separately (`resize_screen_simple`) and only the
    /// committed history rewraps here — matching xterm, which never reflows the
    /// live screen the app is managing.
    pub(crate) fn reflow_scrollback_only(&mut self, new_cols: u16) {
        let cols = new_cols as usize;
        let sb_len = self.scrollback.len();
        if sb_len == 0 || cols == 0 {
            return;
        }

        // Take ownership of the scrollback rows + their wrap bits.
        let mut all_rows: Vec<(Vec<Cell>, bool)> = Vec::with_capacity(sb_len);
        let old_scrollback = std::mem::take(&mut self.scrollback);
        for (i, row) in old_scrollback.into_iter().enumerate() {
            let row = row.to_vec();
            let w = self.wrapped_scrollback[i];
            all_rows.push((row, w));
        }
        // Whether the newest scrollback row continued (soft-wrapped) into live
        // row 0. We can't rejoin across that boundary without the live grid, so
        // preserve the continuation bit on the final reflowed row instead.
        let tail_wraps_into_live = all_rows[sb_len - 1].1;

        // Join soft-wrapped runs into logical lines, then re-wrap at `cols`.
        // (Same inner machinery as `reflow_primary`, minus cursor tracking.)
        let mut reflowed: Vec<(Vec<Cell>, bool)> = Vec::new();
        let mut i = 0;
        while i < all_rows.len() {
            let mut logical: Vec<Cell> = Vec::new();
            loop {
                logical.extend_from_slice(&all_rows[i].0);
                let was_wrapped = all_rows[i].1;
                i += 1;
                if !was_wrapped || i >= all_rows.len() {
                    break;
                }
            }
            while logical.last() == Some(&Cell::default()) {
                logical.pop();
            }
            if logical.is_empty() {
                reflowed.push((vec![Cell::default(); cols], false));
                continue;
            }
            let mut pos = 0;
            while pos < logical.len() {
                let mut row = Vec::with_capacity(cols);
                let mut col: usize = 0;
                while col < cols && pos < logical.len() {
                    let cell = logical[pos];
                    let w = cell.width.max(1) as usize;
                    if w == 2 && col + 2 > cols {
                        break;
                    }
                    row.push(cell);
                    col += w;
                    pos += 1;
                    while pos < logical.len() && logical[pos].width == 0 {
                        row.push(logical[pos]);
                        pos += 1;
                    }
                }
                while row.len() < cols {
                    row.push(Cell::default());
                }
                let is_wrapped = pos < logical.len();
                reflowed.push((row, is_wrapped));
            }
        }

        // Preserve continuation into the live grid on the last row.
        if tail_wraps_into_live && let Some(last) = reflowed.last_mut() {
            last.1 = true;
        }

        // Write back, enforcing scrollback capacity (counts evictions).
        let mut new_sb: VecDeque<CompactRow> = VecDeque::with_capacity(reflowed.len());
        let mut new_wrapped_sb: VecDeque<bool> = VecDeque::with_capacity(reflowed.len());
        for (row, w) in reflowed {
            new_sb.push_back(CompactRow::from_cells(row));
            new_wrapped_sb.push_back(w);
        }
        while new_sb.len() > self.scrollback_capacity {
            new_sb.pop_front();
            new_wrapped_sb.pop_front();
            self.eviction_counter += 1;
        }
        self.scrollback = new_sb;
        self.wrapped_scrollback = new_wrapped_sb;
    }
}
