//! Pure cell→Quad frame builder.
//!
//! Everything here is deterministic math over a [`ScreenBuffer`] snapshot —
//! no GPU, no atlas, no locks. Glyph placement is injected via a closure so
//! the caller (terminal_shader) owns the registry/atlas/retry machinery.
//! This is what makes frame layering testable headlessly.

use muxdock_core::vt::{Color as TermColor, CursorStyle, ScreenBuffer};
use muxdock_render::{GlyphStyle, PlacedGlyph, Quad, ShadingType};
use muxdock_theme::ThemeTokens;

use crate::terminal_shader::CursorOverlayMode;
use crate::terminal_state::{FindState, Point, Preedit, Selection};
use crate::theme_ext::ToIced;

/// Shader flag bits — MUST match the `FLAG_*` constants in
/// `muxdock-render/src/cell.wgsl` / `cell_dual_source.wgsl` (the WGSL pair is
/// kept in sync by `shader_variants_share_constants_and_vertex_layout`).
pub const FLAG_CURSOR_UNDER: u32 = 4;
pub const FLAG_CURSOR_BAR: u32 = 8;
pub const FLAG_PREEDIT: u32 = 16;

/// A visible-row span that should receive the terminal link affordance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LinkUnderline {
    pub row: u16,
    pub start_col: u16,
    pub end_col: u16,
}

/// One frame's worth of render inputs, snapshotted by the caller.
pub struct FrameParams<'a> {
    pub screen: &'a ScreenBuffer,
    pub theme: &'a ThemeTokens,
    pub selection: Option<&'a Selection>,
    pub find: Option<&'a FindState>,
    /// `logical_id` of the current find match (drives the brighter
    /// current-match background).
    pub current_logical_id: Option<u32>,
    pub preedit: Option<&'a Preedit>,
    /// Persistent file/URL affordances, already resolved and filtered by the
    /// widget for the current session target.
    pub link_underlines: &'a [LinkUnderline],
    /// Where to draw the cursor overlay, if anywhere (settle logic and
    /// overlay gating live with the caller's state lock).
    pub cursor_overlay_pos: Option<(u16, u16)>,
    pub cursor_overlay_mode: CursorOverlayMode,
    pub scroll_back: u32,
    pub bottom_padding: u16,
    /// History rows a relay pane taller than its host's grid draws above
    /// that grid (ADR-0282); zero elsewhere.
    pub top_rows: u16,
    /// Appearance-only live input rows; callers opt in only for recognized TUIs.
    pub input_rows: Option<(u16, u16)>,
    /// Top and bottom blank rows of an existing shared-project Codex band.
    pub project_padding: Option<(u16, u16)>,
    pub cell_w_phys: u32,
    pub cell_h_phys: u32,
    /// Canonical live-grid rows cropped from the top of this local viewport.
    /// Non-zero only for host-owned Live Share grids.
    pub viewport_row_offset: u16,
    /// Canonical columns panned off the left of this local viewport. Non-zero
    /// only for a Live Share grid zoomed wider than its pane (ADR-0216).
    pub viewport_col_offset: u16,
    /// Visual wrapping for a relay pane zoomed past its fit (ADR-0237). When
    /// set, every layer draws a host cell where the layout puts it, and the
    /// viewport offsets are zero.
    pub wrap: Option<&'a crate::relay_wrap::WrapLayout>,
}

#[derive(Clone, Copy)]
struct BackgroundRun {
    row: u16,
    start_col: u16,
    end_col: u16,
    color: [f32; 4],
    top_inset: u32,
    bottom_inset: u32,
}

#[allow(clippy::similar_names)] // cell width/height are the renderer's established geometry pair
fn flush_background_run(
    quads: &mut Vec<Quad>,
    pending: &mut Option<BackgroundRun>,
    cell_w_phys: u32,
    cell_h_phys: u32,
) {
    let Some(run) = pending.take() else {
        return;
    };
    #[allow(clippy::cast_possible_wrap)]
    let x = (u32::from(run.start_col) * cell_w_phys) as i32;
    #[allow(clippy::cast_possible_wrap)]
    let y = (u32::from(run.row) * cell_h_phys + run.top_inset) as i32;
    quads.push(Quad {
        position: [x, y],
        size: [
            u32::from(run.end_col - run.start_col) * cell_w_phys,
            cell_h_phys.saturating_sub(run.top_inset + run.bottom_inset),
        ],
        texcoord: [0, 0],
        color: run.color,
        flags_kind: [0, ShadingType::Background as u32],
    });
}

