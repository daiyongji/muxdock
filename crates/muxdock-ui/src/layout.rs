// Tab bar
pub const TAB_BAR_HEIGHT: f32 = 35.0;
pub const TAB_BORDER_RADIUS: f32 = 4.0;
pub const TAB_PADDING_H: f32 = 12.0;
pub const TAB_PADDING_V: f32 = 6.0;
pub const TAB_GAP: f32 = 2.0;
pub const TAB_CLOSE_PADDING: f32 = 4.0;
pub const TAB_ACCENT_BORDER: f32 = 2.0;
/// Leading tool-icon size in a tab. Larger than the label text so detailed
/// brand marks (e.g. the Codex glyph's interior cut-outs) stay legible; the
/// 35px strip has ample room.
pub const TAB_ICON_SIZE: f32 = 16.0;

// Activity bar
pub const ACTIVITY_BAR_WIDTH: f32 = 44.0;
pub const ACTIVITY_BUTTON_SIZE: f32 = 32.0;
pub const ACTIVITY_BUTTON_RADIUS: f32 = 4.0;
pub const ACTIVITY_BUTTON_GAP: f32 = 8.0;

// Side panel
pub const SIDE_PANEL_DEFAULT_WIDTH: f32 = 250.0;
/// The divider can be dragged all the way to the activity bar (ADR-0215).
pub const SIDE_PANEL_MIN_WIDTH: f32 = 0.0;
/// Narrowest width the sidebar content is laid out at.
///
/// A narrower sidebar clips this layout on the right instead of reflowing it
/// (ADR-0215). Also the floor of the 40%-of-window cap, so small windows keep
/// their old width.
pub const SIDE_PANEL_CONTENT_MIN_WIDTH: f32 = 180.0;
/// Opening the collapsed sidebar returns a Custom width narrower than this
/// to Auto: such a slit would make the open panel look like it never opened.
pub const SIDE_PANEL_REOPEN_MIN_WIDTH: f32 = 24.0;
pub const SIDE_PANEL_MAX_WIDTH: f32 = 480.0;
pub const SIDE_PANEL_AUTO_MIN_WIDTH: f32 = 240.0;
pub const SIDE_PANEL_AUTO_MAX_WIDTH: f32 = 340.0;
pub const SIDE_PANEL_AUTO_RATIO: f32 = 0.24;
pub const SIDE_PANEL_WINDOW_MAX_RATIO: f32 = 0.40;
/// Invisible resize hit target; the painted divider remains one logical pixel.
pub const SIDE_PANEL_RESIZE_HIT_WIDTH: f32 = 8.0;

/// User intent for the shared Projects / Agent Dock sidebar width.
///
/// Auto follows the current window. Custom keeps the user's dragged logical
/// width, while [`Self::resolve`] still prevents it from consuming more than
/// 40% of the usable window on a smaller display.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub enum SidePanelSizing {
    #[default]
    Auto,
    Custom(f32),
}

impl SidePanelSizing {
    #[must_use]
    pub fn custom(width: f32) -> Self {
        Self::Custom(sanitize_side_panel_width(width))
    }

    #[must_use]
    pub const fn is_auto(self) -> bool {
        matches!(self, Self::Auto)
    }

    /// Width written alongside the mode for backward-compatible readers.
    #[must_use]
    pub fn persisted_width(self) -> f32 {
        match self {
            Self::Auto => SIDE_PANEL_DEFAULT_WIDTH,
            Self::Custom(width) => sanitize_side_panel_width(width),
        }
    }

    /// Sizing to use when the collapsed sidebar is opened again. A Custom
    /// width below [`SIDE_PANEL_REOPEN_MIN_WIDTH`] becomes Auto; any wider
    /// choice, even a narrow one, is kept.
    #[must_use]
    pub fn reopened(self) -> Self {
        match self {
            Self::Custom(width) if width < SIDE_PANEL_REOPEN_MIN_WIDTH => Self::Auto,
            other => other,
        }
    }

