//! GPU glyph atlas — packs rasterised glyph bitmaps into one large
//! BGRA8_UNORM texture so the cell shader can sample any glyph in one
//! draw call.
//!
//! BGRA (rather than R8) lets us carry per-subpixel ClearType coverage,
//! matching Windows Terminal's atlas engine.
//!
//! # Strategy
//!
//! Shelf packer: the atlas stores variable-sized glyph rectangles in
//! horizontal *shelves*. The first glyph opens a shelf at `y = 0` whose
//! height is the glyph's bitmap height; subsequent glyphs that are no
//! taller than an open shelf and still fit within the row width are laid
//! left-to-right on it. When none fits, a new shelf opens directly below
//! the previous ones. This stores glyphs at their true rasterised size
//! (no fixed-cell truncation), which is what lets glyph overhang spill
//! past the cell box — the whole point of the N15 pipeline.
//!
//! There is **no in-atlas eviction**. When a glyph can't be placed,
//! [`GlyphAtlas::insert`] returns [`AtlasError::Full`] and the caller
//! may grow and rebuild before retrying. At its configured size cap the
//! terminal renderer keeps the existing stable working set and omits only
//! new glyphs that do not fit; it does not reset as an eviction policy. A
//! bitmap larger than the whole atlas also reports `Full` (never panics),
//! so the same bounded fallback can react. Cell rendering treats `link_id` /
//! `attr` as orthogonal to glyphs — only the codepoint + font-size pair
//! (the [`GlyphKey`]) keys the cache. SGR colour is applied at sample
//! time in the shader.
//!
//! # No GPU dependency
//!
//! This module is pure data + integer math. The atlas's contents are
//! exposed as a flat `&[u8]` (or per-rect `&[u8]`); the GPU upload is
//! the caller's responsibility (via wgpu). That keeps `muxdock-render`
//! testable on a headless CI box without a wgpu adapter.
//!
//! # Wide glyphs
//!
//! Wide cells (CJK, emoji) are just wider rectangles — the **renderer**
//! positions them via the packed [`AtlasRect`]. The atlas doesn't know
//! about cell width; that's a [`crate::cell_shader`] concern.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};

/// Process-wide source of atlas versions. Versions must be monotonic for the
/// lifetime of the shared atlas *slot*, not just one `GlyphAtlas` instance:
/// the zoom rebuild swaps a fresh atlas into the shared `Arc<Mutex<_>>`, and
/// the GPU upload cache skips re-upload purely on version equality. Seeding
/// every new atlas — and every mutation — from one global counter guarantees a
/// replacement atlas can never reuse a version the GPU already uploaded.
static NEXT_VERSION: AtomicU64 = AtomicU64::new(1);

/// Fetch a fresh, globally-unique version. Monotonic across all atlas
/// instances in the process (wraps only after 2^64 bumps — never in practice).
fn next_version() -> u64 {
    NEXT_VERSION.fetch_add(1, Ordering::Relaxed)
}

/// Lookup key for an atlas rect. Keyed by glyph ID + font face + size +
/// terminal cell span so the same glyph at two zoom levels, from two
/// faces, or rasterized for one vs. two cells caches independently.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct GlyphKey {
    /// Font-specific glyph index (from the cmap table).
    pub glyph_id: u16,
    /// Index into the font face registry (0 = primary, 1+ = fallback).
    pub font_face_id: u16,
    /// Font size in pixels (post-DPI). Stored as `u16` so the key stays
    /// `Copy + Hash`.
    pub font_size_px: u16,
    /// Terminal cell span requested by the screen buffer: 1 for normal
    /// glyphs, 2 for CJK/emoji/fullwidth leading cells.
    pub cell_span: u8,
}

/// Packed glyph rectangle in atlas texel space. UV math + the actual
/// `&[u8]` bitmap live on the [`GlyphAtlas`].
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct AtlasRect {
    /// Left edge of the rect in atlas texels (0-based).
    pub x: u16,
    /// Top edge of the rect in atlas texels (0-based).
    pub y: u16,
    /// Rect width in texels (= the glyph bitmap width).
    pub w: u16,
    /// Rect height in texels (= the glyph bitmap height).
    pub h: u16,
}

/// Pixel changes needed to advance a GPU copy from an earlier atlas version.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AtlasUpdates {
    Unchanged,
    Full,
    Rects(Vec<AtlasRect>),
}

#[derive(Copy, Clone)]
struct DirtyRect {
    version: u64,
    rect: AtlasRect,
}

