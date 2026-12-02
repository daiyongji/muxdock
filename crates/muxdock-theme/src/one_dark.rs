use crate::tokens::{AnsiPalette, Color, ThemeAppearance, ThemeTokens};

const fn hex(r: u8, g: u8, b: u8) -> Color {
    Color {
        r: r as f32 / 255.0,
        g: g as f32 / 255.0,
        b: b as f32 / 255.0,
        a: 1.0,
    }
}

#[must_use]
pub fn one_dark() -> ThemeTokens {
    crate::workbench::refine(ThemeTokens {
        appearance: ThemeAppearance::Dark,

        bg_base: hex(0x28, 0x2c, 0x34),
        bg_surface: hex(0x21, 0x25, 0x2b),
        bg_elevated: hex(0x1e, 0x21, 0x27),
        bg_overlay: hex(0x3d, 0x42, 0x4b),
        bg_input: hex(0x2c, 0x31, 0x3a),

        text_primary: hex(0xab, 0xb2, 0xbf),
        text_secondary: hex(0x7e, 0x84, 0x91),
        text_muted: hex(0x5c, 0x63, 0x70),
        text_disabled: hex(0x4b, 0x52, 0x63),

        accent: hex(0x56, 0x8a, 0xf2),
        accent_hover: hex(0x64, 0x94, 0xed),
        accent_muted: Color::rgba(0.337, 0.541, 0.949, 0.2),

        success: hex(0x98, 0xc3, 0x79),
        warning: hex(0xe5, 0xc0, 0x7b),
        error: hex(0xe0, 0x6c, 0x75),
        info: hex(0x61, 0xaf, 0xef),

        border: hex(0x33, 0x38, 0x41),
        border_subtle: hex(0x2d, 0x31, 0x37),
        border_focus: hex(0x56, 0x8a, 0xf2),
        window_border: hex(0x16, 0x19, 0x1e),

        hover: hex(0x32, 0x38, 0x44),
        pressed: hex(0x3d, 0x42, 0x4b),
        selection: hex(0x4d, 0x78, 0xcc),
        selection_fg: hex(0xff, 0xff, 0xff),
        find_match_bg: hex(0x46, 0x40, 0x18),
        find_current_bg: hex(0xb5, 0x8b, 0x00),

        ansi: AnsiPalette {
            black: hex(0x3f, 0x44, 0x51),
            red: hex(0xe0, 0x6c, 0x75),
            green: hex(0x98, 0xc3, 0x79),
            yellow: hex(0xe5, 0xc0, 0x7b),
            blue: hex(0x61, 0xaf, 0xef),
            magenta: hex(0xc6, 0x78, 0xdd),
            cyan: hex(0x56, 0xb6, 0xc2),
            white: hex(0xab, 0xb2, 0xbf),
            bright_black: hex(0x4f, 0x56, 0x66),
            bright_red: hex(0xe0, 0x6c, 0x75),
            bright_green: hex(0x98, 0xc3, 0x79),
            bright_yellow: hex(0xe5, 0xc0, 0x7b),
            bright_blue: hex(0x61, 0xaf, 0xef),
            bright_magenta: hex(0xc6, 0x78, 0xdd),
            bright_cyan: hex(0x56, 0xb6, 0xc2),
            bright_white: hex(0xd7, 0xda, 0xe0),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_dark_bg_base_is_correct() {
        let t = one_dark();
        assert!((t.bg_base.r - 0.157).abs() < 0.01);
        assert!((t.bg_base.g - 0.173).abs() < 0.01);
        assert!((t.bg_base.b - 0.204).abs() < 0.01);
    }

    #[test]
    fn one_dark_accent_is_blue() {
        let t = one_dark();
        assert!(t.accent.b > t.accent.r);
        assert!(t.accent.b > t.accent.g);
    }

    #[test]
    fn ansi_palette_has_distinct_colors() {
        let t = one_dark();
        assert!((t.ansi.red.r - t.ansi.green.r).abs() > 0.1);
    }
}
