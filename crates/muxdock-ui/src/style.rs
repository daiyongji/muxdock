//! Shared style helpers for the UI foundation.
//!
//! The color math, semantic-tone vocabulary, and truncation helpers here are
//! pure and unit-tested; the iced style closures (added alongside) are
//! exercised by `examples/gallery.rs`.
//!
//! `SemanticTone` decouples the visual vocabulary from any one state machine:
//! the Agent Dock maps [`muxdock_core::agent_dock::AgentStatus`] via
//! [`agent_tone`], while the status bar can also express `Neutral` (e.g. a
//! plain `Shell`) without an agent status.

use iced::widget::{button, container, scrollable};
use iced::{Background, Border, Color as IcedColor};
use muxdock_core::agent_dock::AgentStatus;
use muxdock_core::tool::ToolKind;
use muxdock_theme::{Color, ThemeAppearance, ThemeTokens};

use crate::layout::LayoutScale;
use crate::theme_ext::ToIced;

/// Return `color` with its alpha replaced by `alpha` (clamped to 0..=1).
/// RGB channels are preserved. Used for translucent accents/overlays.
#[must_use]
pub fn with_alpha(color: Color, alpha: f32) -> Color {
    Color {
        a: alpha.clamp(0.0, 1.0),
        ..color
    }
}

/// Theme-derived workbench chrome roles.
///
/// The original dark UI used `bg_base` plus a two-pixel `window_border` groove
/// for every structural edge. Reusing that mapping in Light+ made the whole
/// window look like white boxes outlined in charcoal. Light workbench chrome
/// instead uses the surface layer, subtle one-pixel separators, and a white
/// active tab connected to the terminal. Dark themes retain their established
/// mapping.
#[derive(Debug, Clone, Copy)]
pub struct WorkbenchChromeStyle {
    pub background: Color,
    pub active_tab_background: Color,
    pub separator: Color,
    pub control_border: Color,
    pub structural_border_width: f32,
}

#[must_use]
pub fn workbench_chrome_style(theme: &ThemeTokens, layout: LayoutScale) -> WorkbenchChromeStyle {
    match theme.appearance {
        ThemeAppearance::Light => WorkbenchChromeStyle {
            background: theme.bg_surface,
            active_tab_background: theme.bg_base,
            separator: theme.border_subtle,
            control_border: theme.border,
            structural_border_width: layout.border_thin(),
        },
        ThemeAppearance::Dark => WorkbenchChromeStyle {
            background: theme.bg_base,
            active_tab_background: theme.bg_surface,
            separator: theme.window_border,
            control_border: theme.window_border,
            structural_border_width: layout.border_structural(),
        },
    }
}

/// Shared translucent danger background for destructive hover states.
/// Replaces the hard-coded `Color::from_rgba(1.0, 0.3, 0.3, ..)` literals
/// currently duplicated in `tab_bar.rs` and `pane_header.rs`.
#[must_use]
pub fn danger_hover_bg(theme: &ThemeTokens) -> Color {
    with_alpha(theme.error, 0.45)
}

/// An overlay scrollbar style for side-panel lists.
///
/// Invisible at rest, the thumb fades in only while the pointer is over the
/// list (or the scroller is being dragged), and is never drawn when the
/// content fits. This keeps a list from showing a permanent rail that reads as
/// a "divider line" — matching the macOS/Warp idiom. There is no track
/// background, so only the thumb ever appears.
pub fn auto_hide_scrollable_style(
    theme: &ThemeTokens,
) -> impl Fn(&iced::Theme, scrollable::Status) -> scrollable::Style {
    let scroller = theme.text_muted.to_iced();
    move |t, status| {
        let mut style = scrollable::default(t, status);
        // Show the thumb only on hover/drag, and only when the content
        // actually overflows; otherwise it is fully transparent.
        let visible = matches!(
            status,
            scrollable::Status::Hovered {
                is_vertical_scrollbar_disabled: false,
                ..
            } | scrollable::Status::Dragged {
                is_vertical_scrollbar_disabled: false,
                ..
            }
        );
        let mut color = scroller;
        color.a = if visible { 0.55 } else { 0.0 };
        let rail = scrollable::Rail {
            background: None,
            border: Border {
                radius: 4.0.into(),
                ..Default::default()
            },
            scroller: scrollable::Scroller {
                background: Background::Color(color),
                border: Border {
                    radius: 4.0.into(),
                    ..Default::default()
                },
            },
        };
        style.vertical_rail = rail;
        style.horizontal_rail = rail;
        style
    }
}