/// A glyph's atlas placement plus an opaque, caller-defined pixel `offset`.
///
/// The atlas stores `offset` verbatim and never interprets it; the renderer
/// uses it as the glyph's position relative to its cell origin (so glyph ink
/// can overhang the cell). Persisting it here means a cache hit recovers the
/// offset without re-rasterising — the single source of truth for both the
/// texel rect and the placement, cleared together on reset/grow.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct PlacedGlyph {
    /// Texel sub-rect of this glyph in the atlas.
    pub rect: AtlasRect,
    /// Caller-defined pixel offset (e.g. cell-relative glyph position). Opaque
    /// to the atlas.
    pub offset: [i32; 2],
}

/// Errors that can come out of atlas operations.
#[derive(Debug, PartialEq, Eq)]
pub enum AtlasError {
    /// No room to place the glyph: every shelf is too narrow/short and no
    /// new shelf fits, or the bitmap is larger than the whole atlas. The
    /// caller may grow/rebuild or retain its stable working set (no in-atlas
    /// eviction).
    Full,
    /// Atlas dimensions don't make sense (e.g. zero width or height).
    InvalidGeometry,
}

impl std::fmt::Display for AtlasError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Full => write!(f, "glyph atlas is full"),
            Self::InvalidGeometry => write!(f, "atlas geometry invalid"),
        }
    }
}

impl std::error::Error for AtlasError {}

/// One horizontal shelf in the packer. Shelves stack top-to-bottom; each
/// fills left-to-right as glyphs are placed.
struct Shelf {
    /// Top edge of the shelf in atlas texels.
    y: u16,
    /// Shelf height in texels — set by the first glyph placed on it. Only
    /// glyphs no taller than this can join.
    height: u16,
    /// Next free x within the shelf (= total width of glyphs placed so far).
    cursor_x: u16,
}

/// Atlas row alignment (matches wgpu's `COPY_BYTES_PER_ROW_ALIGNMENT`).
const ROW_ALIGN: u32 = 256;
const DIRTY_JOURNAL_CAPACITY: usize = 8192;

/// Bytes per pixel in the atlas (BGRA8 → 4).
pub const BYTES_PER_PIXEL: u32 = 4;

/// Shelf-packed glyph atlas.
///
/// The atlas owns a single BGRA8_UNORM bitmap whose row stride is padded
/// up to a 256-byte multiple to match wgpu's `COPY_BYTES_PER_ROW_ALIGNMENT`.
/// Sampling math uses the padded stride as the texture width, so unused
/// trailing bytes per row are harmless. Glyphs are packed only within the
/// logical (unpadded) [`Self::width`]-texel region.
pub struct GlyphAtlas {
    /// BGRA8 pixels, length = `stride_bytes * height`. Layout is row-major
    /// over the whole atlas. `stride_bytes` is the padded byte width of one
    /// row (a multiple of 256).
    pixels: Vec<u8>,
    /// Logical atlas width in texels (what `new` was given). Packing never
    /// crosses this — the padding columns up to `stride_bytes` stay unused.
    width: u16,
    /// Atlas height in texels.
    height: u16,
    /// Padded row stride in bytes. `>= width * BYTES_PER_PIXEL`.
    stride_bytes: u32,
    /// Open shelves, stacked top-to-bottom in insertion order.
    shelves: Vec<Shelf>,
    /// `key → placed glyph` (texel rect + opaque pixel offset). Hash for
    /// O(1) lookup.
    by_key: HashMap<GlyphKey, PlacedGlyph>,
    /// Monotonic counter bumped every time `pixels` is mutated, drawn from a
    /// process-wide sequence ([`next_version`]) so it is unique across atlas
    /// instances — a fresh atlas swapped into the shared slot on zoom can never
    /// reuse a version the GPU already uploaded. Renderers snapshot this and
    /// skip GPU re-upload when it hasn't changed since the last frame, avoiding
    /// a per-frame clone of the whole atlas.
    version: u64,
    /// Rectangles changed since recent versions. Each renderer pipeline tracks
    /// its own uploaded version, so this bounded journal lets all of them apply
    /// small patches without cloning/uploading the whole atlas per new glyph.
    dirty_rects: VecDeque<DirtyRect>,
    /// Versions older than this require a full upload (new/reset atlas, or a
    /// renderer that fell behind the bounded dirty journal).
    full_upload_version: u64,
}

