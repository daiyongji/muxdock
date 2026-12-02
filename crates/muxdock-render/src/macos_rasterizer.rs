//! CoreText/CoreGraphics-backed terminal glyph rasterization for macOS.

use std::sync::Arc;

use core_foundation::array::CFArray;
use core_foundation::base::{CFIndex, CFType, TCFType};
use core_foundation::dictionary::CFDictionary;
use core_foundation::string::CFString;
use core_graphics::color_space::CGColorSpace;
use core_graphics::context::{CGContext, CGTextDrawingMode};
use core_graphics::geometry::{CGAffineTransform, CGPoint, CGRect, CGSize};
use core_text::font::CTFont;
use core_text::font_descriptor::kCTFontDefaultOrientation;
use font_kit::canvas::{Canvas, Format, RasterizationOptions};
use font_kit::family_name::FamilyName;
use font_kit::font::Font;
use font_kit::hinting::HintingOptions;
use font_kit::properties::{Properties, Style, Weight};
use font_kit::source::SystemSource;
use pathfinder_geometry::transform2d::Transform2F;
use pathfinder_geometry::vector::{Vector2F, Vector2I};

use crate::bundled_font::{self, BundledStyle};
use crate::font_config::FontConfig;
use crate::glyph_rasterizer::{
    CellMetrics, GlyphRasterizer, GlyphStyle, MACOS_TERMINAL_LINE_HEIGHT_MULTIPLIER,
    RasterizedGlyph,
};

const STYLE_COUNT: usize = 4;

/// `kCGImageAlphaOnly`, which `core-graphics` does not export. font-kit uses
/// the same value for its A8 canvases.
const CG_IMAGE_ALPHA_ONLY: u32 = 7;

/// macOS system-font rasterizer.
///
/// Primary faces go through `font-kit`'s CoreText loader; installed fallback
/// faces are opened directly through CoreText. Both use CoreGraphics for the
/// actual grayscale bitmap.
pub struct MacOsRasterizer {
    primary_faces: [Font; STYLE_COUNT],
    /// Fallbacks open lazily on their first glyph lookup and then stay
    /// resident. font-kit reads and copies a whole font file (PingFang ~75 MiB,
    /// Apple Color Emoji ~183 MiB, several times per open), so an installed
    /// family is referenced through CoreText instead: its system-managed file
    /// mapping costs no private memory and opens in milliseconds (ADR-0165).
    fallback_families: Vec<FallbackFamily>,
    cell_metrics: CellMetrics,
    size_px: f32,
}

struct FallbackFamily {
    name: String,
    face: FallbackFace,
}

enum FallbackFace {
    /// Not opened yet.
    Pending,
    /// A bundled face parsed from the embedded bytes (a few MiB at most).
    Bundled(Font),
    /// An installed face referenced through CoreText.
    System(SystemFace),
    /// Neither bundled nor installed; never probed again.
    Unavailable,
}

/// An installed font opened by family name through CoreText, without reading
/// the font file into process memory.
struct SystemFace {
    font: CTFont,
}

impl SystemFace {
    fn open(family: &str, size_px: f32) -> Option<Self> {
        // Match through a font collection, as font-kit's family lookup does:
        // an absent family yields no descriptor, whereas creating a CTFont by
        // name silently substitutes a default font.
        let attributes: CFDictionary<CFString, CFType> = CFDictionary::from_CFType_pairs(&[(
            CFString::new("NSFontFamilyAttribute"),
            CFString::new(family).as_CFType(),
        )]);
        let wanted = core_text::font_descriptor::new_from_attributes(&attributes);
        let matched =
            core_text::font_collection::new_from_descriptors(&CFArray::from_CFTypes(&[wanted]))
                .get_descriptors()?;
        let chosen = matched
            .iter()
            .find(|descriptor| descriptor.style_name().eq_ignore_ascii_case("Regular"))
            .or_else(|| matched.get(0))?;
        Some(Self {
            font: core_text::font::new_from_descriptor(&chosen, f64::from(size_px)),
        })
    }

    #[allow(unsafe_code)]
    fn glyph_for_char(&self, ch: char) -> Option<u16> {
        let mut units = [0u16; 2];
        let units = ch.encode_utf16(&mut units);
        let mut glyphs = [0u16; 2];
        // SAFETY: `units` holds `units.len()` (1 or 2) UTF-16 code units and
        // `glyphs` has room for that many glyphs, matching the count passed.
        unsafe {
            self.font.get_glyphs_for_characters(
                units.as_ptr(),
                glyphs.as_mut_ptr(),
                CFIndex::try_from(units.len()).ok()?,
            );
        }
        // A surrogate pair maps to one glyph in the first slot.
        (glyphs[0] != 0).then_some(glyphs[0])
    }