/// Visual tone vocabulary used across tabs, Agent Dock, and the status bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SemanticTone {
    Running,
    Waiting,
    Success,
    Warning,
    Error,
    Muted,
    /// No special state (e.g. a plain shell session).
    Neutral,
}

/// Map an agent status to its visual tone. Pure; no theme needed.
#[must_use]
pub fn agent_tone(status: AgentStatus) -> SemanticTone {
    match status {
        // A background shell is still active, so use the active/running colour;
        // the Agent Dock keeps it static (no Running sparkle) to distinguish
        // "waiting on work" from an actively executing agent turn.
        AgentStatus::Running | AgentStatus::WaitingForShell => SemanticTone::Running,
        AgentStatus::WaitingForInput => SemanticTone::Waiting,
        AgentStatus::Completed => SemanticTone::Success,
        AgentStatus::Error { .. } => SemanticTone::Error,
        // Idle and Canceled are both visually "dimmed".
        AgentStatus::Idle | AgentStatus::Canceled => SemanticTone::Muted,
    }
}

/// Resolve a tone to a concrete theme color.
#[must_use]
// Waiting and Warning currently share `theme.warning` but are kept as
// distinct arms: the tone vocabulary is intentionally richer than the
// theme's palette, and a future theme may give them separate colors.
#[allow(clippy::match_same_arms)]
pub fn tone_color(theme: &ThemeTokens, tone: SemanticTone) -> Color {
    match tone {
        SemanticTone::Running => theme.info,
        SemanticTone::Waiting => theme.warning,
        SemanticTone::Success => theme.success,
        SemanticTone::Warning => theme.warning,
        SemanticTone::Error => theme.error,
        SemanticTone::Muted => theme.text_muted,
        SemanticTone::Neutral => theme.text_secondary,
    }
}

/// A stable per-agent identity color for footer text, so a card's tool is
/// recognizable at a glance.
///
/// Fixed brand hues (not theme-derived), mirroring the "brand artwork is
/// never recoloured" rule in `tool_icon`.
#[must_use]
pub fn tool_brand_color(tool: ToolKind, theme: &ThemeTokens) -> Color {
    // `Color::from_hex` returns Option; these literals are known-valid.
    // (NB: `Color::rgb` takes f32 0..1, not u8 — never pass 0xD9 there.)
    match tool {
        ToolKind::ClaudeCode => Color::from_hex("#D97757").unwrap_or(theme.text_secondary),
        ToolKind::Codex => Color::from_hex("#4EC9B0").unwrap_or(theme.text_secondary),
        ToolKind::OpenCode => theme.text_secondary,
        ToolKind::Shell => theme.text_muted,
    }
}