impl GlyphAtlas {
    /// Build a `width_px × height_px` texel atlas.
    ///
    /// # Errors
    ///
    /// Returns [`AtlasError::InvalidGeometry`] when either dimension is 0
    /// or the allocation size overflows.
    pub fn new(width_px: u16, height_px: u16) -> Result<Self, AtlasError> {
        if width_px == 0 || height_px == 0 {
            return Err(AtlasError::InvalidGeometry);
        }
        let unpadded_width_bytes = u32::from(width_px) * BYTES_PER_PIXEL;
        let stride_bytes = unpadded_width_bytes.next_multiple_of(ROW_ALIGN);
        let n_bytes = stride_bytes
            .checked_mul(u32::from(height_px))
            .ok_or(AtlasError::InvalidGeometry)?;
        let n_bytes = usize::try_from(n_bytes).map_err(|_| AtlasError::InvalidGeometry)?;
        let version = next_version();
        Ok(Self {
            pixels: vec![0; n_bytes],
            width: width_px,
            height: height_px,
            stride_bytes,
            shelves: Vec::new(),
            by_key: HashMap::new(),
            version,
            dirty_rects: VecDeque::new(),
            full_upload_version: version,
        })
    }

    /// Default 1024×1024 atlas — spec §4.3 baseline.
    ///
    /// # Panics
    ///
    /// Cannot panic — the constants are valid.
    #[must_use]
    pub fn default_geometry() -> Self {
        #[allow(clippy::expect_used)] // baseline geometry verified at build time
        Self::new(1024, 1024).expect("baseline geometry valid")
    }

    /// Atlas texture width in pixels. The actual byte stride may be larger
    /// (see [`Self::bytes_per_row`]) because rows are padded to wgpu's
    /// 256-byte alignment requirement.
    #[must_use]
    pub fn width_px(&self) -> u32 {
        self.stride_bytes / BYTES_PER_PIXEL
    }

    /// Padded row stride in bytes (a multiple of 256). Use this for
    /// `bytes_per_row` in `queue.write_texture` calls.
    #[must_use]
    pub fn bytes_per_row(&self) -> u32 {
        self.stride_bytes
    }

    #[must_use]
    pub fn height_px(&self) -> u32 {
        u32::from(self.height)
    }

    /// Number of glyphs currently packed.
    #[must_use]
    pub fn len(&self) -> usize {
        self.by_key.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.by_key.is_empty()
    }

    /// Drop all packed glyphs and zero the pixels, keeping the current
    /// dimensions. Bumps `version` so the renderer re-uploads. Used by the
    /// caller's flush-then-retry path when [`Self::insert`] returns
    /// [`AtlasError::Full`] but the atlas is already at its maximum size.
    pub fn reset(&mut self) {
        self.shelves.clear();
        self.by_key.clear();
        self.pixels.iter_mut().for_each(|b| *b = 0);
        self.version = next_version();
        self.dirty_rects.clear();
        self.full_upload_version = self.version;
    }

    /// Double both logical dimensions (capped at 4096 texels) and reallocate
    /// an empty atlas. Drops all packed glyphs — the caller re-inserts on the
    /// next frame. Returns `false` if already at the cap (caller should
    /// [`Self::reset`] instead). Bumps `version`.
    pub fn grow(&mut self) -> bool {
        const MAX_DIM: u16 = 4096;
        if self.width >= MAX_DIM && self.height >= MAX_DIM {
            return false;
        }
        let new_w = self.width.saturating_mul(2).min(MAX_DIM);
        let new_h = self.height.saturating_mul(2).min(MAX_DIM);
        Self::new(new_w, new_h).is_ok_and(|grown| {
            // `Self::new` already seeded a fresh global version, so the grown
            // atlas re-uploads. (Don't derive it from the old version — that
            // could collide with a value the GPU already holds.)
            *self = grown;
            true
        })
    }

    /// All atlas pixels, BGRA8 row-major. Row stride is
    /// [`Self::bytes_per_row`] (≥ `width_px * 4`, padded to 256).
    #[must_use]
    pub fn pixels(&self) -> &[u8] {
        &self.pixels
    }

    /// Monotonic version bumped every time atlas pixels mutate. Use this
    /// to skip GPU re-upload when the atlas hasn't changed.
    #[must_use]
    pub fn version(&self) -> u64 {
        self.version
    }