    /// Resolve to an unscaled view-space width from the usable window width
    /// (the full view width after subtracting the activity bar).
    #[must_use]
    pub fn resolve(self, usable_window_width: f32) -> f32 {
        let usable = if usable_window_width.is_finite() {
            usable_window_width.max(0.0)
        } else {
            0.0
        };
        let window_max = (usable * SIDE_PANEL_WINDOW_MAX_RATIO)
            .clamp(SIDE_PANEL_CONTENT_MIN_WIDTH, SIDE_PANEL_MAX_WIDTH);
        let preferred = match self {
            Self::Auto => (usable * SIDE_PANEL_AUTO_RATIO)
                .clamp(SIDE_PANEL_AUTO_MIN_WIDTH, SIDE_PANEL_AUTO_MAX_WIDTH),
            Self::Custom(width) => sanitize_side_panel_width(width),
        };
        preferred.min(window_max)
    }
}

fn sanitize_side_panel_width(width: f32) -> f32 {
    if width.is_finite() {
        width.clamp(SIDE_PANEL_MIN_WIDTH, SIDE_PANEL_MAX_WIDTH)
    } else {
        SIDE_PANEL_DEFAULT_WIDTH
    }
}

// Pane header
pub const PANE_HEADER_HEIGHT: f32 = 28.0;
pub const PANE_FOCUS_BORDER_WIDTH: f32 = 2.0;

// Window chrome
/// Custom title-bar height. Slightly taller than the status bar while keeping
/// the top chrome compact at enlarged UI scales.
pub const TITLE_BAR_HEIGHT: f32 = 28.0;
/// Caption controls keep a generous hit target without dominating the title
/// bar when the whole UI is scaled up.
pub const TITLE_CONTROL_WIDTH: f32 = 40.0;
pub const TITLE_CONTROL_ICON_SIZE: f32 = 15.0;

// Status bar
pub const STATUS_BAR_HEIGHT: f32 = 24.0;

// Status indicators / badges
pub const STATUS_DOT_SIZE: f32 = 8.0;
pub const BADGE_HEIGHT: f32 = 16.0;
pub const BADGE_PADDING_H: f32 = 6.0;
pub const BADGE_RADIUS: f32 = 3.0;

// List primitives
pub const LIST_ROW_HEIGHT: f32 = 24.0;
pub const PANEL_HEADER_HEIGHT: f32 = 32.0;
pub const ICON_BUTTON_SIZE: f32 = 24.0;
pub const ICON_BUTTON_RADIUS: f32 = 4.0;

// General radii
pub const BORDER_RADIUS_SM: f32 = 4.0;
pub const MODAL_RADIUS: f32 = 8.0;

// Context menu
pub const CONTEXT_MENU_WIDTH: f32 = 220.0;

// General padding
pub const PADDING_XS: f32 = 2.0;
pub const PADDING_SM: f32 = 4.0;
pub const PADDING_MD: f32 = 8.0;
pub const PADDING_LG: f32 = 12.0;
pub const PADDING_XL: f32 = 16.0;

// Sidebar items
pub const SIDEBAR_SECTION_HEADER_SIZE: f32 = 11.0;

// Text sizes
pub const TEXT_SIZE_XS: f32 = 9.0;
pub const TEXT_SIZE_SM: f32 = 10.0;
pub const TEXT_SIZE_MD: f32 = 11.0;
pub const TEXT_SIZE_LG: f32 = 12.0;
pub const TEXT_SIZE_XL: f32 = 13.0;
pub const TEXT_SIZE_HEADER: f32 = 14.0;

// Shadows (for future use when iced supports them natively)
pub const SHADOW_OFFSET_Y: f32 = 2.0;
pub const SHADOW_BLUR: f32 = 8.0;
pub const SHADOW_ALPHA: f32 = 0.3;

// Find panel
pub const FIND_PANEL_WIDTH: f32 = 320.0;
pub const FIND_PANEL_RADIUS: f32 = 6.0;
pub const FIND_PANEL_PADDING: f32 = 6.0;
pub const FIND_PANEL_TOP_OFFSET: f32 = 4.0;
pub const FIND_PANEL_RIGHT_OFFSET: f32 = 8.0;
pub const FIND_BUTTON_SIZE: f32 = 20.0;
pub const FIND_BUTTON_RADIUS: f32 = 3.0;

