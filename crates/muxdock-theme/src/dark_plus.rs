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
pub fn dark_plus() -> ThemeTokens {
    crate::workbench::refine(ThemeTokens {
        appearance: ThemeAppearance::Dark,

        bg_base: hex(0x1e, 0x1e, 0x1e),
        bg_surface: hex(0x25, 0x25, 0x25),
        bg_elevated: hex(0x2d, 0x2d, 0x2d),
        bg_overlay: hex(0x3c, 0x3c, 0x3c),
        bg_input: hex(0x31, 0x31, 0x31),

        text_primary: hex(0xd4, 0xd4, 0xd4),
        text_secondary: hex(0x9d, 0x9d, 0x9d),
        text_muted: hex(0x6a, 0x6a, 0x6a),
        text_disabled: hex(0x4e, 0x4e, 0x4e),

        accent: hex(0x00, 0x78, 0xd4),
        accent_hover: hex(0x1a, 0x8c, 0xe0),
        accent_muted: Color::rgba(0.0, 0.471, 0.831, 0.2),

        success: hex(0x6a, 0x99, 0x55),
        warning: hex(0xce, 0x91, 0x78),
        error: hex(0xf4, 0x44, 0x47),
        info: hex(0x56, 0x9c, 0xd6),

        border: hex(0x47, 0x47, 0x47),
        border_subtle: hex(0x3c, 0x3c, 0x3c),
        border_focus: hex(0x00, 0x78, 0xd4),
        window_border: hex(0x18, 0x18, 0x18),

        hover: hex(0x2a, 0x2d, 0x2e),
        pressed: hex(0x37, 0x37, 0x38),
        selection: hex(0x26, 0x4f, 0x78),
        selection_fg: hex(0xff, 0xff, 0xff),
        find_match_bg: hex(0x51, 0x50, 0x29),
        find_current_bg: hex(0xea, 0x5c, 0x00),

        ansi: AnsiPalette {
            black: hex(0x00, 0x00, 0x00),
            red: hex(0xcd, 0x31, 0x31),
            green: hex(0x0d, 0xbc, 0x79),
            yellow: hex(0xe5, 0xe5, 0x10),
            blue: hex(0x24, 0x72, 0xc8),
            magenta: hex(0xbc, 0x3f, 0xbc),
            cyan: hex(0x11, 0xa8, 0xcd),
            white: hex(0xe5, 0xe5, 0xe5),
            bright_black: hex(0x66, 0x66, 0x66),
            bright_red: hex(0xf1, 0x4c, 0x4c),
            bright_green: hex(0x23, 0xd1, 0x8b),
            bright_yellow: hex(0xf5, 0xf5, 0x43),
            bright_blue: hex(0x3b, 0x8e, 0xea),
            bright_magenta: hex(0xd6, 0x70, 0xd6),
            bright_cyan: hex(0x29, 0xb8, 0xdb),
            bright_white: hex(0xe5, 0xe5, 0xe5),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dark_plus_bg_base_is_correct() {
        let t = dark_plus();
        assert!((t.bg_base.r - 0.118).abs() < 0.01);
        assert!((t.bg_base.g - 0.118).abs() < 0.01);
        assert!((t.bg_base.b - 0.118).abs() < 0.01);
    }

    #[test]
    fn dark_plus_accent_is_blue() {
        let t = dark_plus();
        assert!(t.accent.b > t.accent.r);
        assert!(t.accent.b > t.accent.g);
    }

    #[test]
    fn ansi_palette_has_distinct_colors() {
        let t = dark_plus();
        assert!((t.ansi.red.r - t.ansi.green.r).abs() > 0.1);
    }
}
