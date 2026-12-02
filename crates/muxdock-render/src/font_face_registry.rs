//! Font face registry — maps font_face_id slots to rasterizer backends
//! and provides the primary interface for character → glyph resolution.
//!
//! Supports a primary font (font_face_id=0) plus an ordered fallback chain
//! (font_face_id=1..N). When the primary font lacks a glyph, fallback fonts
//! are tried in order.

use std::collections::HashMap;

use crate::glyph_rasterizer::{CellMetrics, GlyphRasterizer, GlyphStyle, RasterizedGlyph};

/// Central registry that owns the rasterizer and resolves characters to
/// (glyph_id, font_face_id, bitmap) triples suitable for atlas insertion.
pub struct FontFaceRegistry {
    rasterizer: Box<dyn GlyphRasterizer>,
    cell_metrics: CellMetrics,
    size_px: f32,
    /// Number of loaded font faces (1 = primary only, >1 = primary + fallbacks).
    face_count: u16,
    /// Draw U+005C procedurally because the selected primary face presents it
    /// as a yen sign (notably MS Gothic).
    force_ascii_backslash: bool,
    /// Cache successful and missing character-to-face resolutions independently
    /// of atlas contents. A missing glyph must not reopen every fallback on
    /// each repaint. Font configuration changes replace the whole registry.
    resolved_chars: HashMap<(char, GlyphStyle), Option<(u16, u16)>>,
}

impl FontFaceRegistry {
    /// Create a registry with a single primary font at the given pixel size.
    #[must_use]
    pub fn new(rasterizer: Box<dyn GlyphRasterizer>, size_px: f32) -> Self {
        let cell_metrics = rasterizer.cell_metrics(size_px);
        Self {
            rasterizer,
            cell_metrics,
            size_px,
            face_count: 1,
            force_ascii_backslash: false,
            resolved_chars: HashMap::new(),
        }
    }

    /// Create a registry with primary + fallback fonts.
    #[must_use]
    pub fn with_fallback_count(
        rasterizer: Box<dyn GlyphRasterizer>,
        size_px: f32,
        fallback_count: u16,
    ) -> Self {
        let cell_metrics = rasterizer.cell_metrics(size_px);
        Self {
            rasterizer,
            cell_metrics,
            size_px,
            face_count: 1 + fallback_count,
            force_ascii_backslash: false,
            resolved_chars: HashMap::new(),
        }
    }

    /// Configure whether U+005C should bypass the font's legacy yen glyph.
    #[must_use]
    pub fn with_ascii_backslash_override(mut self, enabled: bool) -> Self {
        self.force_ascii_backslash = enabled;
        self
    }

    /// Whether `ch` should use the synthetic ASCII backslash bitmap.
    #[must_use]
    pub fn uses_ascii_backslash_override(&self, ch: char) -> bool {
        self.force_ascii_backslash && ch == '\\'
    }

    /// Cell metrics for the primary font at the configured size.
    #[must_use]
    pub fn cell_metrics(&self) -> CellMetrics {
        self.cell_metrics
    }

    /// The pixel size this registry was configured with.
    #[must_use]
    pub fn size_px(&self) -> f32 {
        self.size_px
    }

    /// Total number of loaded font faces.
    #[must_use]
    pub fn face_count(&self) -> u16 {
        self.face_count
    }

    /// Rasterize a character, trying the primary font first, then each
    /// fallback in order. Returns `(glyph_id, font_face_id, bitmap)`.
    pub fn rasterize_char(&mut self, ch: char) -> Option<(u16, u16, RasterizedGlyph)> {
        self.rasterize_char_styled(ch, GlyphStyle::Regular)
    }

    /// Style-aware variant of [`Self::rasterize_char`]. Only the primary
    /// face honours `style`; fallback faces are rasterized as regular
    /// (terminal CJK / emoji glyphs do not have meaningful bold/italic).
    pub fn rasterize_char_styled(
        &mut self,
        ch: char,
        style: GlyphStyle,
    ) -> Option<(u16, u16, RasterizedGlyph)> {
        for face_id in 0..self.face_count {
            let face_style = if face_id == 0 {
                style
            } else {
                GlyphStyle::Regular
            };
            if let Some((glyph_id, glyph)) =
                self.rasterizer
                    .rasterize_char_styled(ch, face_id, face_style, self.size_px)
            {
                return Some((glyph_id, face_id, glyph));
            }
        }
        None
    }

