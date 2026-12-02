//! DirectWrite glyph rasterizer for Windows.
//!
//! This module is the crate's only `#[cfg(windows)]` code. It uses the
//! `windows` crate to call DirectWrite APIs for glyph rasterization.
#![allow(unsafe_code)]
// Pedantic casts are unavoidable in Win32 interop code.
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    clippy::cast_possible_wrap
)]

use std::collections::{BTreeMap, HashSet};
use std::mem::ManuallyDrop;
use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};

use windows::Win32::Foundation::{COLORREF, RECT};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_FACE_TYPE_TRUETYPE, DWRITE_FONT_METRICS,
    DWRITE_FONT_SIMULATIONS, DWRITE_FONT_SIMULATIONS_BOLD, DWRITE_FONT_SIMULATIONS_NONE,
    DWRITE_FONT_SIMULATIONS_OBLIQUE, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_ITALIC,
    DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_BOLD, DWRITE_FONT_WEIGHT_NORMAL,
    DWRITE_GLYPH_METRICS, DWRITE_GLYPH_OFFSET, DWRITE_GLYPH_RUN, DWRITE_MEASURING_MODE_NATURAL,
    DWRITE_PIXEL_GEOMETRY_RGB, DWRITE_RENDERING_MODE_NATURAL_SYMMETRIC, DWRITE_SCRIPT_ANALYSIS,
    DWRITE_SCRIPT_SHAPES_DEFAULT, DWRITE_SHAPING_GLYPH_PROPERTIES, DWRITE_SHAPING_TEXT_PROPERTIES,
    DWriteCreateFactory, IDWriteBitmapRenderTarget, IDWriteFactory, IDWriteFontCollection,
    IDWriteFontFace, IDWriteGdiInterop, IDWriteRenderingParams, IDWriteTextAnalyzer,
};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC, FillRect,
    GetDIBits, OBJ_BITMAP, RGBQUAD, SelectObject,
};
use windows::core::{BOOL, PCWSTR};

use crate::bundled_font::{self, BundledStyle};
use crate::font_config::FontConfig;
use crate::glyph_rasterizer::{CellMetrics, GlyphRasterizer, GlyphStyle, RasterizedGlyph};
use crate::shaper::{ShapedGlyph, ShapedRun, TextShaper};

const RENDER_PAD: u32 = 2;
const BYTES_PER_PIXEL: usize = 4;
const STYLE_COUNT: usize = 4;

/// The tight non-zero-coverage crop of a rendered glyph buffer: the cropped
/// BGRA bitmap plus the top-left corner of the ink box in the source buffer's
/// coordinates (used to derive bearings).
struct InkBox {
    bitmap: Vec<u8>,
    min_x: u32,
    min_y: u32,
    width: usize,
    height: usize,
}

fn style_index(style: GlyphStyle) -> usize {
    match style {
        GlyphStyle::Regular => 0,
        GlyphStyle::Bold => 1,
        GlyphStyle::Italic => 2,
        GlyphStyle::BoldItalic => 3,
    }
}

fn bundled_style(style: GlyphStyle) -> BundledStyle {
    match style {
        GlyphStyle::Regular => BundledStyle::Regular,
        GlyphStyle::Bold => BundledStyle::Bold,
        GlyphStyle::Italic => BundledStyle::Italic,
        GlyphStyle::BoldItalic => BundledStyle::BoldItalic,
    }
}

/// Per-style primary font face. Bold/italic may be a real face from the
/// family, or a synthetic one (regular face + DirectWrite simulation
/// flags) when the family lacks a real bold/italic.
struct StyledFace {
    face: IDWriteFontFace,
}

/// DirectWrite-based glyph rasterizer.
pub struct DWriteRasterizer {
    factory: IDWriteFactory,
    /// Indexed by `style_index(GlyphStyle)`.
    primary_faces: [StyledFace; STYLE_COUNT],
    /// Configured fallbacks first, then system fonts added on demand
    /// ([`GlyphRasterizer::add_system_fallback_for`]).
    fallback_faces: Vec<IDWriteFontFace>,
    gdi_interop: IDWriteGdiInterop,
    rendering_params: IDWriteRenderingParams,
    cell_metrics: CellMetrics,
    size_px: f32,
    /// Characters no installed font draws, so the system search runs once.
    system_misses: HashSet<char>,
}

/// Families searched first when no configured face draws a character: the
/// symbol fonts every Windows 10/11 install ships. Every other installed
/// family follows in collection order.
const SYSTEM_FALLBACK_FIRST: [&str; 4] = [
    "Segoe UI Symbol",
    "Segoe UI Emoji",
    "Segoe UI Historic",
    "Cambria Math",
];

/// Upper bound on faces, primary included. The atlas key keeps a face id in
/// eight bits; this leaves room to spare.
const MAX_FACES: usize = 64;