/// User-controlled UI zoom multiplier. All UI-chrome dimensions
/// (borders, padding, radii, fixed widths/heights, text sizes) are
/// scaled by this factor before being passed to iced widgets.
///
/// `ui_scale = 1.0` is the unscaled baseline. The OS HiDPI factor is
/// applied separately by iced and the rasterizer (`window_scale`), so
/// `LayoutScale` only carries the user-zoom multiplier.
#[derive(Clone, Copy, Debug)]
pub struct LayoutScale {
    pub ui_scale: f32,
}

impl LayoutScale {
    #[must_use]
    pub const fn new(ui_scale: f32) -> Self {
        Self { ui_scale }
    }

    #[must_use]
    pub const fn identity() -> Self {
        Self { ui_scale: 1.0 }
    }

    // Terminal canvas
    #[must_use]
    pub fn terminal_padding_h(self, platform_padding: f32) -> f32 {
        platform_padding * self.ui_scale
    }
    /// Right padding of the terminal: at least the scrollbar lane, so the
    /// scrollbar sits beside the grid instead of over its last column. The
    /// native terminal surface covers exactly the grid bounds, so text under
    /// an overlay lane would be clipped there (ADR-0269).
    #[must_use]
    pub fn terminal_padding_trailing(self, platform_padding: f32) -> f32 {
        self.terminal_padding_h(platform_padding)
            .max(crate::Scrollbar::lane_width(1.0))
    }
    #[must_use]
    pub fn terminal_padding_v(self, platform_padding: f32) -> f32 {
        platform_padding * self.ui_scale
    }

    // Tab bar
    #[must_use]
    pub fn tab_bar_height(self) -> f32 {
        TAB_BAR_HEIGHT * self.ui_scale
    }
    #[must_use]
    pub fn tab_border_radius(self) -> f32 {
        TAB_BORDER_RADIUS * self.ui_scale
    }
    #[must_use]
    pub fn tab_padding_h(self) -> f32 {
        TAB_PADDING_H * self.ui_scale
    }
    #[must_use]
    pub fn tab_padding_v(self) -> f32 {
        TAB_PADDING_V * self.ui_scale
    }
    #[must_use]
    pub fn tab_gap(self) -> f32 {
        TAB_GAP * self.ui_scale
    }
    #[must_use]
    pub fn tab_close_padding(self) -> f32 {
        TAB_CLOSE_PADDING * self.ui_scale
    }
    #[must_use]
    pub fn tab_accent_border(self) -> f32 {
        TAB_ACCENT_BORDER * self.ui_scale
    }
    #[must_use]
    pub fn tab_icon_size(self) -> f32 {
        TAB_ICON_SIZE * self.ui_scale
    }

    // Activity bar
    #[must_use]
    pub fn activity_bar_width(self) -> f32 {
        ACTIVITY_BAR_WIDTH * self.ui_scale
    }
    #[must_use]
    pub fn activity_button_size(self) -> f32 {
        ACTIVITY_BUTTON_SIZE * self.ui_scale
    }
    #[must_use]
    pub fn activity_button_radius(self) -> f32 {
        ACTIVITY_BUTTON_RADIUS * self.ui_scale
    }
    #[must_use]
    pub fn activity_button_gap(self) -> f32 {
        ACTIVITY_BUTTON_GAP * self.ui_scale
    }

    // Side panel (logical → scaled)
    #[must_use]
    pub fn side_panel_default_width(self) -> f32 {
        SIDE_PANEL_DEFAULT_WIDTH * self.ui_scale
    }
    #[must_use]
    pub fn scale_side_panel_width(self, logical: f32) -> f32 {
        logical * self.ui_scale
    }

    // Pane chrome
    #[must_use]
    pub fn pane_header_height(self) -> f32 {
        PANE_HEADER_HEIGHT * self.ui_scale
    }
    #[must_use]
    pub fn pane_focus_border(self) -> f32 {
        PANE_FOCUS_BORDER_WIDTH * self.ui_scale
    }

    // Window chrome
    #[must_use]
    pub fn title_bar_height(self) -> f32 {
        TITLE_BAR_HEIGHT * self.ui_scale
    }
    #[must_use]
    pub fn title_control_width(self) -> f32 {
        TITLE_CONTROL_WIDTH * self.ui_scale
    }
    #[must_use]
    pub fn title_control_icon_size(self) -> f32 {
        TITLE_CONTROL_ICON_SIZE * self.ui_scale
    }