/// Truncate to at most `max` chars, appending an ellipsis when cut.
/// `max == 0` yields an empty string. Char-boundary safe.
#[must_use]
pub fn truncate_end(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    if max == 0 {
        return String::new();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('\u{2026}');
    out
}

/// Truncate keeping head and tail, ellipsis in the middle. Good for paths
/// where both the root and the leaf carry meaning. Char-boundary safe.
#[must_use]
pub fn truncate_middle(s: &str, max: usize) -> String {
    let total = s.chars().count();
    if total <= max {
        return s.to_string();
    }
    if max <= 1 {
        return "\u{2026}".to_string();
    }
    let keep = max - 1; // room for the ellipsis
    let head_len = keep / 2;
    let tail_len = keep - head_len;
    let head: String = s.chars().take(head_len).collect();
    let tail: String = s
        .chars()
        .rev()
        .take(tail_len)
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    format!("{head}\u{2026}{tail}")
}

/// Truncate to at most `max` chars, keeping the tail and prefixing an
/// ellipsis when cut. Good for paths where the leaf matters most.
/// Char-boundary safe.
#[must_use]
pub fn truncate_start(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    if max == 0 {
        return String::new();
    }
    let tail: String = s
        .chars()
        .rev()
        .take(max.saturating_sub(1))
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    format!("\u{2026}{tail}")
}

/// Square icon-button style. `active` paints the accent background;
/// hovering paints the theme hover color; otherwise transparent.
pub fn icon_button_style(
    theme: &ThemeTokens,
    active: bool,
    layout: LayoutScale,
) -> impl Fn(&iced::Theme, button::Status) -> button::Style + 'static {
    let accent = theme.accent.to_iced();
    let hover = theme.hover.to_iced();
    let muted = theme.text_muted.to_iced();
    let selected_fg = theme.accent.readable_text().to_iced();
    let hover_fg = theme.text_primary.to_iced();
    let radius = layout.icon_button_radius();
    move |_t, status| {
        let (bg, fg) = if active {
            (accent, selected_fg)
        } else {
            match status {
                button::Status::Hovered | button::Status::Pressed => (hover, hover_fg),
                _ => (IcedColor::TRANSPARENT, muted),
            }
        };
        button::Style {
            background: Some(Background::Color(bg)),
            text_color: fg,
            border: Border {
                radius: radius.into(),
                ..Default::default()
            },
            ..Default::default()
        }
    }
}

/// Destructive icon-button style (e.g. a close `x`): transparent at rest,
/// shared translucent danger background on hover/press.
pub fn danger_icon_button_style(
    theme: &ThemeTokens,
    layout: LayoutScale,
) -> impl Fn(&iced::Theme, button::Status) -> button::Style + 'static {
    let danger = danger_hover_bg(theme).to_iced();
    let muted = theme.text_muted.to_iced();
    let radius = layout.icon_button_radius();
    move |_t, status| {
        let bg = match status {
            button::Status::Hovered | button::Status::Pressed => Some(Background::Color(danger)),
            _ => None,
        };
        button::Style {
            background: bg,
            text_color: muted,
            border: Border {
                radius: radius.into(),
                ..Default::default()
            },
            ..Default::default()
        }
    }
}

/// Filled call-to-action button: the single main action of a surface.
pub fn primary_button_style(
    theme: &ThemeTokens,
    layout: LayoutScale,
) -> impl Fn(&iced::Theme, button::Status) -> button::Style + 'static {
    let accent = theme.accent.to_iced();
    let hover = theme.accent_hover.to_iced();
    let disabled = theme.accent_muted.to_iced();
    let foreground = theme.accent.readable_text().to_iced();
    let disabled_foreground = theme.text_disabled.to_iced();
    let radius = layout.border_radius_sm();
    move |_t, status| {
        let (background, text_color) = match status {
            button::Status::Disabled => (disabled, disabled_foreground),
            button::Status::Hovered | button::Status::Pressed => (hover, foreground),
            button::Status::Active => (accent, foreground),
        };
        button::Style {
            background: Some(Background::Color(background)),
            text_color,
            border: Border {
                radius: radius.into(),
                ..Default::default()
            },
            ..Default::default()
        }
    }
}

/// Bordered button for every action that is not the surface's main one.
pub fn secondary_button_style(
    theme: &ThemeTokens,
    layout: LayoutScale,
) -> impl Fn(&iced::Theme, button::Status) -> button::Style + 'static {
    let normal = theme.bg_input.to_iced();
    let hover = theme.hover.to_iced();
    let pressed = theme.pressed.to_iced();
    let disabled = with_alpha(theme.bg_input, 0.45).to_iced();
    let foreground = theme.text_primary.to_iced();
    let disabled_foreground = theme.text_disabled.to_iced();
    let border = theme.border.to_iced();
    let width = layout.border_thin();
    let radius = layout.border_radius_sm();
    move |_t, status| button::Style {
        background: Some(Background::Color(match status {
            button::Status::Hovered => hover,
            button::Status::Pressed => pressed,
            button::Status::Disabled => disabled,
            button::Status::Active => normal,
        })),
        text_color: if status == button::Status::Disabled {
            disabled_foreground
        } else {
            foreground
        },
        border: Border {
            color: border,
            width,
            radius: radius.into(),
        },
        ..Default::default()
    }
}