    /// Version of the most recent structural replacement, reset, or grow.
    ///
    /// Incremental glyph inserts advance [`Self::version`] without changing
    /// this value. Renderer-neutral frame producers use this epoch to detect a
    /// font/atlas replacement without rebuilding for glyphs inserted by a
    /// different visible pane.
    #[must_use]
    pub fn structural_version(&self) -> u64 {
        self.full_upload_version
    }

    /// Return the smallest upload that advances a GPU texture from `uploaded`
    /// to the current atlas version.
    #[must_use]
    pub fn updates_since(&self, uploaded: Option<u64>) -> AtlasUpdates {
        let Some(uploaded) = uploaded else {
            return AtlasUpdates::Full;
        };
        if uploaded == self.version {
            return AtlasUpdates::Unchanged;
        }
        if uploaded < self.full_upload_version || uploaded > self.version {
            return AtlasUpdates::Full;
        }
        AtlasUpdates::Rects(
            self.dirty_rects
                .iter()
                .filter(|dirty| dirty.version > uploaded)
                .map(|dirty| dirty.rect)
                .collect(),
        )
    }

    /// Look up a glyph. On hit, returns its [`PlacedGlyph`] (texel rect +
    /// stored pixel offset). On miss, returns `None`; the caller should
    /// rasterise the glyph and call [`Self::insert`]. Pure lookup.
    pub fn get(&mut self, key: GlyphKey) -> Option<PlacedGlyph> {
        self.by_key.get(&key).copied()
    }

    /// Insert (or update) a glyph bitmap with an opaque pixel `offset` (stored
    /// verbatim and returned on later [`Self::get`] hits). Bitmap is BGRA8,
    /// 4 bytes per pixel, total length `bitmap_w * bitmap_h * 4`.
    ///
    /// Re-inserting an already-cached key with matching dimensions overwrites
    /// that rect's pixels in place and refreshes the offset.
    ///
    /// # Errors
    ///
    /// Returns [`AtlasError::Full`] when the glyph can't be placed — either
    /// no shelf fits and no new shelf opens, or the bitmap is larger than
    /// the whole atlas. The caller chooses whether to grow/rebuild or retain a
    /// bounded stable working set.
    pub fn insert(
        &mut self,
        key: GlyphKey,
        bitmap_w: u16,
        bitmap_h: u16,
        offset: [i32; 2],
        bitmap: &[u8],
    ) -> Result<PlacedGlyph, AtlasError> {
        // Cached key: overwrite the existing rect's pixels in place — but only
        // if the new bitmap has the SAME dimensions as the cached rect. A glyph
        // key normally maps to fixed dimensions, but real-bounds rasterization
        // (N15 Task 6) can in principle perturb them; if so, blitting the new
        // (possibly larger) bitmap into the old rect would silently corrupt the
        // adjacent glyph's texels. Fall through to a fresh placement instead.
        if let Some(placed) = self.by_key.get(&key).copied()
            && placed.rect.w == bitmap_w
            && placed.rect.h == bitmap_h
        {
            self.blit(placed.rect, bitmap_w, bitmap_h, bitmap);
            let refreshed = PlacedGlyph {
                rect: placed.rect,
                offset,
            };
            self.by_key.insert(key, refreshed);
            return Ok(refreshed);
        }

        // A bitmap larger than the whole atlas can never fit — report Full
        // (not a panic) so the caller's grow path can react.
        if bitmap_w > self.width || bitmap_h > self.height {
            return Err(AtlasError::Full);
        }

        // Try to place on an existing shelf: tall enough and with room left.
        let shelf_idx = self.shelves.iter().position(|shelf| {
            shelf.height >= bitmap_h
                && u32::from(shelf.cursor_x) + u32::from(bitmap_w) <= u32::from(self.width)
        });

        let rect = if let Some(i) = shelf_idx {
            let shelf = &mut self.shelves[i];
            let rect = AtlasRect {
                x: shelf.cursor_x,
                y: shelf.y,
                w: bitmap_w,
                h: bitmap_h,
            };
            // cursor_x + bitmap_w <= width <= u16::MAX, so no overflow.
            shelf.cursor_x += bitmap_w;
            rect
        } else {
            // Open a new shelf directly below the existing ones. The bottom
            // edge of the last shelf is <= height <= u16::MAX, so the u16
            // add below cannot overflow.
            let used_y: u16 = self.shelves.last().map_or(0, |s| s.y + s.height);
            if u32::from(used_y) + u32::from(bitmap_h) > u32::from(self.height) {
                return Err(AtlasError::Full);
            }
            self.shelves.push(Shelf {
                y: used_y,
                height: bitmap_h,
                cursor_x: bitmap_w,
            });
            AtlasRect {
                x: 0,
                y: used_y,
                w: bitmap_w,
                h: bitmap_h,
            }
        };

        self.blit(rect, bitmap_w, bitmap_h, bitmap);
        let placed = PlacedGlyph { rect, offset };
        self.by_key.insert(key, placed);
        Ok(placed)
    }

