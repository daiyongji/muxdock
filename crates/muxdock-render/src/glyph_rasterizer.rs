//! Platform-independent glyph rasterization trait and types.

/// Extra leading used by the macOS CoreText visual calibration.
#[cfg(target_os = "macos")]
pub(crate) const MACOS_TERMINAL_LINE_HEIGHT_MULTIPLIER: f32 = 1.12;

/// Stylistic variant requested for a glyph. Maps onto the four
/// standard regular/bold/italic/bold-italic combinations that DirectWrite
/// (and equivalents) expose.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Default)]
pub enum GlyphStyle {
    #[default]
    Regular,
    Bold,
    Italic,
    BoldItalic,
}

impl GlyphStyle {
    #[must_use]
    pub fn from_flags(bold: bool, italic: bool) -> Self {
        match (bold, italic) {
            (false, false) => Self::Regular,
            (true, false) => Self::Bold,
            (false, true) => Self::Italic,
            (true, true) => Self::BoldItalic,
        }
    }
}

/// A rasterized glyph bitmap with positioning metadata.
#[derive(Debug, Clone)]
pub struct RasterizedGlyph {
    /// BGRA8 bitmap data (4 bytes per pixel). Each channel carries
    /// per-subpixel ClearType coverage; the cell shader blends per
    /// channel against the cell's fg/bg.
    pub bitmap: Vec<u8>,
    /// Bitmap width in pixels.
    pub width: u16,
    /// Bitmap height in pixels.
    pub height: u16,
    /// Horizontal bearing (offset from pen position to left edge of bitmap).
    pub bearing_x: i16,
    /// Vertical bearing (offset from baseline to top edge of bitmap).
    pub bearing_y: i16,
    /// Horizontal advance width in pixels.
    pub advance: f32,
}

/// Cell metrics for a monospace font at a given size.
#[derive(Debug, Clone, Copy)]
pub struct CellMetrics {
    /// Cell width in pixels (advance of 'M').
    pub width: f32,
    /// Cell height in pixels (ascent + descent + line gap).
    pub height: f32,
    /// Distance from top of cell to baseline.
    pub baseline: f32,
}

/// Trait for platform-specific glyph rasterization backends.
pub trait GlyphRasterizer: Send {
    /// Rasterize a glyph by its font-specific glyph index.
    fn rasterize(
        &mut self,
        glyph_id: u16,
        font_face_id: u16,
        size_px: f32,
    ) -> Option<RasterizedGlyph>;

    /// Rasterize a glyph for the requested terminal cell span.
    ///
    /// Wide terminal cells are still packed into one atlas slot; backends
    /// that need to preserve wide glyph proportions can render at two-cell
    /// width and downsample before atlas insertion. The caller's screen cell
    /// width is authoritative.
    fn rasterize_for_cell_span(
        &mut self,
        glyph_id: u16,
        font_face_id: u16,
        size_px: f32,
        cell_span: u8,
    ) -> Option<RasterizedGlyph> {
        let _ = cell_span;
        self.rasterize(glyph_id, font_face_id, size_px)
    }

    /// Rasterize a character (looks up glyph index internally).
    /// Returns the resolved glyph ID alongside the bitmap.
    fn rasterize_char(
        &mut self,
        ch: char,
        font_face_id: u16,
        size_px: f32,
    ) -> Option<(u16, RasterizedGlyph)>;

    /// Style-aware variant of [`Self::rasterize`]. Backends that can
    /// honour bold/italic override this; the default ignores style.
    fn rasterize_styled(
        &mut self,
        glyph_id: u16,
        font_face_id: u16,
        style: GlyphStyle,
        size_px: f32,
    ) -> Option<RasterizedGlyph> {
        let _ = style;
        self.rasterize(glyph_id, font_face_id, size_px)
    }

    /// Style-aware variant of [`Self::rasterize_for_cell_span`].
    fn rasterize_styled_for_cell_span(
        &mut self,
        glyph_id: u16,
        font_face_id: u16,
        style: GlyphStyle,
        size_px: f32,
        cell_span: u8,
    ) -> Option<RasterizedGlyph> {
        let _ = style;
        self.rasterize_for_cell_span(glyph_id, font_face_id, size_px, cell_span)
    }

    /// Style-aware variant of [`Self::rasterize_char`].
    fn rasterize_char_styled(
        &mut self,
        ch: char,
        font_face_id: u16,
        style: GlyphStyle,
        size_px: f32,
    ) -> Option<(u16, RasterizedGlyph)> {
        let _ = style;
        self.rasterize_char(ch, font_face_id, size_px)
    }

    /// Resolve a character to a glyph index on the given face WITHOUT
    /// rasterising. This is the fast path for the hot atlas-lookup loop
    /// — `terminal_shader::build_primitive` calls this once per visible
    /// cell every frame, then only invokes [`Self::rasterize_styled`]
    /// on atlas miss.
    ///
    /// Returns `None` if the face has no glyph for `ch` (caller should
    /// try the next fallback face). Returns `Some(0)` if the face exists
    /// but the glyph is the .notdef glyph — backends typically return
    /// `None` instead, but the contract permits both.
    ///
    /// Default implementation falls back to the eager `rasterize_char_styled`
    /// path; backends should override for performance.
    fn glyph_id_for_char(
        &mut self,
        ch: char,
        font_face_id: u16,
        style: GlyphStyle,
        size_px: f32,
    ) -> Option<u16> {
        self.rasterize_char_styled(ch, font_face_id, style, size_px)
            .map(|(id, _)| id)
    }

    /// Whether a resolved glyph draws anything. A face may map a character
    /// to an empty glyph; the registry then tries the next face. The
    /// default trusts the face.
    fn glyph_has_ink(&mut self, glyph_id: u16, font_face_id: u16, style: GlyphStyle) -> bool {
        let _ = (glyph_id, font_face_id, style);
        true
    }

    /// Load an installed font that draws `ch`, for when no configured face
    /// does, and return its new face id (one past the last). `None` when no
    /// installed font draws it. The default adds nothing.
    fn add_system_fallback_for(&mut self, ch: char) -> Option<u16> {
        let _ = ch;
        None
    }

    /// Get cell metrics for the given font size.
    fn cell_metrics(&self, size_px: f32) -> CellMetrics;
}
