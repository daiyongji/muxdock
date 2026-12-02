//! SGR (Select Graphic Rendition) parsing and color handling.
//!
//! Handles CSI m sequences for text attributes (bold, italic, colors, etc.)
//! and extended color modes (256-color palette and truecolor RGB).

use super::screen::{Attr, Color};

pub mod attr_flag {
    pub const BOLD: u16 = 1 << 0;
    pub const UNDERLINE: u16 = 1 << 1;
    pub const REVERSE: u16 = 1 << 2;
    pub const ITALIC: u16 = 1 << 3;
    pub const BLINK: u16 = 1 << 4;
    pub const STRIKETHROUGH: u16 = 1 << 5;
    pub const FAINT: u16 = 1 << 6;
    pub const HIDDEN: u16 = 1 << 7;
}

/// Parse SGR 38/48 extended-color sub-sequence starting at `params[i+1]`.
///
/// Returns `(color, params_consumed_after_i)` on success, or `None` if
/// the form is incomplete. Translation of `screen_buffer.cpp:58-75`.
///
/// Cases handled:
/// - `38;5;N` / `48;5;N`  → `Color::Palette(N as u8)`, consumed = 2
/// - `38;2;R;G;B` / `48;2;R;G;B` → `Color::Rgb(R, G, B)`, consumed = 4
#[allow(clippy::cast_possible_truncation)]
#[must_use]
pub fn parse_extended_color(params: &[u16], i: usize) -> Option<(Color, usize)> {
    // u16 & 0xFF always fits in u8
    let kind = *params.get(i + 1)?;
    if kind == 5 {
        let n = *params.get(i + 2)?;
        return Some((Color::Palette((n & 0xFF) as u8), 2));
    }
    if kind == 2 {
        let r = *params.get(i + 2)?;
        let g = *params.get(i + 3)?;
        let b = *params.get(i + 4)?;
        return Some((
            Color::Rgb((r & 0xFF) as u8, (g & 0xFF) as u8, (b & 0xFF) as u8),
            4,
        ));
    }
    None
}

/// Apply SGR parameters to an attribute, mutating it in place.
/// Handles all SGR codes: flags (bold, italic, etc.), foreground/background colors,
/// and extended color modes (256-color and truecolor).
pub fn apply_sgr(attr: &mut Attr, params: &[u16]) {
    if params.is_empty() {
        *attr = Attr::default();
        return;
    }

    let mut i = 0;
    while i < params.len() {
        let p = params[i];
        match p {
            0 => *attr = Attr::default(),
            1 => attr.flags |= attr_flag::BOLD,
            2 => attr.flags |= attr_flag::FAINT,
            3 => attr.flags |= attr_flag::ITALIC,
            4 => attr.flags |= attr_flag::UNDERLINE,
            5 | 6 => attr.flags |= attr_flag::BLINK,
            7 => attr.flags |= attr_flag::REVERSE,
            8 => attr.flags |= attr_flag::HIDDEN,
            9 => attr.flags |= attr_flag::STRIKETHROUGH,
            22 => {
                attr.flags &= !(attr_flag::BOLD | attr_flag::FAINT);
            }
            23 => attr.flags &= !attr_flag::ITALIC,
            24 => attr.flags &= !attr_flag::UNDERLINE,
            25 => attr.flags &= !attr_flag::BLINK,
            27 => attr.flags &= !attr_flag::REVERSE,
            28 => attr.flags &= !attr_flag::HIDDEN,
            29 => {
                attr.flags &= !attr_flag::STRIKETHROUGH;
            }
            39 => attr.fg = Color::default(),
            49 => attr.bg = Color::default(),
            38 => {
                if let Some((c, consumed)) = parse_extended_color(params, i) {
                    attr.fg = c;
                    i += consumed;
                }
            }
            48 => {
                if let Some((c, consumed)) = parse_extended_color(params, i) {
                    attr.bg = c;
                    i += consumed;
                }
            }
            #[allow(clippy::cast_possible_truncation)] // p in 30..=37 fits in u8
            30..=37 => {
                attr.fg = Color::Palette((p - 30) as u8);
            }
            #[allow(clippy::cast_possible_truncation)] // p in 40..=47 fits in u8
            40..=47 => {
                attr.bg = Color::Palette((p - 40) as u8);
            }
            #[allow(clippy::cast_possible_truncation)] // p-90+8 in 8..=15 fits in u8
            90..=97 => {
                attr.fg = Color::Palette((p - 90 + 8) as u8);
            }
            #[allow(clippy::cast_possible_truncation)] // p-100+8 in 8..=15 fits in u8
            100..=107 => {
                attr.bg = Color::Palette((p - 100 + 8) as u8);
            }
            _ => {}
        }
        i += 1;
    }
}