    #[allow(unsafe_code)]
    fn advance_px(&self, glyph_id: u16, scale: f64) -> f32 {
        let mut advance = CGSize::new(0.0, 0.0);
        // SAFETY: one glyph in, one advance out, matching the count passed.
        unsafe {
            self.font.get_advances_for_glyphs(
                kCTFontDefaultOrientation,
                &raw const glyph_id,
                &raw mut advance,
                1,
            );
        }
        #[allow(clippy::cast_possible_truncation)]
        let advance = (advance.width * scale) as f32;
        advance
    }

    /// Mirrors font-kit's CoreText `raster_bounds` + `rasterize_glyph` for an
    /// untransformed A8 grayscale glyph, so fallback bitmaps are unchanged.
    #[allow(clippy::cast_possible_truncation)] // glyph bounds are small pixel counts
    fn render(&self, glyph_id: u16, size_px: f32) -> Option<RasterizedGlyph> {
        let scale = f64::from(size_px) / self.font.pt_size();
        let rect = self
            .font
            .get_bounding_rects_for_glyphs(kCTFontDefaultOrientation, &[glyph_id]);
        // Glyph space is y-up; bitmap rows run top-down from the ink top.
        let left = (rect.origin.x * scale).floor();
        let right = ((rect.origin.x + rect.size.width) * scale).ceil();
        let top = (-(rect.origin.y + rect.size.height) * scale).floor();
        let bottom = (-rect.origin.y * scale).ceil();
        let width = usize::try_from((right - left) as i64).ok()?;
        let height = usize::try_from((bottom - top) as i64).ok()?;
        if width == 0 || height == 0 {
            return None;
        }

        let mut context = CGContext::create_bitmap_context(
            None,
            width,
            height,
            8,
            0,
            &CGColorSpace::create_device_gray(),
            CG_IMAGE_ALPHA_ONLY,
        );
        #[allow(clippy::cast_precision_loss)]
        let (width_f, height_f) = (width as f64, height as f64);
        context.set_gray_fill_color(0.0, 0.0);
        context.fill_rect(CGRect::new(
            &CGPoint::new(0.0, 0.0),
            &CGSize::new(width_f, height_f),
        ));
        context.set_allows_font_smoothing(true);
        context.set_should_smooth_fonts(true);
        context.set_should_antialias(true);
        context.set_gray_fill_color(1.0, 1.0);
        context.translate(0.0, height_f);
        context.set_font(&self.font.copy_to_CGFont());
        context.set_font_size(f64::from(size_px));
        context.set_text_drawing_mode(CGTextDrawingMode::CGTextFill);
        context.set_text_matrix(&CGAffineTransform {
            a: 1.0,
            b: 0.0,
            c: 0.0,
            d: 1.0,
            tx: -left,
            ty: top,
        });
        context.show_glyphs_at_positions(&[glyph_id], &[CGPoint::new(0.0, 0.0)]);

        let stride = context.bytes_per_row();
        let mut bitmap = Vec::with_capacity(width * height * 4);
        for row in context.data().chunks(stride).take(height) {
            for &coverage in row.get(..width)? {
                bitmap.extend_from_slice(&[coverage, coverage, coverage, coverage]);
            }
        }

        Some(RasterizedGlyph {
            bitmap,
            width: u16::try_from(width).ok()?,
            height: u16::try_from(height).ok()?,
            bearing_x: i16::try_from(left as i64).unwrap_or(0),
            bearing_y: i16::try_from(-(top as i64)).unwrap_or(0),
            advance: self.advance_px(glyph_id, scale),
        })
    }
}