    /// Pixel data for one packed rect, BGRA8, length = `rect.w * rect.h * 4`.
    /// Useful for tests verifying that `insert` touched the right region.
    #[must_use]
    pub fn slot_pixels(&self, rect: AtlasRect) -> Vec<u8> {
        let bpp = BYTES_PER_PIXEL as usize;
        let row_bytes = usize::from(rect.w) * bpp;
        let mut out = Vec::with_capacity(row_bytes * usize::from(rect.h));
        let stride = self.stride_bytes as usize;
        let x0_bytes = usize::from(rect.x) * bpp;
        let y0 = usize::from(rect.y);
        for r in 0..usize::from(rect.h) {
            let row_start = (y0 + r) * stride + x0_bytes;
            out.extend_from_slice(&self.pixels[row_start..row_start + row_bytes]);
        }
        out
    }

    /// Pixel data for a sub-rectangle with a 256-byte-aligned row stride,
    /// suitable for `wgpu::Queue::write_texture`.
    #[must_use]
    pub fn upload_rect_pixels(&self, rect: AtlasRect) -> (Vec<u8>, u32) {
        let source_row_bytes = u32::from(rect.w) * BYTES_PER_PIXEL;
        let upload_row_bytes = source_row_bytes.next_multiple_of(ROW_ALIGN);
        let mut out = vec![0; upload_row_bytes as usize * usize::from(rect.h)];
        let source_stride = self.stride_bytes as usize;
        let source_x = usize::from(rect.x) * BYTES_PER_PIXEL as usize;
        for row in 0..usize::from(rect.h) {
            let source_start = (usize::from(rect.y) + row) * source_stride + source_x;
            let destination_start = row * upload_row_bytes as usize;
            out[destination_start..destination_start + source_row_bytes as usize].copy_from_slice(
                &self.pixels[source_start..source_start + source_row_bytes as usize],
            );
        }
        (out, upload_row_bytes)
    }

    /// Copy a BGRA8 bitmap into the atlas at `rect`'s origin, row by row,
    /// honouring the padded row stride. `bw`/`bh` are the bitmap's texel
    /// dimensions (equal to `rect.w`/`rect.h` for a fresh placement).
    fn blit(&mut self, rect: AtlasRect, bw: u16, bh: u16, bitmap: &[u8]) {
        self.version = next_version();
        if self.dirty_rects.len() >= DIRTY_JOURNAL_CAPACITY {
            self.dirty_rects.clear();
            self.full_upload_version = self.version;
        } else {
            self.dirty_rects.push_back(DirtyRect {
                version: self.version,
                rect,
            });
        }
        let bpp = BYTES_PER_PIXEL as usize;
        let stride = self.stride_bytes as usize;
        let x0_bytes = usize::from(rect.x) * bpp;
        let y0 = usize::from(rect.y);
        let bw_bytes = usize::from(bw) * bpp;
        let bh_u = usize::from(bh);
        let bitmap_len_expected = bw_bytes * bh_u;
        let take = bitmap_len_expected.min(bitmap.len());
        for r in 0..bh_u {
            let src_off = r * bw_bytes;
            if src_off + bw_bytes > take {
                break;
            }
            let dst_off = (y0 + r) * stride + x0_bytes;
            self.pixels[dst_off..dst_off + bw_bytes]
                .copy_from_slice(&bitmap[src_off..src_off + bw_bytes]);
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic)]
    use super::*;

    fn key(glyph_id: u16, cell_span: u8) -> GlyphKey {
        GlyphKey {
            glyph_id,
            font_face_id: 0,
            font_size_px: 14,
            cell_span,
        }
    }

    /// Test helper: insert with a zero offset and return just the texel rect
    /// (most packing tests care only about placement, not the offset).
    fn ins(
        a: &mut GlyphAtlas,
        k: GlyphKey,
        w: u16,
        h: u16,
        bitmap: &[u8],
    ) -> Result<AtlasRect, AtlasError> {
        a.insert(k, w, h, [0, 0], bitmap).map(|p| p.rect)
    }