/// xterm-style 256-colour palette lookup. Mirrors the C++ implementation
/// at `screen_buffer.cpp:1146-1185`. Returns `(R, G, B)` 8-bit values.
#[must_use]
pub fn palette_256(idx: u8) -> (u8, u8, u8) {
    // VS Code / xterm-compatible 16-colour defaults.
    const BASE: [(u8, u8, u8); 16] = [
        (30, 30, 30),
        (205, 49, 49),
        (13, 188, 121),
        (229, 229, 16),
        (36, 114, 200),
        (188, 63, 188),
        (17, 168, 205),
        (229, 229, 229),
        (102, 102, 102),
        (241, 76, 76),
        (35, 209, 139),
        (245, 245, 67),
        (59, 142, 234),
        (214, 112, 214),
        (41, 184, 219),
        (229, 229, 229),
    ];
    const RAMP: [u8; 6] = [0, 95, 135, 175, 215, 255];

    if (idx as usize) < BASE.len() {
        return BASE[idx as usize];
    }

    let idx = idx as usize - 16;
    if idx < 216 {
        // 6×6×6 RGB cube.
        let r = RAMP[(idx / 36) % 6];
        let g = RAMP[(idx / 6) % 6];
        let b = RAMP[idx % 6];
        return (r, g, b);
    }

    // Grayscale ramp: 232..=255 → 8..=238 in steps of 10.
    #[allow(clippy::cast_possible_truncation)]
    let gray = 8 + ((idx - 216) as u8) * 10;
    (gray, gray, gray)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sgr_bold_fg_retained() {
        let mut attr = Attr::default();
        attr.flags |= attr_flag::BOLD;
        attr.fg = Color::Palette(1);
        apply_sgr(&mut attr, &[0]);
        assert_eq!(attr.flags, 0);
        assert_eq!(attr.fg, Color::default());
    }

    #[test]
    fn sgr_38_5_palette_fg() {
        let mut attr = Attr::default();
        apply_sgr(&mut attr, &[38, 5, 196]);
        assert_eq!(attr.fg, Color::Palette(196));
    }

    #[test]
    fn sgr_38_2_truecolor_fg_and_48_2_bg() {
        let mut attr = Attr::default();
        apply_sgr(&mut attr, &[38, 2, 255, 0, 0, 48, 2, 0, 255, 0]);
        assert_eq!(attr.fg, Color::Rgb(255, 0, 0));
        assert_eq!(attr.bg, Color::Rgb(0, 255, 0));
    }

    #[test]
    fn sgr_3_4_9_set_italic_underline_strikethrough() {
        let mut attr = Attr::default();
        apply_sgr(&mut attr, &[3, 4, 9]);
        let f = attr.flags;
        assert!(f & attr_flag::ITALIC != 0);
        assert!(f & attr_flag::UNDERLINE != 0);
        assert!(f & attr_flag::STRIKETHROUGH != 0);
    }

    #[test]
    fn palette_256_base_colors() {
        let (r, g, b) = palette_256(1);
        assert_eq!((r, g, b), (205, 49, 49));
    }

    #[test]
    fn palette_256_rgb_cube() {
        let (r, g, b) = palette_256(16); // First color in 6×6×6 cube
        assert_eq!((r, g, b), (0, 0, 0));
    }

    #[test]
    fn palette_256_grayscale() {
        let (r, g, b) = palette_256(232); // First grayscale
        assert_eq!((r, g, b), (8, 8, 8));
    }
}