impl MacOsRasterizer {
    /// Create a rasterizer from the configured family, falling back to the
    /// bundled JetBrains Mono when a system family cannot be resolved.
    #[must_use]
    pub fn new(config: &FontConfig, dpi_scale: f32) -> Option<Self> {
        let size_px = config.size_px(dpi_scale);
        let source = SystemSource::new();
        let family = load_face(&source, &config.family, GlyphStyle::Regular)
            .or_else(|| load_face(&source, bundled_font::PRIMARY_FAMILY, GlyphStyle::Regular))?;

        let primary_faces = std::array::from_fn(|index| {
            let style = match index {
                1 => GlyphStyle::Bold,
                2 => GlyphStyle::Italic,
                3 => GlyphStyle::BoldItalic,
                _ => GlyphStyle::Regular,
            };
            load_face(&source, &config.family, style)
                .or_else(|| load_face(&source, bundled_font::PRIMARY_FAMILY, style))
                .unwrap_or_else(|| family.clone())
        });

        let mut fallback_families = Vec::new();
        for family_name in config.fallback.iter().map(String::as_str).chain([
            "PingFang SC",
            "Apple Symbols",
            "Apple Color Emoji",
        ]) {
            if !fallback_families
                .iter()
                .any(|existing: &FallbackFamily| existing.name.eq_ignore_ascii_case(family_name))
            {
                fallback_families.push(FallbackFamily {
                    name: family_name.to_owned(),
                    face: FallbackFace::Pending,
                });
            }
        }

        let cell_metrics = compute_cell_metrics(&primary_faces[0], size_px);
        Some(Self {
            primary_faces,
            fallback_families,
            cell_metrics,
            size_px,
        })
    }

    /// Number of installed fallback faces loaded after the primary family.
    #[must_use]
    pub fn fallback_count(&self) -> u16 {
        u16::try_from(self.fallback_families.len()).unwrap_or(u16::MAX)
    }

    fn fallback_face(&mut self, font_face_id: u16) -> Option<&FallbackFace> {
        let size_px = self.size_px;
        let fallback = self
            .fallback_families
            .get_mut(usize::from(font_face_id.checked_sub(1)?))?;
        if matches!(fallback.face, FallbackFace::Pending) {
            fallback.face = open_fallback(&fallback.name, size_px);
        }
        Some(&fallback.face)
    }

    fn render(
        &mut self,
        glyph_id: u16,
        font_face_id: u16,
        style: GlyphStyle,
        size_px: f32,
    ) -> Option<RasterizedGlyph> {
        if font_face_id == 0 {
            return render_face(
                self.primary_faces.get(style_index(style))?,
                glyph_id,
                size_px,
            );
        }
        match self.fallback_face(font_face_id)? {
            FallbackFace::Bundled(face) => render_face(face, glyph_id, size_px),
            FallbackFace::System(face) => face.render(glyph_id, size_px),
            FallbackFace::Pending | FallbackFace::Unavailable => None,
        }
    }

    fn glyph_id_for_face(&mut self, ch: char, font_face_id: u16, style: GlyphStyle) -> Option<u16> {
        if font_face_id == 0 {
            return u16::try_from(
                self.primary_faces
                    .get(style_index(style))?
                    .glyph_for_char(ch)?,
            )
            .ok();
        }
        match self.fallback_face(font_face_id)? {
            FallbackFace::Bundled(face) => u16::try_from(face.glyph_for_char(ch)?).ok(),
            FallbackFace::System(face) => face.glyph_for_char(ch),
            FallbackFace::Pending | FallbackFace::Unavailable => None,
        }
    }
}

fn open_fallback(family: &str, size_px: f32) -> FallbackFace {
    if let Some(asset) = bundled_font::find(family, BundledStyle::Regular) {
        return Font::from_bytes(Arc::new(asset.bytes.to_vec()), 0)
            .map_or(FallbackFace::Unavailable, FallbackFace::Bundled);
    }
    SystemFace::open(family, size_px).map_or(FallbackFace::Unavailable, FallbackFace::System)
}

#[allow(clippy::cast_precision_loss)] // glyph bounds and EM sizes are tiny exact integers
fn render_face(face: &Font, glyph_id: u16, size_px: f32) -> Option<RasterizedGlyph> {
    let glyph_id = u32::from(glyph_id);
    let bounds = face
        .raster_bounds(
            glyph_id,
            size_px,
            Transform2F::default(),
            HintingOptions::None,
            RasterizationOptions::GrayscaleAa,
        )
        .ok()?;
    let size = bounds.size();
    if size.x() <= 0 || size.y() <= 0 {
        return None;
    }

    let mut canvas = Canvas::new(Vector2I::new(size.x(), size.y()), Format::A8);
    let transform = Transform2F::from_translation(Vector2F::new(
        -(bounds.origin_x() as f32),
        -(bounds.origin_y() as f32),
    ));
    face.rasterize_glyph(
        &mut canvas,
        glyph_id,
        size_px,
        transform,
        HintingOptions::None,
        RasterizationOptions::GrayscaleAa,
    )
    .ok()?;

    let mut bitmap = Vec::with_capacity(canvas.pixels.len() * 4);
    for coverage in canvas.pixels {
        bitmap.extend_from_slice(&[coverage, coverage, coverage, coverage]);
    }
    let units_per_em = face.metrics().units_per_em as f32;
    let advance = face.advance(glyph_id).ok()?.x() * size_px / units_per_em;

    Some(RasterizedGlyph {
        bitmap,
        width: u16::try_from(size.x()).ok()?,
        height: u16::try_from(size.y()).ok()?,
        bearing_x: i16::try_from(bounds.origin_x()).unwrap_or(0),
        bearing_y: i16::try_from(-bounds.origin_y()).unwrap_or(0),
        advance,
    })
}

