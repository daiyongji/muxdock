//! Synthetic glyph bitmaps — characters rendered by math, not by a font.
//!
//! Two families:
//! - **Block elements** (U+2580..U+259F subset): rendered at the exact
//!   physical cell size so adjacent blocks tile seamlessly. Font-rasterized
//!   block glyphs leave hairline gaps between cells. Includes the half/eighth
//!   blocks and the ten **quadrant** blocks (▖▗▘▙▚▛▜▝▞▟, U+2596..U+259F) —
//!   Claude Code's "Clawd" mascot is drawn with quadrants, so an un-synthesized
//!   quadrant rendered the mascot fragmented (gaps where the font glyph didn't
//!   fill its cell) until they tiled like the half blocks it sits beside.
//! - **Spoked asterisks** (U+2731..U+273D, Claude Code's spinner frames):
//!   drawn isotropically so the star stays circular in tall monospace cells
//!   instead of stretching into an ellipse.
//!
//! Output format: 4 bytes per pixel, all four channels carrying the same
//! coverage value — matches what [`crate::glyph_atlas::GlyphAtlas::insert`]
//! expects for grayscale-AA glyphs.

// `suboptimal_flops`: `mul_add` is cleaner for FMA hardware but the math here
// is pure geometry and not in a hot path — keeping `a + b * c` form is more
// readable and the intent is clear.
// `items_after_statements`: the DIRS const is defined just before its only
// loop; hoisting it to module level would be misleading (it's local to the fn).
#![allow(clippy::suboptimal_flops, clippy::items_after_statements)]

type BlockCoverageFn = fn(u32, u32) -> (u32, u32, u32, u32);

fn block_coverage(ch: char) -> Option<BlockCoverageFn> {
    match ch {
        '\u{2580}' => Some(|w, h| (0, 0, w, h / 2)), // ▀ upper half
        '\u{2581}' => Some(|w, h| (0, h - h / 8, w, h)), // ▁ lower 1/8
        '\u{2582}' => Some(|w, h| (0, h - h / 4, w, h)), // ▂ lower 1/4
        '\u{2583}' => Some(|w, h| (0, h - h * 3 / 8, w, h)), // ▃ lower 3/8
        '\u{2584}' => Some(|w, h| (0, h / 2, w, h)), // ▄ lower half
        '\u{2585}' => Some(|w, h| (0, h - h * 5 / 8, w, h)), // ▅ lower 5/8
        '\u{2586}' => Some(|w, h| (0, h - h * 3 / 4, w, h)), // ▆ lower 3/4
        '\u{2587}' => Some(|w, h| (0, h - h * 7 / 8, w, h)), // ▇ lower 7/8
        '\u{2588}' => Some(|w, h| (0, 0, w, h)),     // █ full block
        '\u{2589}' => Some(|w, h| (0, 0, w * 7 / 8, h)), // ▉ left 7/8
        '\u{258A}' => Some(|w, h| (0, 0, w * 3 / 4, h)), // ▊ left 3/4
        '\u{258B}' => Some(|w, h| (0, 0, w * 5 / 8, h)), // ▋ left 5/8
        '\u{258C}' => Some(|w, h| (0, 0, w / 2, h)), // ▌ left half
        '\u{258D}' => Some(|w, h| (0, 0, w * 3 / 8, h)), // ▍ left 3/8
        '\u{258E}' => Some(|w, h| (0, 0, w / 4, h)), // ▎ left 1/4
        '\u{258F}' => Some(|w, h| (0, 0, w / 8, h)), // ▏ left 1/8
        '\u{2590}' => Some(|w, h| (w / 2, 0, w, h)), // ▐ right half
        '\u{2594}' => Some(|w, h| (0, 0, w, h / 8)), // ▔ upper 1/8
        '\u{2595}' => Some(|w, h| (w - w / 8, 0, w, h)), // ▕ right 1/8
        _ => None,
    }
}

/// Filled 2×2 sub-cells for the quadrant block elements (U+2596..U+259F), as a
/// bitmask: TL=1, TR=2, BL=4, BR=8. The four sub-cells split at the same
/// `w/2`, `h/2` boundaries the half blocks use (▌ = TL|BL, ▀ = TL|TR), so
/// quadrants tile seamlessly with the rest of the block family.
fn quadrant_mask(ch: char) -> Option<u8> {
    const TL: u8 = 1;
    const TR: u8 = 2;
    const BL: u8 = 4;
    const BR: u8 = 8;
    Some(match ch {
        '\u{2596}' => BL,           // ▖ quadrant lower left
        '\u{2597}' => BR,           // ▗ quadrant lower right
        '\u{2598}' => TL,           // ▘ quadrant upper left
        '\u{2599}' => TL | BL | BR, // ▙ all but upper right
        '\u{259A}' => TL | BR,      // ▚ upper-left + lower-right
        '\u{259B}' => TL | TR | BL, // ▛ all but lower right
        '\u{259C}' => TL | TR | BR, // ▜ all but lower left
        '\u{259D}' => TR,           // ▝ quadrant upper right
        '\u{259E}' => TR | BL,      // ▞ upper-right + lower-left
        '\u{259F}' => TR | BL | BR, // ▟ all but upper left
        _ => return None,
    })
}