    // Status bar
    #[must_use]
    pub fn status_bar_height(self) -> f32 {
        STATUS_BAR_HEIGHT * self.ui_scale
    }

    // Status indicators / badges
    #[must_use]
    pub fn status_dot_size(self) -> f32 {
        STATUS_DOT_SIZE * self.ui_scale
    }
    #[must_use]
    pub fn badge_height(self) -> f32 {
        BADGE_HEIGHT * self.ui_scale
    }
    #[must_use]
    pub fn badge_padding_h(self) -> f32 {
        BADGE_PADDING_H * self.ui_scale
    }
    #[must_use]
    pub fn badge_radius(self) -> f32 {
        BADGE_RADIUS * self.ui_scale
    }

    // List primitives
    #[must_use]
    pub fn list_row_height(self) -> f32 {
        LIST_ROW_HEIGHT * self.ui_scale
    }
    #[must_use]
    pub fn panel_header_height(self) -> f32 {
        PANEL_HEADER_HEIGHT * self.ui_scale
    }
    #[must_use]
    pub fn icon_button_size(self) -> f32 {
        ICON_BUTTON_SIZE * self.ui_scale
    }
    #[must_use]
    pub fn icon_button_radius(self) -> f32 {
        ICON_BUTTON_RADIUS * self.ui_scale
    }

    // Radii
    #[must_use]
    pub fn border_radius_sm(self) -> f32 {
        BORDER_RADIUS_SM * self.ui_scale
    }
    #[must_use]
    pub fn modal_radius(self) -> f32 {
        MODAL_RADIUS * self.ui_scale
    }
    #[must_use]
    pub fn context_menu_width(self) -> f32 {
        CONTEXT_MENU_WIDTH * self.ui_scale
    }

    // Padding
    #[must_use]
    pub fn padding_xs(self) -> f32 {
        PADDING_XS * self.ui_scale
    }
    #[must_use]
    pub fn padding_sm(self) -> f32 {
        PADDING_SM * self.ui_scale
    }
    #[must_use]
    pub fn padding_md(self) -> f32 {
        PADDING_MD * self.ui_scale
    }
    #[must_use]
    pub fn padding_lg(self) -> f32 {
        PADDING_LG * self.ui_scale
    }
    #[must_use]
    pub fn padding_xl(self) -> f32 {
        PADDING_XL * self.ui_scale
    }

    // Sidebar items
    #[must_use]
    pub fn sidebar_section_header_size(self) -> f32 {
        SIDEBAR_SECTION_HEADER_SIZE * self.ui_scale
    }

    // Text sizes
    #[must_use]
    pub fn text_size_xs(self) -> f32 {
        TEXT_SIZE_XS * self.ui_scale
    }
    #[must_use]
    pub fn text_size_sm(self) -> f32 {
        TEXT_SIZE_SM * self.ui_scale
    }
    #[must_use]
    pub fn text_size_md(self) -> f32 {
        TEXT_SIZE_MD * self.ui_scale
    }
    #[must_use]
    pub fn text_size_lg(self) -> f32 {
        TEXT_SIZE_LG * self.ui_scale
    }
    #[must_use]
    pub fn text_size_xl(self) -> f32 {
        TEXT_SIZE_XL * self.ui_scale
    }
    #[must_use]
    pub fn text_size_header(self) -> f32 {
        TEXT_SIZE_HEADER * self.ui_scale
    }

    // Border widths that today are written as literal `1.0` / `2.0`.
    #[must_use]
    pub fn border_thin(self) -> f32 {
        1.0 * self.ui_scale
    }

    /// Width of the window frame and structural region separators
    /// (title bar / activity bar / side panel / status bar edges). Wider
    /// than `border_thin` so the dark groove reads clearly (VSCode-style).
    #[must_use]
    pub fn border_structural(self) -> f32 {
        2.0 * self.ui_scale
    }