impl GlyphRasterizer for MacOsRasterizer {
    fn rasterize(
        &mut self,
        glyph_id: u16,
        font_face_id: u16,
        size_px: f32,
    ) -> Option<RasterizedGlyph> {
        self.render(glyph_id, font_face_id, GlyphStyle::Regular, size_px)
    }

    fn rasterize_char(
        &mut self,
        ch: char,
        font_face_id: u16,
        size_px: f32,
    ) -> Option<(u16, RasterizedGlyph)> {
        self.rasterize_char_styled(ch, font_face_id, GlyphStyle::Regular, size_px)
    }

    fn rasterize_styled(
        &mut self,
        glyph_id: u16,
        font_face_id: u16,
        style: GlyphStyle,
        size_px: f32,
    ) -> Option<RasterizedGlyph> {
        self.render(glyph_id, font_face_id, style, size_px)
    }

    fn rasterize_char_styled(
        &mut self,
        ch: char,
        font_face_id: u16,
        style: GlyphStyle,
        size_px: f32,
    ) -> Option<(u16, RasterizedGlyph)> {
        let glyph_id = self.glyph_id_for_char(ch, font_face_id, style, size_px)?;
        Some((
            glyph_id,
            self.render(glyph_id, font_face_id, style, size_px)?,
        ))
    }

    fn glyph_id_for_char(
        &mut self,
        ch: char,
        font_face_id: u16,
        style: GlyphStyle,
        _size_px: f32,
    ) -> Option<u16> {
        self.glyph_id_for_face(ch, font_face_id, style)
    }

    fn cell_metrics(&self, size_px: f32) -> CellMetrics {
        if (size_px - self.size_px).abs() < f32::EPSILON {
            self.cell_metrics
        } else {
            compute_cell_metrics(&self.primary_faces[0], size_px)
        }
    }
}

fn load_face(source: &SystemSource, family: &str, style: GlyphStyle) -> Option<Font> {
    if let Some(asset) = bundled_font::find(family, bundled_style(style)) {
        return Font::from_bytes(Arc::new(asset.bytes.to_vec()), 0).ok();
    }

    let (weight, font_style) = match style {
        GlyphStyle::Regular => (Weight::NORMAL, Style::Normal),
        GlyphStyle::Bold => (Weight::BOLD, Style::Normal),
        GlyphStyle::Italic => (Weight::NORMAL, Style::Italic),
        GlyphStyle::BoldItalic => (Weight::BOLD, Style::Italic),
    };
    let properties = Properties {
        weight,
        style: font_style,
        ..Properties::default()
    };
    source
        .select_best_match(&[FamilyName::Title(family.to_owned())], &properties)
        .ok()?
        .load()
        .ok()
}

fn bundled_style(style: GlyphStyle) -> BundledStyle {
    match style {
        GlyphStyle::Regular => BundledStyle::Regular,
        GlyphStyle::Bold => BundledStyle::Bold,
        GlyphStyle::Italic => BundledStyle::Italic,
        GlyphStyle::BoldItalic => BundledStyle::BoldItalic,
    }
}

fn style_index(style: GlyphStyle) -> usize {
    match style {
        GlyphStyle::Regular => 0,
        GlyphStyle::Bold => 1,
        GlyphStyle::Italic => 2,
        GlyphStyle::BoldItalic => 3,
    }
}