    /// Resolve a character to `(glyph_id, font_face_id)` WITHOUT
    /// rasterising. Tries the primary face first (with `style`), then
    /// each fallback face (always Regular), then an installed font the
    /// rasterizer finds for it. A face whose glyph for a visible character
    /// is empty is passed over. Returns `None` if nothing draws `ch`.
    ///
    /// Before the system search, a machine whose fallback list lacked the
    /// symbol fonts drew Claude Code's `❯`, `⏵` and `⎿` as blanks.
    ///
    /// Hot-path replacement for `rasterize_char_styled` when the caller
    /// only needs the (glyph_id, face_id) pair to look up an atlas slot.
    /// Avoids per-cell DirectWrite raster on atlas-cache hits. Results,
    /// misses included, are cached per character and style.
    pub fn resolve_char_styled(&mut self, ch: char, style: GlyphStyle) -> Option<(u16, u16)> {
        if let Some(resolved) = self.resolved_chars.get(&(ch, style)).copied() {
            return resolved;
        }
        let needs_ink = !ch.is_whitespace() && !ch.is_control();
        for face_id in 0..self.face_count {
            let face_style = if face_id == 0 {
                style
            } else {
                GlyphStyle::Regular
            };
            if let Some(glyph_id) =
                self.rasterizer
                    .glyph_id_for_char(ch, face_id, face_style, self.size_px)
                && (!needs_ink || self.rasterizer.glyph_has_ink(glyph_id, face_id, face_style))
            {
                let resolved = (glyph_id, face_id);
                self.resolved_chars.insert((ch, style), Some(resolved));
                return Some(resolved);
            }
        }
        let system = needs_ink
            .then(|| self.rasterizer.add_system_fallback_for(ch))
            .flatten()
            .and_then(|face_id| {
                self.face_count = self.face_count.max(face_id.saturating_add(1));
                // The new face may draw characters cached as missing.
                self.resolved_chars.retain(|_, resolved| resolved.is_some());
                self.rasterizer
                    .glyph_id_for_char(ch, face_id, GlyphStyle::Regular, self.size_px)
                    .map(|glyph_id| (glyph_id, face_id))
            });
        self.resolved_chars.insert((ch, style), system);
        system
    }

    /// Rasterize by glyph_id + font_face_id directly (for atlas re-rasterization
    /// after eviction or size change).
    pub fn rasterize(&mut self, glyph_id: u16, font_face_id: u16) -> Option<RasterizedGlyph> {
        self.rasterize_styled(glyph_id, font_face_id, GlyphStyle::Regular)
    }

    /// Style-aware rasterize by glyph_id. As with `rasterize_char_styled`,
    /// fallback faces ignore `style`.
    pub fn rasterize_styled(
        &mut self,
        glyph_id: u16,
        font_face_id: u16,
        style: GlyphStyle,
    ) -> Option<RasterizedGlyph> {
        let face_style = if font_face_id == 0 {
            style
        } else {
            GlyphStyle::Regular
        };
        self.rasterizer
            .rasterize_styled(glyph_id, font_face_id, face_style, self.size_px)
    }