impl DWriteRasterizer {
    /// Create a new `DWriteRasterizer` from the given font configuration.
    ///
    /// Returns `None` if DirectWrite initialization fails.
    #[must_use]
    pub fn new(config: &FontConfig, dpi_scale: f32) -> Option<Self> {
        let size_px = config.size_px(dpi_scale);

        // Safety: COM factory creation via DirectWrite.
        let factory: IDWriteFactory =
            unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).ok()? };

        let gdi_interop: IDWriteGdiInterop = unsafe { factory.GetGdiInterop().ok()? };

        // Custom rendering params: cleartype_level=1.0 enables full
        // subpixel (RGB stripe) rendering. Each channel of the BGRA
        // atlas carries coverage for one subpixel, and the cell shader
        // blends per-channel against the cell's fg/bg — matching the
        // smoothness of Windows Terminal's atlas engine.
        let rendering_params: IDWriteRenderingParams = unsafe {
            factory
                .CreateCustomRenderingParams(
                    1.8, // gamma
                    0.5, // enhanced_contrast
                    1.0, // cleartype_level (1 = full ClearType)
                    DWRITE_PIXEL_GEOMETRY_RGB,
                    DWRITE_RENDERING_MODE_NATURAL_SYMMETRIC,
                )
                .ok()?
        };

        let primary_faces = Self::load_primary_faces(&factory, &config.family)?;

        let cell_metrics = Self::compute_cell_metrics(&primary_faces[0].face, size_px);

        let mut rasterizer = Self {
            factory,
            primary_faces,
            fallback_faces: Vec::new(),
            gdi_interop,
            rendering_params,
            cell_metrics,
            size_px,
            system_misses: HashSet::new(),
        };

        // Load fallback fonts from config.
        rasterizer.load_fallback_fonts(&config.fallback);

        Some(rasterizer)
    }

    /// Number of loaded fallback fonts (not counting the primary).
    #[must_use]
    pub fn fallback_count(&self) -> u16 {
        self.fallback_faces.len() as u16
    }

    /// Load fallback fonts by family name. Fonts not found on the system
    /// are silently skipped with a warning.
    fn load_fallback_fonts(&mut self, families: &[String]) {
        for family in families {
            match Self::load_font_face(&self.factory, family) {
                Some(face) => {
                    eprintln!("[muxdock-render] loaded fallback font: {family:?}");
                    self.fallback_faces.push(face);
                }
                None => {
                    eprintln!("[muxdock-render] fallback font not found: {family:?}");
                }
            }
        }
    }

    /// Load all four style faces (regular/bold/italic/bold-italic) for the
    /// primary family. For each non-regular style we first try to match a
    /// real face in the family; on failure we fall back to the regular
    /// face with DirectWrite simulations baked in.
    fn load_primary_faces(
        factory: &IDWriteFactory,
        family: &str,
    ) -> Option<[StyledFace; STYLE_COUNT]> {
        let Some(regular) = Self::load_font_face(factory, family) else {
            if !family.eq_ignore_ascii_case(bundled_font::PRIMARY_FAMILY) {
                eprintln!(
                    "[muxdock-render] primary family {family:?} not found, using bundled {:?}",
                    bundled_font::PRIMARY_FAMILY,
                );
                return Self::load_primary_faces(factory, bundled_font::PRIMARY_FAMILY);
            }
            return None;
        };
        let bold = Self::load_styled_face(factory, family, GlyphStyle::Bold, &regular);
        let italic = Self::load_styled_face(factory, family, GlyphStyle::Italic, &regular);
        let bold_italic = Self::load_styled_face(factory, family, GlyphStyle::BoldItalic, &regular);
        Some([StyledFace { face: regular }, bold, italic, bold_italic])
    }

    /// Resolve a styled face: prefer a real font with the requested
    /// weight/style; fall back to applying DirectWrite simulations to the
    /// regular face if the family lacks a real one.
    fn load_styled_face(
        factory: &IDWriteFactory,
        family: &str,
        style: GlyphStyle,
        regular: &IDWriteFontFace,
    ) -> StyledFace {
        let (weight, dwrite_style, sim_flags) = match style {
            GlyphStyle::Regular => (
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_SIMULATIONS_NONE,
            ),
            GlyphStyle::Bold => (
                DWRITE_FONT_WEIGHT_BOLD,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_SIMULATIONS_BOLD,
            ),
            GlyphStyle::Italic => (
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_FONT_STYLE_ITALIC,
                DWRITE_FONT_SIMULATIONS_OBLIQUE,
            ),
            GlyphStyle::BoldItalic => (
                DWRITE_FONT_WEIGHT_BOLD,
                DWRITE_FONT_STYLE_ITALIC,
                DWRITE_FONT_SIMULATIONS(
                    DWRITE_FONT_SIMULATIONS_BOLD.0 | DWRITE_FONT_SIMULATIONS_OBLIQUE.0,
                ),
            ),
        };

        if let Some(real) = Self::load_bundled_font_face(factory, family, bundled_style(style)) {
            eprintln!("[muxdock-render] {family:?} {style:?}: bundled face");
            return StyledFace { face: real };
        }

        if let Some(real) = Self::try_match_styled_face(factory, family, weight, dwrite_style) {
            eprintln!("[muxdock-render] {family:?} {style:?}: real face");
            return StyledFace { face: real };
        }

        if let Some(synth) = Self::clone_face_with_simulations(factory, regular, sim_flags) {
            eprintln!("[muxdock-render] {family:?} {style:?}: simulated (sim={sim_flags:?})");
            return StyledFace { face: synth };
        }

        eprintln!("[muxdock-render] {family:?} {style:?}: simulation failed, using regular face");
        StyledFace {
            face: regular.clone(),
        }
    }

    /// Try to find a real font face in `family` matching `weight`+`style`.
    /// Returns `None` if the system collection has nothing close, or if
    /// the closest match is the regular face itself (i.e. DirectWrite
    /// would silently substitute regular for bold/italic).
    fn try_match_styled_face(
        factory: &IDWriteFactory,
        family: &str,
        weight: windows::Win32::Graphics::DirectWrite::DWRITE_FONT_WEIGHT,
        style: windows::Win32::Graphics::DirectWrite::DWRITE_FONT_STYLE,
    ) -> Option<IDWriteFontFace> {
        let mut collection: Option<IDWriteFontCollection> = None;
        unsafe {
            factory
                .GetSystemFontCollection(&raw mut collection, false)
                .ok()?;
        }
        let collection = collection?;

        let family_wide: Vec<u16> = family.encode_utf16().chain(std::iter::once(0)).collect();
        let mut index = 0u32;
        let mut exists = BOOL::default();
        unsafe {
            collection
                .FindFamilyName(
                    PCWSTR(family_wide.as_ptr()),
                    &raw mut index,
                    &raw mut exists,
                )
                .ok()?;
        }
        if !exists.as_bool() {
            return None;
        }
        let font_family = unsafe { collection.GetFontFamily(index).ok()? };
        let font = unsafe {
            font_family
                .GetFirstMatchingFont(weight, DWRITE_FONT_STRETCH_NORMAL, style)
                .ok()?
        };

        // Reject substitutions where DirectWrite handed us the regular face.
        let actual_weight = unsafe { font.GetWeight() };
        let actual_style = unsafe { font.GetStyle() };
        if actual_weight != weight || actual_style != style {
            return None;
        }

        let face = unsafe { font.CreateFontFace().ok()? };
        Some(face)
    }

    /// Re-open `regular`'s underlying file with `sim_flags` applied.
    fn clone_face_with_simulations(
        factory: &IDWriteFactory,
        regular: &IDWriteFontFace,
        sim_flags: DWRITE_FONT_SIMULATIONS,
    ) -> Option<IDWriteFontFace> {
        unsafe {
            let mut file_count = 0u32;
            regular.GetFiles(&raw mut file_count, None).ok()?;
            if file_count == 0 {
                return None;
            }
            let mut files = vec![None; file_count as usize];
            regular
                .GetFiles(&raw mut file_count, Some(files.as_mut_ptr()))
                .ok()?;
            let face_type = regular.GetType();
            let face_index = regular.GetIndex();
            factory
                .CreateFontFace(face_type, &files, face_index, sim_flags)
                .ok()
        }
    }

    /// Attempt to load a font face by family name.
    fn load_font_face(factory: &IDWriteFactory, family: &str) -> Option<IDWriteFontFace> {
        if let Some(face) = Self::load_bundled_font_face(factory, family, BundledStyle::Regular) {
            eprintln!("[muxdock-render] loaded bundled font family {family:?}");
            return Some(face);
        }

        let mut collection: Option<IDWriteFontCollection> = None;
        unsafe {
            factory
                .GetSystemFontCollection(&raw mut collection, false)
                .ok()?;
        }
        let collection = collection?;

        let family_wide: Vec<u16> = family.encode_utf16().chain(std::iter::once(0)).collect();
        let mut index = 0u32;
        let mut exists = BOOL::default();

        unsafe {
            collection
                .FindFamilyName(
                    PCWSTR(family_wide.as_ptr()),
                    &raw mut index,
                    &raw mut exists,
                )
                .ok()?;
        }

        if !exists.as_bool() {
            return None;
        }

        let font_family = unsafe { collection.GetFontFamily(index).ok()? };
        let font = unsafe { font_family.GetFont(0).ok()? };
        let face = unsafe { font.CreateFontFace().ok()? };

        Some(face)
    }

    /// Materialize an executable-embedded TTF for DirectWrite, whose v1 file
    /// loader requires a stable filesystem path for the lifetime of the face.
    fn load_bundled_font_face(
        factory: &IDWriteFactory,
        family: &str,
        style: BundledStyle,
    ) -> Option<IDWriteFontFace> {
        let asset = bundled_font::find(family, style)?;
        let path = materialized_bundled_font(&asset)?;

        let path_str = path.to_string_lossy().into_owned();
        let path_wide: Vec<u16> = path_str.encode_utf16().chain(std::iter::once(0)).collect();

        unsafe {
            let font_file = factory
                .CreateFontFileReference(PCWSTR(path_wide.as_ptr()), None)
                .ok()?;
            let face = factory
                .CreateFontFace(
                    DWRITE_FONT_FACE_TYPE_TRUETYPE,
                    &[Some(font_file)],
                    0,
                    DWRITE_FONT_SIMULATIONS_NONE,
                )
                .ok()?;
            Some(face)
        }
    }

    /// Compute cell metrics from the font face design metrics.
    fn compute_cell_metrics(font_face: &IDWriteFontFace, size_px: f32) -> CellMetrics {
        let mut metrics = DWRITE_FONT_METRICS::default();
        unsafe { font_face.GetMetrics(&raw mut metrics) };

        let em = f32::from(metrics.designUnitsPerEm);
        let scale = size_px / em;

        let ascent = f32::from(metrics.ascent) * scale;
        let descent = f32::from(metrics.descent) * scale;
        let line_gap = f32::from(metrics.lineGap) * scale;

        let cell_width = Self::measure_advance(font_face, size_px, 'M');
        let (cell_height, baseline) = directwrite_vertical_metrics(ascent, descent, line_gap);

        eprintln!(
            "[muxdock-render] metrics: size={size_px} ascent={ascent} descent={descent} lineGap={line_gap} cell={cell_width}x{cell_height}",
        );

        CellMetrics {
            width: cell_width,
            height: cell_height,
            baseline,
        }
    }

    /// Measure the advance width of a character.
    fn measure_advance(font_face: &IDWriteFontFace, size_px: f32, ch: char) -> f32 {
        let code_point = ch as u32;
        let mut glyph_index = 0u16;

        unsafe {
            let _ = font_face.GetGlyphIndices(&raw const code_point, 1, &raw mut glyph_index);
        }

        if glyph_index == 0 {
            // Fallback: assume 60% of size as a rough cell width.
            return size_px * 0.6;
        }

        let mut metrics = DWRITE_FONT_METRICS::default();
        unsafe { font_face.GetMetrics(&raw mut metrics) };

        let em = f32::from(metrics.designUnitsPerEm);
        let scale = size_px / em;

        let mut glyph_metrics = [DWRITE_GLYPH_METRICS::default()];
        unsafe {
            let _ = font_face.GetDesignGlyphMetrics(
                &raw const glyph_index,
                1,
                glyph_metrics.as_mut_ptr(),
                false,
            );
        }

        let advance = glyph_metrics[0].advanceWidth;
        (advance as f32) * scale
    }

    /// Horizontal ink extent of a glyph, in pixels relative to the pen origin
    /// (x = 0). Returns `(ink_left, ink_right)`: `ink_left` is the left side
    /// bearing (negative ⇒ ink overhangs left of the pen); `ink_right` is the
    /// right edge of the ink (`advanceWidth - rightSideBearing`). Used to size
    /// the render canvas so a glyph whose ink is wider than its terminal cell
    /// span (e.g. ⚠ U+26A0 in a fallback font, laid out as one cell but drawn
    /// ~two cells wide) is not clipped before the ink-box scan. On any failure
    /// returns a conservative `(0, size_px * 2.0)` so the caller still gets a
    /// generous canvas.
    fn glyph_h_extent_px(face: &IDWriteFontFace, glyph_id: u16, size_px: f32) -> (f32, f32) {
        if glyph_id == 0 {
            return (0.0, size_px * 2.0);
        }
        let mut fm = DWRITE_FONT_METRICS::default();
        unsafe { face.GetMetrics(&raw mut fm) };
        let em = f32::from(fm.designUnitsPerEm);
        if em <= 0.0 {
            return (0.0, size_px * 2.0);
        }
        let scale = size_px / em;
        let mut gm = [DWRITE_GLYPH_METRICS::default()];
        let hr =
            unsafe { face.GetDesignGlyphMetrics(&raw const glyph_id, 1, gm.as_mut_ptr(), false) };
        if hr.is_err() {
            return (0.0, size_px * 2.0);
        }
        let g = gm[0];
        let left = g.leftSideBearing as f32 * scale;
        let right = (g.advanceWidth as i32 - g.rightSideBearing) as f32 * scale;
        (left, right)
    }

    /// Map a character to its glyph index on the regular primary face.
    fn char_to_glyph(&self, ch: char) -> u16 {
        Self::char_to_glyph_on_face(&self.primary_faces[0].face, ch)
    }

    /// Map a character to its glyph index on a specific font face.
    fn char_to_glyph_on_face(face: &IDWriteFontFace, ch: char) -> u16 {
        let code_point = ch as u32;
        let mut glyph_index = 0u16;

        unsafe {
            let _ = face.GetGlyphIndices(&raw const code_point, 1, &raw mut glyph_index);
        }

        glyph_index
    }

    /// Whether a glyph draws anything. Some fonts map a character to an
    /// empty glyph; the registry then looks further. When the metrics can't
    /// be read the glyph counts as drawn, which is the old behaviour.
    fn face_glyph_has_ink(face: &IDWriteFontFace, glyph_id: u16) -> bool {
        if glyph_id == 0 {
            return false;
        }
        let mut gm = [DWRITE_GLYPH_METRICS::default()];
        let read =
            unsafe { face.GetDesignGlyphMetrics(&raw const glyph_id, 1, gm.as_mut_ptr(), false) };
        if read.is_err() {
            return true;
        }
        let g = gm[0];
        let ink_w = i64::from(g.advanceWidth)
            - i64::from(g.leftSideBearing)
            - i64::from(g.rightSideBearing);
        let ink_h = i64::from(g.advanceHeight)
            - i64::from(g.topSideBearing)
            - i64::from(g.bottomSideBearing);
        ink_w > 0 && ink_h > 0
    }

    /// An installed font that draws `ch`: the families in
    /// [`SYSTEM_FALLBACK_FIRST`] first, then every family. `None` when no
    /// installed font has a glyph with ink for it.
    fn find_system_face(&self, ch: char) -> Option<(IDWriteFontFace, String)> {
        let mut collection: Option<IDWriteFontCollection> = None;
        unsafe {
            self.factory
                .GetSystemFontCollection(&raw mut collection, false)
                .ok()?;
        }
        let collection = collection?;
        let count = unsafe { collection.GetFontFamilyCount() };
        let mut order: Vec<(u32, String)> = Vec::new();
        for name in SYSTEM_FALLBACK_FIRST {
            let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
            let mut index = 0u32;
            let mut exists = BOOL::default();
            let found = unsafe {
                collection.FindFamilyName(PCWSTR(wide.as_ptr()), &raw mut index, &raw mut exists)
            };
            if found.is_ok() && exists.as_bool() {
                order.push((index, name.to_owned()));
            }
        }
        let first: Vec<u32> = order.iter().map(|(index, _)| *index).collect();
        order.extend(
            (0..count)
                .filter(|index| !first.contains(index))
                .map(|index| (index, format!("system family #{index}"))),
        );
        let code_point = ch as u32;
        order.into_iter().find_map(|(index, name)| {
            let family = unsafe { collection.GetFontFamily(index) }.ok()?;
            let font = unsafe {
                family.GetFirstMatchingFont(
                    DWRITE_FONT_WEIGHT_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    DWRITE_FONT_STYLE_NORMAL,
                )
            }
            .ok()?;
            if !unsafe { font.HasCharacter(code_point) }.ok()?.as_bool() {
                return None;
            }
            let face = unsafe { font.CreateFontFace() }.ok()?;
            let glyph = Self::char_to_glyph_on_face(&face, ch);
            Self::face_glyph_has_ink(&face, glyph).then_some((face, name))
        })
    }

    /// Get a font face by id + style. 0 = styled primary, 1..N = fallback
    /// (fallbacks ignore style: terminal CJK is usually one weight anyway).
    fn get_face(&self, font_face_id: u16, style: GlyphStyle) -> Option<&IDWriteFontFace> {
        if font_face_id == 0 {
            Some(&self.primary_faces[style_index(style)].face)
        } else {
            self.fallback_faces.get((font_face_id - 1) as usize)
        }
    }

    /// Render a glyph from a specific font face + style.
    fn render_glyph_from_face(
        &self,
        glyph_id: u16,
        font_face_id: u16,
        style: GlyphStyle,
        size_px: f32,
        cell_span: u8,
    ) -> Option<RasterizedGlyph> {
        let face = self.get_face(font_face_id, style)?;
        self.render_glyph_with_face(face, glyph_id, size_px, cell_span)
    }

    /// Render a glyph to a tight BGRA bitmap cropped to the glyph's real ink
    /// bounds, with bearings describing where that ink box sits relative to the
    /// pen origin + baseline. Glyph ink may overhang the logical cell box
    /// (italic tails, swashes, symbol side bearings); the caller positions the
    /// bitmap via `bearing_x`/`bearing_y`. `cell_span` still sizes the render
    /// canvas (a 2-cell CJK glyph needs a 2-cell-wide canvas so its ink is not
    /// clipped) but no longer downsamples.
    fn render_glyph_with_face(
        &self,
        face: &IDWriteFontFace,
        glyph_id: u16,
        size_px: f32,
        cell_span: u8,
    ) -> Option<RasterizedGlyph> {
        let scale = size_px / self.size_px;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let cell_w_px = (self.cell_metrics.width * scale).ceil() as u32;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let cell_h_px = (self.cell_metrics.height * scale).ceil() as u32;

        if cell_w_px == 0 || cell_h_px == 0 {
            return None;
        }

        // cell_span is the terminal layout width (1 or 2 cells). But a glyph's
        // actual INK can be wider than its cell span — e.g. ⚠ (U+26A0) is laid
        // out as one cell yet its fallback glyph draws ~two cells wide. The
        // baseline canvas (cell_span wide + pad) clips that ink off the right
        // before the ink-box scan runs, so the atlas bitmap is born truncated.
        // We measure the glyph's real horizontal ink extent and widen the
        // canvas to the RIGHT to cover it. Crucially we leave `pad`, `bmp_h`,
        // the pen position and all vertical math UNTOUCHED — only the right edge
        // grows — so glyph bearings are byte-identical to the cell-only path for
        // every glyph that already fit (only newly-unclipped ink changes). The
        // canvas is a transient GDI bitmap and the scan crops to actual ink, so
        // a wider canvas only costs scratch memory, never atlas space.
        let span = if cell_span >= 2 { 2 } else { 1 };
        let cell_render_w = cell_w_px * span;

        // Pad is unchanged from the original cell-only path. (Enlarging it would
        // shift bearing_y when size_px != self.size_px, since the glyph origin
        // scales with SetPixelsPerDip — keep it fixed.)
        let pad = RENDER_PAD.max(cell_w_px / 2);

        // Right-of-pen extent must cover both the cell span and the glyph's real
        // ink (ink_right is the ink's right edge relative to the pen at x=0, in
        // the same size_px-pixel units as cell_w_px). max() guarantees the
        // canvas never shrinks below the original for glyphs that already fit.
        let (_ink_left, ink_right) = Self::glyph_h_extent_px(face, glyph_id, size_px);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let ink_right_px = ink_right.max(0.0).ceil() as u32;
        let right_extent = (cell_render_w + pad).max(ink_right_px + RENDER_PAD);
        let bmp_w = pad + right_extent;
        let bmp_h = cell_h_px + pad * 2;

        if bmp_w == 0 || bmp_h == 0 {
            return None;
        }

        let render_target: IDWriteBitmapRenderTarget = unsafe {
            self.gdi_interop
                .CreateBitmapRenderTarget(None, bmp_w, bmp_h)
                .ok()?
        };
        unsafe {
            render_target.SetPixelsPerDip(scale).ok()?;
        }

        let hdc = unsafe { render_target.GetMemoryDC() };

        // Clear to black.
        unsafe {
            let rect = RECT {
                left: 0,
                top: 0,
                right: bmp_w as i32,
                bottom: bmp_h as i32,
            };
            let brush = windows::Win32::Graphics::Gdi::CreateSolidBrush(COLORREF(0));
            FillRect(hdc, &raw const rect, brush);
            let _ = windows::Win32::Graphics::Gdi::DeleteObject(brush.into());
        }

        let advance = self.cell_metrics.width * scale * span as f32;
        let advances = [advance];
        let offsets = [DWRITE_GLYPH_OFFSET::default()];
        let glyph_indices = [glyph_id];

        let glyph_run = DWRITE_GLYPH_RUN {
            fontFace: ManuallyDrop::new(Some(face.clone())),
            fontEmSize: size_px,
            glyphCount: 1,
            glyphIndices: glyph_indices.as_ptr(),
            glyphAdvances: advances.as_ptr(),
            glyphOffsets: offsets.as_ptr(),
            isSideways: BOOL(0),
            bidiLevel: 0,
        };

        let baseline_y = self.cell_metrics.baseline * scale;

        // Draw white on black. The pen origin sits at buffer coords
        // (pad, baseline_y + pad): pad horizontally, baseline-relative
        // vertically. We scan the rendered pixels below for the tight ink box.
        let color = COLORREF(0x00FF_FFFF);
        unsafe {
            let _ = render_target.DrawGlyphRun(
                pad as f32,
                baseline_y + pad as f32,
                DWRITE_MEASURING_MODE_NATURAL,
                &raw const glyph_run,
                &self.rendering_params,
                color,
                None,
            );
        }

        let bitmap_data = Self::extract_bitmap(hdc, bmp_w, bmp_h)?;
        // GetDIBits hands us BGRA bytes already; the GPU atlas stores BGRA8 too.
        // Scan for the tight ink box and crop to it; None ⇒ no ink (e.g. space).
        let ink = Self::crop_to_ink(&bitmap_data, bmp_w, bmp_h)?;

        // Bearings relative to the pen origin, which sits at buffer coords
        // (pad, baseline_y + pad):
        //   bearing_x = ink-left minus pen-x (negative ⇒ left overhang).
        //   bearing_y = baseline UP to ink-top (positive ⇒ ink above baseline,
        //     since ink-top min_y < baseline_y + pad).
        let bearing_x = ink.min_x as i32 - pad as i32;
        #[allow(clippy::cast_possible_truncation)]
        let bearing_y_f = (baseline_y + pad as f32) - ink.min_y as f32;
        let bearing_y = bearing_y_f.round() as i32;

        // ink_w/ink_h fit u16 and bearings fit i16 for any sane glyph; clamp
        // defensively rather than panic if a pathological font blows the range.
        Some(RasterizedGlyph {
            bitmap: ink.bitmap,
            width: u16::try_from(ink.width).unwrap_or(u16::MAX),
            height: u16::try_from(ink.height).unwrap_or(u16::MAX),
            bearing_x: i16::try_from(bearing_x).unwrap_or(0),
            bearing_y: i16::try_from(bearing_y).unwrap_or(0),
            advance,
        })
    }

    /// Scan a white-on-black BGRA buffer for the tight bounding box of non-zero
    /// coverage and crop to it. Returns `None` if the buffer is fully blank
    /// (no ink — for example U+0020 space). A pixel is "ink" if any of its
    /// B/G/R bytes is non-zero.
    fn crop_to_ink(bitmap_data: &[u8], bmp_w: u32, bmp_h: u32) -> Option<InkBox> {
        let stride = bmp_w as usize * BYTES_PER_PIXEL;
        let mut min_x = bmp_w;
        let mut min_y = bmp_h;
        let mut max_x = 0u32;
        let mut max_y = 0u32;
        let mut found = false;
        for y in 0..bmp_h {
            let row_start = y as usize * stride;
            for x in 0..bmp_w {
                let px = row_start + x as usize * BYTES_PER_PIXEL;
                // BGRA: alpha (byte 3) is left untouched by GDI here, so test
                // the color channels only.
                if bitmap_data[px] != 0 || bitmap_data[px + 1] != 0 || bitmap_data[px + 2] != 0 {
                    found = true;
                    min_x = min_x.min(x);
                    min_y = min_y.min(y);
                    max_x = max_x.max(x);
                    max_y = max_y.max(y);
                }
            }
        }

        if !found {
            return None;
        }

        // Crop to the tight ink box (inclusive max).
        let width = (max_x - min_x + 1) as usize;
        let height = (max_y - min_y + 1) as usize;
        let row_bytes = width * BYTES_PER_PIXEL;
        let mut bitmap = Vec::with_capacity(row_bytes * height);
        for y in min_y..=max_y {
            let row_start = y as usize * stride + min_x as usize * BYTES_PER_PIXEL;
            bitmap.extend_from_slice(&bitmap_data[row_start..row_start + row_bytes]);
        }

        Some(InkBox {
            bitmap,
            min_x,
            min_y,
            width,
            height,
        })
    }

    /// Extract BGRA pixel data from the render target's GDI bitmap.
    fn extract_bitmap(
        hdc: windows::Win32::Graphics::Gdi::HDC,
        width: u32,
        height: u32,
    ) -> Option<Vec<u8>> {
        // Get the current bitmap from the DC.
        let hbitmap = unsafe {
            let obj = windows::Win32::Graphics::Gdi::GetCurrentObject(hdc, OBJ_BITMAP);
            windows::Win32::Graphics::Gdi::HBITMAP(obj.0)
        };

        let mut bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: u32::try_from(std::mem::size_of::<BITMAPINFOHEADER>()).ok()?,
                biWidth: width as i32,
                biHeight: -(height as i32), // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                biSizeImage: 0,
                biXPelsPerMeter: 0,
                biYPelsPerMeter: 0,
                biClrUsed: 0,
                biClrImportant: 0,
            },
            bmiColors: [RGBQUAD::default()],
        };

        let buf_size = (width * height * 4) as usize;
        let mut buffer = vec![0u8; buf_size];

        // Create a compatible DC for GetDIBits.
        let compat_dc = unsafe { CreateCompatibleDC(Some(hdc)) };

        let old_obj = unsafe { SelectObject(compat_dc, hbitmap.into()) };

        let result = unsafe {
            GetDIBits(
                compat_dc,
                hbitmap,
                0,
                height,
                Some(buffer.as_mut_ptr().cast()),
                &raw mut bmi,
                DIB_RGB_COLORS,
            )
        };

        unsafe {
            SelectObject(compat_dc, old_obj);
            let _ = DeleteDC(compat_dc);
        }

        if result == 0 {
            return None;
        }

        Some(buffer)
    }
}