    /// Test helper: `get` returning just the texel rect.
    fn get_rect(a: &mut GlyphAtlas, k: GlyphKey) -> Option<AtlasRect> {
        a.get(k).map(|p| p.rect)
    }

    #[test]
    fn updates_since_reports_only_new_rectangles() {
        let mut atlas = GlyphAtlas::new(64, 64).unwrap();
        let baseline = atlas.version();
        let first = ins(&mut atlas, key(1, 1), 4, 5, &[7; 4 * 5 * 4]).unwrap();
        let after_first = atlas.version();
        let second = ins(&mut atlas, key(2, 1), 3, 5, &[9; 3 * 5 * 4]).unwrap();

        assert_eq!(atlas.updates_since(None), AtlasUpdates::Full);
        assert_eq!(
            atlas.updates_since(Some(baseline)),
            AtlasUpdates::Rects(vec![first, second])
        );
        assert_eq!(
            atlas.updates_since(Some(after_first)),
            AtlasUpdates::Rects(vec![second])
        );
        assert_eq!(
            atlas.updates_since(Some(atlas.version())),
            AtlasUpdates::Unchanged
        );
    }

    #[test]
    fn reset_requires_a_full_upload() {
        let mut atlas = GlyphAtlas::new(64, 64).unwrap();
        let before_reset = atlas.version();
        atlas.reset();
        assert_eq!(atlas.updates_since(Some(before_reset)), AtlasUpdates::Full);
    }

    #[test]
    fn upload_rect_pixels_preserves_pixels_and_aligns_rows() {
        let mut atlas = GlyphAtlas::new(64, 64).unwrap();
        let bitmap: Vec<u8> = (0_u8..24).collect();
        let rect = ins(&mut atlas, key(1, 1), 3, 2, &bitmap).unwrap();

        let (upload, bytes_per_row) = atlas.upload_rect_pixels(rect);

        assert_eq!(bytes_per_row, 256);
        assert_eq!(&upload[..12], &bitmap[..12]);
        assert_eq!(&upload[256..268], &bitmap[12..]);
    }

    #[test]
    fn new_rejects_zero_dims() {
        assert!(matches!(
            GlyphAtlas::new(0, 1),
            Err(AtlasError::InvalidGeometry)
        ));
        assert!(matches!(
            GlyphAtlas::new(1, 0),
            Err(AtlasError::InvalidGeometry)
        ));
    }

    #[test]
    fn reinsert_with_changed_dims_reallocates_not_corrupts() {
        // A cached key whose dimensions change (as real-bounds rasterization in
        // a later milestone could cause) must get a FRESH rect, never overwrite
        // the old (smaller) rect with a larger bitmap. Guards against silent
        // cross-glyph corruption in the cached-overwrite path.
        let mut a = GlyphAtlas::new(64, 64).unwrap();
        let k = key(1, 1);
        let small = ins(&mut a, k, 6, 8, &[0x11; 6 * 8 * 4]).unwrap();
        let big = ins(&mut a, k, 12, 8, &[0x22; 12 * 8 * 4]).unwrap();
        assert_ne!(small, big, "changed dims must allocate a new rect");
        assert_eq!((big.w, big.h), (12, 8));
        // get() now returns the new rect, and the new rect lies outside the old.
        assert_eq!(get_rect(&mut a, k), Some(big));
        let disjoint_or_moved =
            big.x >= small.x + small.w || big.y >= small.y + small.h || big.x + big.w <= small.x;
        assert!(disjoint_or_moved, "new rect must not overlap the stale one");
    }

    #[test]
    fn version_is_globally_monotonic_across_instances() {
        // The zoom rebuild (`rebuild_font_system`) swaps a brand-new atlas into
        // the shared `Arc<Mutex<GlyphAtlas>>`. The GPU upload cache skips
        // re-uploading the texture when the atlas version equals the last value
        // it uploaded — keyed on version ALONE. A replacement atlas that
        // restarts its version at 0 (and climbs back to the same small number,
        // since the on-screen glyph set is similar) can land on the exact value
        // already uploaded, leaving stale pre-zoom pixels on the GPU while the
        // new quads index the new layout → garbled glyphs. Guard the invariant:
        // a later-constructed atlas must never reuse an earlier one's version.
        let mut a = GlyphAtlas::new(64, 64).unwrap();
        ins(&mut a, key(1, 1), 8, 8, &vec![0xFF; 8 * 8 * 4]).unwrap();
        let highest_a = a.version();

        let b = GlyphAtlas::new(1024, 1024).unwrap();
        assert!(
            b.version() > highest_a,
            "replacement atlas version {} must exceed prior atlas's last version {highest_a}",
            b.version(),
        );

        // And the replacement's own mutations keep climbing from there.
        let mut b = b;
        ins(&mut b, key(2, 1), 8, 8, &vec![0xFF; 8 * 8 * 4]).unwrap();
        assert!(b.version() > highest_a);
    }

