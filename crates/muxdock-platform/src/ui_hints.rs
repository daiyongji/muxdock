//! Platform-dependent UI facts, exposed as data so the shared UI crate
//! never needs `#[cfg]`. Like the desktop mouse module, the `#[cfg]` selection
//! lives here in `muxdock-platform`; `muxdock-ui` consumes the populated
//! [`PlatformUiHints`] struct only.
//!
//! Covers window-control placement, modifier-key display labels, terminal
//! visual defaults, and the draggable-title exclusion margins reserved for
//! the OS caption / traffic lights.

/// Where the OS draws window min/max/close controls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowControlPlacement {
    /// macOS: close/minimize/zoom cluster on the leading (left) edge.
    LeadingMacLike,
    /// Windows: minimize/maximize/close cluster on the trailing (right) edge.
    TrailingWindowsLike,
}

/// Platform UI facts the shared widgets need but must not branch on.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlatformUiHints {
    pub window_controls: WindowControlPlacement,
    /// Display label for the primary application modifier (`Ctrl` / `Cmd`).
    pub primary_modifier_label: &'static str,
    /// Display label for the alternate modifier (`Alt` / `Option`).
    pub alternate_modifier_label: &'static str,
    /// Cmd+C / Cmd+V / Cmd+A copy, paste and select all in the terminal, and
    /// other Cmd+character presses never type into it (macOS).
    pub command_key_clipboard: bool,
    /// Logical px reserved from the draggable title region on the leading
    /// edge (macOS traffic-light cluster; 0 on Windows).
    pub titlebar_drag_margin_left: f32,
    /// Logical px reserved from the draggable title region on the trailing
    /// edge (Windows caption buttons; 0 on macOS).
    pub titlebar_drag_margin_right: f32,
    /// Primary terminal family used when `[font].family` is absent.
    pub default_terminal_font_family: &'static str,
    /// Logical terminal-grid inset. macOS uses the reading gutter introduced
    /// with its CoreText visual calibration; Windows preserves the established
    /// edge-to-edge DirectWrite layout.
    pub terminal_padding_h: f32,
    pub terminal_padding_v: f32,
}

/// The hints for the current build target. `#[cfg]` selection is confined
/// to this function per the repo convention.
#[must_use]
pub fn platform_ui_hints() -> PlatformUiHints {
    #[cfg(target_os = "macos")]
    {
        MACOS_HINTS
    }
    #[cfg(not(target_os = "macos"))]
    {
        WINDOWS_HINTS
    }
}

/// macOS hint values. Exposed (not `#[cfg]`-gated) so the gallery and unit
/// tests can render and assert both value sets on any host.
pub const MACOS_HINTS: PlatformUiHints = PlatformUiHints {
    window_controls: WindowControlPlacement::LeadingMacLike,
    primary_modifier_label: "Cmd",
    alternate_modifier_label: "Option",
    command_key_clipboard: true,
    titlebar_drag_margin_left: 72.0,
    titlebar_drag_margin_right: 0.0,
    default_terminal_font_family: "JetBrains Mono",
    terminal_padding_h: 16.0,
    terminal_padding_v: 8.0,
};

/// Windows hint values. Exposed for the same reason as [`MACOS_HINTS`].
pub const WINDOWS_HINTS: PlatformUiHints = PlatformUiHints {
    window_controls: WindowControlPlacement::TrailingWindowsLike,
    primary_modifier_label: "Ctrl",
    alternate_modifier_label: "Alt",
    command_key_clipboard: false,
    titlebar_drag_margin_left: 0.0,
    titlebar_drag_margin_right: 138.0,
    default_terminal_font_family: "Consolas",
    terminal_padding_h: 0.0,
    terminal_padding_v: 0.0,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macos_hints_are_leading_and_cmd() {
        // `black_box` defeats const-folding so the asserts aren't flagged as
        // `assertions_on_constants`; we are checking the const's field values.
        let hints = std::hint::black_box(MACOS_HINTS);
        assert_eq!(
            hints.window_controls,
            WindowControlPlacement::LeadingMacLike
        );
        assert_eq!(hints.primary_modifier_label, "Cmd");
        assert_eq!(hints.alternate_modifier_label, "Option");
        assert!(hints.command_key_clipboard);
        assert!(hints.titlebar_drag_margin_right.abs() < f32::EPSILON);
        assert!(hints.titlebar_drag_margin_left > 0.0);
        assert_eq!(hints.default_terminal_font_family, "JetBrains Mono");
        assert!((hints.terminal_padding_h - 16.0).abs() < f32::EPSILON);
        assert!((hints.terminal_padding_v - 8.0).abs() < f32::EPSILON);
    }

    #[test]
    fn windows_hints_are_trailing_and_ctrl() {
        let hints = std::hint::black_box(WINDOWS_HINTS);
        assert_eq!(
            hints.window_controls,
            WindowControlPlacement::TrailingWindowsLike
        );
        assert_eq!(hints.primary_modifier_label, "Ctrl");
        assert_eq!(hints.alternate_modifier_label, "Alt");
        assert!(!hints.command_key_clipboard);
        assert!(hints.titlebar_drag_margin_left.abs() < f32::EPSILON);
        assert!(hints.titlebar_drag_margin_right > 0.0);
        assert_eq!(hints.default_terminal_font_family, "Consolas");
        assert!(hints.terminal_padding_h.abs() < f32::EPSILON);
        assert!(hints.terminal_padding_v.abs() < f32::EPSILON);
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn current_target_is_macos() {
        assert_eq!(platform_ui_hints(), MACOS_HINTS);
    }

    #[test]
    #[cfg(not(target_os = "macos"))]
    fn current_target_is_windows_like() {
        assert_eq!(platform_ui_hints(), WINDOWS_HINTS);
    }
}
