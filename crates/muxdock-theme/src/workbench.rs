//! Quiet interface layers around each theme's original terminal palette.

use crate::{Color, ThemeAppearance, ThemeTokens};

pub fn refine(mut theme: ThemeTokens) -> ThemeTokens {
    let base = theme.bg_base;
    let foreground = theme.text_primary;
    let dark = Color::rgb(0.0, 0.0, 0.0);
    let light = Color::rgb(1.0, 1.0, 1.0);
    let is_dark = theme.appearance == ThemeAppearance::Dark;
    theme.bg_surface = if is_dark {
        base.mix(dark, 0.16)
    } else {
        base.mix(foreground, 0.045)
    };
    theme.bg_elevated = if is_dark {
        base.mix(light, 0.035)
    } else {
        base
    };
    theme.bg_overlay = if is_dark {
        base.mix(light, 0.065)
    } else {
        base
    };
    theme.bg_input = base.mix(foreground, 0.07);
    theme.text_secondary = readable_muted(theme.bg_surface, foreground, 0.82);
    theme.text_muted = readable_muted(theme.bg_surface, foreground, 0.65);
    theme.text_disabled = theme.bg_surface.mix(foreground, 0.40);
    theme.border = base.mix(foreground, 0.22);
    theme.border_subtle = base.mix(foreground, 0.10);
    theme.border_focus = theme.accent;
    theme.accent_muted = theme
        .bg_surface
        .mix(theme.accent, if is_dark { 0.18 } else { 0.12 });
    theme.hover = theme.bg_surface.mix(foreground, 0.055);
    theme.pressed = theme.bg_surface.mix(foreground, 0.10);
    theme.selection = base.mix(theme.accent, if is_dark { 0.28 } else { 0.20 });
    theme.find_match_bg = base.mix(theme.ansi.yellow, if is_dark { 0.22 } else { 0.16 });
    theme.find_current_bg = base.mix(theme.accent, if is_dark { 0.34 } else { 0.26 });
    theme
}

fn readable_muted(surface: Color, foreground: Color, initial_amount: f32) -> Color {
    for step in 0_u8..=40 {
        let amount = f32::from(step).mul_add(0.025, initial_amount).min(1.0);
        let candidate = surface.mix(foreground, amount);
        if candidate.contrast_ratio(surface) >= 4.5 {
            return candidate;
        }
    }
    foreground
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_interface_text_and_input_boundaries_remain_readable() {
        let themes = [
            crate::presets::slate(),
            crate::presets::paper(),
            crate::dark_plus(),
            crate::light_plus(),
            crate::one_dark(),
            crate::dracula(),
            crate::nord(),
            crate::solarized_dark(),
            crate::solarized_light(),
            crate::gruvbox_dark(),
            crate::monokai(),
        ];
        for theme in themes {
            assert!(theme.text_secondary.contrast_ratio(theme.bg_surface) >= 4.5);
            assert!(theme.text_muted.contrast_ratio(theme.bg_surface) >= 4.5);
            assert!(
                theme
                    .text_primary
                    .contrast_ratio(theme.terminal_input_surface())
                    >= 4.5
            );
            assert!(theme.terminal_input_surface().contrast_ratio(theme.bg_base) >= 1.08);
            assert!(theme.accent.readable_text().contrast_ratio(theme.accent) >= 4.5);
        }
    }

    #[test]
    fn workbench_refinement_preserves_terminal_and_accent_identity() {
        let mut before = crate::dark_plus();
        before.ansi.red = Color::rgb(0.37, 0.18, 0.42);
        let after = refine(before.clone());
        assert_eq!(after.ansi, before.ansi);
        assert_eq!(after.bg_base, before.bg_base);
        assert_eq!(after.text_primary, before.text_primary);
        assert_eq!(after.accent, before.accent);
    }
}