/// Build the full instance list for one frame: background layer, then glyph
/// layer, then overlays (cursor shapes, preedit), concatenated in paint
/// order. `glyph` resolves a (char, cell_span, style) to its atlas
/// placement; returning `None` skips the glyph quad (cell keeps its bg).
// Exact RGBA equality is deliberate: only values copied from the same resolved
// theme/terminal colours may share or omit opaque background geometry.
#[allow(clippy::float_cmp, clippy::too_many_lines, clippy::similar_names)]
pub fn build_frame_quads(
    p: &FrameParams<'_>,
    glyph: &mut dyn FnMut(char, u8, GlyphStyle) -> Option<PlacedGlyph>,
) -> Vec<Quad> {
    let size = p.screen.size();
    let cell_w_phys = p.cell_w_phys;
    let cell_h_phys = p.cell_h_phys;

    let viewport =
        crate::terminal_viewport::TerminalViewport::new(p.screen, p.scroll_back, p.bottom_padding)
            .with_top_rows(p.top_rows);
    let visible_rows = viewport.visible_rows(size.rows);
    let buffer_point_of = |r: u16, c: u16| viewport.buffer_row(r).map(|row| Point { row, col: c });
    let in_selection = |bp: Point| -> bool {
        let Some(sel) = p.selection else {
            return false;
        };
        let (start, end) = sel.normalized();
        match sel {
            Selection::Linear { .. } => {
                if bp.row < start.row || bp.row > end.row {
                    return false;
                }
                if bp.row == start.row && bp.col < start.col {
                    return false;
                }
                if bp.row == end.row && bp.col >= end.col {
                    return false;
                }
                true
            }
            Selection::Block { .. } => {
                let (lo, hi) = if start.col <= end.col {
                    (start.col, end.col)
                } else {
                    (end.col, start.col)
                };
                bp.row >= start.row && bp.row <= end.row && bp.col >= lo && bp.col <= hi
            }
        }
    };

    // Layered emission (no depth buffer — paint order = submission order).
    // The owning pane already fills the widget bounds with `theme.bg_base`, so
    // the background layer contains only visual exceptions (ANSI backgrounds,
    // reverse video, selection, find matches) and horizontally coalesces equal
    // adjacent cells. This avoids repainting the whole terminal once per cell
    // over an identical pane underlay while preserving every non-default cell.
    // Three vectors are concatenated bg → glyph → overlay so later layers
    // composite over earlier ones.
    let cell_count = (size.rows as usize) * (size.cols as usize);
    let mut bg_quads: Vec<Quad> = Vec::new();
    let mut glyph_quads: Vec<Quad> = Vec::with_capacity(cell_count / 2);
    let mut over_quads: Vec<Quad> = Vec::new();
    let pane_underlay = resolve_color(p.theme, TermColor::Default, false);
    let input_surface = p.theme.terminal_input_surface();
    let input_bg = [
        input_surface.r,
        input_surface.g,
        input_surface.b,
        input_surface.a,
    ];
    let input_border = p.theme.terminal_input_border();
    let divider_height = (cell_h_phys / 16).clamp(1, 2);
    // The pane cell where a host cell (visible row, column) is drawn.
    let place = |row: u16, col: u16| -> Option<(u16, u16)> {
        p.wrap.map_or(Some((row, col)), |wrap| wrap.place(row, col))
    };
    let pane_cols = p
        .wrap
        .map_or(size.cols, crate::relay_wrap::WrapLayout::cols);
    let input_start = p.input_rows.and_then(|(start, _)| viewport.live_row(start));
    let padding = p
        .project_padding
        .map(|(top, bottom)| (viewport.live_row(top), viewport.live_row(bottom)));
    if let Some(row) = input_start.filter(|&row| row < visible_rows)
        && let Some((divider_row, _)) = place(row, 0)
    {
        #[allow(clippy::cast_possible_wrap)]
        let y = (u32::from(divider_row) * cell_h_phys) as i32;
        bg_quads.push(Quad {
            position: [0, y],
            size: [u32::from(pane_cols) * cell_w_phys, divider_height],
            texcoord: [0, 0],
            color: [
                input_border.r,
                input_border.g,
                input_border.b,
                input_border.a,
            ],
            flags_kind: [0, ShadingType::Background as u32],
        });
    }

    for r in 0..visible_rows {
        if viewport.buffer_row(r).is_none() {
            continue;
        }
        let mut pending_bg = None;
        // Leave half a cell of colour on each side of the text. Keep the
        // original row positions for all input, selection and glyph geometry.
        let padding_insets = match padding {
            Some((Some(top), _)) if r == top => (cell_h_phys / 2, 0),
            Some((_, Some(bottom))) if r == bottom => (0, cell_h_phys / 2),
            _ => (0, 0),
        };
        for c in 0..size.cols {
            let cell = viewport.cell(p.screen, r, c);
            if cell.width == 0 {
                continue;
            }
            let Some((pane_row, pane_col)) = place(r, c) else {
                flush_background_run(&mut bg_quads, &mut pending_bg, cell_w_phys, cell_h_phys);
                continue;
            };

            let mut fg = resolve_color(p.theme, cell.attr.fg, true);
            let mut bg = resolve_color(p.theme, cell.attr.bg, false);
            let mut input_cell = p.input_rows.is_some_and(|(start, end)| {
                let Some(buffer_row) = viewport.buffer_row(r) else {
                    return false;
                };
                let history = u32::try_from(p.screen.scrollback_rows()).unwrap_or(u32::MAX);
                buffer_row >= history.saturating_add(u32::from(start))
                    && buffer_row <= history.saturating_add(u32::from(end))
            }) && cell.attr.bg == TermColor::Default
                && cell.attr.flags & muxdock_core::vt::sgr::attr_flag::REVERSE == 0;
            if input_cell {
                bg = input_bg;
            }
            if cell.attr.flags & muxdock_core::vt::sgr::attr_flag::REVERSE != 0 {
                std::mem::swap(&mut fg, &mut bg);
            }
            if cell.attr.flags & muxdock_core::vt::sgr::attr_flag::HIDDEN != 0 {
                fg = bg;
            }
            apply_extended_default_bg_contrast_guard(
                p.theme,
                cell.attr.fg,
                cell.attr.bg,
                cell.attr.flags,
                &mut fg,
                bg,
            );
            apply_cell_render_effects(cell.attr.flags, &mut fg, bg);
            let mut insets = padding_insets;
            if buffer_point_of(r, c).is_some_and(&in_selection) {
                input_cell = false;
                insets = (0, 0);
                let sb = &p.theme.selection;
                bg = [sb.r, sb.g, sb.b, sb.a];
                let sf = &p.theme.selection_fg;
                fg = [sf.r, sf.g, sf.b, sf.a];
            } else if let Some(fs) = p.find
                && let Some(bp) = buffer_point_of(r, c)
            {
                let mut is_match = false;
                let mut is_current = false;
                for m in &fs.matches {
                    if bp.row == m.start.row && bp.col >= m.start.col && bp.col < m.end.col {
                        is_match = true;
                        if Some(m.logical_id) == p.current_logical_id {
                            is_current = true;
                        }
                        break;
                    }
                }
                if is_match {
                    input_cell = false;
                    insets = (0, 0);
                    let mb = if is_current {
                        &p.theme.find_current_bg
                    } else {
                        &p.theme.find_match_bg
                    };
                    bg = [mb.r, mb.g, mb.b, mb.a];
                }
            }

            #[allow(clippy::cast_possible_wrap)]
            let cell_x = (u32::from(pane_col) * cell_w_phys) as i32;
            #[allow(clippy::cast_possible_wrap)]
            let cell_y = (u32::from(pane_row) * cell_h_phys) as i32;

            // The pane has already painted `pane_underlay`. Emit only cells
            // whose resolved background differs, merging adjacent cells of the
            // same colour into one run. A wide cell contributes its full span;
            // its width-zero continuation is skipped by the loop above. A run
            // never continues across a wrapped row.
            let on_divider = input_start == Some(r)
                && place(r, 0).is_some_and(|(divider_row, _)| divider_row == pane_row);
            if input_cell && on_divider {
                insets.0 = divider_height;
            }
            let (top_inset, bottom_inset) = insets;
            let masks_divider = on_divider && !input_cell;
            if bg == pane_underlay && !masks_divider {
                flush_background_run(&mut bg_quads, &mut pending_bg, cell_w_phys, cell_h_phys);
            } else {
                let end_col = pane_col.saturating_add(u16::from(cell.width.max(1)));
                let extended = pending_bg.as_mut().is_some_and(|run: &mut BackgroundRun| {
                    if run.row == pane_row
                        && run.end_col == pane_col
                        && run.color == bg
                        && run.top_inset == top_inset
                        && run.bottom_inset == bottom_inset
                    {
                        run.end_col = end_col;
                        true
                    } else {
                        false
                    }
                });
                if !extended {
                    flush_background_run(&mut bg_quads, &mut pending_bg, cell_w_phys, cell_h_phys);
                    pending_bg = Some(BackgroundRun {
                        row: pane_row,
                        start_col: pane_col,
                        end_col,
                        color: bg,
                        top_inset,
                        bottom_inset,
                    });
                }
            }

            let bold = cell.attr.flags & muxdock_core::vt::sgr::attr_flag::BOLD != 0;
            let italic = cell.attr.flags & muxdock_core::vt::sgr::attr_flag::ITALIC != 0;
            let glyph_style = GlyphStyle::from_flags(bold, italic);

            // Glyph layer: only emit when a real glyph resolved. The new
            // shader has no no-glyph branch — a glyph-less cell is just its
            // background quad. The ink box is positioned at the cell origin
            // plus the glyph's stored cell-relative offset, so ink may
            // overhang the cell box.
            if cell.ch != ' '
                && cell.ch != '\0'
                && let Some(g) = glyph(cell.ch, cell.width.max(1), glyph_style)
            {
                glyph_quads.push(Quad {
                    position: [cell_x + g.offset[0], cell_y + g.offset[1]],
                    size: [u32::from(g.rect.w), u32::from(g.rect.h)],
                    texcoord: [u32::from(g.rect.x), u32::from(g.rect.y)],
                    color: fg,
                    flags_kind: [0, ShadingType::Glyph as u32],
                });
            }
        }
        flush_background_run(&mut bg_quads, &mut pending_bg, cell_w_phys, cell_h_phys);
    }

    // Links keep the program-selected glyph colour and gain only a muted,
    // dashed underline. This makes them discoverable without letting link
    // styling overpower the terminal program's original ANSI presentation.
    let link_color = {
        let c = p.theme.text_muted.to_iced();
        [c.r, c.g, c.b, c.a]
    };
    let mut underline = |(row, start, end): (u16, u16, u16)| {
        #[allow(clippy::cast_possible_wrap)]
        let x = (u32::from(start) * cell_w_phys) as i32;
        #[allow(clippy::cast_possible_wrap)]
        let y = (u32::from(row) * cell_h_phys) as i32;
        over_quads.push(Quad {
            position: [x, y],
            size: [u32::from(end - start) * cell_w_phys, cell_h_phys],
            texcoord: [0, 0],
            color: link_color,
            flags_kind: [0, ShadingType::LinkUnderline as u32],
        });
    };
    for link in p.link_underlines {
        let start = link.start_col.min(size.cols);
        let end = link.end_col.min(size.cols);
        if link.row >= visible_rows {
            continue;
        }
        // A wrapped link gets one underline per pane row it covers.
        let mut run: Option<(u16, u16, u16)> = None;
        for col in start..end {
            let Some((pane_row, pane_col)) = place(link.row, col) else {
                continue;
            };
            match run.as_mut() {
                Some((row, _, run_end)) if *row == pane_row && *run_end == pane_col => {
                    *run_end += 1;
                }
                _ => {
                    if let Some(done) = run.replace((pane_row, pane_col, pane_col + 1)) {
                        underline(done);
                    }
                }
            }
        }
        if let Some(done) = run {
            underline(done);
        }
    }

    // Cursor: append extra quads on top of the base grid. For block
    // cursors we paint an accent background fill (appended after the
    // loop's backgrounds so it over-paints the cell's normal bg) plus
    // the cell glyph re-sampled with fg/bg swapped, so the character
    // reads through the inverted background. For under/bar cursors we
    // overlay only the cursor-shape rectangle (the shader discards
    // pixels outside the shape). The cursor lives on the live grid;
    // when scrolled into scrollback (`scroll_back > 0`) it falls
    // below the visible viewport, so we hide it.
    if let Some((cursor_row, cursor_col)) = p.cursor_overlay_pos
        // The overlay position is snapshotted by the caller (and the BarOnly
        // path caches a *settled* position across frames), so it can lag a
        // grid resize — e.g. a DPI change shrinks the grid before the cached
        // position updates. Indexing `screen.cell` with a stale position then
        // panics, so drop the overlay for this frame when it falls outside
        // the current grid; the next frame re-snapshots a valid position.
        && cursor_row < size.rows
        && cursor_col < size.cols
        && let Some(display_cursor_row) = viewport.live_row(cursor_row)
        && display_cursor_row < visible_rows
        && let Some((cursor_pane_row, cursor_pane_col)) = place(display_cursor_row, cursor_col)
        && should_draw_cursor_overlay(
            p.screen,
            p.scroll_back,
            p.preedit.is_some(),
            p.cursor_overlay_mode,
        )
    {
        let cell = p.screen.cell(cursor_row, cursor_col);
        let accent = {
            let c = p.theme.accent.to_iced();
            [c.r, c.g, c.b, c.a]
        };
        let bg_base = {
            let c = p.theme.bg_base.to_iced();
            [c.r, c.g, c.b, c.a]
        };

        let style = cursor_overlay_style(p.screen, p.cursor_overlay_mode)
            .unwrap_or_else(|| p.screen.cursor_style());
        let is_block = matches!(style, CursorStyle::BlinkingBlock | CursorStyle::SteadyBlock);

        if is_block {
            let width_mult = u32::from(cell.width.max(1));
            #[allow(clippy::cast_possible_wrap)]
            let cur_x = (u32::from(cursor_pane_col) * cell_w_phys) as i32;
            #[allow(clippy::cast_possible_wrap)]
            let cur_y = (u32::from(cursor_pane_row) * cell_h_phys) as i32;

            // Accent background fill over the cursor cell. Appended to
            // bg_quads so it paints after (over) the cell's normal bg.
            bg_quads.push(Quad {
                position: [cur_x, cur_y],
                size: [cell_w_phys * width_mult, cell_h_phys],
                texcoord: [0, 0],
                color: accent,
                flags_kind: [0, ShadingType::Background as u32],
            });

            // Inverted glyph (fg=bg_base over the accent framebuffer fill).
            // Appended after the loop's glyphs; uncovered pixels preserve the
            // accent and covered pixels paint bg_base. Blank cells get only
            // the accent fill above.
            let bold = cell.attr.flags & muxdock_core::vt::sgr::attr_flag::BOLD != 0;
            let italic = cell.attr.flags & muxdock_core::vt::sgr::attr_flag::ITALIC != 0;
            let glyph_style = GlyphStyle::from_flags(bold, italic);
            if cell.ch != ' '
                && cell.ch != '\0'
                && let Some(g) = glyph(cell.ch, cell.width.max(1), glyph_style)
            {
                glyph_quads.push(Quad {
                    position: [cur_x + g.offset[0], cur_y + g.offset[1]],
                    size: [u32::from(g.rect.w), u32::from(g.rect.h)],
                    texcoord: [u32::from(g.rect.x), u32::from(g.rect.y)],
                    color: bg_base,
                    flags_kind: [0, ShadingType::Glyph as u32],
                });
            }
        } else {
            let shape_flag = match style {
                CursorStyle::BlinkingUnder | CursorStyle::SteadyUnder => FLAG_CURSOR_UNDER,
                CursorStyle::BlinkingBar | CursorStyle::SteadyBar => FLAG_CURSOR_BAR,
                _ => 0,
            };
            #[allow(clippy::cast_possible_wrap)]
            let cur_x = (u32::from(cursor_pane_col) * cell_w_phys) as i32;
            #[allow(clippy::cast_possible_wrap)]
            let cur_y = (u32::from(cursor_pane_row) * cell_h_phys) as i32;
            over_quads.push(Quad {
                position: [cur_x, cur_y],
                size: [cell_w_phys, cell_h_phys],
                texcoord: [0, 0],
                color: accent,
                flags_kind: [shape_flag, ShadingType::Cursor as u32],
            });
        }
    }

    // Preedit (IME composition): drawn entirely as an overlay so its
    // opaque tinted background occludes whatever base character sits
    // underneath — matching the old on-top draw. The whole preedit
    // goes into over_quads (NOT bg/glyph layers): a preedit SPACE cell
    // over a non-blank base cell must still hide the base glyph, and
    // it does because the tinted Background occluder paints after the
    // base glyph layer.
    if let Some(preedit) = p.preedit
        && p.scroll_back == 0
        && preedit.anchor_row < size.rows
        && let Some(display_preedit_row) = viewport.live_row(preedit.anchor_row)
        && display_preedit_row < visible_rows
    {
        let bg_base = {
            let c = p.theme.bg_base.to_iced();
            [c.r, c.g, c.b, c.a]
        };
        let accent = {
            let c = p.theme.accent.to_iced();
            [c.r, c.g, c.b, c.a]
        };
        // Tint bg toward accent at 20% — inline mix without a helper.
        let tinted_bg = [
            bg_base[0] * 0.8 + accent[0] * 0.2,
            bg_base[1] * 0.8 + accent[1] * 0.2,
            bg_base[2] * 0.8 + accent[2] * 0.2,
            1.0,
        ];
        let fg = {
            let c = p.theme.text_primary.to_iced();
            [c.r, c.g, c.b, c.a]
        };

        let (cells, caret_col) = preedit_cell_layout(
            &preedit.content,
            preedit.caret,
            preedit.anchor_col,
            size.cols,
        );
        // Pixel origin of a composition cell; a wrapped row continues below.
        #[allow(clippy::cast_possible_wrap)]
        let at = |col: u16| {
            place(display_preedit_row, col).map(|(row, col)| {
                [
                    (u32::from(col) * cell_w_phys) as i32,
                    (u32::from(row) * cell_h_phys) as i32,
                ]
            })
        };

        // Typed or committed text awaiting its echo, and Backspace blanks,
        // look like ordinary text: plain background, no underline
        // (ADR-0252). Only a live composition is tinted and underlined.
        let plain_cells = preedit
            .content
            .get(..preedit.plain_len)
            .map_or(0, |plain| plain.chars().count());

        // Per-cell: background occluder, then glyph (if any).
        for (index, cell) in cells.iter().enumerate() {
            let Some(origin) = at(cell.col) else {
                continue;
            };
            let width_mult = u32::from(cell.width);
            over_quads.push(Quad {
                position: origin,
                size: [cell_w_phys * width_mult.max(1), cell_h_phys],
                texcoord: [0, 0],
                color: if index < plain_cells {
                    bg_base
                } else {
                    tinted_bg
                },
                flags_kind: [0, ShadingType::Background as u32],
            });

            if cell.ch != ' '
                && cell.ch != '\0'
                && let Some(g) = glyph(
                    cell.ch,
                    if cell.width >= 2 { 2 } else { 1 },
                    GlyphStyle::Regular,
                )
            {
                over_quads.push(Quad {
                    position: [origin[0] + g.offset[0], origin[1] + g.offset[1]],
                    size: [u32::from(g.rect.w), u32::from(g.rect.h)],
                    texcoord: [u32::from(g.rect.x), u32::from(g.rect.y)],
                    color: fg,
                    flags_kind: [FLAG_PREEDIT, ShadingType::Glyph as u32],
                });
            }
        }

        // Underline bar at the bottom of every composition cell (the old
        // shader drew it on each FLAG_PREEDIT cell, glyph or not),
        // painted on top of the glyphs.
        for cell in cells.iter().skip(plain_cells) {
            let Some(origin) = at(cell.col) else {
                continue;
            };
            over_quads.push(Quad {
                position: origin,
                size: [cell_w_phys * u32::from(cell.width).max(1), cell_h_phys],
                texcoord: [0, 0],
                color: fg,
                flags_kind: [FLAG_PREEDIT, ShadingType::Underline as u32],
            });
        }

        if caret_col < size.cols
            && let Some(origin) = at(caret_col)
        {
            over_quads.push(Quad {
                position: origin,
                size: [cell_w_phys, cell_h_phys],
                texcoord: [0, 0],
                color: accent,
                flags_kind: [FLAG_CURSOR_BAR | FLAG_PREEDIT, ShadingType::Cursor as u32],
            });
        }
    }

    // Concatenate layers in composite order: base backgrounds, then
    // base glyphs, then overlays (under/bar cursor, then preedit). Apply the
    // canonical-grid crop and pan after composition so every layer moves
    // together.
    let mut instances = concat_layers(bg_quads, glyph_quads, over_quads);
    let x_offset = i32::try_from(u32::from(p.viewport_col_offset).saturating_mul(cell_w_phys))
        .unwrap_or(i32::MAX);
    let y_offset = i32::try_from(u32::from(p.viewport_row_offset).saturating_mul(cell_h_phys))
        .unwrap_or(i32::MAX);
    if x_offset != 0 || y_offset != 0 {
        for quad in &mut instances {
            quad.position[0] = quad.position[0].saturating_sub(x_offset);
            quad.position[1] = quad.position[1].saturating_sub(y_offset);
        }
    }
    instances
}

