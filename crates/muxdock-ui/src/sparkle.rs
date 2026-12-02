//! Animated "running" sparkle — a twinkling 4-point star rendered as an embedded SVG.
//!
//! Uses no font glyphs, so it avoids the proportional-UI-font glyph-coverage gap that
//! blanks dingbat text glyphs in chrome. Used in place of the static status dot on a
//! tab and as the leading status element on an Agent Dock card while a session is Running.

use std::f32::consts::{PI, TAU};

use iced::widget::{container, svg};
use iced::{Element, Length, Point};
use muxdock_theme::ThemeTokens;

use crate::layout::LayoutScale;
use crate::style::{SemanticTone, tone_color};
use crate::theme_ext::ToIced;

/// Frames (RunningAnimTick ticks) for one full opacity/scale twinkle cycle.
/// At ~90 ms/frame this is ~1.3 s.
const TWINKLE_PERIOD: u32 = 14;
/// Frames for one full rotation of the star (~5.4 s at 90 ms/frame).
const ROTATE_PERIOD: u32 = 60;
/// Four-point star with a 0.40 inner/outer radius ratio. The SVG widget follows
/// the normal iced layout/clip path, unlike Canvas geometry, which can be
/// translated outside its scrolled card on some graphics backends.
const SPARKLE_ICON: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><path d="M100 50 64.142 64.142 50 100 35.858 64.142 0 50 35.858 35.858 50 0 64.142 35.858Z" fill="#000"/></svg>"##;

/// Rotation / opacity / scale for a given animation frame.
/// Pure and deterministic (no clock reads) so it is unit-testable.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SparkleTransform {
    pub angle_rad: f32,
    pub alpha: f32,
    pub scale: f32,
}

/// Map an animation frame to its [`SparkleTransform`]. `alpha` sweeps
/// `0.55..=1.0` and `scale` `0.82..=1.0` on a raised cosine (the "twinkle"),
/// while `angle_rad` advances continuously.
#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn sparkle_transform(frame: u32) -> SparkleTransform {
    let rot_phase = (frame % ROTATE_PERIOD) as f32 / ROTATE_PERIOD as f32;
    let angle_rad = rot_phase * TAU;

    let tw_phase = (frame % TWINKLE_PERIOD) as f32 / TWINKLE_PERIOD as f32;
    // Raised cosine: 0 at phase 0, 1 at phase 0.5, back to 0 at phase 1.
    let pulse = 0.5 - 0.5 * (tw_phase * TAU).cos();
    SparkleTransform {
        angle_rad,
        alpha: 0.55 + 0.45 * pulse,
        scale: 0.82 + 0.18 * pulse,
    }
}

/// The 8 vertices of a 4-point concave star centered at `center`, rotated by
/// `rot` radians. Even indices are the outer points, odd the inner concave
/// vertices. Pure.
#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn star_points(center: Point, outer: f32, inner: f32, rot: f32) -> [Point; 8] {
    let mut pts = [Point::ORIGIN; 8];
    for (i, p) in pts.iter_mut().enumerate() {
        let a = rot + (i as f32) * (PI / 4.0);
        let r = if i % 2 == 0 { outer } else { inner };
        *p = Point::new(center.x + r * a.cos(), center.y + r * a.sin());
    }
    pts
}

/// A twinkling sparkle sized to the status-dot footprint, tinted by `tone`
/// (use `SemanticTone::Running`). Drop-in replacement for `status_dot` when a
/// session is running.
#[must_use]
pub fn running_sparkle<'a, Message: 'a>(
    frame: u32,
    tone: SemanticTone,
    theme: &ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let size = layout.status_dot_size();
    let transform = sparkle_transform(frame);
    let glyph_size = size * transform.scale;
    let color = tone_color(theme, tone).to_iced();
    let icon = svg(svg::Handle::from_memory(SPARKLE_ICON))
        .width(Length::Fixed(glyph_size))
        .height(Length::Fixed(glyph_size))
        .rotation(transform.angle_rad)
        .opacity(transform.alpha)
        .style(move |_theme, _status| svg::Style { color: Some(color) });

    // Keep the animated scale inside a fixed status-dot slot. Besides avoiding
    // header-row jitter, this gives scrolling/clipping the same ordinary widget
    // bounds used by the correctly anchored static status dots.
    container(icon)
        .width(Length::Fixed(size))
        .height(Length::Fixed(size))
        .center_x(Length::Fixed(size))
        .center_y(Length::Fixed(size))
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transform_alpha_and_scale_in_range() {
        for frame in 0..200 {
            let t = sparkle_transform(frame);
            assert!(
                (0.55..=1.0).contains(&t.alpha),
                "alpha {} @ {frame}",
                t.alpha
            );
            assert!(
                (0.82..=1.0).contains(&t.scale),
                "scale {} @ {frame}",
                t.scale
            );
            assert!(t.angle_rad.is_finite());
        }
    }

    #[test]
    fn transform_is_periodic() {
        let period = TWINKLE_PERIOD * ROTATE_PERIOD;
        let a = sparkle_transform(7);
        let b = sparkle_transform(7 + period);
        assert!((a.alpha - b.alpha).abs() < 1e-5);
        assert!((a.scale - b.scale).abs() < 1e-5);
        assert!((a.angle_rad - b.angle_rad).abs() < 1e-5);
    }

    #[test]
    fn transform_values_at_frame_zero() {
        let t = sparkle_transform(0);
        // pulse == 0 at frame 0 → minimum alpha/scale, zero rotation.
        assert!((t.alpha - 0.55).abs() < 1e-5);
        assert!((t.scale - 0.82).abs() < 1e-5);
        assert!(t.angle_rad.abs() < 1e-5);
    }

    #[test]
    fn star_has_eight_vertices_within_radius() {
        let c = Point::new(10.0, 10.0);
        let pts = star_points(c, 5.0, 2.0, 0.0);
        assert_eq!(pts.len(), 8);
        for p in &pts {
            let d = (p.x - c.x).hypot(p.y - c.y);
            assert!(d <= 5.0 + 1e-3, "vertex outside outer radius: {d}");
        }
    }

    #[test]
    fn star_even_vertices_are_outer() {
        let c = Point::new(0.0, 0.0);
        let inner_ratio = 0.40;
        let pts = star_points(c, 5.0, 5.0 * inner_ratio, 0.0);
        assert!((pts[0].x - 5.0).abs() < 1e-4 && pts[0].y.abs() < 1e-4);
        // Odd vertices sit at the inner radius used by the embedded SVG.
        let inner = 5.0 * inner_ratio;
        let d_inner = (pts[1].x - c.x).hypot(pts[1].y - c.y);
        assert!(
            (d_inner - inner).abs() < 1e-4,
            "odd vertex not at inner radius: {d_inner}"
        );
    }

    #[test]
    fn sparkle_svg_is_valid() {
        let options = resvg::usvg::Options::default();
        let parsed = resvg::usvg::Tree::from_data(SPARKLE_ICON, &options);
        assert!(
            parsed.is_ok(),
            "sparkle SVG failed to parse: {:?}",
            parsed.err()
        );
    }
}