/// One option of a mutually exclusive group; `selected` shows the current one.
pub fn toggle_button_style(
    theme: &ThemeTokens,
    selected: bool,
    layout: LayoutScale,
) -> impl Fn(&iced::Theme, button::Status) -> button::Style + 'static {
    let foreground = if selected {
        theme.text_primary.to_iced()
    } else {
        theme.text_secondary.to_iced()
    };
    let selected_bg = theme.accent_muted.to_iced();
    let normal_bg = theme.bg_input.to_iced();
    let hover = theme.hover.to_iced();
    let border = if selected {
        theme.accent.to_iced()
    } else {
        theme.border.to_iced()
    };
    let width = layout.border_thin();
    let radius = layout.border_radius_sm();
    move |_t, status| button::Style {
        background: Some(Background::Color(match status {
            button::Status::Hovered | button::Status::Pressed => hover,
            _ if selected => selected_bg,
            _ => normal_bg,
        })),
        text_color: foreground,
        border: Border {
            color: border,
            width,
            radius: radius.into(),
        },
        ..Default::default()
    }
}

/// Rounded, elevated card for one item inside a surface.
pub fn card_container_style(
    theme: &ThemeTokens,
    layout: LayoutScale,
) -> impl Fn(&iced::Theme) -> container::Style + 'static {
    let bg = theme.bg_elevated.to_iced();
    let border = theme.border_subtle.to_iced();
    let width = layout.border_thin();
    let radius = layout.border_radius_sm();
    move |_t| container::Style {
        background: Some(Background::Color(bg)),
        border: Border {
            color: border,
            width,
            radius: radius.into(),
        },
        ..Default::default()
    }
}