    /// Width/height reserved for the draggable divider between two split
    /// children in the dock grid. Equals the engine's `DIVIDER_PX` (4) so
    /// the painted gap matches `set_divider`'s pixel math, and gives a
    /// grabbable hit area (N14 Slice 3).
    #[must_use]
    pub fn divider_gap(self) -> f32 {
        4.0 * self.ui_scale
    }

    // Find panel
    #[must_use]
    pub fn find_panel_width(self) -> f32 {
        FIND_PANEL_WIDTH * self.ui_scale
    }
    #[must_use]
    pub fn find_panel_radius(self) -> f32 {
        FIND_PANEL_RADIUS * self.ui_scale
    }
    #[must_use]
    pub fn find_panel_padding(self) -> f32 {
        FIND_PANEL_PADDING * self.ui_scale
    }
    #[must_use]
    pub fn find_panel_top_offset(self) -> f32 {
        FIND_PANEL_TOP_OFFSET * self.ui_scale
    }
    #[must_use]
    pub fn find_panel_right_offset(self) -> f32 {
        FIND_PANEL_RIGHT_OFFSET * self.ui_scale
    }
    #[must_use]
    pub fn find_button_size(self) -> f32 {
        FIND_BUTTON_SIZE * self.ui_scale
    }
    #[must_use]
    pub fn find_button_radius(self) -> f32 {
        FIND_BUTTON_RADIUS * self.ui_scale
    }