    /// Style-aware rasterize by glyph_id for a specific terminal cell span.
    /// The screen buffer's cell width is authoritative: ambiguous symbols
    /// such as snowflakes may have wide font advances while still occupying
    /// one terminal cell.
    pub fn rasterize_styled_for_cell_span(
        &mut self,
        glyph_id: u16,
        font_face_id: u16,
        style: GlyphStyle,
        cell_span: u8,
    ) -> Option<RasterizedGlyph> {
        let face_style = if font_face_id == 0 {
            style
        } else {
            GlyphStyle::Regular
        };
        self.rasterizer.rasterize_styled_for_cell_span(
            glyph_id,
            font_face_id,
            face_style,
            self.size_px,
            cell_span,
        )
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::sync::{Arc, Mutex};

    use super::*;

    #[derive(Default)]
    struct RecordingRasterizer {
        seen_span: Arc<Mutex<Option<u8>>>,
        lookups: Arc<Mutex<Vec<(char, u16, GlyphStyle)>>>,
    }

    impl GlyphRasterizer for RecordingRasterizer {
        fn rasterize(
            &mut self,
            _glyph_id: u16,
            _font_face_id: u16,
            _size_px: f32,
        ) -> Option<RasterizedGlyph> {
            None
        }

        fn rasterize_char(
            &mut self,
            _ch: char,
            _font_face_id: u16,
            _size_px: f32,
        ) -> Option<(u16, RasterizedGlyph)> {
            None
        }

        fn rasterize_styled_for_cell_span(
            &mut self,
            _glyph_id: u16,
            _font_face_id: u16,
            _style: GlyphStyle,
            _size_px: f32,
            cell_span: u8,
        ) -> Option<RasterizedGlyph> {
            *self.seen_span.lock().unwrap() = Some(cell_span);
            Some(RasterizedGlyph {
                bitmap: vec![0, 0, 0, 0],
                width: 1,
                height: 1,
                bearing_x: 0,
                bearing_y: 0,
                advance: 1.0,
            })
        }

        fn cell_metrics(&self, _size_px: f32) -> CellMetrics {
            CellMetrics {
                width: 8.0,
                height: 16.0,
                baseline: 12.0,
            }
        }

        fn glyph_id_for_char(
            &mut self,
            ch: char,
            font_face_id: u16,
            style: GlyphStyle,
            _size_px: f32,
        ) -> Option<u16> {
            self.lookups.lock().unwrap().push((ch, font_face_id, style));
            (ch == 'M' && font_face_id == 1).then_some(42)
        }
    }

    #[test]
    fn rasterize_styled_for_cell_span_forwards_requested_span() {
        let seen_span = Arc::new(Mutex::new(None));
        let rasterizer = RecordingRasterizer {
            seen_span: Arc::clone(&seen_span),
            ..RecordingRasterizer::default()
        };
        let mut registry = FontFaceRegistry::new(Box::new(rasterizer), 14.0);

        let glyph = registry
            .rasterize_styled_for_cell_span(42, 0, GlyphStyle::Regular, 2)
            .unwrap();

        assert_eq!(glyph.width, 1);
        assert_eq!(*seen_span.lock().unwrap(), Some(2));
    }

    #[test]
    fn ascii_backslash_override_is_narrowly_scoped() {
        let seen_span = Arc::new(Mutex::new(None));
        let rasterizer = RecordingRasterizer {
            seen_span,
            ..RecordingRasterizer::default()
        };
        let registry =
            FontFaceRegistry::new(Box::new(rasterizer), 14.0).with_ascii_backslash_override(true);

        assert!(registry.uses_ascii_backslash_override('\\'));
        assert!(!registry.uses_ascii_backslash_override('¥'));
        assert!(!registry.uses_ascii_backslash_override('/'));
    }

    #[test]
    fn resolved_and_missing_glyphs_do_not_reprobe_fallbacks() {
        let rasterizer = RecordingRasterizer::default();
        let lookups = Arc::clone(&rasterizer.lookups);
        let mut registry = FontFaceRegistry::with_fallback_count(Box::new(rasterizer), 14.0, 2);
        for _ in 0..300 {
            assert_eq!(
                registry.resolve_char_styled('M', GlyphStyle::Bold),
                Some((42, 1))
            );
            assert_eq!(
                registry.resolve_char_styled('\u{10ffff}', GlyphStyle::Bold),
                None
            );
        }
        // One primary + one successful fallback; all three faces for a miss.
        assert_eq!(lookups.lock().unwrap().len(), 5);
        // Styles remain separate because the primary face may cover them differently.
        assert_eq!(
            registry.resolve_char_styled('\u{10ffff}', GlyphStyle::Regular),
            None
        );
        assert_eq!(lookups.lock().unwrap().len(), 8);
    }

    /// Faces 0 and 1 are configured. Face 0 maps 'x' and ' ' to empty
    /// glyphs; face 1 draws 'x'. No configured face has '❯'; the system
    /// search adds face 2 for it.
    #[derive(Default)]
    struct FallbackRasterizer {
        system_searches: Arc<Mutex<Vec<char>>>,
        added: bool,
    }

    impl GlyphRasterizer for FallbackRasterizer {
        fn rasterize(&mut self, _: u16, _: u16, _: f32) -> Option<RasterizedGlyph> {
            None
        }

        fn rasterize_char(&mut self, _: char, _: u16, _: f32) -> Option<(u16, RasterizedGlyph)> {
            None
        }

        fn cell_metrics(&self, _size_px: f32) -> CellMetrics {
            CellMetrics {
                width: 8.0,
                height: 16.0,
                baseline: 12.0,
            }
        }

        fn glyph_id_for_char(&mut self, ch: char, face: u16, _: GlyphStyle, _: f32) -> Option<u16> {
            match (ch, face) {
                ('x' | ' ', 0) => Some(5),
                ('x', 1) => Some(7),
                ('❯', 2) if self.added => Some(9),
                _ => None,
            }
        }

        fn glyph_has_ink(&mut self, glyph_id: u16, _: u16, _: GlyphStyle) -> bool {
            glyph_id != 5
        }

        fn add_system_fallback_for(&mut self, ch: char) -> Option<u16> {
            self.system_searches.lock().unwrap().push(ch);
            (ch == '❯').then(|| {
                self.added = true;
                2
            })
        }
    }

    #[test]
    fn an_empty_glyph_falls_through_to_the_next_face() {
        let mut registry =
            FontFaceRegistry::with_fallback_count(Box::new(FallbackRasterizer::default()), 14.0, 1);
        assert_eq!(
            registry.resolve_char_styled('x', GlyphStyle::Regular),
            Some((7, 1))
        );
        assert_eq!(
            registry.resolve_char_styled(' ', GlyphStyle::Regular),
            Some((5, 0)),
            "a blank character may be empty"
        );
    }

    #[test]
    fn a_character_no_configured_face_draws_comes_from_an_installed_font() {
        let rasterizer = FallbackRasterizer::default();
        let searches = Arc::clone(&rasterizer.system_searches);
        let mut registry = FontFaceRegistry::with_fallback_count(Box::new(rasterizer), 14.0, 1);
        assert_eq!(
            registry.resolve_char_styled('\u{10ffff}', GlyphStyle::Regular),
            None
        );
        for _ in 0..3 {
            assert_eq!(
                registry.resolve_char_styled('❯', GlyphStyle::Regular),
                Some((9, 2))
            );
        }
        assert_eq!(registry.face_count(), 3);
        assert_eq!(
            registry.resolve_char_styled('\u{10ffff}', GlyphStyle::Regular),
            None
        );
        assert_eq!(
            *searches.lock().unwrap(),
            ['\u{10ffff}', '❯', '\u{10ffff}'],
            "each result is cached until a new face may change it"
        );
    }
}