pub fn resolve_color(theme: &ThemeTokens, color: TermColor, is_fg: bool) -> [f32; 4] {
    match color {
        TermColor::Default => {
            if is_fg {
                let c = theme.text_primary.to_iced();
                [c.r, c.g, c.b, c.a]
            } else {
                let c = theme.bg_base.to_iced();
                [c.r, c.g, c.b, c.a]
            }
        }
        TermColor::Palette(idx) if idx < 16 => {
            let c = ansi_color(&theme.ansi, idx);
            [c.r, c.g, c.b, c.a]
        }
        TermColor::Palette(idx) => {
            let (r, g, b) = palette_to_rgb(idx);
            [r, g, b, 1.0]
        }
        TermColor::Rgb(r, g, b) => [
            f32::from(r) / 255.0,
            f32::from(g) / 255.0,
            f32::from(b) / 255.0,
            1.0,
        ],
    }
}

/// Keep extended/truecolor text from disappearing when an already-running TUI
/// retains its old light/dark palette across a live MuxDock theme switch.
///
/// ANSI 0–15 already follows the active theme. We intervene only for a nearly
/// invisible extended foreground over the terminal's default background, and
/// leave explicit backgrounds plus reverse/hidden semantics untouched.
fn apply_extended_default_bg_contrast_guard(
    theme: &ThemeTokens,
    foreground_kind: TermColor,
    background_kind: TermColor,
    flags: u16,
    ink: &mut [f32; 4],
    canvas: [f32; 4],
) {
    const MINIMUM_CONTRAST: f32 = 1.5;

    let is_extended = match foreground_kind {
        TermColor::Palette(idx) => idx >= 16,
        TermColor::Rgb(_, _, _) => true,
        TermColor::Default => false,
    };
    let excluded_flags =
        muxdock_core::vt::sgr::attr_flag::REVERSE | muxdock_core::vt::sgr::attr_flag::HIDDEN;
    if !is_extended
        || !matches!(background_kind, TermColor::Default)
        || flags & excluded_flags != 0
        || contrast_ratio(*ink, canvas) >= MINIMUM_CONTRAST
    {
        return;
    }

    let fallback = theme.text_primary.to_iced();
    *ink = [fallback.r, fallback.g, fallback.b, fallback.a];
}