impl GlyphRasterizer for DWriteRasterizer {
    fn rasterize(
        &mut self,
        glyph_id: u16,
        font_face_id: u16,
        size_px: f32,
    ) -> Option<RasterizedGlyph> {
        self.render_glyph_from_face(glyph_id, font_face_id, GlyphStyle::Regular, size_px, 1)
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
        self.render_glyph_from_face(glyph_id, font_face_id, style, size_px, 1)
    }

    fn rasterize_styled_for_cell_span(
        &mut self,
        glyph_id: u16,
        font_face_id: u16,
        style: GlyphStyle,
        size_px: f32,
        cell_span: u8,
    ) -> Option<RasterizedGlyph> {
        self.render_glyph_from_face(glyph_id, font_face_id, style, size_px, cell_span)
    }

    fn rasterize_char_styled(
        &mut self,
        ch: char,
        font_face_id: u16,
        style: GlyphStyle,
        size_px: f32,
    ) -> Option<(u16, RasterizedGlyph)> {
        let face = self.get_face(font_face_id, style)?;
        let glyph_id = Self::char_to_glyph_on_face(face, ch);
        if glyph_id == 0 {
            return None;
        }
        let glyph = self.render_glyph_from_face(glyph_id, font_face_id, style, size_px, 1)?;
        Some((glyph_id, glyph))
    }