/// Render `ch` as a synthetic bitmap of `w`x`h` physical pixels, or `None`
/// if `ch` has no synthetic form (caller falls through to the font path).
#[must_use]
pub fn glyph_bitmap(ch: char, w: u32, h: u32) -> Option<Vec<u8>> {
    if w == 0 || h == 0 {
        return None;
    }

    if let Some(coverage) = block_coverage(ch) {
        let (x0, y0, x1, y1) = coverage(w, h);
        let mut bitmap = vec![0u8; (w * h * 4) as usize];
        for y in y0..y1 {
            for x in x0..x1 {
                write_pixel(&mut bitmap, w, x, y, 0xFF);
            }
        }
        return Some(bitmap);
    }

    if let Some(mask) = quadrant_mask(ch) {
        let (mid_x, mid_y) = (w / 2, h / 2);
        // (bit, x0, y0, x1, y1) for TL, TR, BL, BR.
        let quads = [
            (1u8, 0, 0, mid_x, mid_y),
            (2u8, mid_x, 0, w, mid_y),
            (4u8, 0, mid_y, mid_x, h),
            (8u8, mid_x, mid_y, w, h),
        ];
        let mut bitmap = vec![0u8; (w * h * 4) as usize];
        for (bit, x0, y0, x1, y1) in quads {
            if mask & bit != 0 {
                for y in y0..y1 {
                    for x in x0..x1 {
                        write_pixel(&mut bitmap, w, x, y, 0xFF);
                    }
                }
            }
        }
        return Some(bitmap);
    }

    if is_spoked_asterisk(ch) {
        return Some(spoked_asterisk_bitmap(w, h));
    }

    None
}

/// Draw an unambiguous ASCII reverse solidus for fonts whose U+005C glyph is
/// the legacy Japanese yen sign. The stroke follows the normal glyph's ink
/// area rather than touching the cell edges.
#[must_use]
#[allow(clippy::cast_precision_loss)] // glyph dims are < 256px; f32 mantissa is exact here
pub fn ascii_backslash_bitmap(w: u32, h: u32) -> Option<Vec<u8>> {
    if w == 0 || h == 0 {
        return None;
    }

    let mut bitmap = vec![0u8; (w * h * 4) as usize];
    let x0 = w as f32 * 0.18;
    let y0 = h as f32 * 0.18;
    let x1 = w as f32 * 0.82;
    let y1 = h as f32 * 0.82;
    let radius = (w.min(h) as f32 * 0.065).clamp(0.75, 1.4);

    for y in 0..h {
        for x in 0..w {
            let coverage = coverage_from_distance(
                point_segment_distance(x as f32 + 0.5, y as f32 + 0.5, x0, y0, x1, y1),
                radius,
            );
            if coverage > 0 {
                write_pixel(&mut bitmap, w, x, y, coverage);
            }
        }
    }

    Some(bitmap)
}

fn is_spoked_asterisk(ch: char) -> bool {
    matches!(
        ch,
        '\u{2731}' // ✱ heavy asterisk
            | '\u{2732}' // ✲ open centre asterisk
            | '\u{2733}' // ✳ eight-spoked asterisk
            | '\u{2734}' // ✴ eight-pointed black star
            | '\u{2735}' // ✵ eight-pointed pinwheel star
            | '\u{2736}' // ✶ six-pointed black star
            | '\u{2737}' // ✷ eight-pointed rectilinear black star
            | '\u{2738}' // ✸ heavy eight-pointed rectilinear black star
            | '\u{2739}' // ✹ twelve-pointed black star
            | '\u{273A}' // ✺ sixteen-pointed asterisk
            | '\u{273B}' // ✻ teardrop-spoked asterisk
            | '\u{273C}' // ✼ open centre teardrop-spoked asterisk
            | '\u{273D}' // ✽ heavy teardrop-spoked pinwheel asterisk
    )
}