#[allow(clippy::cast_precision_loss)] // font units-per-EM is at most 65535
fn compute_cell_metrics(font: &Font, size_px: f32) -> CellMetrics {
    let metrics = font.metrics();
    let scale = size_px / metrics.units_per_em as f32;
    let width = font
        .glyph_for_char('M')
        .and_then(|glyph| font.advance(glyph).ok())
        .map_or(size_px * 0.6, |advance| advance.x() * scale);
    let ascent = metrics.ascent * scale;
    let descent = -metrics.descent * scale;
    let natural_height = metrics.line_gap.mul_add(scale, ascent + descent).max(1.0);
    let height = natural_height * MACOS_TERMINAL_LINE_HEIGHT_MULTIPLIER;
    CellMetrics {
        width,
        height,
        baseline: (height - natural_height).mul_add(0.5, ascent),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn system_font_rasterizes_ascii() {
        let mut rasterizer = MacOsRasterizer::new(&FontConfig::default(), 1.0).unwrap();
        assert!(
            rasterizer.primary_faces[0]
                .full_name()
                .contains("JetBrains Mono")
        );
        let glyph = rasterizer
            .rasterize_char('M', 0, FontConfig::default().size_px(1.0))
            .unwrap()
            .1;
        assert!(glyph.width > 0);
        assert!(glyph.height > 0);
        assert_eq!(
            glyph.bitmap.len(),
            usize::from(glyph.width) * usize::from(glyph.height) * 4
        );
    }

    #[test]
    fn cell_metrics_add_balanced_terminal_leading() {
        let rasterizer = MacOsRasterizer::new(&FontConfig::default(), 1.0).unwrap();
        let metrics = rasterizer.cell_metrics(FontConfig::default().size_px(1.0));
        assert!(metrics.height > FontConfig::default().size_px(1.0));
        assert!(metrics.baseline < metrics.height);
    }

    #[test]
    fn fallbacks_open_lazily_stay_resident_and_remember_absent_families() {
        let config = FontConfig {
            fallback: vec![
                bundled_font::PRIMARY_FAMILY.to_owned(),
                "MuxDock Absent Family".to_owned(),
            ],
            ..FontConfig::default()
        };
        let size_px = config.size_px(1.0);
        let mut rasterizer = MacOsRasterizer::new(&config, 1.0).unwrap();
        // 1 = bundled JetBrains Mono, 2 = absent, 3 = PingFang SC.
        assert_eq!(rasterizer.fallback_families[2].name, "PingFang SC");
        assert!(
            rasterizer
                .fallback_families
                .iter()
                .all(|family| matches!(family.face, FallbackFace::Pending))
        );

        for _ in 0..3 {
            assert!(rasterizer.rasterize_char('M', 1, size_px).is_some());
            assert!(
                rasterizer
                    .glyph_id_for_char('中', 2, GlyphStyle::Regular, size_px)
                    .is_none()
            );
            let (_, glyph) = rasterizer.rasterize_char('中', 3, size_px).unwrap();
            assert!(glyph.bitmap.iter().any(|&coverage| coverage > 0));
        }
        assert!(matches!(
            rasterizer.fallback_families[0].face,
            FallbackFace::Bundled(_)
        ));
        assert!(matches!(
            rasterizer.fallback_families[1].face,
            FallbackFace::Unavailable
        ));
        assert!(matches!(
            rasterizer.fallback_families[2].face,
            FallbackFace::System(_)
        ));
    }

    #[test]
    #[allow(unsafe_code)]
    fn system_fallback_bitmaps_match_font_kit() {
        for size_px in [14.0, 21.0, 28.0] {
            let face = SystemFace::open("PingFang SC", size_px).unwrap();
            // SAFETY: `from_native_font` only retains the CTFont (and reads its
            // file); the reference face is dropped at the end of the iteration.
            let reference = unsafe { Font::from_native_font(face.font.clone()) };
            for ch in ['中', '終', '　', '，', '「'] {
                let glyph_id = face.glyph_for_char(ch).unwrap();
                assert_eq!(
                    reference.glyph_for_char(ch),
                    Some(u32::from(glyph_id)),
                    "{ch:?}"
                );
                let native = face.render(glyph_id, size_px);
                let expected = render_face(&reference, glyph_id, size_px);
                assert_eq!(native.is_some(), expected.is_some(), "{ch:?} at {size_px}");
                if let (Some(native), Some(expected)) = (native, expected) {
                    assert_eq!(
                        (native.width, native.height),
                        (expected.width, expected.height)
                    );
                    assert_eq!(
                        (native.bearing_x, native.bearing_y),
                        (expected.bearing_x, expected.bearing_y)
                    );
                    assert!((native.advance - expected.advance).abs() < 0.01);
                    assert_eq!(native.bitmap, expected.bitmap, "{ch:?} at {size_px}");
                }
            }
        }
    }
}