    fn glyph_id_for_char(
        &mut self,
        ch: char,
        font_face_id: u16,
        style: GlyphStyle,
        _size_px: f32,
    ) -> Option<u16> {
        // Fast path: GetGlyphIndices only, no raster. Used by the per-cell
        // atlas-lookup loop in build_primitive — calling rasterize_char_styled
        // every frame would re-raster every visible cell even on cache hit
        // (the bitmap was discarded as `_rasterized`).
        let face = self.get_face(font_face_id, style)?;
        let glyph_id = Self::char_to_glyph_on_face(face, ch);
        if glyph_id == 0 { None } else { Some(glyph_id) }
    }

    fn glyph_has_ink(&mut self, glyph_id: u16, font_face_id: u16, style: GlyphStyle) -> bool {
        self.get_face(font_face_id, style)
            .is_none_or(|face| Self::face_glyph_has_ink(face, glyph_id))
    }

    fn add_system_fallback_for(&mut self, ch: char) -> Option<u16> {
        if self.system_misses.contains(&ch) || self.fallback_faces.len() + 1 >= MAX_FACES {
            return None;
        }
        let Some((face, name)) = self.find_system_face(ch) else {
            self.system_misses.insert(ch);
            return None;
        };
        self.fallback_faces.push(face);
        let face_id = u16::try_from(self.fallback_faces.len()).ok()?;
        eprintln!(
            "[muxdock-render] no configured font draws U+{:04X}; using {name:?} as face {face_id}",
            ch as u32
        );
        Some(face_id)
    }