#[allow(clippy::cast_precision_loss)] // glyph dims are < 256px; f32 mantissa is exact here
fn spoked_asterisk_bitmap(w: u32, h: u32) -> Vec<u8> {
    let mut bitmap = vec![0u8; (w * h * 4) as usize];
    let cx = (w as f32 - 1.0) * 0.5;
    let cy = (h as f32 - 1.0) * 0.5;
    // Uniform radius (isotropic) so the star stays radially symmetric. Using
    // separate rx = k·w, ry = k·h stretched the star vertically in tall cells
    // (a ~1:2 monospace cell turned the asterisk into an ellipse). Base it on
    // the smaller cell dimension — the star sits centered, roughly circular,
    // like the real font glyph — matching the already-isotropic spoke/cap radii.
    let radius = (w.min(h) as f32 * 0.42).max(1.0);
    let rx = radius;
    let ry = radius;
    let spoke_radius = (w.min(h) as f32 * 0.075).clamp(0.9, 1.6);
    let cap_radius = (w.min(h) as f32 * 0.115).clamp(1.2, 2.2);
    let center_radius = (w.min(h) as f32 * 0.11).clamp(1.1, 2.0);

    const DIRS: &[(f32, f32)] = &[
        (1.0, 0.0),
        (0.707_106_77, 0.707_106_77),
        (0.0, 1.0),
        (-0.707_106_77, 0.707_106_77),
        (-1.0, 0.0),
        (-0.707_106_77, -0.707_106_77),
        (0.0, -1.0),
        (0.707_106_77, -0.707_106_77),
    ];

    for y in 0..h {
        for x in 0..w {
            let px = x as f32 + 0.5;
            let py = y as f32 + 0.5;
            let mut coverage = coverage_from_distance(distance(px, py, cx, cy), center_radius);

            for &(dx, dy) in DIRS {
                let inner_x = cx + dx * rx * 0.18;
                let inner_y = cy + dy * ry * 0.18;
                let outer_x = cx + dx * rx;
                let outer_y = cy + dy * ry;
                coverage = coverage.max(coverage_from_distance(
                    point_segment_distance(px, py, inner_x, inner_y, outer_x, outer_y),
                    spoke_radius,
                ));
                coverage = coverage.max(coverage_from_distance(
                    distance(px, py, outer_x, outer_y),
                    cap_radius,
                ));
            }

            if coverage > 0 {
                write_pixel(&mut bitmap, w, x, y, coverage);
            }
        }
    }

    bitmap
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // clamped to 0.0..=1.0 then ×255 ⇒ 0..=255
fn coverage_from_distance(distance: f32, radius: f32) -> u8 {
    ((radius + 0.5 - distance).clamp(0.0, 1.0) * 255.0).round() as u8
}

fn point_segment_distance(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let seg_x = bx - ax;
    let seg_y = by - ay;
    let rel_x = px - ax;
    let rel_y = py - ay;
    let seg_len2 = seg_x * seg_x + seg_y * seg_y;
    if seg_len2 <= f32::EPSILON {
        return distance(px, py, ax, ay);
    }
    let t = ((rel_x * seg_x + rel_y * seg_y) / seg_len2).clamp(0.0, 1.0);
    distance(px, py, ax + seg_x * t, ay + seg_y * t)
}

fn distance(ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let dx = ax - bx;
    let dy = ay - by;
    dx.hypot(dy)
}

fn write_pixel(bitmap: &mut [u8], w: u32, x: u32, y: u32, coverage: u8) {
    let offset = ((y * w + x) * 4) as usize;
    bitmap[offset] = coverage;
    bitmap[offset + 1] = coverage;
    bitmap[offset + 2] = coverage;
    bitmap[offset + 3] = coverage;
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)] // test helpers; a None here is a real failure
    use super::{ascii_backslash_bitmap, glyph_bitmap};

    fn coverage_at(bitmap: &[u8], w: u32, x: u32, y: u32) -> u8 {
        bitmap[((y * w + x) * 4) as usize]
    }

    #[test]
    fn quadrant_blocks_are_synthesized() {
        #![allow(clippy::panic)]
        // ▖▗▘▙▚▛▜▝▞▟ — Claude Code's Clawd mascot is drawn with these.
        for ch in '\u{2596}'..='\u{259F}' {
            let bitmap =
                glyph_bitmap(ch, 16, 24).unwrap_or_else(|| panic!("{ch} should be synthesized"));
            assert_eq!(bitmap.len(), 16 * 24 * 4);
            assert!(
                bitmap.as_chunks::<4>().0.iter().any(|px| px[0] != 0),
                "{ch} synthetic glyph should contain coverage"
            );
        }
    }

    #[test]
    fn single_quadrants_tile_into_a_full_block_with_no_gaps() {
        // ▘(TL) + ▝(TR) + ▖(BL) + ▗(BR) must cover exactly the same pixels as
        // █ (full block): every pixel set by exactly one quadrant, none missed.
        let (w, h) = (17u32, 25u32); // odd dims to exercise the w/2,h/2 split
        let full = glyph_bitmap('\u{2588}', w, h).unwrap();
        let tl = glyph_bitmap('\u{2598}', w, h).unwrap();
        let tr = glyph_bitmap('\u{259D}', w, h).unwrap();
        let bl = glyph_bitmap('\u{2596}', w, h).unwrap();
        let br = glyph_bitmap('\u{2597}', w, h).unwrap();
        for y in 0..h {
            for x in 0..w {
                let sum = u32::from(coverage_at(&tl, w, x, y) != 0)
                    + u32::from(coverage_at(&tr, w, x, y) != 0)
                    + u32::from(coverage_at(&bl, w, x, y) != 0)
                    + u32::from(coverage_at(&br, w, x, y) != 0);
                // Pixels inside the full block are covered by exactly one
                // quadrant; pixels outside (none here) by zero.
                let expected = u32::from(coverage_at(&full, w, x, y) != 0);
                assert_eq!(sum, expected, "quadrant tiling mismatch at ({x},{y})");
            }
        }
    }

    #[test]
    fn quadrants_align_with_half_blocks() {
        // ▌ (left half) must equal ▘|▖ (upper-left ∪ lower-left), and ▀ (upper
        // half) must equal ▘|▝ — proving quadrants split at the same w/2,h/2
        // boundary so mixed block art tiles seamlessly.
        let (w, h) = (16u32, 24u32);
        let left_half = glyph_bitmap('\u{258C}', w, h).unwrap();
        let tl = glyph_bitmap('\u{2598}', w, h).unwrap();
        let bl = glyph_bitmap('\u{2596}', w, h).unwrap();
        let upper_half = glyph_bitmap('\u{2580}', w, h).unwrap();
        let tr = glyph_bitmap('\u{259D}', w, h).unwrap();
        for y in 0..h {
            for x in 0..w {
                let lh = coverage_at(&left_half, w, x, y) != 0;
                let lq = coverage_at(&tl, w, x, y) != 0 || coverage_at(&bl, w, x, y) != 0;
                assert_eq!(lh, lq, "left-half vs left-quadrants at ({x},{y})");
                let uh = coverage_at(&upper_half, w, x, y) != 0;
                let uq = coverage_at(&tl, w, x, y) != 0 || coverage_at(&tr, w, x, y) != 0;
                assert_eq!(uh, uq, "upper-half vs upper-quadrants at ({x},{y})");
            }
        }
    }

    #[test]
    fn claude_spinner_asterisk_frames_use_one_cell_synthetic_bitmap() {
        #![allow(clippy::panic)] // panic with per-frame detail is the assertion here
        let spinner_frames = [
            '\u{2731}', // ✱ heavy asterisk
            '\u{2733}', // ✳ eight-spoked asterisk
            '\u{2734}', // ✴ eight-pointed black star
            '\u{2736}', // ✶ six-pointed black star
            '\u{2737}', // ✷ eight-pointed rectilinear black star
            '\u{2738}', // ✸ heavy eight-pointed rectilinear black star
            '\u{2739}', // ✹ twelve-pointed black star
            '\u{273A}', // ✺ sixteen-pointed asterisk
            '\u{273B}', // ✻ teardrop-spoked asterisk
            '\u{273D}', // ✽ heavy teardrop-spoked pinwheel asterisk
        ];

        for ch in spinner_frames {
            let bitmap =
                glyph_bitmap(ch, 16, 24).unwrap_or_else(|| panic!("{ch} should be synthesized"));

            assert_eq!(bitmap.len(), 16 * 24 * 4);
            assert!(
                bitmap.as_chunks::<4>().0.iter().any(|px| px[0] != 0),
                "synthetic glyph should contain coverage"
            );
        }
    }

    #[test]
    fn ascii_backslash_descends_from_left_to_right() {
        let (w, h) = (16, 28);
        let bitmap = ascii_backslash_bitmap(w, h).unwrap();

        let top_left = (0..h / 2)
            .flat_map(|y| (0..w / 2).map(move |x| (x, y)))
            .any(|(x, y)| coverage_at(&bitmap, w, x, y) != 0);
        let bottom_right = (h / 2..h)
            .flat_map(|y| (w / 2..w).map(move |x| (x, y)))
            .any(|(x, y)| coverage_at(&bitmap, w, x, y) != 0);
        let top_right = (0..h / 3)
            .flat_map(|y| (w * 2 / 3..w).map(move |x| (x, y)))
            .any(|(x, y)| coverage_at(&bitmap, w, x, y) != 0);

        assert!(top_left && bottom_right);
        assert!(!top_right, "backslash must not be drawn as a forward slash");
    }
}