    #[test]
    fn default_geometry_is_1024x1024() {
        let a = GlyphAtlas::default_geometry();
        assert_eq!(a.width_px(), 1024);
        assert_eq!(a.height_px(), 1024);
        assert_eq!(a.bytes_per_row(), 4096); // 1024 * 4 bpp, already 256-aligned
    }

    #[test]
    fn reset_clears_entries_and_bumps_version() {
        let mut a = GlyphAtlas::new(64, 64).unwrap();
        let k = key(1, 1);
        ins(&mut a, k, 8, 8, &vec![0xFF; 8 * 8 * 4]).unwrap();
        assert!(a.get(k).is_some());
        let v_before = a.version();
        a.reset();
        assert!(a.get(k).is_none(), "reset drops all entries");
        assert!(a.is_empty());
        assert!(a.version() > v_before, "reset bumps version for re-upload");
        // After reset the atlas is reusable at the same dimensions.
        assert!(ins(&mut a, k, 8, 8, &vec![0xFF; 8 * 8 * 4]).is_ok());
    }

    #[test]
    fn grow_doubles_logical_dims_until_cap() {
        // 512 logical width is already 256-aligned, so width_px == logical width.
        let mut a = GlyphAtlas::new(512, 512).unwrap();
        let k = key(1, 1);
        ins(&mut a, k, 8, 8, &vec![0xFF; 8 * 8 * 4]).unwrap();
        let v_before = a.version();
        assert!(a.grow());
        assert_eq!(a.width_px(), 1024);
        assert_eq!(a.height_px(), 1024);
        assert!(a.get(k).is_none(), "grow drops entries (caller re-inserts)");
        assert!(a.version() > v_before);
        assert!(a.grow()); // 1024 -> 2048
        assert!(a.grow()); // 2048 -> 4096
        assert_eq!(a.height_px(), 4096);
        assert!(!a.grow(), "at the 4096 cap grow returns false");
        assert_eq!(a.height_px(), 4096);
    }

    #[test]
    fn row_stride_pads_to_256() {
        // 20 px * 4 bpp = 80 bytes → padded up to 256; width_px reports the
        // padded texel width (64), while packing stays within the logical 20.
        let a = GlyphAtlas::new(20, 40).unwrap();
        assert_eq!(a.bytes_per_row(), 256);
        assert_eq!(a.width_px(), 64);
        assert_eq!(a.height_px(), 40);
    }

    #[test]
    fn packer_places_two_glyphs_without_overlap() {
        let mut a = GlyphAtlas::new(64, 64).unwrap(); // new(width_px, height_px)
        let k1 = key(65, 1);
        let k2 = key(66, 1);
        let r1 = ins(&mut a, k1, 10, 12, &vec![0xFF; 10 * 12 * 4]).unwrap();
        let r2 = ins(&mut a, k2, 8, 12, &vec![0xFF; 8 * 12 * 4]).unwrap();
        assert_eq!((r1.w, r1.h), (10, 12));
        assert_eq!((r2.w, r2.h), (8, 12));
        let disjoint = r1.x + r1.w <= r2.x
            || r2.x + r2.w <= r1.x
            || r1.y + r1.h <= r2.y
            || r2.y + r2.h <= r1.y;
        assert!(disjoint, "packed rects must not overlap: {r1:?} {r2:?}");
    }

    #[test]
    fn get_returns_inserted_rect() {
        let mut a = GlyphAtlas::new(64, 64).unwrap();
        let k = key(1, 1);
        let r = ins(&mut a, k, 8, 8, &vec![0xFF; 8 * 8 * 4]).unwrap();
        assert_eq!(get_rect(&mut a, k), Some(r));
    }