    fn cell_metrics(&self, size_px: f32) -> CellMetrics {
        if (size_px - self.size_px).abs() < f32::EPSILON {
            return self.cell_metrics;
        }
        Self::compute_cell_metrics(&self.primary_faces[0].face, size_px)
    }
}

impl TextShaper for DWriteRasterizer {
    fn shape_run(&mut self, text: &[char], font_face_id: u16, size_px: f32) -> ShapedRun {
        if text.is_empty() {
            return ShapedRun {
                glyphs: Vec::new(),
                start_col: 0,
            };
        }

        // Try DirectWrite shaping; fall back to identity on failure.
        self.shape_run_dwrite(text, font_face_id, size_px)
            .unwrap_or_else(|| self.fallback_shape(text, font_face_id))
    }
}

impl DWriteRasterizer {
    fn shape_run_dwrite(
        &self,
        text: &[char],
        font_face_id: u16,
        size_px: f32,
    ) -> Option<ShapedRun> {
        unsafe {
            let analyzer: IDWriteTextAnalyzer = self.factory.CreateTextAnalyzer().ok()?;

            let text_u16: Vec<u16> = text
                .iter()
                .flat_map(|c| {
                    let mut buf = [0u16; 2];
                    let encoded = c.encode_utf16(&mut buf);
                    encoded.to_vec()
                })
                .collect();
            let text_len = text_u16.len() as u32;

            let max_glyphs = (text_len * 3 / 2 + 16) as usize;
            let mut cluster_map = vec![0u16; text_len as usize];
            let mut text_props = vec![DWRITE_SHAPING_TEXT_PROPERTIES::default(); text_len as usize];
            let mut glyph_indices = vec![0u16; max_glyphs];
            let mut glyph_props = vec![DWRITE_SHAPING_GLYPH_PROPERTIES::default(); max_glyphs];
            let mut actual_glyph_count = 0u32;

            let script_analysis = DWRITE_SCRIPT_ANALYSIS {
                script: 0,
                shapes: DWRITE_SCRIPT_SHAPES_DEFAULT,
            };

            analyzer
                .GetGlyphs(
                    PCWSTR(text_u16.as_ptr()),
                    text_len,
                    &self.primary_faces[0].face,
                    false,
                    false,
                    &raw const script_analysis,
                    PCWSTR::null(),
                    None,
                    None,
                    None,
                    0,
                    max_glyphs as u32,
                    cluster_map.as_mut_ptr(),
                    text_props.as_mut_ptr(),
                    glyph_indices.as_mut_ptr(),
                    glyph_props.as_mut_ptr(),
                    &raw mut actual_glyph_count,
                )
                .ok()?;

            let glyph_count = actual_glyph_count as usize;
            let mut advances = vec![0f32; glyph_count];
            let mut offsets = vec![DWRITE_GLYPH_OFFSET::default(); glyph_count];

            analyzer
                .GetGlyphPlacements(
                    PCWSTR(text_u16.as_ptr()),
                    cluster_map.as_ptr(),
                    text_props.as_mut_ptr(),
                    text_len,
                    glyph_indices.as_ptr(),
                    glyph_props.as_ptr(),
                    glyph_count as u32,
                    &self.primary_faces[0].face,
                    size_px,
                    false,
                    false,
                    &raw const script_analysis,
                    PCWSTR::null(),
                    None,
                    None,
                    0,
                    advances.as_mut_ptr(),
                    offsets.as_mut_ptr(),
                )
                .ok()?;

            // Build ShapedRun: map glyphs back to source characters.
            let mut glyphs = Vec::with_capacity(glyph_count);

            for i in 0..glyph_count {
                // Find how many UTF-16 units map to this glyph cluster.
                let cluster_start = cluster_map
                    .iter()
                    .position(|&c| c as usize == i)
                    .unwrap_or(0);
                let cluster_end = cluster_map
                    .iter()
                    .rposition(|&c| c as usize == i)
                    .map_or(cluster_start + 1, |p| p + 1);

                // Convert UTF-16 span back to char span.
                // For BMP characters (most terminal content), 1 UTF-16 unit = 1 char.
                let char_span = (cluster_end - cluster_start).max(1) as u8;

                glyphs.push(ShapedGlyph {
                    glyph_id: glyph_indices[i],
                    font_face_id,
                    cluster: cluster_start as u16,
                    cell_span: char_span,
                    advance: advances[i],
                    x_offset: offsets[i].advanceOffset,
                    y_offset: offsets[i].ascenderOffset,
                });
            }

            Some(ShapedRun {
                glyphs,
                start_col: 0,
            })
        }
    }