fn contrast_ratio(a: [f32; 4], b: [f32; 4]) -> f32 {
    let a = relative_luminance(a);
    let b = relative_luminance(b);
    let (lighter, darker) = if a >= b { (a, b) } else { (b, a) };
    (lighter + 0.05) / (darker + 0.05)
}

fn relative_luminance(color: [f32; 4]) -> f32 {
    let linear = |channel: f32| {
        if channel <= 0.04045 {
            channel / 12.92
        } else {
            ((channel + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linear(color[0]) + 0.7152 * linear(color[1]) + 0.0722 * linear(color[2])
}

fn should_draw_cursor_overlay(
    screen: &ScreenBuffer,
    scroll_back: u32,
    preedit_present: bool,
    overlay_mode: CursorOverlayMode,
) -> bool {
    let size = screen.size();
    cursor_overlay_style(screen, overlay_mode).is_some()
        && scroll_back == 0
        && screen.cursor_visible()
        && !screen.modes().synchronized_output
        && screen.cursor_row() < size.rows
        && screen.cursor_col() < size.cols
        && !preedit_present
}

fn cursor_overlay_style(
    screen: &ScreenBuffer,
    overlay_mode: CursorOverlayMode,
) -> Option<CursorStyle> {
    match overlay_mode {
        CursorOverlayMode::Full => Some(screen.cursor_style()),
        CursorOverlayMode::BarOnly => Some(CursorStyle::SteadyBar),
        CursorOverlayMode::Hidden => None,
    }
}

fn apply_cell_render_effects(flags: u16, fg: &mut [f32; 4], bg: [f32; 4]) {
    if flags & muxdock_core::vt::sgr::attr_flag::FAINT == 0 {
        return;
    }

    const FAINT_FG_WEIGHT: f32 = 0.55;
    const FAINT_BG_WEIGHT: f32 = 1.0 - FAINT_FG_WEIGHT;
    fg[0] = fg[0] * FAINT_FG_WEIGHT + bg[0] * FAINT_BG_WEIGHT;
    fg[1] = fg[1] * FAINT_FG_WEIGHT + bg[1] * FAINT_BG_WEIGHT;
    fg[2] = fg[2] * FAINT_FG_WEIGHT + bg[2] * FAINT_BG_WEIGHT;
}

/// Look up an ANSI color (0–15) from the theme palette.
fn ansi_color(palette: &muxdock_theme::AnsiPalette, idx: u8) -> muxdock_theme::Color {
    match idx {
        0 => palette.black,
        1 => palette.red,
        2 => palette.green,
        3 => palette.yellow,
        4 => palette.blue,
        5 => palette.magenta,
        6 => palette.cyan,
        7 => palette.white,
        8 => palette.bright_black,
        9 => palette.bright_red,
        10 => palette.bright_green,
        11 => palette.bright_yellow,
        12 => palette.bright_blue,
        13 => palette.bright_magenta,
        14 => palette.bright_cyan,
        _ => palette.bright_white,
    }
}

/// Convert a 256-color palette index (16–255) to (r, g, b) in 0.0..1.0.
fn palette_to_rgb(idx: u8) -> (f32, f32, f32) {
    if idx < 232 {
        let i = idx - 16;
        let r = i / 36;
        let g = (i % 36) / 6;
        let b = i % 6;
        let to_f = |v: u8| {
            if v == 0 {
                0.0
            } else {
                (55.0 + 40.0 * f32::from(v)) / 255.0
            }
        };
        return (to_f(r), to_f(g), to_f(b));
    }

    let gray = 8 + 10 * (idx - 232);
    let v = f32::from(gray) / 255.0;
    (v, v, v)
}

/// One preedit cell's column position and width. Used by
/// [`preedit_cell_layout`] to compute placement before glyph lookup.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct PreeditCell {
    pub col: u16,
    pub width: u16,
    pub ch: char,
}

/// Lay out a preedit string starting at `start_col` in a terminal of
/// `cols` columns. Stops emitting cells once a character would overflow
/// the right edge. Caret column is the column at which the bar caret
/// should be drawn (sum of widths for chars before `caret_bytes`).
#[must_use]
pub fn preedit_cell_layout(
    content: &str,
    caret_bytes: usize,
    start_col: u16,
    cols: u16,
) -> (Vec<PreeditCell>, u16) {
    let mut cells = Vec::new();
    let mut col = start_col;
    for ch in content.chars() {
        let w = u16::from(muxdock_core::vt::cell_width(ch).max(1));
        if col.saturating_add(w) > cols {
            break;
        }
        cells.push(PreeditCell { col, width: w, ch });
        col = col.saturating_add(w);
    }

    let mut caret_col = start_col;
    let mut byte_seen = 0usize;
    for ch in content.chars() {
        if byte_seen >= caret_bytes {
            break;
        }
        let w = u16::from(muxdock_core::vt::cell_width(ch).max(1));
        if caret_col.saturating_add(w) > cols {
            break;
        }
        caret_col = caret_col.saturating_add(w);
        byte_seen += ch.len_utf8();
    }
    (cells, caret_col)
}

/// Concatenate the three quad layers into final submission order. There is no
/// depth buffer: paint order IS this vector order. Base cell backgrounds paint
/// first, then base glyphs, then overlays (under/bar cursor, then preedit).
///
/// Note this is a layer-VECTOR ordering, not a per-`ShadingType` ordering — the
/// same `ShadingType` can appear in two layers (e.g. a `Cursor` quad is the
/// block-cursor accent fill in `bg` but the under/bar shape in `over`), so the
/// invariant lives in which vector a quad was pushed to, not in its kind.
fn concat_layers(bg: Vec<Quad>, glyph: Vec<Quad>, over: Vec<Quad>) -> Vec<Quad> {
    let mut instances = bg;
    instances.extend(glyph);
    instances.extend(over);
    instances
}

#[cfg(test)]
mod tests {
    // Test assertions compare f32 colour arrays for exact equality (the values
    // are copied verbatim from the theme, never arithmetic results) and index
    // into known-non-empty quad vectors with unwrap; the stub glyph always
    // resolves. These lints are noise in this headless characterization suite.
    #![allow(clippy::float_cmp, clippy::unwrap_used, clippy::unnecessary_wraps)]

    mod layer_order_tests {
        use super::super::concat_layers;
        use muxdock_render::{Quad, ShadingType};

        fn tagged(kind: ShadingType) -> Quad {
            Quad {
                position: [0, 0],
                size: [1, 1],
                texcoord: [0, 0],
                color: [0.0; 4],
                flags_kind: [0, kind as u32],
            }
        }

        #[test]
        fn concat_preserves_bg_then_glyph_then_over() {
            // One quad per layer, tagged by kind, fed in the layer-argument order.
            let out = concat_layers(
                vec![tagged(ShadingType::Background)],
                vec![tagged(ShadingType::Glyph)],
                vec![tagged(ShadingType::Underline)],
            );
            let kinds: Vec<u32> = out.iter().map(|q| q.flags_kind[1]).collect();
            assert_eq!(
                kinds,
                vec![
                    ShadingType::Background as u32,
                    ShadingType::Glyph as u32,
                    ShadingType::Underline as u32,
                ],
                "bg layer must precede glyph layer must precede overlay layer"
            );
        }

        #[test]
        fn concat_preserves_within_layer_order() {
            // Order within a layer is preserved (e.g. under/bar cursor before preedit).
            let out = concat_layers(
                vec![],
                vec![],
                vec![tagged(ShadingType::Cursor), tagged(ShadingType::Underline)],
            );
            let kinds: Vec<u32> = out.iter().map(|q| q.flags_kind[1]).collect();
            assert_eq!(
                kinds,
                vec![ShadingType::Cursor as u32, ShadingType::Underline as u32]
            );
        }
    }

    mod cursor_overlay_tests {
        use muxdock_core::vt::{CursorStyle, ScreenBuffer, ScreenSize, VtParser};

        use super::super::{CursorOverlayMode, cursor_overlay_style, should_draw_cursor_overlay};

        #[test]
        fn cursor_overlay_policy_can_hide_terminal_cursor() {
            let screen = ScreenBuffer::new(ScreenSize { cols: 10, rows: 3 });

            assert!(should_draw_cursor_overlay(
                &screen,
                0,
                false,
                CursorOverlayMode::Full
            ));
            assert!(!should_draw_cursor_overlay(
                &screen,
                0,
                false,
                CursorOverlayMode::Hidden
            ));
        }

        #[test]
        fn full_overlay_uses_screen_style_and_bar_only_can_force_caret() {
            let mut parser = VtParser::new(ScreenBuffer::new(ScreenSize { cols: 10, rows: 3 }));

            assert_eq!(
                cursor_overlay_style(parser.sink(), CursorOverlayMode::Full),
                Some(CursorStyle::BlinkingBar)
            );
            parser.feed(b"\x1b[2 q");
            assert_eq!(
                cursor_overlay_style(parser.sink(), CursorOverlayMode::Full),
                Some(CursorStyle::SteadyBlock)
            );
            assert_eq!(
                cursor_overlay_style(parser.sink(), CursorOverlayMode::BarOnly),
                Some(CursorStyle::SteadyBar)
            );
            assert!(should_draw_cursor_overlay(
                parser.sink(),
                0,
                false,
                CursorOverlayMode::BarOnly
            ));
        }

        #[test]
        fn synchronized_output_hides_cursor_overlay() {
            let mut parser = VtParser::new(ScreenBuffer::new(ScreenSize { cols: 10, rows: 3 }));

            assert!(should_draw_cursor_overlay(
                parser.sink(),
                0,
                false,
                CursorOverlayMode::Full
            ));

            parser.feed(b"\x1b[?2026h");
            assert!(!should_draw_cursor_overlay(
                parser.sink(),
                0,
                false,
                CursorOverlayMode::Full
            ));

            parser.feed(b"\x1b[?2026l");
            assert!(should_draw_cursor_overlay(
                parser.sink(),
                0,
                false,
                CursorOverlayMode::Full
            ));
        }

        #[test]
        fn hidden_vt_cursor_hides_overlay() {
            let mut parser = VtParser::new(ScreenBuffer::new(ScreenSize { cols: 10, rows: 3 }));

            parser.feed(b"\x1b[?25l");
            assert!(!should_draw_cursor_overlay(
                parser.sink(),
                0,
                false,
                CursorOverlayMode::Full
            ));
        }
    }

    mod render_effect_tests {
        use muxdock_core::vt::sgr::attr_flag;

        use super::super::apply_cell_render_effects;

        #[test]
        fn faint_text_is_dimmed_toward_cell_background() {
            let mut fg = [0.90, 0.90, 0.90, 1.0];
            let bg = [0.10, 0.10, 0.10, 1.0];

            apply_cell_render_effects(attr_flag::FAINT, &mut fg, bg);

            assert!((fg[0] - 0.54).abs() < f32::EPSILON);
            assert!((fg[1] - 0.54).abs() < f32::EPSILON);
            assert!((fg[2] - 0.54).abs() < f32::EPSILON);
            assert!((fg[3] - 1.0).abs() < f32::EPSILON);
        }
    }

    mod preedit_tests {
        use super::super::{PreeditCell, preedit_cell_layout};

        #[test]
        fn ascii_preedit_lays_out_one_cell_per_char() {
            let (cells, caret) = preedit_cell_layout("nihao", 5, 10, 80);
            assert_eq!(cells.len(), 5);
            assert_eq!(
                cells[0],
                PreeditCell {
                    col: 10,
                    width: 1,
                    ch: 'n'
                }
            );
            assert_eq!(
                cells[4],
                PreeditCell {
                    col: 14,
                    width: 1,
                    ch: 'o'
                }
            );
            assert_eq!(caret, 15, "caret follows the last char");
        }

        #[test]
        fn cjk_preedit_each_char_two_cells() {
            let (cells, caret) = preedit_cell_layout("你好", 6, 10, 80);
            assert_eq!(cells.len(), 2);
            assert_eq!(
                cells[0],
                PreeditCell {
                    col: 10,
                    width: 2,
                    ch: '你'
                }
            );
            assert_eq!(
                cells[1],
                PreeditCell {
                    col: 12,
                    width: 2,
                    ch: '好'
                }
            );
            assert_eq!(caret, 14);
        }

        #[test]
        fn cjk_preedit_clamps_at_right_edge() {
            let (cells, caret) = preedit_cell_layout("你好", 6, 78, 80);
            assert_eq!(cells.len(), 1, "only first wide char fits");
            assert_eq!(
                cells[0],
                PreeditCell {
                    col: 78,
                    width: 2,
                    ch: '你'
                }
            );
            assert_eq!(caret, 80, "caret clamped at right edge");
        }

        #[test]
        fn empty_preedit_yields_no_cells_and_caret_at_start() {
            let (cells, caret) = preedit_cell_layout("", 0, 5, 80);
            assert!(cells.is_empty());
            assert_eq!(caret, 5);
        }

        #[test]
        fn caret_in_middle_of_ascii_preedit() {
            let (_, caret) = preedit_cell_layout("nihao", 2, 10, 80);
            assert_eq!(caret, 12);
        }

        #[test]
        fn caret_in_middle_of_cjk_preedit() {
            let (_, caret) = preedit_cell_layout("你好", 3, 10, 80);
            assert_eq!(caret, 12);
        }
    }

    mod frame_tests {
        use super::super::{
            FLAG_CURSOR_BAR, FrameParams, LinkUnderline, build_frame_quads, resolve_color,
        };
        use crate::terminal_shader::CursorOverlayMode;
        use crate::terminal_state::{FindState, MatchRange, Point, Preedit, SelectMode, Selection};
        use crate::theme_ext::ToIced;
        use muxdock_core::vt::{Color as TermColor, ScreenBuffer, ScreenSize, VtParser};
        use muxdock_render::{AtlasRect, GlyphStyle, PlacedGlyph, Quad, ShadingType};

        fn screen_from(cols: u16, rows: u16, bytes: &str) -> ScreenBuffer {
            let mut p = VtParser::new(ScreenBuffer::new(ScreenSize { cols, rows }));
            p.feed(bytes.as_bytes());
            p.into_sink()
        }

        fn stub_glyph(ch: char, span: u8, _style: GlyphStyle) -> Option<PlacedGlyph> {
            let _ = ch;
            Some(PlacedGlyph {
                rect: AtlasRect {
                    x: 0,
                    y: 0,
                    w: 8 * u16::from(span),
                    h: 16,
                },
                offset: [0, 0],
            })
        }

        fn params<'a>(
            screen: &'a ScreenBuffer,
            theme: &'a muxdock_theme::ThemeTokens,
        ) -> FrameParams<'a> {
            FrameParams {
                screen,
                theme,
                selection: None,
                find: None,
                current_logical_id: None,
                preedit: None,
                link_underlines: &[],
                cursor_overlay_pos: None,
                cursor_overlay_mode: CursorOverlayMode::Full,
                scroll_back: 0,
                bottom_padding: 0,
                top_rows: 0,
                input_rows: None,
                project_padding: None,
                cell_w_phys: 8,
                cell_h_phys: 16,
                viewport_row_offset: 0,
                viewport_col_offset: 0,
                wrap: None,
            }
        }

        fn kinds(quads: &[Quad]) -> Vec<u32> {
            quads.iter().map(|q| q.flags_kind[1]).collect()
        }

        fn background_pixel(quads: &[Quad], underlay: [f32; 4], x: i32, y: i32) -> [f32; 4] {
            let mut color = underlay;
            for quad in quads {
                if quad.flags_kind[1] == ShadingType::Background as u32
                    && x >= quad.position[0]
                    && y >= quad.position[1]
                    && i64::from(x) < i64::from(quad.position[0]) + i64::from(quad.size[0])
                    && i64::from(y) < i64::from(quad.position[1]) + i64::from(quad.size[1])
                {
                    color = quad.color;
                }
            }
            color
        }

        #[test]
        fn input_surface_separates_light_and_dark_without_moving_glyphs() {
            let screen = screen_from(12, 6, "output\x1b[4;1H› input");
            for theme in [muxdock_theme::dark_plus(), muxdock_theme::light_plus()] {
                let mut p = params(&screen, &theme);
                let original = build_frame_quads(&p, &mut stub_glyph);
                p.input_rows = Some((3, 5));
                let styled = build_frame_quads(&p, &mut stub_glyph);
                let glyphs = |quads: &[Quad]| {
                    quads
                        .iter()
                        .filter(|quad| quad.flags_kind[1] == ShadingType::Glyph as u32)
                        .copied()
                        .collect::<Vec<_>>()
                };
                assert_eq!(glyphs(&original), glyphs(&styled));
                let base = resolve_color(&theme, TermColor::Default, false);
                let surface = theme.terminal_input_surface();
                let border = theme.terminal_input_border();
                assert_eq!(
                    background_pixel(&styled, base, 16, 52),
                    [surface.r, surface.g, surface.b, surface.a]
                );
                assert_eq!(
                    background_pixel(&styled, base, 16, 48),
                    [border.r, border.g, border.b, border.a]
                );
                assert_eq!(background_pixel(&styled, base, 0, 0), base);
            }
        }

        #[test]
        fn input_surface_keeps_explicit_program_backgrounds_and_selection_on_top() {
            let screen = screen_from(8, 4, "\x1b[3;1H\x1b[48;2;20;50;80mA\x1b[0mBC");
            let theme = muxdock_theme::dark_plus();
            let mut p = params(&screen, &theme);
            p.input_rows = Some((2, 3));
            let selection = Selection::Linear {
                anchor: Point { row: 2, col: 1 },
                head: Point { row: 2, col: 3 },
                mode: SelectMode::Char,
            };
            p.selection = Some(&selection);
            let quads = build_frame_quads(&p, &mut stub_glyph);
            let base = resolve_color(&theme, TermColor::Default, false);
            assert_eq!(
                background_pixel(&quads, base, 0, 32),
                [20.0 / 255.0, 50.0 / 255.0, 80.0 / 255.0, 1.0]
            );
            let selected = theme.selection;
            assert_eq!(
                background_pixel(&quads, base, 8, 32),
                [selected.r, selected.g, selected.b, selected.a]
            );
        }

        #[test]
        fn link_span_adds_muted_dashed_underline_without_replacing_glyphs() {
            let screen = screen_from(8, 1, "a.rs");
            let theme = muxdock_theme::dark_plus();
            let links = [LinkUnderline {
                row: 0,
                start_col: 0,
                end_col: 4,
            }];
            let mut p = params(&screen, &theme);
            p.link_underlines = &links;
            let quads = build_frame_quads(&p, &mut stub_glyph);
            let muted = theme.text_muted.to_iced();
            assert!(quads.iter().any(|q| {
                q.flags_kind[1] == ShadingType::LinkUnderline as u32
                    && q.position == [0, 0]
                    && q.size == [32, 16]
                    && q.color == [muted.r, muted.g, muted.b, muted.a]
            }));
            assert_eq!(
                quads
                    .iter()
                    .filter(|q| q.flags_kind[1] == ShadingType::Glyph as u32)
                    .count(),
                4
            );
        }

        fn count_kind(quads: &[Quad], k: ShadingType) -> usize {
            quads.iter().filter(|q| q.flags_kind[1] == k as u32).count()
        }

        #[test]
        fn plain_text_reuses_pane_underlay_and_emits_only_ink() {
            let screen = screen_from(4, 1, "ab");
            let theme = muxdock_theme::dark_plus();
            let quads = build_frame_quads(&params(&screen, &theme), &mut stub_glyph);

            assert_eq!(count_kind(&quads, ShadingType::Background), 0);
            assert_eq!(count_kind(&quads, ShadingType::Glyph), 2);
        }

        #[test]
        fn large_blank_grid_emits_no_terminal_quads() {
            let screen = screen_from(240, 60, "");
            let theme = muxdock_theme::dark_plus();
            let quads = build_frame_quads(&params(&screen, &theme), &mut stub_glyph);

            assert!(quads.is_empty());
        }

        #[test]
        fn adjacent_explicit_background_cells_merge_into_one_run() {
            let screen = screen_from(5, 1, "\x1b[48;2;0;100;0mabc\x1b[49mde");
            let theme = muxdock_theme::dark_plus();
            let quads = build_frame_quads(&params(&screen, &theme), &mut stub_glyph);
            let bg: Vec<&Quad> = quads
                .iter()
                .filter(|q| q.flags_kind[1] == ShadingType::Background as u32)
                .collect();

            assert_eq!(bg.len(), 1);
            assert_eq!(bg[0].position, [0, 0]);
            assert_eq!(bg[0].size, [24, 16]);
            assert_eq!(
                bg[0].color,
                super::super::resolve_color(&theme, TermColor::Rgb(0, 100, 0), false)
            );

            let ks = kinds(&quads);
            let last_bg = ks
                .iter()
                .rposition(|&k| k == ShadingType::Background as u32)
                .unwrap();
            let first_glyph = ks
                .iter()
                .position(|&k| k == ShadingType::Glyph as u32)
                .unwrap();
            assert!(last_bg < first_glyph);
        }

        #[test]
        fn reverse_video_emits_the_swapped_non_default_background() {
            let screen = screen_from(1, 1, "\x1b[7mX");
            let theme = muxdock_theme::dark_plus();
            let quads = build_frame_quads(&params(&screen, &theme), &mut stub_glyph);
            let bg = quads
                .iter()
                .find(|q| q.flags_kind[1] == ShadingType::Background as u32)
                .unwrap();
            let expected = theme.text_primary.to_iced();

            assert_eq!(bg.color, [expected.r, expected.g, expected.b, expected.a]);
        }

        #[test]
        fn near_white_extended_text_on_light_default_background_stays_readable() {
            let screen = screen_from(2, 1, "\x1b[38;2;212;212;212mX\x1b[38;5;255mY");
            let theme = muxdock_theme::light_plus();
            let quads = build_frame_quads(&params(&screen, &theme), &mut stub_glyph);
            let expected = theme.text_primary.to_iced();
            let expected = [expected.r, expected.g, expected.b, expected.a];
            let glyphs: Vec<&Quad> = quads
                .iter()
                .filter(|quad| quad.flags_kind[1] == ShadingType::Glyph as u32)
                .collect();

            assert_eq!(glyphs.len(), 2);
            assert_eq!(glyphs[0].color, expected, "truecolor foreground");
            assert_eq!(glyphs[1].color, expected, "extended-palette foreground");
        }

        #[test]
        fn near_black_truecolor_on_dark_default_background_stays_readable() {
            let screen = screen_from(1, 1, "\x1b[38;2;59;59;59mX");
            let theme = muxdock_theme::dark_plus();
            let quads = build_frame_quads(&params(&screen, &theme), &mut stub_glyph);
            let glyph = quads
                .iter()
                .find(|quad| quad.flags_kind[1] == ShadingType::Glyph as u32)
                .unwrap();
            let expected = theme.text_primary.to_iced();

            assert_eq!(
                glyph.color,
                [expected.r, expected.g, expected.b, expected.a]
            );
        }

        #[test]
        fn readable_truecolor_on_light_default_background_is_preserved() {
            let screen = screen_from(1, 1, "\x1b[38;2;188;5;188mX");
            let theme = muxdock_theme::light_plus();
            let quads = build_frame_quads(&params(&screen, &theme), &mut stub_glyph);
            let glyph = quads
                .iter()
                .find(|quad| quad.flags_kind[1] == ShadingType::Glyph as u32)
                .unwrap();

            assert_eq!(
                glyph.color,
                super::super::resolve_color(&theme, TermColor::Rgb(188, 5, 188), true)
            );
        }

        #[test]
        fn explicit_background_preserves_program_truecolor() {
            let screen = screen_from(1, 1, "\x1b[38;2;245;245;245;48;2;0;100;0mX");
            let theme = muxdock_theme::light_plus();
            let quads = build_frame_quads(&params(&screen, &theme), &mut stub_glyph);
            let glyph = quads
                .iter()
                .find(|quad| quad.flags_kind[1] == ShadingType::Glyph as u32)
                .unwrap();

            assert_eq!(
                glyph.color,
                super::super::resolve_color(&theme, TermColor::Rgb(245, 245, 245), true)
            );
        }

        #[test]
        fn hidden_truecolor_text_remains_hidden() {
            let screen = screen_from(1, 1, "\x1b[8;38;2;245;245;245mX");
            let theme = muxdock_theme::light_plus();
            let quads = build_frame_quads(&params(&screen, &theme), &mut stub_glyph);
            let glyph = quads
                .iter()
                .find(|quad| quad.flags_kind[1] == ShadingType::Glyph as u32)
                .unwrap();

            assert_eq!(
                glyph.color,
                super::super::resolve_color(&theme, TermColor::Default, false)
            );
        }

        #[test]
        fn viewport_row_offset_moves_every_quad_layer_together() {
            let screen = screen_from(4, 2, "ab\x1b[2;1Hcd");
            let theme = muxdock_theme::dark_plus();
            let links = [LinkUnderline {
                row: 0,
                start_col: 0,
                end_col: 2,
            }];
            let preedit = Preedit {
                content: "x".into(),
                caret: 1,
                anchor_row: 1,
                anchor_col: 2,
                ambiguous_empty: false,
                plain_len: 0,
            };

            let mut base_params = params(&screen, &theme);
            base_params.link_underlines = &links;
            base_params.preedit = Some(&preedit);
            let base = build_frame_quads(&base_params, &mut stub_glyph);

            let mut cropped_params = params(&screen, &theme);
            cropped_params.link_underlines = &links;
            cropped_params.preedit = Some(&preedit);
            cropped_params.viewport_row_offset = 1;
            let cropped = build_frame_quads(&cropped_params, &mut stub_glyph);

            assert_eq!(cropped.len(), base.len());
            for (before, after) in base.iter().zip(&cropped) {
                assert_eq!(after.position[0], before.position[0]);
                assert_eq!(after.position[1], before.position[1].saturating_sub(16));
                assert_eq!(after.size, before.size);
                assert_eq!(after.flags_kind, before.flags_kind);
            }
        }

        /// ADR-0282: a relay pane taller than its host's grid draws history
        /// in the rows above it, and the live rows, cursor and composition
        /// move down with the grid.
        #[test]
        fn top_rows_draw_history_above_the_live_grid() {
            let screen = screen_from(4, 2, "h1\r\nh2\r\nab\r\ncd");
            assert_eq!(screen.scrollback_rows(), 2);
            let theme = muxdock_theme::dark_plus();
            let glyph_rows = |quads: &[Quad]| {
                let mut rows: Vec<i32> = quads
                    .iter()
                    .filter(|q| {
                        q.flags_kind[1] == ShadingType::Glyph as u32
                            && q.flags_kind[0] & super::super::FLAG_PREEDIT == 0
                    })
                    .map(|q| q.position[1] / 16)
                    .collect();
                rows.dedup();
                rows
            };
            let plain = build_frame_quads(&params(&screen, &theme), &mut stub_glyph);
            assert_eq!(glyph_rows(&plain), vec![0, 1]);

            let preedit = Preedit {
                content: "x".into(),
                caret: 1,
                anchor_row: 1,
                anchor_col: 2,
                ambiguous_empty: false,
                plain_len: 0,
            };
            let mut lifted = params(&screen, &theme);
            lifted.top_rows = 2;
            lifted.preedit = Some(&preedit);
            let quads = build_frame_quads(&lifted, &mut stub_glyph);
            assert_eq!(glyph_rows(&quads), vec![0, 1, 2, 3]);
            let composed = quads
                .iter()
                .find(|q| {
                    q.flags_kind[1] == ShadingType::Glyph as u32
                        && q.flags_kind[0] & super::super::FLAG_PREEDIT != 0
                })
                .unwrap();
            assert_eq!(composed.position, [16, 48]);

            // More top rows than history leaves the rows above it empty.
            lifted.top_rows = 3;
            lifted.preedit = None;
            let short = build_frame_quads(&lifted, &mut stub_glyph);
            assert_eq!(glyph_rows(&short), vec![1, 2, 3, 4]);
        }

        #[test]
        fn a_wrapped_row_draws_its_tail_cursor_and_link_on_the_next_pane_row() {
            // Host row "abcdef" in a pane 4 cells wide: "abcd" then "ef".
            let screen = screen_from(8, 2, "abcdef");
            let theme = muxdock_theme::dark_plus();
            let cells = |row: u16, col: u16| {
                let cell = screen.cell(row, col);
                (cell.ch, cell.width)
            };
            let wrap = crate::relay_wrap::WrapLayout::new(&crate::relay_wrap::WrapInput {
                host_cols: 8,
                host_rows: 2,
                pane_cols: 4,
                pane_rows: 4,
                anchor_row: 0,
                keep: Some((0, 7)),
                cell: &cells,
            });
            let links = [LinkUnderline {
                row: 0,
                start_col: 2,
                end_col: 6,
            }];
            let mut params = params(&screen, &theme);
            params.wrap = Some(&wrap);
            params.link_underlines = &links;
            params.cursor_overlay_pos = Some((0, 6));
            let quads = build_frame_quads(&params, &mut stub_glyph);

            let glyphs: Vec<[i32; 2]> = quads
                .iter()
                .filter(|q| q.flags_kind[1] == ShadingType::Glyph as u32)
                .map(|q| q.position)
                .collect();
            assert_eq!(
                glyphs,
                [[0, 0], [8, 0], [16, 0], [24, 0], [0, 16], [8, 16]],
                "e and f continue on the second pane row"
            );
            let underlines: Vec<([i32; 2], [u32; 2])> = quads
                .iter()
                .filter(|q| q.flags_kind[1] == ShadingType::LinkUnderline as u32)
                .map(|q| (q.position, q.size))
                .collect();
            assert_eq!(underlines, [([16, 0], [16, 16]), ([0, 16], [16, 16])]);
            assert!(
                quads.iter().any(|q| {
                    q.flags_kind[1] == ShadingType::Cursor as u32 && q.position == [16, 16]
                }) || quads
                    .iter()
                    .any(|q| q.position == [16, 16] && q.size == [8, 16]),
                "the cursor after f is drawn on the second pane row"
            );
        }

        #[test]
        fn viewport_col_offset_pans_every_quad_layer_together() {
            let screen = screen_from(4, 2, "ab[2;1Hcd");
            let theme = muxdock_theme::dark_plus();
            let links = [LinkUnderline {
                row: 0,
                start_col: 0,
                end_col: 2,
            }];
            let mut base_params = params(&screen, &theme);
            base_params.link_underlines = &links;
            let base = build_frame_quads(&base_params, &mut stub_glyph);

            let mut panned_params = params(&screen, &theme);
            panned_params.link_underlines = &links;
            panned_params.viewport_col_offset = 1;
            panned_params.viewport_row_offset = 1;
            let panned = build_frame_quads(&panned_params, &mut stub_glyph);

            assert_eq!(panned.len(), base.len());
            for (before, after) in base.iter().zip(&panned) {
                assert_eq!(after.position[0], before.position[0].saturating_sub(8));
                assert_eq!(after.position[1], before.position[1].saturating_sub(16));
                assert_eq!(after.size, before.size);
                assert_eq!(after.flags_kind, before.flags_kind);
            }
        }

        #[test]
        fn inline_tail_mapping_moves_text_selection_find_links_cursor_and_ime_together() {
            let screen = screen_from(8, 5, "ab\x1b[2;1Hcd\x1b[2;2H\x1b[6 q");
            let theme = muxdock_theme::dark_plus();
            let selected = Selection::Linear {
                anchor: Point { row: 0, col: 0 },
                head: Point { row: 0, col: 2 },
                mode: SelectMode::Char,
            };
            let find = FindState {
                query: "cd".into(),
                matches: vec![MatchRange {
                    start: Point { row: 1, col: 0 },
                    end: Point { row: 1, col: 2 },
                    logical_id: 0,
                }],
                current: Some(0),
                ..FindState::default()
            };
            let links = [LinkUnderline {
                row: 3,
                start_col: 0,
                end_col: 2,
            }];
            let mut p = params(&screen, &theme);
            p.bottom_padding = 3;
            p.selection = Some(&selected);
            p.find = Some(&find);
            p.current_logical_id = Some(0);
            p.link_underlines = &links;
            p.cursor_overlay_pos = Some((1, 1));
            let quads = build_frame_quads(&p, &mut stub_glyph);
            assert!(
                quads.iter().all(|q| q.position[1] >= 48),
                "top padding must not paint duplicate history or selection"
            );
            assert!(quads.iter().any(
                |q| q.flags_kind[1] == ShadingType::Background as u32 && q.position == [0, 48]
            ));
            assert!(quads.iter().any(
                |q| q.flags_kind[1] == ShadingType::Background as u32 && q.position == [0, 64]
            ));
            assert!(
                quads
                    .iter()
                    .any(|q| q.flags_kind[1] == ShadingType::LinkUnderline as u32
                        && q.position == [0, 48])
            );
            assert!(quads.iter().any(|q| q.flags_kind[1] == ShadingType::Cursor as u32 && q.position == [8, 64]));
            let preedit = Preedit {
                content: "x".into(),
                caret: 1,
                anchor_row: 1,
                anchor_col: 2,
                ambiguous_empty: false,
                plain_len: 0,
            };
            p.preedit = Some(&preedit);
            let quads = build_frame_quads(&p, &mut stub_glyph);
            assert!(
                quads
                    .iter()
                    .any(|q| q.flags_kind[0] & super::super::FLAG_PREEDIT != 0
                        && q.position[1] == 64)
            );
            assert_eq!(
                crate::selection_text::render_selection_to_string(&screen, &selected, false),
                "ab"
            );
        }

        #[test]
        fn actual_conpty_fixture_caret_is_rendered_near_bottom_after_ctrl_u() {
            let mut parser = VtParser::new(ScreenBuffer::new(ScreenSize {
                cols: 140,
                rows: 40,
            }));
            parser.feed(include_bytes!(
                "../tests/fixtures/codex-inline-0.163-conpty.ansi"
            ));
            let screen = parser.into_sink();
            let theme = muxdock_theme::dark_plus();
            let mut p = params(&screen, &theme);
            p.bottom_padding = crate::terminal_viewport::codex_inline_bottom_padding(&screen);
            p.cursor_overlay_pos = Some((screen.cursor_row(), screen.cursor_col()));
            p.cursor_overlay_mode = CursorOverlayMode::BarOnly;
            let quads = build_frame_quads(&p, &mut stub_glyph);
            assert!(
                quads
                    .iter()
                    .any(|q| q.flags_kind[1] == ShadingType::Cursor as u32
                        && q.position == [16, 37 * 16])
            );
            assert!(
                quads
                    .iter()
                    .filter(|q| q.flags_kind[1] == ShadingType::Glyph as u32)
                    .all(|q| q.position[1] >= 30 * 16)
            );
            assert!(
                quads
                    .iter()
                    .any(|q| q.flags_kind[1] == ShadingType::Glyph as u32
                        && q.position[1] == 39 * 16)
            );
        }

        #[test]
        fn selection_overrides_cell_background() {
            let screen = screen_from(4, 1, "abcd");
            let theme = muxdock_theme::dark_plus();
            let mut p = params(&screen, &theme);
            let sel = Selection::Linear {
                anchor: Point { row: 0, col: 0 },
                head: Point { row: 0, col: 2 },
                mode: SelectMode::Char,
            };
            p.selection = Some(&sel);
            let quads = build_frame_quads(&p, &mut stub_glyph);

            let sb = &theme.selection;
            let expect = [sb.r, sb.g, sb.b, sb.a];
            let bg: Vec<&Quad> = quads
                .iter()
                .filter(|q| q.flags_kind[1] == ShadingType::Background as u32)
                .collect();
            assert_eq!(bg.len(), 1, "adjacent selected cells merge into one run");
            assert_eq!(bg[0].position, [0, 0]);
            assert_eq!(bg[0].size, [16, 16], "selection end remains exclusive");
            assert_eq!(bg[0].color, expect);
        }

        #[test]
        fn find_match_and_current_match_use_distinct_backgrounds() {
            let screen = screen_from(8, 1, "xx ab ab");
            let theme = muxdock_theme::dark_plus();
            let mut p = params(&screen, &theme);
            let find = FindState {
                query: "ab".to_string(),
                matches: vec![
                    MatchRange {
                        start: Point { row: 0, col: 3 },
                        end: Point { row: 0, col: 5 },
                        logical_id: 0,
                    },
                    MatchRange {
                        start: Point { row: 0, col: 6 },
                        end: Point { row: 0, col: 8 },
                        logical_id: 1,
                    },
                ],
                current: Some(0),
                ..FindState::default()
            };
            p.find = Some(&find);
            p.current_logical_id = Some(0);
            let quads = build_frame_quads(&p, &mut stub_glyph);

            let cur = &theme.find_current_bg;
            let mat = &theme.find_match_bg;
            let bg: Vec<&Quad> = quads
                .iter()
                .filter(|q| q.flags_kind[1] == ShadingType::Background as u32)
                .collect();
            assert_eq!(bg.len(), 2);
            assert_eq!(bg[0].position, [24, 0]);
            assert_eq!(bg[0].size, [16, 16]);
            assert_eq!(bg[0].color, [cur.r, cur.g, cur.b, cur.a], "current match");
            assert_eq!(bg[1].position, [48, 0]);
            assert_eq!(bg[1].size, [16, 16]);
            assert_eq!(bg[1].color, [mat.r, mat.g, mat.b, mat.a], "other match");
        }

        #[test]
        fn block_cursor_appends_accent_fill_and_inverted_glyph() {
            // The default cursor style is BlinkingBar, so set a steady block
            // explicitly via DECSCUSR (`CSI 2 SP q`). Overlay pos is caller-
            // provided; park it on the 'a' so the inverted-glyph branch runs
            // (a blank cell would emit only the accent fill).
            let screen = screen_from(4, 1, "a\x1b[2 q");
            let theme = muxdock_theme::dark_plus();
            let mut p = params(&screen, &theme);
            p.cursor_overlay_pos = Some((0, 0));
            let quads = build_frame_quads(&p, &mut stub_glyph);

            let accent = theme.accent.to_iced();
            let accent4 = [accent.r, accent.g, accent.b, accent.a];
            let bg_base = theme.bg_base.to_iced();
            let bg_base4 = [bg_base.r, bg_base.g, bg_base.b, bg_base.a];
            let bg: Vec<&Quad> = quads
                .iter()
                .filter(|q| q.flags_kind[1] == ShadingType::Background as u32)
                .collect();
            // The pane supplies the default background; only the accent cursor
            // fill remains in the background layer.
            assert_eq!(bg.len(), 1);
            assert_eq!(
                bg[0].color, accent4,
                "cursor fill painted over pane underlay"
            );
            let glyphs: Vec<&Quad> = quads
                .iter()
                .filter(|q| q.flags_kind[1] == ShadingType::Glyph as u32)
                .collect();
            // Base 'a' glyph + the inverted cursor glyph appended after it.
            assert_eq!(glyphs.len(), 2);
            assert_eq!(glyphs[1].color, bg_base4, "inverted glyph fg = bg_base");
        }

        #[test]
        fn bar_cursor_emits_overlay_quad_with_bar_flag() {
            let screen = screen_from(4, 1, "a");
            let theme = muxdock_theme::dark_plus();
            let mut p = params(&screen, &theme);
            p.cursor_overlay_pos = Some((0, 1));
            p.cursor_overlay_mode = CursorOverlayMode::BarOnly;
            let quads = build_frame_quads(&p, &mut stub_glyph);

            let cursor: Vec<&Quad> = quads
                .iter()
                .filter(|q| q.flags_kind[1] == ShadingType::Cursor as u32)
                .collect();
            assert_eq!(cursor.len(), 1);
            assert_eq!(cursor[0].flags_kind[0], FLAG_CURSOR_BAR);
        }

        #[test]
        fn stale_cursor_overlay_outside_grid_is_dropped_not_panicking() {
            // A snapshotted (or BarOnly-cached) overlay position can outlive a
            // grid shrink — e.g. a DPI change resizes the grid before the
            // cached position updates. Indexing the screen with it must not
            // panic; the overlay is simply skipped for this frame.
            let screen = screen_from(4, 2, "a"); // 4 cols × 2 rows
            let theme = muxdock_theme::dark_plus();

            for (row, col) in [(0, 9), (5, 0), (5, 9)] {
                let mut p = params(&screen, &theme);
                p.cursor_overlay_pos = Some((row, col));
                p.cursor_overlay_mode = CursorOverlayMode::Full;
                let quads = build_frame_quads(&p, &mut stub_glyph);
                assert_eq!(
                    count_kind(&quads, ShadingType::Cursor),
                    0,
                    "out-of-bounds overlay at ({row},{col}) must emit no cursor quad"
                );
            }
        }

        #[test]
        fn preedit_renders_occluder_glyph_underline_and_caret_as_overlay() {
            let screen = screen_from(8, 1, "");
            let theme = muxdock_theme::dark_plus();
            let mut p = params(&screen, &theme);
            let preedit = Preedit {
                content: "ni".to_string(),
                caret: 2,
                anchor_row: 0,
                anchor_col: 0,
                ambiguous_empty: false,
                plain_len: 0,
            };
            p.preedit = Some(&preedit);
            let quads = build_frame_quads(&p, &mut stub_glyph);

            // Per preedit cell: tinted bg occluder + glyph + underline; then
            // one caret. All in the overlay tail, after the base grid.
            assert_eq!(count_kind(&quads, ShadingType::Underline), 2);
            assert_eq!(count_kind(&quads, ShadingType::Cursor), 1);
            let caret = quads
                .iter()
                .find(|q| q.flags_kind[1] == ShadingType::Cursor as u32)
                .unwrap();
            assert_ne!(caret.flags_kind[0] & FLAG_CURSOR_BAR, 0);
        }

        /// 2026-11-30: underlining typed text that only awaits its echo
        /// "自欺欺人" — it should look typed. Only the live composition
        /// after it keeps the underline (ADR-0252).
        #[test]
        fn text_awaiting_its_echo_is_drawn_plain() {
            let screen = screen_from(8, 1, "");
            let theme = muxdock_theme::dark_plus();
            let mut p = params(&screen, &theme);
            let preedit = Preedit {
                content: "abni".to_string(),
                caret: 4,
                anchor_row: 0,
                anchor_col: 0,
                ambiguous_empty: false,
                plain_len: 2,
            };
            p.preedit = Some(&preedit);
            let quads = build_frame_quads(&p, &mut stub_glyph);
            assert_eq!(
                count_kind(&quads, ShadingType::Underline),
                2,
                "only the composition"
            );
            assert_eq!(count_kind(&quads, ShadingType::Cursor), 1);
        }

        #[test]
        fn preedit_uses_frozen_anchor_instead_of_moving_screen_cursor() {
            let screen = screen_from(8, 1, "xxxxx");
            assert_eq!(screen.cursor_col(), 5);
            let theme = muxdock_theme::dark_plus();
            let mut p = params(&screen, &theme);
            let preedit = Preedit {
                content: "n".to_string(),
                caret: 1,
                anchor_row: 0,
                anchor_col: 1,
                ambiguous_empty: false,
                plain_len: 0,
            };
            p.preedit = Some(&preedit);
            let expected_x = i32::try_from(p.cell_w_phys).unwrap();
            let quads = build_frame_quads(&p, &mut stub_glyph);
            let underline = quads
                .iter()
                .find(|quad| quad.flags_kind[1] == ShadingType::Underline as u32)
                .unwrap();
            assert_eq!(underline.position[0], expected_x);
        }

        #[test]
        fn wide_explicit_background_emits_one_double_width_run() {
            let screen = screen_from(2, 1, "\x1b[48;2;0;100;0m你");
            let theme = muxdock_theme::dark_plus();
            let quads = build_frame_quads(&params(&screen, &theme), &mut stub_glyph);

            let bg: Vec<&Quad> = quads
                .iter()
                .filter(|q| q.flags_kind[1] == ShadingType::Background as u32)
                .collect();
            assert_eq!(bg.len(), 1, "continuation cell extends no second run");
            assert_eq!(bg[0].size, [16, 16], "run spans two 8px cells");
        }

        #[test]
        fn missing_glyph_leaves_the_default_pane_underlay_visible() {
            let screen = screen_from(2, 1, "a");
            let theme = muxdock_theme::dark_plus();
            let mut none_glyph = |_: char, _: u8, _: GlyphStyle| -> Option<PlacedGlyph> { None };
            let quads = build_frame_quads(&params(&screen, &theme), &mut none_glyph);
            assert_eq!(count_kind(&quads, ShadingType::Glyph), 0);
            assert_eq!(count_kind(&quads, ShadingType::Background), 0);
        }

        #[test]
        fn missing_glyph_keeps_an_explicit_background_run() {
            let screen = screen_from(2, 1, "\x1b[48;5;1ma");
            let theme = muxdock_theme::dark_plus();
            let mut none_glyph = |_: char, _: u8, _: GlyphStyle| -> Option<PlacedGlyph> { None };
            let quads = build_frame_quads(&params(&screen, &theme), &mut none_glyph);
            assert_eq!(count_kind(&quads, ShadingType::Glyph), 0);
            assert_eq!(count_kind(&quads, ShadingType::Background), 1);
        }
    }
}
