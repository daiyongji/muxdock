//! Interface-scale math for the persisted UI zoom level.
//!
//! Loading and writing settings belongs to `muxdock_platform::FileSettings`,
//! so the status-bar control and startup restoration share one parser.

pub const ZOOM_MIN: f32 = -8.0;
pub const ZOOM_MAX: f32 = 8.0;
pub const ZOOM_STEP: f32 = 0.5;
/// Baseline application scale at the user-facing 100% zoom level.
///
/// This deliberately matches the former 120% (`zoom_level = 1`) size so the
/// whole interface starts one visual step larger while persisted zoom levels
/// and the Ctrl+0 reset value remain unchanged.
const UI_SCALE_BASE: f32 = 1.2;
const UI_SCALE_STEP: f32 = 1.2;

#[derive(Debug, Clone, Copy)]
pub struct UiConfig {
    pub zoom_level: f32,
}

impl Default for UiConfig {
    fn default() -> Self {
        Self { zoom_level: 0.0 }
    }
}

impl UiConfig {
    #[must_use]
    pub fn clamp_zoom(level: f32) -> f32 {
        if level.is_finite() {
            level.clamp(ZOOM_MIN, ZOOM_MAX)
        } else {
            0.0
        }
    }

    /// `ui_scale = 1.2 * 1.2^zoom_level`.
    ///
    /// The status bar reports zoom relative to this enlarged baseline, so
    /// `zoom_level = 0` remains the user-facing 100% reset point.
    #[must_use]
    pub fn ui_scale(self) -> f32 {
        UI_SCALE_BASE * UI_SCALE_STEP.powf(self.zoom_level)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamps_out_of_range() {
        assert!((UiConfig::clamp_zoom(99.0) - ZOOM_MAX).abs() < f32::EPSILON);
        assert!((UiConfig::clamp_zoom(-99.0) - ZOOM_MIN).abs() < f32::EPSILON);
        assert!(UiConfig::clamp_zoom(f32::NAN).abs() < f32::EPSILON);
    }

    #[test]
    fn ui_scale_zero_matches_the_former_120_percent_size() {
        let cfg = UiConfig { zoom_level: 0.0 };
        assert!((cfg.ui_scale() - 1.2).abs() < f32::EPSILON);
    }

    #[test]
    fn ui_scale_positive_builds_on_the_enlarged_baseline() {
        let cfg = UiConfig { zoom_level: 1.0 };
        assert!((cfg.ui_scale() - 1.44).abs() < 1e-6);
    }

    #[test]
    fn ui_scale_supports_half_levels() {
        let cfg = UiConfig { zoom_level: 1.5 };
        assert!((cfg.ui_scale() - 1.2_f32.powf(2.5)).abs() < 1e-6);
    }
}
