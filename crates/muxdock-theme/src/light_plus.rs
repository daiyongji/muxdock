use crate::tokens::{AnsiPalette, Color, ThemeAppearance, ThemeTokens};

const fn hex(r: u8, g: u8, b: u8) -> Color {
    Color {
        r: r as f32 / 255.0,
        g: g as f32 / 255.0,
        b: b as f32 / 255.0,
        a: 1.0,
    }
}

/// VS Code-inspired light theme.
///
/// The chrome follows VS Code Light Modern while the terminal ANSI palette
/// follows VS Code's light defaults, keeping dark ANSI colors readable on the
/// white terminal background.
#[must_use]
pub fn light_plus() -> ThemeTokens {
    crate::workbench::refine(ThemeTokens {
        appearance: ThemeAppearance::Light,

        bg_base: hex(0xff, 0xff, 0xff),
        // VS Code Light+ keeps the editor/terminal white, places workbench
        // chrome on a quiet gray surface, and returns menus/cards to white.
        bg_surface: hex(0xf3, 0xf3, 0xf3),
        bg_elevated: hex(0xff, 0xff, 0xff),
        bg_overlay: hex(0xff, 0xff, 0xff),
        bg_input: hex(0xff, 0xff, 0xff),

        text_primary: hex(0x3b, 0x3b, 0x3b),
        text_secondary: hex(0x61, 0x61, 0x61),
        text_muted: hex(0x76, 0x76, 0x76),
        text_disabled: hex(0xa0, 0xa0, 0xa0),

        accent: hex(0x00, 0x5f, 0xb8),
        accent_hover: hex(0x02, 0x58, 0xa8),
        accent_muted: hex(0xbe, 0xd6, 0xed),

        success: hex(0x2e, 0xa0, 0x43),
        warning: hex(0x89, 0x55, 0x03),
        error: hex(0xf8, 0x51, 0x49),
        info: hex(0x00, 0x5f, 0xb8),

        border: hex(0xce, 0xce, 0xce),
        border_subtle: hex(0xe5, 0xe5, 0xe5),
        border_focus: hex(0x00, 0x5f, 0xb8),
        // A clearly visible 2 px outer frame on white desktop backgrounds.
        // The previous #d4d4d4 was too close to both bg_base and Explorer.
        window_border: hex(0x88, 0x88, 0x88),

        hover: hex(0xe8, 0xe8, 0xe8),
        pressed: hex(0xdc, 0xdc, 0xdc),
        selection: hex(0xad, 0xd6, 0xff),
        selection_fg: hex(0x00, 0x00, 0x00),
        find_match_bg: hex(0xf2, 0xe9, 0xb8),
        find_current_bg: hex(0xe8, 0xc3, 0x65),

        ansi: AnsiPalette {
            black: hex(0x00, 0x00, 0x00),
            red: hex(0xcd, 0x31, 0x31),
            green: hex(0x10, 0x7c, 0x10),
            yellow: hex(0x94, 0x98, 0x00),
            blue: hex(0x04, 0x51, 0xa5),
            magenta: hex(0xbc, 0x05, 0xbc),
            cyan: hex(0x05, 0x98, 0xbc),
            white: hex(0x55, 0x55, 0x55),
            bright_black: hex(0x66, 0x66, 0x66),
            bright_red: hex(0xcd, 0x31, 0x31),
            bright_green: hex(0x14, 0xce, 0x14),
            bright_yellow: hex(0xb5, 0xba, 0x00),
            bright_blue: hex(0x04, 0x51, 0xa5),
            bright_magenta: hex(0xbc, 0x05, 0xbc),
            bright_cyan: hex(0x05, 0x98, 0xbc),
            bright_white: hex(0xa5, 0xa5, 0xa5),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn light_plus_uses_a_light_background_and_dark_foreground() {
        let t = light_plus();
        assert_eq!(t.appearance, ThemeAppearance::Light);
        assert!(t.bg_base.r > 0.95);
        assert!(t.text_primary.r < 0.3);
        assert!(t.selection_fg.r < 0.01);
    }

    #[test]
    fn light_plus_uses_vscode_blue_accent() {
        let t = light_plus();
        assert!(t.accent.b > t.accent.g);
        assert!(t.accent.g > t.accent.r);
    }

    #[test]
    fn light_plus_separates_white_content_from_gray_workbench_chrome() {
        let t = light_plus();
        assert!(t.bg_base.r > t.bg_surface.r);
        assert!(t.bg_elevated.r > t.bg_surface.r);
        assert!(t.border_subtle.r < t.bg_surface.r);
    }

    #[test]
    fn ansi_palette_uses_light_background_variants() {
        let t = light_plus();
        assert!(t.ansi.white.r < t.bg_base.r);
        assert!(t.ansi.green.g < t.ansi.bright_green.g);
    }

    #[test]
    fn window_frame_is_visibly_darker_than_the_light_background() {
        let t = light_plus();
        assert!(t.bg_base.r - t.window_border.r > 0.4);
        assert!(t.bg_base.g - t.window_border.g > 0.4);
        assert!(t.bg_base.b - t.window_border.b > 0.4);
    }
}
