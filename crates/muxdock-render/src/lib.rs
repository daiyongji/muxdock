//! `muxdock-render`: terminal cell GPU rendering — glyph atlas + cell shader.
//!
//! Modules (delivered across N3a / N3b / N3c):
//! - [`glyph_atlas`] — BGRA8_UNORM grid + packing / eviction. Pure data
//!   structure; no GPU calls. Lands in N3a.
//! - `glyph_rasterizer` — DirectWrite (Win) / CoreText (Mac) →
//!   `(metrics, BGRA8 bitmap)`. The crate's only `#[cfg]`. Lands in N3b.
//! - `cell_shader` — wgpu pipeline + WGSL VS/PS + `CellDrawer::draw`.
//!   Lands in N3c with the iced `Canvas` integration.
//!
//! Does NOT paint chrome — that's iced widgets in `muxdock-ui`. See spec
//! §4.3.

// pedantic / nursery lints that fight the prose-heavy module docs:
// - `doc_markdown` — terms like R8_UNORM, DirectWrite, CoreText are
//   acronyms / product names; wrapping every one would shred the prose.
// - `similar_names` — bw / bh, sw / sh inside the atlas geometry are
//   conventional pairs (bitmap-w/h, slot-w/h) that read better than
//   any verbose alternative.
#![allow(clippy::doc_markdown, clippy::similar_names)]

pub mod bundled_font;
pub mod cell_shader;
#[cfg(windows)]
pub mod dwrite_rasterizer;
pub mod font_config;
pub mod font_face_registry;
pub mod glyph_atlas;
pub mod glyph_rasterizer;
pub mod gpu_backend;
#[cfg(target_os = "macos")]
pub mod macos_rasterizer;
pub mod shaper;
pub mod synthetic;

pub use cell_shader::{
    ENHANCED_CONTRAST, GAMMA_RATIOS, PerWidgetGpuState, Quad, ShadingType, SharedRenderResources,
    TerminalScreenKind, TerminalScrollDamageEvent, TerminalScrollDamageFrame,
    TerminalScrollDamageSnapshot, TerminalSurfaceFrame, Uniforms,
};
#[cfg(windows)]
pub use dwrite_rasterizer::DWriteRasterizer;
#[cfg(windows)]
pub use dwrite_rasterizer::DWriteRasterizer as PlatformRasterizer;
pub use font_config::FontConfig;
pub use font_face_registry::FontFaceRegistry;
pub use glyph_atlas::{AtlasError, AtlasRect, AtlasUpdates, GlyphAtlas, GlyphKey, PlacedGlyph};
pub use glyph_rasterizer::{CellMetrics, GlyphRasterizer, GlyphStyle, RasterizedGlyph};
pub use gpu_backend::{apply_default_backend, apply_present_mode};
#[cfg(target_os = "macos")]
pub use macos_rasterizer::MacOsRasterizer;
#[cfg(target_os = "macos")]
pub use macos_rasterizer::MacOsRasterizer as PlatformRasterizer;
pub use shaper::{ShapedGlyph, ShapedRun, ShapingCache, TextShaper};

/// Query the system DPI scale factor (1.0 = 96 DPI, 1.5 = 144 DPI, 2.0 = 192 DPI).
/// Returns 1.0 on non-Windows platforms or if the query fails.
#[must_use]
pub fn system_dpi_scale() -> f32 {
    #[cfg(windows)]
    {
        use windows::Win32::UI::HiDpi::GetDpiForSystem;
        // Safety: GetDpiForSystem is a thread-safe Win32 call with no preconditions.
        #[allow(unsafe_code)]
        let dpi = unsafe { GetDpiForSystem() };
        if dpi == 0 {
            1.0
        } else {
            f32::from(u16::try_from(dpi).unwrap_or(96)) / 96.0
        }
    }
    #[cfg(not(windows))]
    {
        1.0
    }
}