    /// Multiply an arbitrary logical value by the current UI scale.
    /// Use for one-off literals that don't have a named accessor.
    #[must_use]
    pub fn scale(self, value: f32) -> f32 {
        value * self.ui_scale
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_returns_unscaled_values() {
        let s = LayoutScale::identity();
        assert!((s.tab_bar_height() - TAB_BAR_HEIGHT).abs() < f32::EPSILON);
        assert!((s.title_bar_height() - TITLE_BAR_HEIGHT).abs() < f32::EPSILON);
        assert!((s.title_control_width() - TITLE_CONTROL_WIDTH).abs() < f32::EPSILON);
        assert!((s.title_control_icon_size() - TITLE_CONTROL_ICON_SIZE).abs() < f32::EPSILON);
        assert!((s.padding_md() - PADDING_MD).abs() < f32::EPSILON);
        assert!((s.border_thin() - 1.0).abs() < f32::EPSILON);
    }

    #[test]
    fn double_scale_doubles_everything() {
        let s = LayoutScale::new(2.0);
        assert!((s.tab_bar_height() - TAB_BAR_HEIGHT * 2.0).abs() < f32::EPSILON);
        assert!((s.title_bar_height() - TITLE_BAR_HEIGHT * 2.0).abs() < f32::EPSILON);
        assert!((s.title_control_width() - TITLE_CONTROL_WIDTH * 2.0).abs() < f32::EPSILON);
        assert!((s.title_control_icon_size() - TITLE_CONTROL_ICON_SIZE * 2.0).abs() < f32::EPSILON);
        assert!((s.border_thin() - 2.0).abs() < f32::EPSILON);
        assert!((s.text_size_md() - TEXT_SIZE_MD * 2.0).abs() < f32::EPSILON);
    }

    #[test]
    fn scale_side_panel_width_multiplies_logical() {
        let s = LayoutScale::new(1.5);
        assert!((s.scale_side_panel_width(200.0) - 300.0).abs() < f32::EPSILON);
    }

    #[test]
    fn auto_side_panel_tracks_window_and_clamps_to_comfortable_bounds() {
        assert!((SidePanelSizing::Auto.resolve(1_000.0) - 240.0).abs() < f32::EPSILON);
        assert!((SidePanelSizing::Auto.resolve(1_200.0) - 288.0).abs() < f32::EPSILON);
        assert!((SidePanelSizing::Auto.resolve(1_600.0) - 340.0).abs() < f32::EPSILON);
    }

    #[test]
    fn custom_side_panel_is_capped_to_forty_percent_of_window() {
        assert!((SidePanelSizing::custom(480.0).resolve(1_000.0) - 400.0).abs() < f32::EPSILON);
        assert!((SidePanelSizing::custom(300.0).resolve(2_000.0) - 300.0).abs() < f32::EPSILON);
    }

    #[test]
    fn custom_side_panel_can_be_dragged_down_to_the_activity_bar() {
        // The user asked for a slit, or just the first characters of a name.
        assert!(SidePanelSizing::custom(0.0).resolve(1_600.0).abs() < f32::EPSILON);
        assert!((SidePanelSizing::custom(40.0).resolve(1_600.0) - 40.0).abs() < f32::EPSILON);
        assert!(SidePanelSizing::custom(-30.0).resolve(1_600.0).abs() < f32::EPSILON);
    }

    #[test]
    fn small_windows_keep_the_old_side_panel_width_cap() {
        // 40% of 300 is 120, but the cap never drops below the content floor.
        assert!((SidePanelSizing::Auto.resolve(300.0) - 180.0).abs() < f32::EPSILON);
        assert!((SidePanelSizing::custom(400.0).resolve(300.0) - 180.0).abs() < f32::EPSILON);
    }

    #[test]
    fn reopening_a_slit_side_panel_returns_to_auto() {
        assert_eq!(
            SidePanelSizing::custom(0.0).reopened(),
            SidePanelSizing::Auto
        );
        assert_eq!(
            SidePanelSizing::custom(10.0).reopened(),
            SidePanelSizing::Auto
        );
    }

    #[test]
    fn reopening_keeps_a_deliberately_narrow_or_auto_side_panel() {
        assert_eq!(
            SidePanelSizing::custom(40.0).reopened(),
            SidePanelSizing::Custom(40.0)
        );
        assert_eq!(
            SidePanelSizing::custom(300.0).reopened(),
            SidePanelSizing::Custom(300.0)
        );
        assert_eq!(SidePanelSizing::Auto.reopened(), SidePanelSizing::Auto);
    }

    #[test]
    fn invalid_custom_side_panel_width_falls_back_to_default() {
        assert_eq!(
            SidePanelSizing::custom(f32::NAN),
            SidePanelSizing::Custom(SIDE_PANEL_DEFAULT_WIDTH)
        );
    }

    #[test]
    fn foundation_dims_scale() {
        let s = LayoutScale::new(2.0);
        assert!((s.status_dot_size() - STATUS_DOT_SIZE * 2.0).abs() < f32::EPSILON);
        assert!((s.list_row_height() - LIST_ROW_HEIGHT * 2.0).abs() < f32::EPSILON);
        assert!((s.icon_button_size() - ICON_BUTTON_SIZE * 2.0).abs() < f32::EPSILON);
    }

    #[test]
    fn padding_lg_is_twelve_and_scales() {
        assert!((LayoutScale::identity().padding_lg() - PADDING_LG).abs() < f32::EPSILON);
        assert!((PADDING_LG - 12.0).abs() < f32::EPSILON);
        assert!((LayoutScale::new(2.0).padding_lg() - 24.0).abs() < f32::EPSILON);
    }

    #[test]
    fn terminal_reading_gutter_scales_with_interface() {
        let identity = LayoutScale::identity();
        assert!((identity.terminal_padding_h(16.0) - 16.0).abs() < f32::EPSILON);
        assert!((identity.terminal_padding_v(8.0) - 8.0).abs() < f32::EPSILON);
        assert!(identity.terminal_padding_h(0.0).abs() < f32::EPSILON);
        assert!(identity.terminal_padding_v(0.0).abs() < f32::EPSILON);
        let doubled = LayoutScale::new(2.0);
        assert!((doubled.terminal_padding_h(16.0) - 32.0).abs() < f32::EPSILON);
        assert!((doubled.terminal_padding_v(8.0) - 16.0).abs() < f32::EPSILON);
    }

    #[test]
    fn trailing_terminal_padding_always_holds_the_scrollbar_lane() {
        let identity = LayoutScale::identity();
        let lane = crate::Scrollbar::lane_width(1.0);
        // Windows has no terminal padding: the lane becomes the right padding.
        assert!((identity.terminal_padding_trailing(0.0) - lane).abs() < f32::EPSILON);
        // macOS padding is wider than the lane and stays as it was.
        assert!((identity.terminal_padding_trailing(16.0) - 16.0).abs() < f32::EPSILON);
        assert!((LayoutScale::new(2.0).terminal_padding_trailing(8.0) - 16.0).abs() < f32::EPSILON);
    }
}