/// Surface-level container fill (panels, cards) with an optional subtle
/// border. Use for repeated framed regions.
pub fn surface_container_style(
    theme: &ThemeTokens,
    layout: LayoutScale,
) -> impl Fn(&iced::Theme) -> container::Style + 'static {
    let bg = theme.bg_surface.to_iced();
    let border = theme.border_subtle.to_iced();
    let width = layout.border_thin();
    move |_t| container::Style {
        background: Some(Background::Color(bg)),
        border: Border {
            color: border,
            width,
            radius: 0.0.into(),
        },
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use muxdock_theme::one_dark;

    #[test]
    fn with_alpha_sets_and_clamps() {
        let c = Color::rgb(0.2, 0.4, 0.6);
        let half = with_alpha(c, 0.5);
        assert!((half.a - 0.5).abs() < f32::EPSILON);
        assert!((half.r - 0.2).abs() < f32::EPSILON);
        assert!((with_alpha(c, 2.0).a - 1.0).abs() < f32::EPSILON);
        assert!((with_alpha(c, -1.0).a - 0.0).abs() < f32::EPSILON);
    }

    #[test]
    fn light_workbench_uses_surface_and_subtle_hairlines() {
        let theme = muxdock_theme::light_plus();
        let layout = LayoutScale::identity();
        let chrome = workbench_chrome_style(&theme, layout);
        assert!((chrome.background.r - theme.bg_surface.r).abs() < f32::EPSILON);
        assert!((chrome.active_tab_background.r - theme.bg_base.r).abs() < f32::EPSILON);
        assert!((chrome.separator.r - theme.border_subtle.r).abs() < f32::EPSILON);
        assert!((chrome.control_border.r - theme.border.r).abs() < f32::EPSILON);
        assert!((chrome.structural_border_width - layout.border_thin()).abs() < f32::EPSILON);
    }

    #[test]
    fn dark_workbench_keeps_recessed_structural_chrome() {
        let theme = muxdock_theme::dark_plus();
        let layout = LayoutScale::identity();
        let chrome = workbench_chrome_style(&theme, layout);
        assert!((chrome.background.r - theme.bg_base.r).abs() < f32::EPSILON);
        assert!((chrome.active_tab_background.r - theme.bg_surface.r).abs() < f32::EPSILON);
        assert!((chrome.separator.r - theme.window_border.r).abs() < f32::EPSILON);
        assert!((chrome.control_border.r - theme.window_border.r).abs() < f32::EPSILON);
        assert!((chrome.structural_border_width - layout.border_structural()).abs() < f32::EPSILON);
    }

    #[test]
    fn agent_tone_maps_all_variants() {
        assert_eq!(agent_tone(AgentStatus::Running), SemanticTone::Running);
        assert_eq!(
            agent_tone(AgentStatus::WaitingForShell),
            SemanticTone::Running
        );
        assert_eq!(agent_tone(AgentStatus::Idle), SemanticTone::Muted);
        assert_eq!(
            agent_tone(AgentStatus::WaitingForInput),
            SemanticTone::Waiting
        );
        assert_eq!(agent_tone(AgentStatus::Completed), SemanticTone::Success);
        assert_eq!(
            agent_tone(AgentStatus::Error {
                class: muxdock_core::agent_dock::ErrorClass::Overloaded,
                code: Some(529)
            }),
            SemanticTone::Error
        );
        assert_eq!(agent_tone(AgentStatus::Canceled), SemanticTone::Muted);
    }

    #[test]
    fn tone_color_pulls_from_theme() {
        let t = one_dark();
        let err = tone_color(&t, SemanticTone::Error);
        assert!((err.r - t.error.r).abs() < f32::EPSILON);
        assert!((err.g - t.error.g).abs() < f32::EPSILON);
        assert!((err.b - t.error.b).abs() < f32::EPSILON);
    }

    #[test]
    fn truncate_end_cases() {
        assert_eq!(truncate_end("hello", 10), "hello");
        assert_eq!(truncate_end("hello world!", 8), "hello w\u{2026}");
        assert_eq!(truncate_end("abc", 0), "");
        assert!(truncate_end("abcdef", 4).chars().count() <= 4);
    }

    #[test]
    fn truncate_middle_keeps_head_and_tail() {
        let p = "/very/long/path/to/some/file_x";
        let t = truncate_middle(p, 16);
        assert!(t.contains('\u{2026}'));
        assert!(t.chars().count() <= 16);
        assert!(t.starts_with('/'));
        assert!(t.ends_with("le_x"));
    }

    #[test]
    fn truncate_middle_handles_multibyte() {
        // Must not panic on a char boundary mid-emoji.
        let s = "café—naïve—über—文字列";
        let t = truncate_middle(s, 6);
        assert!(t.chars().count() <= 6);
    }

    #[test]
    fn truncate_start_passthrough_and_cut() {
        assert_eq!(truncate_start("/a/b", 32), "/a/b");
        assert_eq!(truncate_start("abc", 0), "");
        let t = truncate_start("/very/long/path/here/now", 10);
        assert!(t.starts_with('\u{2026}'));
        assert!(t.ends_with("now"));
        assert!(t.chars().count() <= 10);
    }

    #[test]
    fn truncate_start_multibyte_safe() {
        let t = truncate_start("café—naïve—über—文字列", 5);
        assert!(t.chars().count() <= 5);
    }

    #[test]
    #[allow(clippy::cast_precision_loss)]
    fn tool_brand_color_per_tool() {
        use muxdock_core::tool::ToolKind;
        let t = muxdock_theme::dark_plus();
        let claude = tool_brand_color(ToolKind::ClaudeCode, &t);
        assert!((claude.r - 0xD9 as f32 / 255.0).abs() < 0.01);
        assert!((claude.g - 0x77 as f32 / 255.0).abs() < 0.01);
        let codex = tool_brand_color(ToolKind::Codex, &t);
        assert!(codex.g > codex.r); // teal: green channel dominant
        // Neutral fallbacks come straight from the theme.
        let open = tool_brand_color(ToolKind::OpenCode, &t);
        assert!((open.r - t.text_secondary.r).abs() < f32::EPSILON);
        let shell = tool_brand_color(ToolKind::Shell, &t);
        assert!((shell.r - t.text_muted.r).abs() < f32::EPSILON);
    }
}