    #[test]
    fn offset_round_trips_through_insert_and_cache_hit() {
        // The renderer stores each glyph's cell-relative pixel offset (bearing)
        // in the atlas so a cache hit recovers placement without re-rasterising.
        // Verify the opaque offset survives insert and a later get unchanged —
        // including a negative x (left overhang, e.g. italic).
        let mut a = GlyphAtlas::new(64, 64).unwrap();
        let k = key(1, 1);
        let offset = [-3, 11];
        let placed = a.insert(k, 8, 8, offset, &vec![0xFF; 8 * 8 * 4]).unwrap();
        assert_eq!(placed.offset, offset);
        // Cache hit returns the same rect AND offset.
        assert_eq!(a.get(k), Some(placed));
        assert_eq!(a.get(k).map(|p| p.offset), Some(offset));
    }

    #[test]
    fn get_miss_returns_none() {
        let mut a = GlyphAtlas::new(64, 64).unwrap();
        assert_eq!(a.get(key(7, 1)), None);
    }

    #[test]
    fn reinsert_same_key_returns_same_rect_and_overwrites() {
        let mut a = GlyphAtlas::new(64, 64).unwrap();
        let k = key(1, 1);
        let r1 = ins(&mut a, k, 8, 8, &vec![0x11; 8 * 8 * 4]).unwrap();
        let r2 = ins(&mut a, k, 8, 8, &vec![0x22; 8 * 8 * 4]).unwrap();
        assert_eq!(
            r1, r2,
            "re-inserting a cached key must not allocate a new rect"
        );
        assert_eq!(a.len(), 1);
        // The pixels reflect the second blit.
        assert!(a.slot_pixels(r2).iter().all(|&p| p == 0x22));
    }

    #[test]
    fn distinct_cell_spans_pack_separately() {
        let mut a = GlyphAtlas::new(64, 64).unwrap();
        let narrow = key(65, 1);
        let wide = key(65, 2);
        let r1 = ins(&mut a, narrow, 8, 8, &vec![0xFF; 8 * 8 * 4]).unwrap();
        let r2 = ins(&mut a, wide, 8, 8, &vec![0xFF; 8 * 8 * 4]).unwrap();
        assert_ne!(r1, r2);
        assert_eq!(a.len(), 2);
    }

    #[test]
    fn insert_returns_full_when_no_room() {
        let mut a = GlyphAtlas::new(8, 8).unwrap();
        let k1 = key(1, 1);
        let k2 = key(2, 1);
        ins(&mut a, k1, 8, 8, &vec![0xFF; 8 * 8 * 4]).unwrap();
        assert_eq!(
            ins(&mut a, k2, 8, 8, &vec![0xFF; 8 * 8 * 4]),
            Err(AtlasError::Full)
        );
    }

    #[test]
    fn bitmap_larger_than_atlas_returns_full_not_panic() {
        let mut a = GlyphAtlas::new(8, 8).unwrap();
        assert_eq!(
            ins(&mut a, key(1, 1), 16, 4, &vec![0xFF; 16 * 4 * 4]),
            Err(AtlasError::Full)
        );
        assert_eq!(
            ins(&mut a, key(2, 1), 4, 16, &vec![0xFF; 4 * 16 * 4]),
            Err(AtlasError::Full)
        );
    }

    #[test]
    fn second_shelf_opens_below_first() {
        // A glyph that overflows the remaining width on shelf 1 opens a new shelf.
        let mut a = GlyphAtlas::new(20, 40).unwrap();
        let k1 = key(1, 1);
        let k2 = key(2, 1);
        let r1 = ins(&mut a, k1, 16, 12, &vec![0xFF; 16 * 12 * 4]).unwrap();
        let r2 = ins(&mut a, k2, 16, 12, &vec![0xFF; 16 * 12 * 4]).unwrap(); // 16+16 > 20 → new shelf
        assert_eq!(r1.y, 0);
        assert!(
            r2.y >= r1.h,
            "second glyph must be on a lower shelf, got r2.y={}",
            r2.y
        );
    }

    #[test]
    fn slot_pixels_round_trips_bitmap() {
        let mut a = GlyphAtlas::new(8, 8).unwrap();
        // A 4×4 BGRA bitmap: byte ramp 0..=63 (16 px × 4 channels).
        let bm: Vec<u8> = (0..64).collect();
        let rect = ins(&mut a, key(65, 1), 4, 4, &bm).unwrap();
        assert_eq!(a.slot_pixels(rect), bm);
    }

    #[test]
    fn len_and_is_empty_track_state() {
        let mut a = GlyphAtlas::new(16, 16).unwrap();
        assert!(a.is_empty());
        ins(&mut a, key(65, 1), 4, 4, &[0xFF; 4 * 4 * 4]).unwrap();
        assert!(!a.is_empty());
        assert_eq!(a.len(), 1);
    }
}