    fn fallback_shape(&self, text: &[char], font_face_id: u16) -> ShapedRun {
        let glyphs = text
            .iter()
            .enumerate()
            .map(|(i, &ch)| {
                let glyph_id = self.char_to_glyph(ch);
                ShapedGlyph {
                    glyph_id,
                    font_face_id,
                    cluster: i as u16,
                    cell_span: 1,
                    advance: self.cell_metrics.width,
                    x_offset: 0.0,
                    y_offset: 0.0,
                }
            })
            .collect();
        ShapedRun {
            glyphs,
            start_col: 0,
        }
    }
}

fn directwrite_vertical_metrics(ascent: f32, descent: f32, line_gap: f32) -> (f32, f32) {
    (ascent + descent + line_gap, ascent)
}

/// Materialize an embedded TTF once per process and reuse its path.
///
/// DirectWrite's file loader keeps the referenced file open without write
/// sharing, so rewriting it for every rasterizer raced any construction on
/// another thread: `std::fs::write` hit a sharing violation, the bundled
/// lookup returned `None`, and `DWriteRasterizer::new` lost its primary face.
fn materialized_bundled_font(asset: &bundled_font::BundledFont) -> Option<PathBuf> {
    static FILES: Mutex<BTreeMap<&'static str, PathBuf>> = Mutex::new(BTreeMap::new());
    let mut files = FILES.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(path) = files.get(asset.filename) {
        return Some(path.clone());
    }
    let dir = std::env::temp_dir().join(format!("muxdock-fonts-{}", std::process::id()));
    std::fs::create_dir_all(&dir).ok()?;
    let path = dir.join(asset.filename);
    std::fs::write(&path, asset.bytes).ok()?;
    files.insert(asset.filename, path.clone());
    drop(files);
    Some(path)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn directwrite_cell_height_keeps_the_fonts_natural_metrics() {
        let (height, baseline) = directwrite_vertical_metrics(15.0, 4.0, 1.0);
        assert!((height - 20.0).abs() < f32::EPSILON);
        assert!((baseline - 15.0).abs() < f32::EPSILON);
    }

    /// A machine whose fallback list lacks the symbol fonts. Before the
    /// system search, Claude Code's prompt `❯`, mode line `⏵⏵` and tool
    /// output `⎿` resolved to nothing and were drawn as blanks (T8,
    /// reported 2026-11-28 on two laptops).
    #[test]
    fn symbols_missing_from_the_configured_fonts_come_from_installed_fonts() {
        let cfg = crate::FontConfig {
            family: "Consolas".to_owned(),
            size_pt: 14.0,
            fallback: vec!["Microsoft YaHei".to_owned(), "Segoe UI Emoji".to_owned()],
            bold_family: None,
            italic_family: None,
        };
        let rasterizer = crate::DWriteRasterizer::new(&cfg, 1.5).unwrap();
        let configured = 1 + rasterizer.fallback_count();
        let size_px = cfg.size_px(1.5);
        let mut registry = crate::FontFaceRegistry::with_fallback_count(
            Box::new(rasterizer),
            size_px,
            configured - 1,
        );
        for ch in ['❯', '⏵', '⎿'] {
            let resolved = registry.resolve_char_styled(ch, crate::GlyphStyle::Regular);
            assert!(resolved.is_some(), "{ch} resolves");
            let (glyph_id, face) = resolved.unwrap();
            assert!(face >= configured, "{ch} comes from an added face");
            let glyph = registry
                .rasterize_styled_for_cell_span(glyph_id, face, crate::GlyphStyle::Regular, 1)
                .unwrap();
            let ink = glyph
                .bitmap
                .chunks(4)
                .filter(|px| px[..3].iter().any(|&c| c > 0))
                .count();
            assert!(ink > 20, "{ch} draws ink ({ink} px)");
        }
        let (_, face) = registry
            .resolve_char_styled('a', crate::GlyphStyle::Regular)
            .unwrap();
        assert_eq!(face, 0, "the primary still draws what it has");
    }

    #[test]
    fn empty_glyphs_have_no_ink() {
        let cfg = crate::FontConfig::default();
        let mut r = crate::DWriteRasterizer::new(&cfg, 1.0).unwrap();
        let space = r
            .glyph_id_for_char(' ', 0, crate::GlyphStyle::Regular, 14.0)
            .unwrap();
        let prompt = r
            .glyph_id_for_char('❯', 0, crate::GlyphStyle::Regular, 14.0)
            .unwrap();
        assert!(!r.glyph_has_ink(space, 0, crate::GlyphStyle::Regular));
        assert!(r.glyph_has_ink(prompt, 0, crate::GlyphStyle::Regular));
    }

    #[test]
    fn concurrent_construction_keeps_the_bundled_primary_face() {
        // Rasterizers built on several threads at once share one materialized
        // copy of each bundled TTF; before that, every construction rewrote the
        // file DirectWrite was already holding open and lost the primary face.
        let cfg = crate::FontConfig::default();
        let workers: Vec<_> = (0..8)
            .map(|_| {
                let cfg = cfg.clone();
                std::thread::spawn(move || {
                    (0..4).all(|_| crate::DWriteRasterizer::new(&cfg, 1.0).is_some())
                })
            })
            .collect();
        for worker in workers {
            assert!(
                worker.join().unwrap(),
                "DWriteRasterizer::new returned None during concurrent construction"
            );
        }
    }

    #[test]
    fn glyph_reports_real_ink_bounds_not_cell_box() {
        let cfg = crate::FontConfig::default();
        let mut r = crate::DWriteRasterizer::new(&cfg, 1.0).unwrap();
        // 'W' has ink; its tight box should be smaller than the full cell in at
        // least one dimension, and bearing_y should be a positive ascent.
        let (_g, glyph) = r
            .rasterize_char_styled('W', 0, crate::GlyphStyle::Regular, 32.0)
            .unwrap();
        assert!(glyph.width > 0 && glyph.height > 0);
        assert!(glyph.bearing_y > 0, "ink top should sit above the baseline");
        // The bitmap is now tight to the ink: its byte length matches width*height*4.
        assert_eq!(
            glyph.bitmap.len(),
            glyph.width as usize * glyph.height as usize * 4
        );
    }

    #[test]
    fn blank_glyph_returns_none() {
        let cfg = crate::FontConfig::default();
        let mut r = crate::DWriteRasterizer::new(&cfg, 1.0).unwrap();
        // U+0020 space: no ink ⇒ None (caller paints background only).
        let space_gid = {
            // rasterize_char_styled returns None for glyph_id 0; space usually has a
            // real (blank) glyph id, so rasterize it directly via the trait:
            r.rasterize_char_styled(' ', 0, crate::GlyphStyle::Regular, 32.0)
        };
        assert!(
            space_gid.is_none(),
            "blank glyph (space) must rasterize to None"
        );
    }

    #[test]
    fn wide_glyph_keeps_full_width_no_downsample() {
        // A CJK glyph rendered for cell_span=2 must keep its true (wide) ink
        // bitmap — the old code downsampled a 2-cell render into a 1-cell slot.
        // Compare span=2 vs span=1 ink width for the same glyph: span=2 must be
        // meaningfully wider (a full-width ideograph fills ~2 cells of ink).
        let cfg = crate::FontConfig::default();
        let mut r = crate::DWriteRasterizer::new(&cfg, 1.0).unwrap();
        let face = r.get_face(0, crate::GlyphStyle::Regular).unwrap();
        let gid = crate::DWriteRasterizer::char_to_glyph_on_face(face, '中');
        if gid == 0 {
            // The primary font lacks a CJK glyph in this environment; skip rather
            // than assert on a missing glyph (fallback faces aren't span-tested here).
            return;
        }
        let narrow = r
            .rasterize_styled_for_cell_span(gid, 0, crate::GlyphStyle::Regular, 32.0, 1)
            .unwrap();
        let wide = r
            .rasterize_styled_for_cell_span(gid, 0, crate::GlyphStyle::Regular, 32.0, 2)
            .unwrap();
        // Tight-bitmap invariant holds for wide glyphs too.
        assert_eq!(
            wide.bitmap.len(),
            wide.width as usize * wide.height as usize * 4
        );
        // span=2 canvas does not clip the ideograph's ink to one cell.
        assert!(
            wide.width >= narrow.width,
            "span=2 ink width ({}) should be >= span=1 ({}) — no downsample",
            wide.width,
            narrow.width
        );
    }

    #[test]
    fn wide_ink_in_one_cell_glyph_is_not_clipped() {
        // ⚠ (U+26A0) is laid out as ONE cell (cell_width=1, see unicode_width)
        // but its glyph in a symbol font can draw much wider than a cell. The
        // render canvas must be sized from the glyph's real ink extent, not the
        // cell span, or the right side is clipped before the ink scan (the
        // regression this test guards). We measure the glyph's true horizontal
        // ink extent and assert the rasterized bitmap width covers it — i.e. the
        // canvas was wide enough and nothing was truncated. Skips gracefully if
        // ⚠ has no glyph / no ink in this environment.
        let cfg = crate::FontConfig::default();
        let r = crate::DWriteRasterizer::new(&cfg, 1.0).unwrap();
        // Resolve ⚠ on the primary face; if absent there, skip (the registry
        // fallback path used in production isn't reconstructable from here).
        let face = r.get_face(0, crate::GlyphStyle::Regular).unwrap();
        let gid = crate::DWriteRasterizer::char_to_glyph_on_face(face, '\u{26A0}');
        if gid == 0 {
            return;
        }
        let (ink_left, ink_right) = DWriteRasterizer::glyph_h_extent_px(face, gid, 32.0);
        let measured_w = (ink_right - ink_left).max(0.0);
        let Some(glyph) = r.render_glyph_with_face(face, gid, 32.0, 1) else {
            return; // glyph present but no ink
        };
        // Tight-bitmap invariant.
        assert_eq!(
            glyph.bitmap.len(),
            glyph.width as usize * glyph.height as usize * 4
        );
        // The rasterized ink width must cover the measured horizontal extent
        // (within 2px of GDI rounding). If the canvas had clipped the right
        // side, glyph.width would fall well short of measured_w.
        #[allow(clippy::cast_precision_loss)]
        let rasterized_w = f32::from(glyph.width);
        assert!(
            rasterized_w + 2.0 >= measured_w,
            "rasterized ink width {rasterized_w} clipped below measured extent {measured_w}"
        );
    }
}
