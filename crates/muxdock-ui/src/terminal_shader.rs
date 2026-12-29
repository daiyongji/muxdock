//! Terminal shader widget — renders the terminal grid via a custom wgpu
//! pipeline using DirectWrite-rasterized glyphs in an R8 atlas.
//!
//! This replaces the old `fill_text`-based Canvas rendering with a GPU
//! instanced draw that uses the same font metrics as DirectWrite,
//! guaranteeing pixel-perfect alignment (like Windows Terminal).

#![allow(unsafe_code)] // wgpu types require Send/Sync impls

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use iced::advanced::Widget;
use iced::advanced::input_method;
use iced::advanced::layout::{self, Layout};
use iced::advanced::renderer;
use iced::advanced::widget::tree;
use iced::advanced::{Clipboard, Shell};
use iced::widget::shader;
use iced::{Element, Event, Length, Rectangle, keyboard, mouse};
use iced_wgpu::primitive;
use muxdock_core::MutexExt;
use muxdock_core::vt::{ActiveScreen, ScreenBuffer};
use muxdock_render::{
    AtlasError, AtlasUpdates, ENHANCED_CONTRAST, FontFaceRegistry, GAMMA_RATIOS, GlyphAtlas,
    GlyphKey, GlyphStyle, PerWidgetGpuState, PlacedGlyph, Quad, SharedRenderResources,
    TerminalScreenKind, TerminalScrollDamageEvent, TerminalScrollDamageFrame,
    TerminalScrollDamageSnapshot, TerminalSurfaceFrame, Uniforms,
};
use muxdock_theme::ThemeTokens;

use crate::NativeTerminalFramePump;
use crate::terminal_state::{
    AutoScrollDir, ClickKind, DragState, FindState, Point, Preedit, SelectMode, Selection,
    TerminalEvent, TerminalState, TerminalStateHandle,
};
use crate::terminal_viewport::TerminalViewport;

// Re-export wgpu from iced to ensure type compatibility.
use iced::wgpu;

/// Shared screen buffer.
pub type SharedScreen = Arc<Mutex<ScreenBuffer>>;

/// Shared font face registry for glyph rasterization.
pub type SharedRegistry = Arc<Mutex<FontFaceRegistry>>;

/// Shared glyph atlas.
pub type SharedAtlas = Arc<Mutex<GlyphAtlas>>;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum CursorOverlayMode {
    Full,
    BarOnly,
    Hidden,
}

#[derive(Clone)]
pub(crate) struct TerminalFrameSource {
    screen: SharedScreen,
    widget_id: u64,
    registry: SharedRegistry,
    atlas: SharedAtlas,
    theme: ThemeTokens,
    cell_w: f32,
    cell_h: f32,
    state: TerminalStateHandle,
    cursor_overlay_mode: CursorOverlayMode,
    canonical_grid: bool,
    codex_input_surface: bool,
    link_target: Option<muxdock_core::pathlink::LinkTarget>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct TerminalFrameGeometry {
    pub bounds: Rectangle,
    pub surface_bounds: Option<Rectangle>,
    pub physical_scale: f32,
    pub physical_viewport: [u32; 2],
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TerminalFrameRequestKey {
    visual_revision: u64,
    selection: Option<Selection>,
    scroll_back: u32,
    bottom_padding: u16,
    find: Option<FindState>,
    preedit: Option<Preedit>,
    theme: ThemeTokens,
    cell_w_bits: u32,
    cell_h_bits: u32,
    cursor_overlay_mode: CursorOverlayMode,
    canonical_grid: bool,
    /// Relay zoom steps, pan column and whether the host follows the pane;
    /// a change needs a new frame even when nothing else did (ADR-0216).
    relay_view: (i32, u16, bool),
    codex_input_surface: bool,
    link_target: Option<muxdock_core::pathlink::LinkTarget>,
    atlas_structural_version: u64,
    geometry: TerminalFrameGeometry,
}

#[derive(Debug)]
pub(crate) struct BuiltTerminalFrame {
    pub request_key: TerminalFrameRequestKey,
    // Keep the Vec allocation so completing a frame does not copy its quads
    // into a new Arc slice. Native, portable and retained frames share it.
    pub instances: Arc<Vec<Quad>>,
    pub uniforms: Uniforms,
    pub atlas_version: u64,
    pub atlas_width: u32,
    pub atlas_height: u32,
    pub cell_height: u32,
    pub background: [f32; 4],
    pub scroll_damage_revision: u64,
    pub scroll_damage_valid_after: u64,
    pub scroll_damage_events: Vec<TerminalScrollDamageEvent>,
    pub active_screen: TerminalScreenKind,
    pub viewport_at_live_bottom: bool,
    pub visible_rows: u32,
}

// The terminal's real cursor position is already authoritative for ordinary
// moves. Delaying every move made rapid IME commits visibly trail by 120 ms.
// `settled_bar_cursor_position` still filters the known TUI parking sentinel
// at (last row, column 0).
const BAR_CURSOR_SETTLE_DELAY: Duration = Duration::ZERO;

fn debug_enabled() -> bool {
    std::env::var_os("MUXDOCK_DEBUG").is_some() || std::env::var_os("DOYEN_DEBUG").is_some()
}

fn log_prepare_geometry_if_changed(
    bounds: &Rectangle,
    scale: f32,
    primitive_size: [f32; 2],
    viewport_size: [u32; 2],
) {
    if !debug_enabled() {
        return;
    }

    use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
    static LAST_SCALE_BITS: AtomicU32 = AtomicU32::new(0);
    static LAST_VIEWPORT: AtomicU64 = AtomicU64::new(0);
    let scale_bits = scale.to_bits();
    let viewport_bits = (u64::from(viewport_size[0]) << 32) | u64::from(viewport_size[1]);
    let scale_changed = LAST_SCALE_BITS.swap(scale_bits, Ordering::Relaxed) != scale_bits;
    let viewport_changed = LAST_VIEWPORT.swap(viewport_bits, Ordering::Relaxed) != viewport_bits;
    if scale_changed || viewport_changed {
        eprintln!(
            "[muxdock-ui] prepare: bounds={}x{} logical, iced_scale={scale}, primitive={}x{} physical, viewport={}x{} physical",
            bounds.width,
            bounds.height,
            primitive_size[0],
            primitive_size[1],
            viewport_size[0],
            viewport_size[1],
        );
    }
}

/// The iced Shader widget program for terminal rendering.
pub struct TerminalShader {
    screen: SharedScreen,
    widget_id: u64,
    registry: SharedRegistry,
    atlas: SharedAtlas,
    theme: ThemeTokens,
    cell_w: f32,
    cell_h: f32,
    state: TerminalStateHandle,
    atlas_recovery_wake: Option<fn()>,
    surface_probe: Option<muxdock_platform::terminal_surface::TerminalSurfaceProbeLease>,
    native_frame_pump: Option<NativeTerminalFramePump>,
    native_frame_production_enabled: bool,
    native_physical_scale: f32,
    native_physical_viewport: [u32; 2],
    cursor_overlay_mode: CursorOverlayMode,
    /// Keep a host-owned canonical grid intact and crop only this local
    /// viewport. When the local pane is shorter, the crop follows the bottom
    /// of the grid so a TUI's prompt/input row remains fully visible.
    canonical_grid: bool,
    codex_input_surface: bool,
}

impl TerminalShader {
    /// Build a terminal program whose caller paints the widget bounds with
    /// `theme.bg_base`. The quad builder deliberately omits cell backgrounds
    /// that match that underlay, emitting only ANSI/selection/find/reverse
    /// exceptions plus glyphs and overlays.
    #[must_use]
    pub fn new(
        screen: SharedScreen,
        registry: SharedRegistry,
        atlas: SharedAtlas,
        cell_w: f32,
        cell_h: f32,
        theme: ThemeTokens,
        state: TerminalStateHandle,
    ) -> Self {
        let widget_id = screen.lock_or_recover().render_identity();
        Self {
            screen,
            widget_id,
            registry,
            atlas,
            theme,
            cell_w,
            cell_h,
            state,
            atlas_recovery_wake: None,
            surface_probe: None,
            native_frame_pump: None,
            native_frame_production_enabled: false,
            native_physical_scale: 1.0,
            native_physical_viewport: [0, 0],
            cursor_overlay_mode: CursorOverlayMode::Full,
            canonical_grid: false,
            codex_input_surface: false,
        }
    }

    /// Stable process-local identity shared by the portable GPU cache and any
    /// native terminal-surface render lease for this screen.
    #[must_use]
    pub fn render_identity(&self) -> u64 {
        self.widget_id
    }

    /// Install a coalesced application wake used only when another pane
    /// invalidates this primitive's atlas coordinates between view and GPU
    /// prepare. The recovery frame is event-driven; no standing timer is added.
    #[must_use]
    pub fn with_atlas_recovery_wake(mut self, wake: fn()) -> Self {
        self.atlas_recovery_wake = Some(wake);
        self
    }

    #[must_use]
    pub fn with_cursor_overlay(mut self, enabled: bool) -> Self {
        self.cursor_overlay_mode = if enabled {
            CursorOverlayMode::Full
        } else {
            CursorOverlayMode::Hidden
        };
        self
    }

    #[must_use]
    pub fn with_cursor_overlay_mode(mut self, mode: CursorOverlayMode) -> Self {
        self.cursor_overlay_mode = mode;
        self
    }

    /// Tell a canonical-grid pane that its host resizes to the pane's grid
    /// (a shared-project tab in control). It then draws a host grid of
    /// another size at its own cell size until the resize arrives, instead
    /// of stretching it to fit (ADR-0290).
    #[must_use]
    pub fn with_relay_host_following_pane(self, follows: bool) -> Self {
        self.state
            .lock_or_recover()
            .set_relay_host_follows_pane(follows);
        self
    }

    /// Preserve a host-owned terminal grid instead of treating local widget
    /// bounds as authoritative. Used by Live Share joiner sessions, whose
    /// local pane may crop but must never resize/reflow the host PTY.
    #[must_use]
    pub fn with_canonical_grid(mut self, canonical_grid: bool) -> Self {
        self.canonical_grid = canonical_grid;
        if canonical_grid {
            let mut state = self.state.lock_or_recover();
            state.codex_inline_anchor = false;
            state.retain_synchronized_frames = false;
        }
        self
    }

    /// Keep Codex's native grid coordinates and retain completed synchronized
    /// frames. The former automatic inline offset could move the whole screen
    /// whenever cursor/footer recognition changed, even outside DEC 2026.
    #[must_use]
    pub fn with_codex_frame_retention(self, enabled: bool) -> Self {
        let mut state = self.state.lock_or_recover();
        state.codex_inline_anchor = false;
        state.retain_synchronized_frames = enabled && !self.canonical_grid;
        drop(state);
        self
    }

    /// Enable Codex background styling. Local tabs use a themed surface,
    /// controlled projects trim existing padding, and viewers keep the host image.
    #[must_use]
    pub fn with_codex_input_surface(mut self, enabled: bool) -> Self {
        self.codex_input_surface = enabled;
        self
    }

    /// Attach the opt-in native pane coexistence probe to this widget. The
    /// surface covers exactly the widget bounds, which are the grid bounds;
    /// iced-owned pane overlays such as the scrollbar live in the layout's
    /// padding beside them (ADR-0269).
    #[must_use]
    pub fn with_terminal_surface_probe(
        mut self,
        probe: muxdock_platform::terminal_surface::TerminalSurfaceProbeLease,
    ) -> Self {
        self.surface_probe = Some(probe);
        self
    }

    /// Route terminal pixels through the per-window native frame producer.
    ///
    /// The widget keeps its ordinary iced layout/input/IME responsibilities;
    /// only the grid primitive is omitted after the pump has acknowledged an
    /// exact native frame.
    #[must_use]
    pub fn with_native_frame_pump(
        mut self,
        pump: NativeTerminalFramePump,
        physical_scale: f32,
        physical_viewport: [u32; 2],
    ) -> Self {
        self.native_frame_pump = Some(pump);
        self.native_frame_production_enabled = true;
        self.native_physical_scale = physical_scale;
        self.native_physical_viewport = physical_viewport;
        self
    }

    /// Keep the pump attached to portable primitives while native production
    /// is blocked (IME/find/upload overlays).
    ///
    /// FallingBack uses this observer to stamp the exact portable generation
    /// that was encoded and successfully presented before hiding an already
    /// visible native child surface.
    #[must_use]
    pub fn with_native_frame_fallback_observer(mut self, pump: NativeTerminalFramePump) -> Self {
        self.native_frame_pump = Some(pump);
        self.native_frame_production_enabled = false;
        self
    }

    #[allow(clippy::fn_params_excessive_bools, clippy::too_many_arguments)]
    pub fn view<Message: 'static>(
        self,
        focused: bool,
        ctrl_held: bool,
        shift_held: bool,
        logo_held: bool,
        link_target: Option<muxdock_core::pathlink::LinkTarget>,
        wysiwyg_copy: bool,
        on_event: impl Fn(TerminalEvent) -> Message + 'static,
    ) -> iced::Element<'static, Message> {
        Element::new(TerminalWidget {
            inner: self,
            on_event: Box::new(on_event),
            focused,
            ctrl_held,
            shift_held,
            logo_held,
            link_target,
            wysiwyg_copy,
        })
    }
}

// --- Primitive ---

/// Per-frame data sent from `draw()` to `prepare()`/`draw()`.
#[derive(Clone)]
pub struct TerminalPrimitive {
    /// Stable per-widget id. Derived from `Arc::as_ptr(&screen) as u64`
    /// so distinct sessions get distinct GPU buffer slots — `iced_wgpu`
    /// stores Pipelines by Primitive `TypeId`, so without this id every
    /// widget would share one set of buffers and the last `prepare()`
    /// would clobber the others.
    widget_id: u64,
    atlas_recovery_wake: Option<fn()>,
    surface_probe: Option<muxdock_platform::terminal_surface::TerminalSurfaceProbeLease>,
    surface_visible_bounds: Option<Rectangle>,
    native_frame_pump: Option<NativeTerminalFramePump>,
    portable_fallback_token: Option<crate::native_terminal_frame::PortableFallbackToken>,
    instances: Arc<Vec<Quad>>,
    uniforms: Uniforms,
    atlas: SharedAtlas,
    atlas_version: u64,
    atlas_width: u32,
    atlas_height: u32,
    cell_height: u32,
    background: [f32; 4],
    scroll_damage_revision: u64,
    scroll_damage_valid_after: u64,
    scroll_damage_events: Vec<TerminalScrollDamageEvent>,
    active_screen: TerminalScreenKind,
    viewport_at_live_bottom: bool,
    visible_rows: u32,
}

impl TerminalPrimitive {
    fn mark_portable_encoded(&self, prepared_generation: Option<u64>) {
        if let (Some(pump), Some(token)) = (&self.native_frame_pump, self.portable_fallback_token)
            && prepared_generation == Some(token.generation)
        {
            pump.mark_portable_encoded(token);
        }
    }

    fn scroll_damage_frame(&self) -> TerminalScrollDamageFrame<'_> {
        TerminalScrollDamageFrame {
            snapshot: TerminalScrollDamageSnapshot {
                revision: self.scroll_damage_revision,
                valid_after: self.scroll_damage_valid_after,
                events: &self.scroll_damage_events,
            },
            active_screen: self.active_screen,
            viewport_at_live_bottom: self.viewport_at_live_bottom,
            visible_rows: self.visible_rows,
        }
    }

    fn sync_surface_probe(&self, scale: f32, viewport_width: u32, viewport_height: u32) {
        let Some(probe) = &self.surface_probe else {
            return;
        };
        let rect = self.surface_visible_bounds.and_then(|bounds| {
            muxdock_platform::terminal_surface::PhysicalPaneRect::from_logical(
                bounds.x,
                bounds.y,
                bounds.width,
                bounds.height,
                scale,
            )
        });
        let fully_visible_rect =
            rect.filter(|rect| rect.clipped_to(viewport_width, viewport_height) == Some(*rect));
        match fully_visible_rect {
            Some(rect) => probe.show(rect),
            None => probe.hide(),
        }
    }
}

fn primitive_atlas_is_compatible(atlas: &GlyphAtlas, primitive_version: u64) -> bool {
    !matches!(
        atlas.updates_since(Some(primitive_version)),
        AtlasUpdates::Full
    )
}

/// The native surface's rectangle: the whole widget bounds, which the PTY grid
/// is sized from, and only when the viewport shows all of it.
fn fully_visible_surface_bounds(bounds: Rectangle, viewport: &Rectangle) -> Option<Rectangle> {
    let finite = [bounds.x, bounds.y, bounds.width, bounds.height]
        .into_iter()
        .all(f32::is_finite);
    (finite
        && bounds.width > 0.0
        && bounds.height > 0.0
        && bounds.intersection(viewport) == Some(bounds))
    .then_some(bounds)
}

// Manual impl: GlyphAtlas inside `atlas` doesn't derive Debug, and
// dumping every Quad on `{:?}` would be noisy.
#[allow(clippy::missing_fields_in_debug)]
impl std::fmt::Debug for TerminalPrimitive {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TerminalPrimitive")
            .field("widget_id", &self.widget_id)
            .field("instance_count", &self.instances.len())
            .field("atlas_version", &self.atlas_version)
            .field("atlas_dims", &(self.atlas_width, self.atlas_height))
            .finish()
    }
}

// --- Pipeline ---

/// Persistent GPU state (created once, lives across frames).
///
/// `iced_wgpu` keys pipeline storage by primitive `TypeId`, so a single
/// `TerminalPipeline` instance is shared across every `TerminalShader`
/// widget on screen. The shared resources (pipeline, atlas) live here;
/// per-widget GPU buffers are looked up in `per_widget` by the
/// `widget_id` stamped onto each frame's primitive.
pub struct TerminalPipeline {
    shared: SharedRenderResources,
    per_widget: std::collections::HashMap<u64, PerWidgetEntry>,
    current_atlas_dims: Option<(u32, u32)>,
    /// Version of the atlas pixels last uploaded to the GPU texture. The
    /// atlas is shared across widgets within a single pipeline, so one
    /// counter is enough — uploading once per content change keeps the
    /// per-frame work O(instances) instead of O(atlas).
    last_uploaded_atlas_version: Option<u64>,
    /// Bumped only when atlas texels may have been replaced in-place. Additive
    /// glyph inserts leave retained terminal rows valid.
    atlas_epoch: u64,
}

struct PerWidgetEntry {
    state: PerWidgetGpuState,
    /// Last prepare across every window sharing iced's primitive storage.
    /// `Pipeline::trim` is called once per presented window, so frame-local
    /// booleans cannot distinguish a hidden widget from one owned by another
    /// window that presented immediately before this trim.
    last_seen_at: Instant,
    surface_released: bool,
    /// Widget viewport in physical target pixels: x, y, width, height.
    target_viewport: [f32; 4],
    /// Fallback generation built by this exact primitive's successful prepare.
    /// A retained surface from an older/stale-atlas primitive cannot satisfy
    /// the native-hide barrier.
    prepared_fallback_generation: Option<u64>,
}

const RELEASE_SURFACE_AFTER_UNSEEN: Duration = Duration::from_secs(1);
const EVICT_ENTRY_AFTER_UNSEEN: Duration = Duration::from_secs(30);

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum WidgetTrimAction {
    Keep,
    ReleaseSurface,
    Evict,
}

fn widget_trim_action(unseen_for: Duration, surface_released: bool) -> WidgetTrimAction {
    if unseen_for >= EVICT_ENTRY_AFTER_UNSEEN {
        WidgetTrimAction::Evict
    } else if unseen_for >= RELEASE_SURFACE_AFTER_UNSEEN && !surface_released {
        WidgetTrimAction::ReleaseSurface
    } else {
        WidgetTrimAction::Keep
    }
}

impl shader::Pipeline for TerminalPipeline {
    fn new(device: &wgpu::Device, _queue: &wgpu::Queue, format: wgpu::TextureFormat) -> Self {
        let atlas = GlyphAtlas::default_geometry();
        // Use per-channel ClearType blending when the device supports
        // dual-source blending (the vendored iced_wgpu requests the feature
        // when the adapter has it); else the grayscale fallback shader.
        let dual_source = device
            .features()
            .contains(wgpu::Features::DUAL_SOURCE_BLENDING);
        // Gated behind MUXDOCK_DEBUG so it doesn't print on every launch; set the
        // env var to see which glyph-blend path a given GPU took.
        if debug_enabled() {
            eprintln!(
                "[muxdock-ui] cell pipeline blend path: {}",
                if dual_source {
                    "dual-source ClearType"
                } else {
                    "grayscale AA (DUAL_SOURCE_BLENDING unavailable)"
                }
            );
        }
        let shared = SharedRenderResources::new(device, format, &atlas, dual_source);
        Self {
            shared,
            per_widget: std::collections::HashMap::new(),
            current_atlas_dims: None,
            last_uploaded_atlas_version: None,
            atlas_epoch: 0,
        }
    }

    fn trim(&mut self) {
        // Primitive storage is shared by all window renderers while each
        // window calls trim after its own present. Age from prepare time, not
        // trim count, so interleaved windows cannot release each other's cache.
        let now = Instant::now();
        self.per_widget.retain(|_, entry| {
            let unseen_for = now.saturating_duration_since(entry.last_seen_at);
            match widget_trim_action(unseen_for, entry.surface_released) {
                WidgetTrimAction::Keep => true,
                WidgetTrimAction::ReleaseSurface => {
                    // Release opportunistically on any later rendered frame;
                    // no timer or redraw wakeup is introduced. Hidden tabs do
                    // not retain a pane-sized target indefinitely.
                    entry.state.release_retained_surface();
                    entry.surface_released = true;
                    true
                }
                WidgetTrimAction::Evict => false,
            }
        });
    }
}

impl TerminalPipeline {
    fn prepare_widget_surface(
        &mut self,
        widget_id: u64,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        surface_frame: &TerminalSurfaceFrame<'_>,
        target_viewport: [f32; 4],
    ) {
        let now = Instant::now();
        let entry = self.per_widget.entry(widget_id).or_insert_with(|| {
            // Build a temporary atlas matching current dims to seed initial
            // uniforms. This prepare overwrites them with physical values.
            let seed_atlas = GlyphAtlas::default_geometry();
            PerWidgetEntry {
                state: PerWidgetGpuState::new(device, &self.shared, &seed_atlas),
                last_seen_at: now,
                surface_released: false,
                target_viewport,
                prepared_fallback_generation: None,
            }
        });
        entry.last_seen_at = now;
        entry.surface_released = false;
        entry.target_viewport = target_viewport;
        entry
            .state
            .update_retained_surface(device, queue, &self.shared, surface_frame);
    }
}

impl shader::Primitive for TerminalPrimitive {
    type Pipeline = TerminalPipeline;

    #[allow(clippy::too_many_lines)]
    fn prepare(
        &self,
        pipeline: &mut Self::Pipeline,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        bounds: &Rectangle,
        viewport: &shader::Viewport,
    ) {
        if let Some(entry) = pipeline.per_widget.get_mut(&self.widget_id) {
            entry.prepared_fallback_generation = None;
        }
        // bounds is logical pixels, but the wgpu render target uses
        // physical pixels. Convert both bounds and cell_size to physical
        // so the shader maps the cell grid 1:1 onto physical pixels
        // (matching the resolution at which DirectWrite rasterized the
        // glyphs into the atlas).
        // Quads carry physical-pixel geometry (cell pitch = ceil(metrics)
        // matching build_font_system; glyph offsets from the atlas). The only
        // job here is to give the shader the physical viewport size so it can
        // map those pixel coordinates to NDC. cell_size/slot_size are no longer
        // consumed by the vertex shader.
        let scale = viewport.scale_factor();
        let physical_viewport = viewport.physical_size();
        let phys_w = bounds.width * scale;
        let phys_h = bounds.height * scale;

        log_prepare_geometry_if_changed(
            bounds,
            scale,
            [phys_w, phys_h],
            [physical_viewport.width, physical_viewport.height],
        );

        let physical_uniforms = Uniforms {
            viewport_size: [phys_w, phys_h],
            cell_size: self.uniforms.cell_size,
            atlas_size: self.uniforms.atlas_size,
            gamma_params: self.uniforms.gamma_params,
            gamma_ratios: self.uniforms.gamma_ratios,
        };
        let atlas = self.atlas.lock_or_recover();
        if !primitive_atlas_is_compatible(&atlas, self.atlas_version) {
            // A later pane grew/replaced the shared atlas after this primitive was
            // built. Its quads no longer name the live texels. Keep this
            // widget's last complete retained surface instead of uploading a
            // larger atlas into the old texture or pairing stale quads with a
            // replacement atlas. The next primitive rebuilt against the live
            // atlas will advance it normally.
            if let Some(probe) = &self.surface_probe {
                probe.hide();
            }
            drop(atlas);
            let target_viewport = [bounds.x * scale, bounds.y * scale, phys_w, phys_h];
            let now = Instant::now();
            let can_hold_complete_surface = pipeline
                .per_widget
                .get_mut(&self.widget_id)
                .is_some_and(|entry| {
                    if !entry.state.hold_last_complete_retained_surface() {
                        return false;
                    }
                    entry.last_seen_at = now;
                    entry.surface_released = false;
                    entry.target_viewport = target_viewport;
                    true
                });
            if !can_hold_complete_surface {
                pipeline.per_widget.remove(&self.widget_id);
            }
            if let Some(wake) = self.atlas_recovery_wake {
                wake();
            }
            return;
        }
        self.sync_surface_probe(scale, physical_viewport.width, physical_viewport.height);

        let live_atlas_width = atlas.width_px();
        let live_atlas_height = atlas.height_px();
        let live_atlas_version = atlas.version();

        // Recreate atlas texture if dimensions changed (first frame, or
        // atlas was reconfigured). Rebuild every per-widget bind group
        // since they all reference the now-replaced atlas view.
        let dims_match = pipeline
            .current_atlas_dims
            .is_some_and(|(w, h)| w == live_atlas_width && h == live_atlas_height);

        let dims_changed = !dims_match;
        if dims_changed {
            // Recreate the GPU texture to match the current atlas dimensions.
            // Pass the real atlas (the shelf packer has no fixed slots, so we
            // can't reconstruct it from slot counts) — recreate_atlas only
            // reads its pixel dimensions + contents.
            pipeline.shared.recreate_atlas(device, queue, &atlas);
            for entry in pipeline.per_widget.values_mut() {
                entry.state.rebuild_bind_group(device, &pipeline.shared);
            }
            pipeline.current_atlas_dims = Some((live_atlas_width, live_atlas_height));
            pipeline.atlas_epoch = pipeline.atlas_epoch.wrapping_add(1);
            // `recreate_atlas` already uploaded every pixel. Recording that
            // version avoids immediately queueing the same (up to 64 MB)
            // upload a second time below.
            pipeline.last_uploaded_atlas_version = Some(live_atlas_version);
        }

        // Upload only glyph rectangles added since this pipeline's last
        // version. A 4096² atlas is 64 MB; full uploads for each newly seen
        // glyph leave several Metal staging allocations in flight and can
        // inflate RSS by hundreds of megabytes.
        if pipeline.last_uploaded_atlas_version != Some(live_atlas_version) {
            match atlas.updates_since(pipeline.last_uploaded_atlas_version) {
                AtlasUpdates::Unchanged => {}
                AtlasUpdates::Full => {
                    pipeline.shared.upload_atlas(queue, &atlas);
                    pipeline.atlas_epoch = pipeline.atlas_epoch.wrapping_add(1);
                }
                AtlasUpdates::Rects(rects) => {
                    for rect in rects {
                        let (pixels, bytes_per_row) = atlas.upload_rect_pixels(rect);
                        queue.write_texture(
                            wgpu::TexelCopyTextureInfo {
                                texture: pipeline.shared.atlas_texture(),
                                mip_level: 0,
                                origin: wgpu::Origin3d {
                                    x: u32::from(rect.x),
                                    y: u32::from(rect.y),
                                    z: 0,
                                },
                                aspect: wgpu::TextureAspect::All,
                            },
                            &pixels,
                            wgpu::TexelCopyBufferLayout {
                                offset: 0,
                                bytes_per_row: Some(bytes_per_row),
                                rows_per_image: Some(u32::from(rect.h)),
                            },
                            wgpu::Extent3d {
                                width: u32::from(rect.w),
                                height: u32::from(rect.h),
                                depth_or_array_layers: 1,
                            },
                        );
                    }
                }
            }
            pipeline.last_uploaded_atlas_version = Some(live_atlas_version);
        }
        drop(atlas);

        let surface_frame = TerminalSurfaceFrame {
            instances: &self.instances,
            uniforms: physical_uniforms,
            physical_size: [phys_w, phys_h],
            cell_height: self.cell_height,
            background: self.background,
            atlas_epoch: pipeline.atlas_epoch,
            scroll_damage: self.scroll_damage_frame(),
        };
        pipeline.prepare_widget_surface(
            self.widget_id,
            device,
            queue,
            &surface_frame,
            [bounds.x * scale, bounds.y * scale, phys_w, phys_h],
        );
        if let Some(entry) = pipeline.per_widget.get_mut(&self.widget_id) {
            entry.prepared_fallback_generation =
                self.portable_fallback_token.map(|token| token.generation);
        }
    }

    fn draw(&self, pipeline: &Self::Pipeline, render_pass: &mut wgpu::RenderPass<'_>) -> bool {
        if let Some(entry) = pipeline.per_widget.get(&self.widget_id) {
            if entry.state.has_pending_retained_surface_update() {
                return false;
            }
            entry.state.render_prepared(&pipeline.shared, render_pass);
            self.mark_portable_encoded(entry.prepared_fallback_generation);
        }
        true
    }

    fn render(
        &self,
        pipeline: &Self::Pipeline,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        clip_bounds: &Rectangle<u32>,
    ) {
        let Some(entry) = pipeline.per_widget.get(&self.widget_id) else {
            return;
        };
        if !entry.state.has_pending_retained_surface_update() {
            return;
        }

        entry
            .state
            .encode_pending_retained_surface_update(encoder, &pipeline.shared);

        let [x, y, width, height] = entry.target_viewport;
        if width <= 0.0 || height <= 0.0 || clip_bounds.width == 0 || clip_bounds.height == 0 {
            return;
        }
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("terminal_retained_surface_composite"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_viewport(x, y, width, height, 0.0, 1.0);
        pass.set_scissor_rect(
            clip_bounds.x,
            clip_bounds.y,
            clip_bounds.width,
            clip_bounds.height,
        );
        entry
            .state
            .render_retained_surface(&pipeline.shared, &mut pass);
        drop(pass);
        self.mark_portable_encoded(entry.prepared_fallback_generation);
    }
}

// --- Widget wrapper ---
//
// We implement `iced::core::Widget` directly (instead of using
// `iced::widget::Shader`) because the `Shader` widget wrapper does not
// pass `Shell` into its `Program`, and `Shell::request_input_method` is
// required to enable platform IME on the window.

/// Wraps a [`TerminalShader`] so it can be inserted into an iced widget
/// tree, owns the message-mapping callback, and routes IME events to
/// the terminal state.
#[allow(clippy::struct_excessive_bools)]
pub struct TerminalWidget<Message> {
    inner: TerminalShader,
    on_event: Box<dyn Fn(TerminalEvent) -> Message>,
    focused: bool,
    ctrl_held: bool,
    /// True while Shift is held. Bypasses terminal mouse-reporting mode so the
    /// user can drag-select and wheel-scroll locally even when a TUI (e.g.
    /// Claude Code) has grabbed the mouse — the standard terminal escape hatch
    /// (matches Windows Terminal / xterm Shift-override).
    shift_held: bool,
    /// True while the logo/Cmd key is held (the macOS half of the open
    /// modifier; Ctrl is the Win/Linux half).
    logo_held: bool,
    /// Where the focused session runs, for resolving clicked paths. `None`
    /// disables link activation (e.g. unknown target).
    link_target: Option<muxdock_core::pathlink::LinkTarget>,
    /// True when this session is an agent TUI (Claude Code / Codex / `OpenCode`):
    /// its classic renderer repaints the primary screen, so multi-logical-line
    /// copy must be WYSIWYG. A single logical line can still rejoin soft wraps.
    /// False for a plain shell. See
    /// `ToolKind::wysiwyg_copy` and `selection_text::render_selection_to_string`.
    wysiwyg_copy: bool,
}

/// Local discriminator returned by the mouse-handler helpers; replaces
/// the former `shader::Action<Message>` so `Widget::update` can route
/// outcomes to the `Shell`.
enum MouseAction<Message> {
    Publish(Message),
    Redraw,
}

/// Update an IME composition without letting background PTY repaint move its
/// anchor. A new composition starts at the current cursor; later preedit events
/// retain that first position until Commit/Closed clears the state.
fn stable_preedit(
    previous: Option<&crate::terminal_state::Preedit>,
    content: String,
    caret: usize,
    current_cursor: (u16, u16),
) -> crate::terminal_state::Preedit {
    let (anchor_row, anchor_col) = previous.map_or(current_cursor, |preedit| {
        (preedit.anchor_row, preedit.anchor_col)
    });
    crate::terminal_state::Preedit {
        content,
        caret,
        anchor_row,
        anchor_col,
        ambiguous_empty: false,
        plain_len: 0,
    }
}

/// Apply one platform preedit event while preserving the composition through
/// winit's transient empty marker.
///
/// On Windows, `WM_IME_COMPOSITION` with no payload and the pre-commit result
/// path both become `Preedit("", None)`. Sogou can emit that marker between
/// two non-empty updates. Clearing immediately makes both the inline text and
/// its candidate anchor disappear for one rendered frame. An empty preedit
/// with a concrete selection remains an intentional content update and clears
/// normally; Commit/Closed also clear explicitly in the event handler.
fn updated_preedit(
    previous: Option<&crate::terminal_state::Preedit>,
    content: String,
    selection: Option<&std::ops::Range<usize>>,
    current_cursor: (u16, u16),
) -> Option<crate::terminal_state::Preedit> {
    if content.is_empty() {
        return if selection.is_none() {
            previous.cloned().map(|mut preedit| {
                preedit.ambiguous_empty = true;
                preedit
            })
        } else {
            None
        };
    }

    let caret = selection.map_or(content.len(), |range| range.start);
    Some(stable_preedit(previous, content, caret, current_cursor))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct PreeditKeyOutcome {
    capture: bool,
    redraw: bool,
}

/// Decide whether the current IME composition owns one keyboard press.
///
/// Escape always ends the retained local preedit so a missing platform
/// `Closed` event can never swallow every later Escape. An ambiguous-empty
/// composition is already stale-capable, so that same press falls through to
/// the PTY. A visibly live composition consumes the cancelling press; the next
/// Escape is then guaranteed to reach the PTY.
fn handle_preedit_key(
    preedit: &mut Option<crate::terminal_state::Preedit>,
    key: &keyboard::Key,
    physical_escape: bool,
    committed_text: Option<&str>,
) -> PreeditKeyOutcome {
    let Some(ambiguous_empty) = preedit.as_ref().map(|preedit| preedit.ambiguous_empty) else {
        return PreeditKeyOutcome::default();
    };

    // Some Windows IMEs finish punctuation by emitting a keyboard press with
    // committed text after the last `Preedit("", None)`, without a separate
    // InputMethod::Commit. After switching to a Latin layout that text can be
    // ASCII too. `text_with_all_modifiers` can also carry a control character
    // for an application chord such as Ctrl+Shift+T; that chord must escape a
    // stale ambiguous composition as well. Release it so the app-level
    // mode-aware encoder or shortcut handler can receive the event. A visibly
    // live composition still owns the same press.
    if ambiguous_empty && committed_text.is_some_and(|text| !text.is_empty()) {
        *preedit = None;
        return PreeditKeyOutcome {
            capture: false,
            redraw: true,
        };
    }

    if physical_escape || matches!(key, keyboard::Key::Named(keyboard::key::Named::Escape)) {
        *preedit = None;
        return PreeditKeyOutcome {
            capture: !ambiguous_empty,
            redraw: true,
        };
    }

    PreeditKeyOutcome {
        capture: true,
        redraw: false,
    }
}

struct FocusedTerminalTransition {
    clear_current: bool,
    previous: Option<TerminalStateHandle>,
}

/// Reconcile the terminal-state handle that owns IME focus in a reusable iced
/// widget slot. Returning the previous handle lets the caller clear both sides
/// of A-to-B tab changes before the current terminal receives another event.
fn transition_focused_terminal(
    focused_terminal: &mut Option<TerminalStateHandle>,
    terminal: &TerminalStateHandle,
    focused: bool,
) -> FocusedTerminalTransition {
    let same_terminal = focused_terminal
        .as_ref()
        .is_some_and(|owner| Arc::ptr_eq(owner, terminal));
    if focused && same_terminal {
        return FocusedTerminalTransition {
            clear_current: false,
            previous: None,
        };
    }

    let previous = focused_terminal.take();
    let had_previous = previous.is_some();
    if focused {
        *focused_terminal = Some(Arc::clone(terminal));
    }
    FocusedTerminalTransition {
        clear_current: focused || had_previous,
        previous: previous.filter(|owner| !Arc::ptr_eq(owner, terminal)),
    }
}

fn reconcile_focused_terminal_preedit(
    focused_terminal: &mut Option<TerminalStateHandle>,
    terminal: &TerminalStateHandle,
    focused: bool,
) -> bool {
    let transition = transition_focused_terminal(focused_terminal, terminal, focused);
    let previous_cleared = transition
        .previous
        .is_some_and(|state| state.lock_or_recover().preedit.take().is_some());
    let current_cleared =
        transition.clear_current && terminal.lock_or_recover().preedit.take().is_some();
    previous_cleared || current_cleared
}

/// Rebind widget-local click metadata when a reusable terminal slot changes
/// session identity. PTY button ownership itself lives on TerminalState.
fn reconcile_widget_terminal_owner(
    owner_terminal: &mut Option<usize>,
    terminal_id: usize,
    pending_click_open: &mut Option<LinkHit>,
) -> bool {
    if *owner_terminal == Some(terminal_id) {
        return false;
    }
    *owner_terminal = Some(terminal_id);
    *pending_click_open = None;
    true
}

impl<Message> MouseAction<Message> {
    /// Whether handling this action should mark the iced event `Captured`.
    ///
    /// Only `Publish` captures — the terminal *consumed* the event (forwarded
    /// to the PTY, copied a selection, focused, opened a context menu, …). A
    /// bare `Redraw` is a repaint side-effect, NOT consumption, so it must not
    /// capture: `event::listen()` delivers only *uncaptured* events to the app,
    /// and drag-to-split's `DragEnd` runs off the global `ButtonReleased(Left)`.
    /// Dropping a tab on a pane body releases over the terminal, which — having
    /// no PTY press of its own — emits only a trailing `Redraw`; capturing it
    /// swallowed the release and silently broke the split (TODO regression
    /// 2026-06-04, `195c413`).
    fn captures_event(&self) -> bool {
        matches!(self, Self::Publish(_))
    }
}

/// Per-widget transient state held in iced's widget tree.
#[derive(Default)]
struct WidgetState {
    /// State-handle identity currently associated with widget-local click
    /// metadata. A tab swap reuses the widget slot but must not reuse the old
    /// tab's pending link activation.
    mouse_terminal: Option<usize>,
    /// Live `(ctrl, shift, logo)` modifier state, tracked from the keyboard events
    /// this widget receives. `None` until the first keyboard event, then the
    /// authoritative source for Ctrl+wheel zoom and the Shift mouse-report
    /// bypass. Preferred over the view-time `ctrl_held`/`shift_held` snapshot,
    /// which lags a frame and is cleared when the window loses focus.
    /// Live `(ctrl, shift, logo)` modifier state, tracked from keyboard events.
    modifiers: Option<(bool, bool, bool)>,
    /// State-handle identity of the terminal that most recently owned IME
    /// focus in this reusable widget slot. A tab swap can replace the handle
    /// without changing the slot or its `focused` flag.
    focused_terminal: Option<TerminalStateHandle>,
    /// Link hit recorded on a **no-modifier** left press, consumed on the
    /// matching release to open on a *clean single click* (press→release with
    /// no drag). `None` unless the press landed on a resolvable link with no
    /// modifier held. Ctrl/Cmd+click opens immediately on press instead.
    pending_click_open: Option<LinkHit>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct LinkHit {
    resolved: muxdock_core::pathlink::ResolvedOpen,
    search: Option<muxdock_core::pathfind::SearchHint>,
    /// A bare token that is actionable only when it resolves to an existing
    /// local directory. It is considered on press only, never during hover or
    /// rendering, so the hot path remains I/O-free and ordinary prose stays
    /// non-clickable.
    bare_directory_candidate: bool,
    /// Longer unquoted path candidates containing spaces, resolved without I/O.
    /// On a local press, the first existing directory replaces `resolved`.
    directory_candidates: Vec<std::path::PathBuf>,
}

fn confirm_local_directory_hit(
    hit: Option<LinkHit>,
    mut is_dir: impl FnMut(&std::path::Path) -> bool,
) -> Option<LinkHit> {
    let mut hit = hit?;
    if let Some(path) = hit
        .directory_candidates
        .iter()
        .find(|path| is_dir(path))
        .cloned()
    {
        hit.resolved = muxdock_core::pathlink::ResolvedOpen::LocalPath(path);
        hit.search = None;
        hit.bare_directory_candidate = false;
        return Some(hit);
    }
    if hit.bare_directory_candidate
        && !matches!(
            &hit.resolved,
            muxdock_core::pathlink::ResolvedOpen::LocalPath(path) if is_dir(path)
        )
    {
        return None;
    }
    Some(hit)
}

#[derive(Copy, Clone)]
struct MousePoints {
    buffer: Point,
    report: Point,
}

/// Convert canvas bounds (logical px) and cell metrics (logical px) into
/// a (cols, rows) grid. Floors and clamps to >=1 — matches the PTY's
/// minimum size guarantee in `muxdock-platform::pty::PtySize::new`.
#[must_use]
pub fn bounds_to_grid(width: f32, height: f32, cell_w: f32, cell_h: f32) -> (u16, u16) {
    if cell_w <= 0.0 || cell_h <= 0.0 {
        return (1, 1);
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let cols = ((width / cell_w).floor().max(1.0)) as u16;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let rows = ((height / cell_h).floor().max(1.0)) as u16;
    (cols.max(1), rows.max(1))
}

/// What a relay pane's unzoomed fit (Ctrl+0) makes visible (ADR-0243).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RelayFit {
    /// The host's full width spans the pane. Rows that no longer fit are
    /// cropped from the top, as when zoomed in, so the right edge of the text
    /// is the pane edge and the first zoom step starts wrapping. Used on the
    /// primary screen, where a zoomed pane wraps.
    Width,
    /// The whole host grid fits on both axes. Used on the alternate screen:
    /// full-screen programs never wrap, and their top rows matter.
    WholeGrid,
}

impl RelayFit {
    fn for_screen(screen: &muxdock_core::vt::ScreenBuffer) -> Self {
        if screen.on_alt_screen() {
            Self::WholeGrid
        } else {
            Self::Width
        }
    }
}

/// Client-local fit scale for a host-owned Live Share grid; `None` for an
/// owned pane, which always draws at scale 1.
///
/// The host's canonical `(cols, rows)` remains authoritative, so a joiner pane
/// cannot resize or reflow it. Scale the already-rasterized cell geometry
/// uniformly until the grid fills the pane as `fit` asks. The fit is measured
/// against the current cell metrics, so it does not depend on the global
/// terminal font; the pane's own relay zoom multiplies it (ADR-0216).
#[must_use]
fn canonical_grid_render_scale(
    fit: Option<RelayFit>,
    screen_cols: u16,
    screen_rows: u16,
    viewport_width: f32,
    viewport_height: f32,
    base_cell_w: f32,
    base_cell_h: f32,
) -> f32 {
    let Some(fit) = fit else {
        return 1.0;
    };
    if screen_cols == 0
        || screen_rows == 0
        || viewport_width <= 0.0
        || viewport_height <= 0.0
        || base_cell_w <= 0.0
        || base_cell_h <= 0.0
    {
        return 1.0;
    }

    let width_scale = viewport_width / (f32::from(screen_cols) * base_cell_w);
    let scale = match fit {
        RelayFit::Width => width_scale,
        RelayFit::WholeGrid => {
            width_scale.min(viewport_height / (f32::from(screen_rows) * base_cell_h))
        }
    };
    if scale.is_finite() && scale > 0.0 {
        if (scale - 1.0).abs() > f32::EPSILON {
            // Leave a sub-pixel rounding margin so converting the effective
            // metrics back through `bounds_to_grid(...).floor()` cannot lose
            // the final canonical row or column. This applies in both fit
            // directions because either axis can be the exact constraint.
            scale * (1.0 - 4.0 * f32::EPSILON)
        } else {
            1.0
        }
    } else {
        1.0
    }
}

/// How a pane shows its terminal grid: the cell scale, the grid of cells
/// that fit, and the first canonical row and column on screen.
#[derive(Clone, Copy, Debug, PartialEq)]
struct GridView {
    render_scale: f32,
    grid: (u16, u16),
    origin_col: u16,
    origin_row: u16,
    /// History rows shown above the host grid when the pane is taller than
    /// it on the primary screen, so the grid ends at the pane's bottom like
    /// a local terminal (ADR-0282). Zero when rows are cropped instead, on
    /// the alternate screen, when wrapping, and for owned panes.
    top_rows: u16,
}

impl GridView {
    /// Last first-column a pan may reach for a host grid `screen_cols` wide.
    const fn max_origin_col(&self, screen_cols: u16) -> u16 {
        screen_cols.saturating_sub(self.grid.0)
    }
}

/// Relay zoom steps, pan column and host-follows-pane as a frame-key
/// component.
const fn relay_view_key(state: &TerminalState, canonical_grid: bool) -> (i32, u16, bool) {
    if canonical_grid {
        (
            state.relay_zoom_steps(),
            state.relay_pan_col(),
            state.relay_host_follows_pane(),
        )
    } else {
        (0, 0, false)
    }
}

/// Host rows a relay pane keeps in view, counted from the top of the grid
/// (ADR-0219). Owned panes never crop, so they skip the row scan.
fn relay_content_rows(
    canonical_grid: bool,
    screen: &muxdock_core::vt::ScreenBuffer,
    viewport: TerminalViewport,
) -> u16 {
    if canonical_grid {
        crate::terminal_viewport::rows_through_content(screen, viewport.bottom_padding())
    } else {
        screen.size().rows
    }
}

/// A relay pane's zoom and pan, and whether its host follows its size.
#[derive(Clone, Copy, Debug, PartialEq)]
struct RelayView {
    zoom: f32,
    pan_col: u16,
    /// The host resizes to this pane's grid (a shared-project tab in
    /// control). A host grid of another size is a resize still on its way,
    /// so the pane draws it at the pane's own cell size, cropped or with
    /// room to spare, instead of stretching it to fit; stretching made the
    /// text grow and shrink while the window was dragged (ADR-0290).
    host_follows_pane: bool,
}

impl RelayView {
    /// A pane that fits the host grid, as a joined Live Share tab does.
    #[cfg(test)]
    const fn fitted(zoom: f32, pan_col: u16) -> Self {
        Self {
            zoom,
            pan_col,
            host_follows_pane: false,
        }
    }

    /// Whether a host grid wider than the pane is only a resize on its way:
    /// the host follows the pane and the pane is not zoomed. Such a pane
    /// crops for that moment instead of wrapping (ADR-0237, ADR-0290).
    fn awaits_host_width(self) -> bool {
        self.host_follows_pane && (self.zoom - 1.0).abs() <= f32::EPSILON
    }
}

/// Relay zoom and pan for a pane; owned panes always use the identity.
fn relay_view_params(state: &TerminalState, canonical_grid: bool) -> RelayView {
    if canonical_grid {
        RelayView {
            zoom: state.relay_zoom(),
            pan_col: state.relay_pan_col(),
            host_follows_pane: state.relay_host_follows_pane(),
        }
    } else {
        RelayView {
            zoom: 1.0,
            pan_col: 0,
            host_follows_pane: false,
        }
    }
}

/// Lay out a pane's grid. Owned panes show their own grid at scale 1 from
/// the top-left. A relay pane fits the host grid as `fit` asks (ADR-0243),
/// unless the host follows the pane's size (ADR-0290), multiplies that by
/// its own zoom, keeps the lowest content row (and the
/// input line) in view, and starts at the panned column when the zoom makes
/// the grid wider than the pane (ADR-0216, ADR-0219). `content_rows` is the
/// host grid's
/// [`rows_through_content`](crate::terminal_viewport::rows_through_content).
#[allow(clippy::too_many_arguments)]
#[must_use]
fn grid_view(
    canonical_grid: bool,
    relay_fit: RelayFit,
    screen_cols: u16,
    screen_rows: u16,
    content_rows: u16,
    viewport_width: f32,
    viewport_height: f32,
    cell_w: f32,
    cell_h: f32,
    relay_view: RelayView,
) -> GridView {
    let RelayView {
        zoom: relay_zoom,
        pan_col: relay_pan_col,
        host_follows_pane,
    } = relay_view;
    let fit = canonical_grid_render_scale(
        (canonical_grid && !host_follows_pane).then_some(relay_fit),
        screen_cols,
        screen_rows,
        viewport_width,
        viewport_height,
        cell_w,
        cell_h,
    );
    let zoom = if canonical_grid && relay_zoom.is_finite() && relay_zoom > 0.0 {
        relay_zoom
    } else {
        1.0
    };
    let render_scale = fit * zoom;
    let grid = bounds_to_grid(
        viewport_width,
        viewport_height,
        (cell_w * render_scale).max(f32::EPSILON),
        (cell_h * render_scale).max(f32::EPSILON),
    );
    let origin_row = viewport_origin_row(canonical_grid, content_rows.min(screen_rows), grid.1);
    let origin_col = if canonical_grid {
        relay_pan_col.min(screen_cols.saturating_sub(grid.0))
    } else {
        0
    };
    GridView {
        render_scale,
        grid,
        origin_col,
        origin_row,
        top_rows: relay_top_rows(canonical_grid, relay_fit, screen_cols, screen_rows, grid),
    }
}

/// History rows above the host grid in a relay pane taller than that grid
/// (ADR-0282). A relay tab of the orchard project (2026-12-06) drew a host grid shorter
/// than its width-fitted pane from the top, leaving blank rows under Claude's
/// input box. Only the primary screen has history to show, and a pane
/// narrower than the host wraps instead (ADR-0237), which anchors its own
/// bottom row.
#[must_use]
const fn relay_top_rows(
    canonical_grid: bool,
    fit: RelayFit,
    screen_cols: u16,
    screen_rows: u16,
    grid: (u16, u16),
) -> u16 {
    if canonical_grid && matches!(fit, RelayFit::Width) && grid.0 >= screen_cols {
        grid.1.saturating_sub(screen_rows)
    } else {
        0
    }
}

/// Columns one wheel notch pans a zoomed relay pane: an eighth of the
/// visible width, at least 3.
fn relay_pan_cols_per_notch(visible_cols: u16) -> i32 {
    i32::from((visible_cols / 8).max(3))
}

/// Horizontal pan, in columns, for a wheel event over a zoomed relay pane.
/// A horizontal wheel or trackpad swipe always pans; a vertical wheel pans
/// only with Shift. Positive deltas reveal content to the left, like the
/// vertical wheel reveals content above, so they move the first visible
/// column toward 0.
#[allow(clippy::cast_possible_truncation)]
fn relay_wheel_pan_cols(
    delta: &mouse::ScrollDelta,
    shift_held: bool,
    visible_cols: u16,
    cell_w: f32,
) -> i32 {
    match *delta {
        mouse::ScrollDelta::Lines { x, y } => {
            let notches = if x.abs() >= f32::EPSILON {
                x
            } else if shift_held {
                y
            } else {
                0.0
            };
            -(notches.round() as i32).saturating_mul(relay_pan_cols_per_notch(visible_cols))
        }
        mouse::ScrollDelta::Pixels { x, y } => {
            let pixels = if x.abs() >= f32::EPSILON {
                x
            } else if shift_held {
                y
            } else {
                0.0
            };
            -((pixels / cell_w.max(f32::EPSILON)).round() as i32)
        }
    }
}

/// First canonical row shown in a local terminal viewport.
///
/// Owned PTYs resize to the viewport and therefore always start at row zero.
/// A Live Share joiner cannot resize the host-owned grid; when its pane is
/// shorter, crop rows from the top so the lowest content row (the
/// prompt/input) stays fully visible. `content_rows` counts the host rows
/// through that content, so blank rows under a short session are cropped
/// before its input line (ADR-0219). On the primary screen the fit spans the
/// host width, so a pane wider than the host's aspect crops here even
/// unzoomed (ADR-0243); on the alternate screen the whole grid fits.
#[must_use]
const fn viewport_origin_row(canonical_grid: bool, content_rows: u16, viewport_rows: u16) -> u16 {
    if canonical_grid {
        content_rows.saturating_sub(viewport_rows)
    } else {
        0
    }
}

/// The wrap layout for a relay pane zoomed wider than its pane, on the
/// primary screen (ADR-0237). `None` keeps the plain grid with its crop and
/// pan: owned panes, a relay pane at or below its fit, and full-screen
/// programs on the alternate screen, whose layout wrapping would break.
#[allow(clippy::too_many_arguments)]
fn relay_wrap_layout(
    canonical_grid: bool,
    screen: &muxdock_core::vt::ScreenBuffer,
    viewport: TerminalViewport,
    view: &GridView,
    relay_view: RelayView,
    content_rows: u16,
    keep: Option<(u16, u16)>,
) -> Option<crate::relay_wrap::WrapLayout> {
    let size = screen.size();
    if !canonical_grid
        || screen.on_alt_screen()
        || view.grid.0 >= size.cols
        || size.rows == 0
        || relay_view.awaits_host_width()
    {
        return None;
    }
    // At the live bottom the input line ends the pane; scrolled back, the
    // last row of the scrolled view does.
    let anchor_row = if viewport.effective_scroll_back() > 0 {
        size.rows - 1
    } else {
        content_rows.clamp(1, size.rows) - 1
    };
    let cell = |row: u16, col: u16| {
        let cell = viewport.cell(screen, row, col);
        (cell.ch, cell.width)
    };
    Some(crate::relay_wrap::WrapLayout::new(
        &crate::relay_wrap::WrapInput {
            host_cols: size.cols,
            host_rows: size.rows,
            pane_cols: view.grid.0,
            pane_rows: view.grid.1,
            anchor_row,
            keep,
            cell: &cell,
        },
    ))
}

/// The host (column, visible row) a pane cell shows: through the wrap layout
/// when the relay pane wraps (ADR-0237), else through the crop and pan.
fn pane_cell_to_host(
    view: &GridView,
    wrap: Option<&crate::relay_wrap::WrapLayout>,
    screen_cols: u16,
    screen_rows: u16,
    local_col: u16,
    local_row: u16,
) -> (u16, u16) {
    wrap.and_then(|wrap| wrap.host_cell(local_row, local_col))
        .map_or_else(
            || canonical_visible_cell(view, screen_cols, screen_rows, local_col, local_row),
            |(row, col)| (col, row),
        )
}

/// Map one local viewport cell back into the canonical live grid. This keeps
/// mouse reports, selection, and link hit-testing aligned with a relay pane's
/// bottom crop and horizontal pan.
#[must_use]
fn canonical_visible_cell(
    view: &GridView,
    screen_cols: u16,
    screen_rows: u16,
    local_col: u16,
    local_row: u16,
) -> (u16, u16) {
    let col = local_col.saturating_add(view.origin_col);
    let row = local_row.saturating_add(view.origin_row);
    (
        col.min(screen_cols.saturating_sub(1)),
        row.min(screen_rows.saturating_add(view.top_rows).saturating_sub(1)),
    )
}

/// Shrink the grid by one column to trigger a SIGWINCH resize.
///
/// Used by the "Reformat" action to force the agent + buffer to re-wrap at
/// the current width. Returns `None` for a degenerate pane (≤1 col) that
/// can't shrink without hitting zero.
#[must_use]
pub fn reformat_nudge(cols: u16, rows: u16) -> Option<(u16, u16)> {
    if cols > 1 {
        Some((cols - 1, rows))
    } else {
        None
    }
}

/// Map iced/winit's semantic wheel delta to a zoom-step delta.
///
/// Positive vertical deltas move content down and reveal older content,
/// which follows the universal wheel-up = zoom-in convention. The OS backend
/// already incorporates device and user preferences such as macOS Natural
/// Scrolling, so no platform sign correction belongs here.
#[must_use]
fn wheel_zoom_steps(notches: i32) -> i32 {
    notches
}

#[must_use]
fn reported_wheel_button(lines: i32) -> Option<muxdock_core::vt::mouse::MouseButton> {
    match lines.cmp(&0) {
        std::cmp::Ordering::Greater => Some(muxdock_core::vt::mouse::MouseButton::WheelUp),
        std::cmp::Ordering::Less => Some(muxdock_core::vt::mouse::MouseButton::WheelDown),
        std::cmp::Ordering::Equal => None,
    }
}

#[must_use]
fn mouse_tracking_enabled(modes: &muxdock_core::vt::screen::ModeState) -> bool {
    modes.mouse_x10 || modes.mouse_normal || modes.mouse_button_event || modes.mouse_any_event
}

#[must_use]
fn reported_motion_button(
    modes: &muxdock_core::vt::screen::ModeState,
    left_button_reported: bool,
) -> Option<muxdock_core::vt::mouse::MouseButton> {
    if left_button_reported && (modes.mouse_button_event || modes.mouse_any_event) {
        Some(muxdock_core::vt::mouse::MouseButton::Left)
    } else if !left_button_reported && modes.mouse_any_event {
        Some(muxdock_core::vt::mouse::MouseButton::NoButton)
    } else {
        None
    }
}

#[must_use]
fn encode_mouse_report(
    button: muxdock_core::vt::mouse::MouseButton,
    action: muxdock_core::vt::mouse::MouseAction,
    point: Point,
    modes: &muxdock_core::vt::screen::ModeState,
) -> Option<Vec<u8>> {
    let event = muxdock_core::vt::mouse::MouseEvent {
        button,
        action,
        row: point.row.try_into().unwrap_or(u16::MAX),
        col: point.col,
        shift: false,
        ctrl: false,
        alt: false,
    };
    muxdock_core::vt::mouse::encode(&event, modes)
}

#[must_use]
fn wheel_input_bytes(
    modes: &muxdock_core::vt::screen::ModeState,
    on_alt_screen: bool,
    shift_held: bool,
    lines: i32,
    point: Point,
) -> Option<Vec<u8>> {
    if shift_held {
        return None;
    }
    if let Some(button) = reported_wheel_button(lines)
        && let Some(bytes) = encode_mouse_report(
            button,
            muxdock_core::vt::mouse::MouseAction::Press,
            point,
            modes,
        )
    {
        return Some(bytes);
    }
    muxdock_core::vt::mouse::encode_alternate_scroll(lines, modes, on_alt_screen)
}

#[must_use]
fn scroll_back_after_wheel(scroll_back: u32, max_scroll: u32, lines: i32) -> u32 {
    if lines > 0 {
        scroll_back
            .saturating_add(lines.unsigned_abs())
            .min(max_scroll)
    } else {
        scroll_back.saturating_sub(lines.unsigned_abs())
    }
}

/// True while the left button is still dragging out a selection.
///
/// A finished selection stays in [`TerminalState`] after auto-copy, and in a
/// mouse-reporting TUI it is not painted at all, so only a drag in progress may
/// change what the wheel does.
#[must_use]
const fn selection_drag_active(state: &TerminalState) -> bool {
    state.drag.is_some() && state.selection.is_some()
}

#[must_use]
const fn ctrl_wheel_is_zoom(ctrl_held: bool, selection_drag_active: bool) -> bool {
    ctrl_held && !selection_drag_active
}

impl<Message: 'static, Theme, Renderer> Widget<Message, Theme, Renderer> for TerminalWidget<Message>
where
    Renderer: primitive::Renderer,
{
    fn size(&self) -> iced::Size<Length> {
        iced::Size {
            width: Length::Fill,
            height: Length::Fill,
        }
    }

    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<WidgetState>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(WidgetState::default())
    }

    fn layout(
        &mut self,
        _tree: &mut tree::Tree,
        _renderer: &Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        layout::atomic(limits, Length::Fill, Length::Fill)
    }

    #[allow(clippy::significant_drop_tightening, clippy::too_many_lines)]
    fn update(
        &mut self,
        tree: &mut tree::Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _renderer: &Renderer,
        _clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        _viewport: &Rectangle,
    ) {
        let bounds = layout.bounds();

        // Publish a BoundsChanged event when the rendered widget size
        // crosses a cell boundary. The app uses this as the authoritative
        // PTY/screen size for the active session — see TerminalEvent
        // docs in terminal_state.rs.
        let grid = bounds_to_grid(
            bounds.width,
            bounds.height,
            self.inner.cell_w,
            self.inner.cell_h,
        );
        let grid_changed = self.inner.state.lock_or_recover().report_grid_change(grid);
        if grid_changed {
            shell.publish((self.on_event)(TerminalEvent::BoundsChanged {
                cols: grid.0,
                rows: grid.1,
            }));
        }
        let widget_state = tree.state.downcast_mut::<WidgetState>();

        let terminal_id = Arc::as_ptr(&self.inner.state) as usize;
        reconcile_widget_terminal_owner(
            &mut widget_state.mouse_terminal,
            terminal_id,
            &mut widget_state.pending_click_open,
        );
        if reconcile_focused_terminal_preedit(
            &mut widget_state.focused_terminal,
            &self.inner.state,
            self.focused,
        ) {
            shell.request_redraw();
        }

        // Track live modifier state from the keyboard events this widget
        // receives, and use it for the rest of this call. The view-time
        // `ctrl_held`/`shift_held` snapshot is a frame behind (it is baked from
        // `self.modifiers` when `view()` last ran) and is cleared when the
        // window loses focus, so Ctrl+wheel zoom and the Shift bypass would
        // miss. Keyboard events carry the current modifiers and are dispatched
        // to every widget, so this stays correct without the app threading it
        // in. Falls back to the snapshot until the first keyboard event.
        match event {
            Event::Keyboard(keyboard::Event::ModifiersChanged(m)) => {
                widget_state.modifiers = Some((m.control(), m.shift(), m.logo()));
            }
            Event::Keyboard(
                keyboard::Event::KeyPressed { modifiers, .. }
                | keyboard::Event::KeyReleased { modifiers, .. },
            ) => {
                widget_state.modifiers =
                    Some((modifiers.control(), modifiers.shift(), modifiers.logo()));
            }
            _ => {}
        }
        if let Some((ctrl, shift, logo)) = widget_state.modifiers {
            self.ctrl_held = ctrl;
            self.shift_held = shift;
            self.logo_held = logo;
        }

        // Request IME on every update tick when this pane is focused.
        // The cursor rectangle positions the OS candidate window next to
        // the terminal caret rather than at the screen corner.
        let (
            current_cursor,
            screen_size,
            visual_revision,
            content_viewport,
            content_rows,
            relay_fit,
            frame_in_progress,
        ) = {
            let mut state = self.inner.state.lock_or_recover();
            let screen = self.inner.screen.lock_or_recover();
            let content_viewport = state.sync_viewport(&screen);
            state.reconcile_pending_commit(&screen);
            (
                (screen.cursor_row(), screen.cursor_col()),
                screen.size(),
                screen.revision().visual_revision(),
                content_viewport,
                relay_content_rows(self.inner.canonical_grid, &screen, content_viewport),
                RelayFit::for_screen(&screen),
                screen.modes().synchronized_output,
            )
        };
        let now = Instant::now();
        // Committed IME text stays drawn until its echo arrives or its deadline
        // passes; keep a frame scheduled for that deadline.
        {
            let mut state = self.inner.state.lock_or_recover();
            if state.expire_pending_commit(now) {
                shell.request_redraw();
            } else if let Some(deadline) = state.prediction_deadline() {
                shell.request_redraw_at(iced::window::RedrawRequest::At(deadline));
            }
        }
        let (view, wrap) = {
            let mut state = self.inner.state.lock_or_recover();
            // A wrapping relay pane shows every column; nothing to pan to.
            let wrap = state.relay_wrap().cloned();
            let layout_view = |state: &TerminalState| {
                grid_view(
                    self.inner.canonical_grid,
                    relay_fit,
                    screen_size.cols,
                    screen_size.rows,
                    content_rows,
                    bounds.width,
                    bounds.height,
                    self.inner.cell_w,
                    self.inner.cell_h,
                    relay_view_params(state, self.inner.canonical_grid),
                )
            };
            let view = layout_view(&state);
            // After the user types into a zoomed relay pane, keep the host
            // cursor's column on screen so the echo is not hidden (ADR-0216).
            // Mid-frame the cursor is wherever the host is drawing, often the
            // last column of a full-width border, not where it will rest
            // (ADR-0220).
            let view = if self.inner.canonical_grid
                && wrap.is_none()
                && !frame_in_progress
                && state.follow_relay_cursor(
                    current_cursor.1,
                    view.grid.0,
                    view.max_origin_col(screen_size.cols),
                    now,
                ) {
                shell.request_redraw();
                layout_view(&state)
            } else {
                view
            };
            // The pan hint overlay reads this when it draws (ADR-0228).
            let hidden = if self.inner.canonical_grid && wrap.is_none() {
                view.origin_col
            } else {
                0
            };
            if state.set_relay_top_rows(view.top_rows) {
                shell.request_redraw();
            }
            if state.note_relay_hidden_cols(hidden) {
                shell.request_redraw();
            }
            (view, wrap)
        };
        let render_cell_w = (self.inner.cell_w * view.render_scale).max(f32::EPSILON);
        let render_cell_h = (self.inner.cell_h * view.render_scale).max(f32::EPSILON);
        let viewport_grid = view.grid;
        let viewport_row = view.origin_row;
        if self.focused {
            let (cursor_row, cursor_col) = self
                .inner
                .state
                .lock_or_recover()
                .ime_anchor(current_cursor, now);
            // Clamp into visible pane bounds. TUIs in alternate-buffer mode
            // (e.g. Claude Code) often park the PTY cursor outside the
            // visible grid because they handle their own input layout.
            // Without this clamp we'd send winit a window-relative point
            // outside the actual window, and the IME candidate window
            // appears in arbitrary positions.
            let max_x = (bounds.x + bounds.width - render_cell_w).max(bounds.x);
            let max_y = (bounds.y + bounds.height - render_cell_h).max(bounds.y);
            let live_row = content_viewport
                .with_top_rows(view.top_rows)
                .live_row(cursor_row)
                .unwrap_or(u16::MAX);
            // Pane cells from the pane's top-left to the cursor cell.
            let (cursor_x, cursor_y) = wrap
                .as_ref()
                .and_then(|wrap| wrap.place(live_row, cursor_col))
                .map_or_else(
                    || {
                        (
                            f32::from(cursor_col) - f32::from(view.origin_col),
                            f32::from(live_row) - f32::from(viewport_row),
                        )
                    },
                    |(row, col)| (f32::from(col), f32::from(row)),
                );
            let cursor_rect = Rectangle {
                x: (bounds.x + cursor_x * render_cell_w).clamp(bounds.x, max_x),
                y: (bounds.y + cursor_y * render_cell_h).clamp(bounds.y, max_y),
                width: render_cell_w,
                height: render_cell_h,
            };
            shell.request_input_method::<String>(&input_method::InputMethod::Enabled {
                cursor: cursor_rect,
                purpose: input_method::Purpose::Terminal,
                preedit: None,
            });
        }

        // IME composition events belong only to the focused terminal. Iced
        // dispatches keyboard events to every widget, so an inactive pane with
        // a stale preedit must not capture Escape (or any other key) before the
        // focused pane/app can forward it to its PTY. Mouse events still need
        // to reach inactive panes so a click can focus them.
        if self.focused {
            match event {
                Event::InputMethod(input_method::Event::Opened) => return,
                Event::InputMethod(input_method::Event::Preedit(content, selection)) => {
                    let mut state = self.inner.state.lock_or_recover();
                    let start = state.composition_start(current_cursor, now);
                    state.preedit = updated_preedit(
                        state.preedit.as_ref(),
                        content.clone(),
                        selection.as_ref(),
                        start,
                    );
                    drop(state);
                    shell.capture_event();
                    shell.request_redraw();
                    return;
                }
                Event::InputMethod(input_method::Event::Commit(text)) => {
                    self.inner.state.lock_or_recover().commit_composition(
                        text,
                        current_cursor,
                        visual_revision,
                        now,
                    );
                    shell.publish((self.on_event)(TerminalEvent::WriteText(text.clone())));
                    shell.capture_event();
                    shell.request_redraw();
                    return;
                }
                Event::InputMethod(input_method::Event::Closed) => {
                    {
                        let mut state = self.inner.state.lock_or_recover();
                        state.preedit = None;
                    }
                    shell.request_redraw();
                    return;
                }
                Event::Keyboard(keyboard::Event::KeyPressed {
                    key,
                    physical_key,
                    text,
                    ..
                }) => {
                    // While composing, the IME owns the keys; swallow them so
                    // the app-level event listener does not double-forward.
                    let outcome = self.inner.state.lock().ok().map_or_else(
                        PreeditKeyOutcome::default,
                        |mut state| {
                            handle_preedit_key(
                                &mut state.preedit,
                                key,
                                *physical_key == keyboard::key::Code::Escape,
                                text.as_deref(),
                            )
                        },
                    );
                    if outcome.capture {
                        shell.capture_event();
                    }
                    if outcome.redraw {
                        shell.request_redraw();
                    }
                    return;
                }
                Event::Keyboard(_) => {
                    let has_preedit = self.inner.state.lock().is_ok_and(|st| st.preedit.is_some());
                    if has_preedit {
                        shell.capture_event();
                    }
                    return;
                }
                _ => {}
            }
        }

        // Mouse handling (logic transplanted from the former
        // shader::Program::update impl).
        use iced::mouse::{Button, Event as MouseEvent, ScrollDelta};

        let mut state = self.inner.state.lock_or_recover();
        // A left release is not guaranteed to arrive after the pointer leaves
        // the window (Alt+Tab and overlay/window transitions are the common
        // cases). Cancel both halves of the gesture before the cursor-position
        // early return below. Otherwise a drag whose pointer was above/below
        // the pane can leave `auto_scroll` armed forever, keeping the app's
        // 16 ms auto-scroll subscription — and therefore full-window presents
        // — alive while MuxDock is unfocused.
        if let Some(cancelled) = cancel_left_gesture_on_unfocus(event, &mut state, widget_state) {
            drop(state);
            if cancelled.preedit_cleared {
                shell.request_redraw();
            }
            if let Some(report_point) = cancelled.reported_release_point {
                let modes = *self.inner.screen.lock_or_recover().modes();
                if let Some(bytes) = encode_mouse_report(
                    muxdock_core::vt::mouse::MouseButton::Left,
                    muxdock_core::vt::mouse::MouseAction::Release,
                    report_point,
                    &modes,
                ) {
                    shell.publish((self.on_event)(TerminalEvent::WriteToPty(bytes)));
                }
            }
            return;
        }
        let continuing_left_gesture = matches!(
            event,
            Event::Mouse(MouseEvent::CursorMoved { .. } | MouseEvent::ButtonReleased(Button::Left))
        ) && left_gesture_active(
            state.drag.is_some(),
            state.reported_left_button,
        );
        let Some((cursor_pos, raw_cursor_y)) = terminal_mouse_position(
            cursor.position_in(bounds),
            cursor.position(),
            bounds,
            continuing_left_gesture,
        ) else {
            return;
        };

        let cell_w = render_cell_w;
        let cell_h = render_cell_h;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let local_col = ((cursor_pos.x / cell_w).floor().max(0.0) as u16)
            .min(viewport_grid.0.saturating_sub(1));
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let local_row = ((cursor_pos.y / cell_h).floor().max(0.0) as u16)
            .min(viewport_grid.1.saturating_sub(1));

        let screen = self.inner.screen.lock_or_recover();
        let screen_size = screen.size();
        let (visible_col, visible_row) = pane_cell_to_host(
            &view,
            wrap.as_deref(),
            screen_size.cols,
            screen_size.rows,
            local_col,
            local_row,
        );
        let content_viewport = state.sync_viewport(&screen).with_top_rows(view.top_rows);
        let mapped_row = content_viewport.buffer_row(visible_row);
        if mapped_row.is_none()
            && matches!(event, Event::Mouse(MouseEvent::ButtonPressed(Button::Left)))
        {
            shell.publish((self.on_event)(TerminalEvent::Focus));
            shell.capture_event();
            return;
        }
        // Dragging into top padding clamps at the first real retained row;
        // starting a selection in that padding is refused above.
        let buffer_row = mapped_row.unwrap_or(0);
        let point = Point {
            row: buffer_row,
            col: visible_col,
        };
        // Mouse reports address the host's live grid, below any history rows
        // drawn above it (ADR-0282).
        let report_point = Point {
            row: u32::from(visible_row.saturating_sub(view.top_rows)),
            col: visible_col,
        };
        let mouse_points = MousePoints {
            buffer: point,
            report: report_point,
        };
        let modes = *screen.modes();
        let on_alt_screen = screen.on_alt_screen();
        // Left-press over a path/URL = activate link. Hit-test on ANY left
        // press while the screen is still locked: Ctrl/Cmd opens immediately
        // (press arm); a no-modifier press stashes the hit so a *clean single
        // click* opens on release without stealing drag-to-select (release arm).
        let press_hit = if matches!(event, Event::Mouse(MouseEvent::ButtonPressed(Button::Left))) {
            self.hit_test(&screen, buffer_row, visible_col, true)
        } else {
            None
        };
        drop(screen);
        // The fallback candidate is intentionally validated only on press.
        // This keeps local filesystem I/O out of mouse hover and frame render.
        let press_hit = confirm_local_directory_hit(press_hit, std::path::Path::is_dir);

        if mouse_press_focuses_terminal(event) {
            shell.publish((self.on_event)(TerminalEvent::Focus));
        }

        let actions: Vec<MouseAction<Message>> = match event {
            Event::Mouse(MouseEvent::ButtonPressed(Button::Left)) => {
                let open_mod = self.ctrl_held || self.logo_held;
                match press_hit {
                    // Ctrl/Cmd held → open (or Ctrl+Shift → share) on press.
                    Some(LinkHit {
                        resolved, search, ..
                    }) if open_mod => {
                        match muxdock_core::pathlink::link_action(
                            self.ctrl_held,
                            self.logo_held,
                            self.shift_held,
                        ) {
                            muxdock_core::pathlink::LinkAction::Share => {
                                vec![MouseAction::Publish((self.on_event)(
                                    TerminalEvent::ShareResolved {
                                        resolved,
                                        search,
                                        anchor: (bounds.x + cursor_pos.x, bounds.y + cursor_pos.y),
                                    },
                                ))]
                            }
                            _ => vec![MouseAction::Publish((self.on_event)(
                                TerminalEvent::OpenResolved {
                                    resolved,
                                    search,
                                    anchor: (bounds.x + cursor_pos.x, bounds.y + cursor_pos.y),
                                },
                            ))],
                        }
                    }
                    // No activation modifier: remember the hit (unless Shift is
                    // held for select-bypass) so a clean single-click opens on
                    // release, and start the normal press (selection / forward /
                    // focus) meanwhile.
                    hit => {
                        let extend_selection = self.shift_held || (self.ctrl_held && hit.is_none());
                        widget_state.pending_click_open = if self.shift_held || extend_selection {
                            None
                        } else {
                            hit
                        };
                        self.on_left_press(&mut state, mouse_points, &modes, extend_selection)
                    }
                }
            }
            Event::Mouse(MouseEvent::ButtonPressed(Button::Right)) => {
                // A release outside the pane used to return before reaching
                // `on_left_release`, leaving a stale drag behind. Finish any
                // such gesture before opening the menu so later pointer motion
                // over the overlay cannot rewrite the existing selection.
                let mut actions =
                    if left_gesture_active(state.drag.is_some(), state.reported_left_button) {
                        widget_state.pending_click_open = None;
                        self.on_left_release(&mut state, report_point, &modes)
                    } else {
                        Vec::new()
                    };
                actions.push(MouseAction::Publish((self.on_event)(
                    TerminalEvent::OpenContextMenu {
                        x: bounds.x + cursor_pos.x,
                        y: bounds.y + cursor_pos.y,
                    },
                )));
                actions
            }
            Event::Mouse(MouseEvent::CursorMoved { .. }) => {
                self.on_motion(&mut state, mouse_points, bounds, raw_cursor_y, &modes)
            }
            Event::Mouse(MouseEvent::ButtonReleased(Button::Left)) => {
                // A clean single-click (no drag, not a double/triple) on a link
                // opens it. Read the click shape + the stashed hit BEFORE
                // on_left_release consumes the drag.
                let opens = release_opens_link(
                    state.drag.as_ref(),
                    self.shift_held,
                    state.selection.is_some(),
                );
                let pending = widget_state.pending_click_open.take();
                let mut actions = self.on_left_release(&mut state, report_point, &modes);
                if opens
                    && let Some(LinkHit {
                        resolved, search, ..
                    }) = pending
                {
                    actions.push(MouseAction::Publish((self.on_event)(
                        TerminalEvent::OpenResolved {
                            resolved,
                            search,
                            anchor: (bounds.x + cursor_pos.x, bounds.y + cursor_pos.y),
                        },
                    )));
                }
                actions
            }
            Event::Mouse(MouseEvent::WheelScrolled { delta }) => {
                if ctrl_wheel_is_zoom(self.ctrl_held, selection_drag_active(&state)) {
                    // Ctrl + wheel = terminal font size. Use the raw signed notch count
                    // (not the wheel_scroll_lines multiplier, which only
                    // shapes scroll feel). `wheel_zoom_steps` maps the
                    // notch count to a zoom-step delta so that wheel-up =
                    // zoom-in on every platform (see its docs).
                    #[allow(clippy::cast_possible_truncation)]
                    let notches = match delta {
                        ScrollDelta::Lines { y, .. } => y.round() as i32,
                        ScrollDelta::Pixels { y, .. } => (*y / cell_h).round() as i32,
                    };
                    let steps = wheel_zoom_steps(notches);
                    if steps != 0 {
                        vec![MouseAction::Publish((self.on_event)(TerminalEvent::Zoom {
                            steps,
                        }))]
                    } else {
                        Vec::new()
                    }
                } else if self.inner.canonical_grid
                    && wrap.is_none()
                    && view.grid.0 < screen_size.cols
                    && relay_wheel_pan_cols(delta, self.shift_held, view.grid.0, cell_w) != 0
                {
                    // A relay pane zoomed past the fit is narrower than the
                    // host grid: Shift+wheel or a horizontal swipe pans it
                    // instead of reaching the host (ADR-0216).
                    let pan = relay_wheel_pan_cols(delta, self.shift_held, view.grid.0, cell_w);
                    if state.pan_relay(pan, view.max_origin_col(screen_size.cols)) {
                        vec![MouseAction::Redraw]
                    } else {
                        Vec::new()
                    }
                } else {
                    #[allow(clippy::cast_possible_truncation)]
                    let raw_lines = match delta {
                        // Per-notch line delta: scale by the OS "wheel scroll
                        // lines" setting (Windows default 3) so scroll speed
                        // matches Windows Terminal and browsers. winit reports
                        // one line per notch on its own.
                        ScrollDelta::Lines { y, .. } => {
                            #[allow(clippy::cast_possible_wrap)]
                            let per_notch = muxdock_platform::wheel_scroll_lines() as i32;
                            (*y as i32).saturating_mul(per_notch)
                        }
                        // Trackpad / high-resolution wheels report pixels; the
                        // cell-height conversion already gives the right feel.
                        ScrollDelta::Pixels { y, .. } => (*y / cell_h).round() as i32,
                    };
                    vec![self.on_wheel(&mut state, &modes, on_alt_screen, raw_lines, report_point)]
                }
            }
            _ => Vec::new(),
        };
        drop(state);

        // Capture the event once if any action wants it, then apply each
        // action in order (a forwarded drag emits both a WriteToPty for the
        // agent and a Redraw/CopyToClipboard for the parallel local selection).
        let mut captured = false;
        for action in actions {
            if action.captures_event() && !captured {
                shell.capture_event();
                captured = true;
            }
            match action {
                MouseAction::Publish(msg) => shell.publish(msg),
                MouseAction::Redraw => shell.request_redraw(),
            }
        }
    }

    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    fn mouse_interaction(
        &self,
        _tree: &tree::Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _viewport: &Rectangle,
        _renderer: &Renderer,
    ) -> mouse::Interaction {
        let bounds = layout.bounds();
        let Some(pos) = cursor.position_in(bounds) else {
            return mouse::Interaction::default();
        };
        // Show the hand cursor whenever the cursor is over a resolvable link —
        // no modifier required (a clean plain click opens it; see `update`).
        // Snapshot state before taking the screen lock. Native frame building
        // deliberately uses the same state -> screen order.
        let mut state = self.inner.state.lock_or_recover();
        let screen = self.inner.screen.lock_or_recover();
        let content_viewport = state.sync_viewport(&screen);
        let relay_view = relay_view_params(&state, self.inner.canonical_grid);
        let wrap = state.relay_wrap().cloned();
        drop(state);
        let screen_size = screen.size();
        let view = grid_view(
            self.inner.canonical_grid,
            RelayFit::for_screen(&screen),
            screen_size.cols,
            screen_size.rows,
            relay_content_rows(self.inner.canonical_grid, &screen, content_viewport),
            bounds.width,
            bounds.height,
            self.inner.cell_w,
            self.inner.cell_h,
            relay_view,
        );
        let cell_w = (self.inner.cell_w * view.render_scale).max(f32::EPSILON);
        let cell_h = (self.inner.cell_h * view.render_scale).max(f32::EPSILON);
        let grid = view.grid;
        let local_col = ((pos.x / cell_w).floor().max(0.0) as u16).min(grid.0.saturating_sub(1));
        let local_row = ((pos.y / cell_h).floor().max(0.0) as u16).min(grid.1.saturating_sub(1));
        let hit = {
            let (visible_col, visible_row) = pane_cell_to_host(
                &view,
                wrap.as_deref(),
                screen_size.cols,
                screen_size.rows,
                local_col,
                local_row,
            );
            let hit = content_viewport
                .with_top_rows(view.top_rows)
                .buffer_row(visible_row)
                .and_then(|row| self.hit_test(&screen, row, visible_col, false));
            drop(screen);
            hit
        };
        match hit {
            // Detection stays I/O-free on the hover/render hot path. Local and
            // remote existence is verified on click; relative paths can also
            // use the project-search fallback.
            Some(_) => mouse::Interaction::Pointer,
            None => mouse::Interaction::default(),
        }
    }

    fn draw(
        &self,
        _tree: &tree::Tree,
        renderer: &mut Renderer,
        _theme: &Theme,
        _style: &renderer::Style,
        layout: Layout<'_>,
        _cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        let bounds = layout.bounds();
        let surface_visible_bounds = fully_visible_surface_bounds(bounds, viewport);
        let geometry = TerminalFrameGeometry {
            bounds,
            surface_bounds: surface_visible_bounds,
            physical_scale: self.inner.native_physical_scale,
            physical_viewport: self.inner.native_physical_viewport,
        };
        let source = self.frame_source();
        if self.inner.native_frame_production_enabled
            && let Some(pump) = &self.inner.native_frame_pump
            && pump.configure(source.clone(), geometry)
                == crate::NativeTerminalFramePhase::Exclusive
        {
            return;
        }
        let primitive = self.build_primitive(&source, geometry);
        renderer.draw_primitive(bounds, primitive);
    }
}

impl<Message: 'static, Theme, Renderer> From<TerminalWidget<Message>>
    for Element<'_, Message, Theme, Renderer>
where
    Renderer: primitive::Renderer,
{
    fn from(widget: TerminalWidget<Message>) -> Self {
        Self::new(widget)
    }
}

impl TerminalFrameSource {
    pub(crate) fn widget_id(&self) -> u64 {
        self.widget_id
    }

    pub(crate) fn capture_request_key(
        &self,
        geometry: TerminalFrameGeometry,
    ) -> TerminalFrameRequestKey {
        let mut state = self.state.lock_or_recover();
        let screen = self.screen.lock_or_recover();
        state.reconcile_selection(screen.eviction_counter(), screen.on_alt_screen());
        let content_viewport = state.sync_viewport(&screen);
        let bottom_padding = content_viewport.bottom_padding();
        let visual_revision = screen.revision().visual_revision();
        let selection = state.selection.clone();
        let scroll_back = state.scroll_back;
        let find = state.find.clone();
        state.reconcile_pending_commit(&screen);
        let preedit = state.displayed_preedit(Instant::now());
        let relay_view = relay_view_key(&state, self.canonical_grid);
        drop(screen);
        drop(state);
        let atlas_structural_version = self.atlas.lock_or_recover().structural_version();
        TerminalFrameRequestKey {
            visual_revision,
            selection,
            scroll_back,
            bottom_padding,
            find,
            preedit,
            theme: self.theme.clone(),
            cell_w_bits: self.cell_w.to_bits(),
            cell_h_bits: self.cell_h.to_bits(),
            cursor_overlay_mode: self.cursor_overlay_mode,
            canonical_grid: self.canonical_grid,
            relay_view,
            codex_input_surface: self.codex_input_surface,
            link_target: self.link_target.clone(),
            atlas_structural_version,
            geometry,
        }
    }

    #[allow(
        clippy::significant_drop_tightening,
        clippy::too_many_lines,
        clippy::similar_names
    )]
    pub(crate) fn build_with_atlas<R>(
        &self,
        geometry: TerminalFrameGeometry,
        consume: impl FnOnce(Arc<BuiltTerminalFrame>, &GlyphAtlas) -> R,
    ) -> R {
        let bounds = geometry.bounds;
        // Global lock order is terminal state -> screen -> registry -> atlas.
        // Message::Repaint uses the same first pair when pinning scrollback;
        // keeping this order is load-bearing once a native frame worker can
        // build concurrently with iced. Hold the state guard through frame
        // publication so caching never reacquires state under the screen lock.
        // Find matches are recomputed eagerly on every find mutation.
        let mut st = self.state.lock_or_recover();
        let screen = match self.screen.lock() {
            Ok(s) => s,
            Err(e) => e.into_inner(),
        };
        if st.retain_synchronized_frames
            && !screen.on_alt_screen()
            && screen.modes().synchronized_output
        {
            let atlas = self.atlas.lock_or_recover();
            if let Some((owner, frame)) = &st.committed_frame
                && *owner == self.widget_id
                && self.can_retain_frame(frame, geometry, &atlas)
            {
                let frame = Arc::clone(frame);
                drop(screen);
                drop(st);
                return consume(frame, &atlas);
            }
        }
        st.reconcile_selection(screen.eviction_counter(), screen.on_alt_screen());
        let mut content_viewport = st.sync_viewport(&screen);
        let relay_view = relay_view_params(&st, self.canonical_grid);
        let relay_view_key = relay_view_key(&st, self.canonical_grid);
        let bottom_padding = content_viewport.bottom_padding();
        let visual_revision = screen.revision().visual_revision();
        let screen_cursor_row = screen.cursor_row();
        let screen_cursor_col = screen.cursor_col();
        let screen_size = screen.size();
        let screen_rows = screen_size.rows;
        let scroll_damage = screen.scroll_damage_snapshot();
        let active_screen = match screen.active_screen() {
            ActiveScreen::Primary => TerminalScreenKind::Primary,
            ActiveScreen::Alternate => TerminalScreenKind::Alternate,
        };
        let scroll_damage_events = scroll_damage
            .events
            .into_iter()
            .map(|event| TerminalScrollDamageEvent {
                revision: event.revision,
                screen: match event.screen {
                    ActiveScreen::Primary => TerminalScreenKind::Primary,
                    ActiveScreen::Alternate => TerminalScreenKind::Alternate,
                },
                top: u32::from(event.top),
                bottom_exclusive: u32::from(event.bottom_exclusive),
                delta_rows: event.delta_rows,
            })
            .collect();
        let content_rows = relay_content_rows(self.canonical_grid, &screen, content_viewport);
        let view = grid_view(
            self.canonical_grid,
            RelayFit::for_screen(&screen),
            screen_size.cols,
            screen_size.rows,
            content_rows,
            bounds.width,
            bounds.height,
            self.cell_w,
            self.cell_h,
            relay_view,
        );
        // Pointer input and the IME read the history rows above the host
        // grid from the state, so record what this frame draws (ADR-0282).
        if st.set_relay_top_rows(view.top_rows) {
            content_viewport = st.sync_viewport(&screen);
        }
        let render_scale = view.render_scale;
        let now = Instant::now();

        let cursor_overlay_pos = if self.cursor_overlay_mode == CursorOverlayMode::BarOnly {
            st.settled_bar_cursor_position(
                screen_cursor_row,
                screen_cursor_col,
                screen_rows,
                now,
                BAR_CURSOR_SETTLE_DELAY,
            )
        } else {
            Some((screen_cursor_row, screen_cursor_col))
        };
        let selection = st.selection.clone();
        let scroll_back = st.scroll_back;
        let find_snapshot = st.find.clone();
        st.reconcile_pending_commit(&screen);
        let preedit_snapshot = st.displayed_preedit(now);
        // A relay pane zoomed wider than itself wraps long host rows instead
        // of cutting them at its edge (ADR-0237). The cursor row wraps far
        // enough to show the cursor and any IME composition after it.
        let keep = (scroll_back == 0)
            .then(|| content_viewport.live_row(screen_cursor_row))
            .flatten()
            .map(|row| {
                let composing_end = preedit_snapshot.as_ref().map_or(0, |preedit| {
                    let (cells, caret) = crate::quad_builder::preedit_cell_layout(
                        &preedit.content,
                        preedit.caret,
                        preedit.anchor_col,
                        screen_size.cols,
                    );
                    cells
                        .iter()
                        .map(|cell| cell.col.saturating_add(cell.width.max(1)))
                        .max()
                        .unwrap_or(0)
                        .max(caret.saturating_add(1))
                });
                (row, screen_cursor_col.saturating_add(1).max(composing_end))
            });
        let wrap = relay_wrap_layout(
            self.canonical_grid,
            &screen,
            content_viewport,
            &view,
            relay_view,
            content_rows,
            keep,
        )
        .map(Arc::new);
        st.set_relay_wrap(wrap.clone());
        let (viewport_row_offset, viewport_col_offset) = if wrap.is_some() {
            (0, 0)
        } else {
            (view.origin_row, view.origin_col)
        };
        let current_logical_id = find_snapshot.as_ref().and_then(|f| {
            f.current
                .and_then(|i| f.matches.get(i).map(|m| m.logical_id))
        });

        let link_underlines = self.link_target.as_ref().map_or_else(Vec::new, |target| {
            visible_link_underlines(&screen, content_viewport, target)
        });

        // screen is already locked above — continue using it.
        let mut registry = self.registry.lock_or_recover();
        let mut atlas = self.atlas.lock_or_recover();

        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let font_size_px = registry.size_px() as u16;

        // Physical cell pitch — the integer grid step glyphs are positioned
        // against. Matches build_font_system's `metrics.width.ceil()` so cell
        // origins land on exact pixel boundaries (no fractional drift/gaps).
        let metrics = registry.cell_metrics();
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let cell_w_phys = metrics.width.ceil().max(1.0) as u32;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let cell_h_phys = metrics.height.ceil().max(1.0) as u32;

        let params = crate::quad_builder::FrameParams {
            screen: &screen,
            theme: &self.theme,
            selection: selection.as_ref(),
            find: find_snapshot.as_ref(),
            current_logical_id,
            preedit: preedit_snapshot.as_ref(),
            link_underlines: &link_underlines,
            cursor_overlay_pos,
            cursor_overlay_mode: self.cursor_overlay_mode,
            scroll_back,
            bottom_padding,
            top_rows: view.top_rows,
            input_rows: if self.codex_input_surface && !self.canonical_grid {
                crate::terminal_viewport::codex_composer_rows(&screen)
            } else {
                None
            },
            project_padding: if self.codex_input_surface
                && self.canonical_grid
                && relay_view.host_follows_pane
                && scroll_back == 0
                && wrap.is_none()
            {
                crate::terminal_viewport::codex_project_padding(&screen)
            } else {
                None
            },
            cell_w_phys,
            cell_h_phys,
            viewport_row_offset,
            viewport_col_offset,
            wrap: wrap.as_deref(),
        };

        // Flush-then-retry: if any glyph insert overflows the atlas, grow and
        // rebuild the whole frame, so no quad references a rect invalidated by
        // a mid-frame grow. At the size cap we keep the stable working set and
        // omit only glyphs that did not fit. A per-widget destructive reset
        // here lets two visible panes whose union exceeds the cap reset each
        // other forever, producing continuous recovery wakes and old frames.
        let mut instances;
        let mut attempt = 0u8;
        loop {
            let mut atlas_full = false;
            {
                let mut glyph = |ch: char, span: u8, style: GlyphStyle| {
                    self.lookup_or_rasterize(
                        ch,
                        span,
                        font_size_px,
                        cell_w_phys,
                        cell_h_phys,
                        style,
                        &mut registry,
                        &mut atlas,
                        &mut atlas_full,
                    )
                };
                instances = crate::quad_builder::build_frame_quads(&params, &mut glyph);
            }
            attempt += 1;
            if atlas_full && attempt < 3 && atlas.grow() {
                continue;
            }
            break;
        }

        let atlas_version = atlas.version();
        let atlas_width = atlas.width_px();
        let atlas_height = atlas.height_px();
        let atlas_structural_version = atlas.structural_version();
        let request_key = TerminalFrameRequestKey {
            visual_revision,
            selection,
            scroll_back,
            bottom_padding,
            find: find_snapshot,
            preedit: preedit_snapshot,
            theme: self.theme.clone(),
            cell_w_bits: self.cell_w.to_bits(),
            cell_h_bits: self.cell_h.to_bits(),
            cursor_overlay_mode: self.cursor_overlay_mode,
            canonical_grid: self.canonical_grid,
            relay_view: relay_view_key,
            codex_input_surface: self.codex_input_surface,
            link_target: self.link_target.clone(),
            atlas_structural_version,
            geometry,
        };
        let built = Arc::new(BuiltTerminalFrame {
            request_key,
            instances: Arc::new(instances),
            uniforms: Uniforms {
                viewport_size: [bounds.width, bounds.height],
                cell_size: [self.cell_w * render_scale, self.cell_h * render_scale],
                #[allow(clippy::cast_precision_loss)]
                atlas_size: [atlas_width as f32, atlas_height as f32],
                // ClearType contrast plus client-local terminal geometry scale:
                // [enhanced_contrast, content_scale].
                gamma_params: [ENHANCED_CONTRAST, render_scale],
                gamma_ratios: GAMMA_RATIOS,
            },
            atlas_version,
            atlas_width,
            atlas_height,
            cell_height: cell_h_phys,
            background: [
                self.theme.bg_base.r,
                self.theme.bg_base.g,
                self.theme.bg_base.b,
                self.theme.bg_base.a,
            ],
            scroll_damage_revision: scroll_damage.revision,
            scroll_damage_valid_after: scroll_damage.valid_after,
            scroll_damage_events,
            active_screen,
            // Scroll damage shifts whole pane rows; a wrapped row is not one.
            viewport_at_live_bottom: wrap.is_none()
                && scroll_back == 0
                && viewport_row_offset == 0
                && viewport_col_offset == 0
                && bottom_padding == 0
                && view.top_rows == 0,
            visible_rows: u32::from(screen_rows),
        });
        if st.retain_synchronized_frames
            && !screen.on_alt_screen()
            && !screen.modes().synchronized_output
        {
            st.committed_frame = Some((self.widget_id, Arc::clone(&built)));
        } else if !st.retain_synchronized_frames || screen.on_alt_screen() {
            st.committed_frame = None;
        }
        drop(registry);
        drop(screen);
        drop(st);
        consume(built, &atlas)
    }

    /// Reuse only quads whose geometry and atlas coordinates are still valid.
    /// A resize, zoom, theme change or atlas replacement needs a fresh build.
    fn can_retain_frame(
        &self,
        frame: &BuiltTerminalFrame,
        geometry: TerminalFrameGeometry,
        atlas: &GlyphAtlas,
    ) -> bool {
        let key = &frame.request_key;
        key.geometry == geometry
            && key.theme == self.theme
            && key.cell_w_bits == self.cell_w.to_bits()
            && key.cell_h_bits == self.cell_h.to_bits()
            && key.cursor_overlay_mode == self.cursor_overlay_mode
            && key.canonical_grid == self.canonical_grid
            && key.codex_input_surface == self.codex_input_surface
            && key.atlas_structural_version == atlas.structural_version()
            && primitive_atlas_is_compatible(atlas, frame.atlas_version)
    }
}

impl<Message: 'static> TerminalWidget<Message> {
    fn frame_source(&self) -> TerminalFrameSource {
        TerminalFrameSource {
            screen: Arc::clone(&self.inner.screen),
            widget_id: self.inner.widget_id,
            registry: Arc::clone(&self.inner.registry),
            atlas: Arc::clone(&self.inner.atlas),
            theme: self.inner.theme.clone(),
            cell_w: self.inner.cell_w,
            cell_h: self.inner.cell_h,
            state: Arc::clone(&self.inner.state),
            cursor_overlay_mode: self.inner.cursor_overlay_mode,
            canonical_grid: self.inner.canonical_grid,
            codex_input_surface: self.inner.codex_input_surface,
            link_target: self.link_target.clone(),
        }
    }

    fn build_primitive(
        &self,
        source: &TerminalFrameSource,
        geometry: TerminalFrameGeometry,
    ) -> TerminalPrimitive {
        let widget_id = source.widget_id;
        let atlas = Arc::clone(&source.atlas);
        let atlas_recovery_wake = self.inner.atlas_recovery_wake;
        let surface_probe = self.inner.surface_probe.clone();
        let surface_visible_bounds = geometry.surface_bounds;
        let native_frame_pump = self.inner.native_frame_pump.clone();
        let portable_fallback_token = native_frame_pump
            .as_ref()
            .and_then(NativeTerminalFramePump::portable_fallback_token);
        source.build_with_atlas(geometry, move |built, _atlas| TerminalPrimitive {
            widget_id,
            atlas_recovery_wake,
            surface_probe,
            surface_visible_bounds,
            native_frame_pump,
            portable_fallback_token,
            instances: Arc::clone(&built.instances),
            uniforms: built.uniforms,
            atlas,
            atlas_version: built.atlas_version,
            atlas_width: built.atlas_width,
            atlas_height: built.atlas_height,
            cell_height: built.cell_height,
            background: built.background,
            scroll_damage_revision: built.scroll_damage_revision,
            scroll_damage_valid_after: built.scroll_damage_valid_after,
            scroll_damage_events: built.scroll_damage_events.clone(),
            active_screen: built.active_screen,
            viewport_at_live_bottom: built.viewport_at_live_bottom,
            visible_rows: built.visible_rows,
        })
    }
}

fn mouse_press_focuses_terminal(event: &Event) -> bool {
    matches!(
        event,
        Event::Mouse(iced::mouse::Event::ButtonPressed(
            iced::mouse::Button::Left | iced::mouse::Button::Right
        ))
    )
}

/// Resolve a cursor position for terminal mouse handling.
///
/// Ordinary events are accepted only inside the terminal. An in-progress left
/// gesture keeps receiving motion/release events after the cursor crosses the
/// pane edge: the clamped point updates/finalizes the selection, while the raw
/// Y coordinate still drives drag auto-scroll.
#[must_use]
fn terminal_mouse_position(
    cursor_in_bounds: Option<iced::Point>,
    cursor_window: Option<iced::Point>,
    bounds: Rectangle,
    continue_outside: bool,
) -> Option<(iced::Point, f32)> {
    if let Some(position) = cursor_in_bounds {
        return Some((position, position.y));
    }
    if !continue_outside {
        return None;
    }
    let position = cursor_window?;
    let local = iced::Point::new(position.x - bounds.x, position.y - bounds.y);
    Some((
        iced::Point::new(
            local.x.clamp(0.0, bounds.width.max(0.0)),
            local.y.clamp(0.0, bounds.height.max(0.0)),
        ),
        local.y,
    ))
}

#[must_use]
const fn left_gesture_active(drag_active: bool, reported_left_button: bool) -> bool {
    drag_active || reported_left_button
}

const AUTO_SCROLL_EDGE_PX: f32 = 8.0;

#[must_use]
fn auto_scroll_direction(cursor_y: f32, height: f32) -> Option<AutoScrollDir> {
    let edge = AUTO_SCROLL_EDGE_PX.min((height.max(0.0) / 2.0).max(0.0));
    if cursor_y <= edge {
        Some(AutoScrollDir::Up)
    } else if cursor_y >= height - edge {
        Some(AutoScrollDir::Down)
    } else {
        None
    }
}

/// Cancel an in-progress left gesture when the owning window loses focus.
///
/// The current/finalized selection remains available for Copy; only transient
/// press/drag state is discarded. Returning `true` lets the widget stop before
/// cursor hit-testing, which may have no position for a window event.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
struct CancelledLeftGesture {
    reported_release_point: Option<Point>,
    preedit_cleared: bool,
}

fn cancel_left_gesture_on_unfocus(
    event: &Event,
    state: &mut TerminalState,
    widget_state: &mut WidgetState,
) -> Option<CancelledLeftGesture> {
    if !matches!(event, Event::Window(iced::window::Event::Unfocused)) {
        return None;
    }

    let reported_release_point = state
        .reported_left_button
        .then_some(state.last_reported_mouse_point)
        .flatten();
    let preedit_cleared = state.preedit.take().is_some();
    state.drag = None;
    state.reported_left_button = false;
    state.last_reported_mouse_point = None;
    widget_state.pending_click_open = None;
    widget_state.focused_terminal = None;
    Some(CancelledLeftGesture {
        reported_release_point,
        preedit_cleared,
    })
}

/// Whether a no-modifier left-release should open the link hit on the matching
/// press. True only for a *clean single click* — a `ClickKind::Single` that
/// never moved, with no Shift held and no resulting text selection. A drag
/// (range select), a double-click (word select), and a triple-click (line
/// select) all return false, so selecting text on a path still works. Ctrl/Cmd
/// opens on press, so this governs only the plain-click path.
#[must_use]
fn release_opens_link(drag: Option<&DragState>, shift_held: bool, has_selection: bool) -> bool {
    !shift_held
        && !has_selection
        && matches!(
            drag,
            Some(DragState {
                click_kind: ClickKind::Single,
                moved: false,
                ..
            })
        )
}

impl TerminalFrameSource {
    #[allow(clippy::unused_self, clippy::too_many_arguments, clippy::similar_names)]
    fn lookup_or_rasterize(
        &self,
        ch: char,
        cell_span: u8,
        font_size_px: u16,
        cell_w_phys: u32,
        cell_h_phys: u32,
        style: GlyphStyle,
        registry: &mut FontFaceRegistry,
        atlas: &mut GlyphAtlas,
        atlas_full: &mut bool,
    ) -> Option<PlacedGlyph> {
        let cell_span = cell_span.clamp(1, 2);

        if let Some(placed) = self.try_synthetic_glyph(
            ch,
            cell_span,
            font_size_px,
            cell_w_phys,
            cell_h_phys,
            registry.uses_ascii_backslash_override(ch),
            atlas,
            atlas_full,
        ) {
            return Some(placed);
        }

        // Fast path: resolve glyph_id only (no DirectWrite raster), check
        // the atlas, return on hit. Atlas cache hits dominate steady-state
        // rendering — every visible cell would otherwise re-raster on
        // every frame even when the bitmap is already cached.
        let (glyph_id, font_face_id) = registry.resolve_char_styled(ch, style)?;

        // Encode style into the unused upper bits of font_face_id so the
        // atlas caches each (face, style) pair independently. Fallback
        // faces are always rasterized as Regular by the registry, so this
        // only adds variants for face 0.
        let key = GlyphKey {
            glyph_id,
            font_face_id: encode_face_style(font_face_id, style),
            font_size_px,
            cell_span,
        };

        if let Some(placed) = atlas.get(key) {
            return Some(placed);
        }

        // Slow path: atlas miss — rasterize and insert. A blank glyph
        // (no ink, e.g. space) rasterizes to None and has no atlas rect.
        let rasterized =
            registry.rasterize_styled_for_cell_span(glyph_id, font_face_id, style, cell_span)?;

        // Cell-relative pixel offset for the ink box: x = left bearing (may be
        // negative for overhang); y = baseline minus the ink's ascent, i.e. the
        // top of the ink box measured from the cell top. The atlas stores this
        // verbatim so cache hits recover it without re-rasterising.
        #[allow(clippy::cast_possible_truncation)]
        let baseline = registry.cell_metrics().baseline.round() as i32;
        let offset = [
            i32::from(rasterized.bearing_x),
            baseline - i32::from(rasterized.bearing_y),
        ];

        match atlas.insert(
            key,
            rasterized.width,
            rasterized.height,
            offset,
            &rasterized.bitmap,
        ) {
            Ok(placed) => Some(placed),
            Err(AtlasError::Full) => {
                // Signal the caller to grow the atlas and rebuild the whole
                // frame. At the size cap, retain the stable working set and
                // omit this new glyph.
                *atlas_full = true;
                None
            }
            Err(_) => None,
        }
    }

    #[allow(clippy::unused_self, clippy::similar_names, clippy::too_many_arguments)]
    fn try_synthetic_glyph(
        &self,
        ch: char,
        cell_span: u8,
        font_size_px: u16,
        cell_w_phys: u32,
        cell_h_phys: u32,
        use_ascii_backslash_override: bool,
        atlas: &mut GlyphAtlas,
        atlas_full: &mut bool,
    ) -> Option<PlacedGlyph> {
        let key = GlyphKey {
            glyph_id: ch as u16,
            font_face_id: u16::MAX,
            font_size_px,
            cell_span,
        };

        if let Some(placed) = atlas.get(key) {
            return Some(placed);
        }

        // Synthetic glyphs (block elements, spinner asterisks) render at the
        // physical cell size so block elements tile seamlessly. Wide cells
        // span two cells.
        let w = cell_w_phys * u32::from(cell_span.max(1));
        let h = cell_h_phys;
        let bitmap = if use_ascii_backslash_override {
            muxdock_render::synthetic::ascii_backslash_bitmap(w, h)?
        } else {
            muxdock_render::synthetic::glyph_bitmap(ch, w, h)?
        };

        #[allow(clippy::cast_possible_truncation)]
        match atlas.insert(key, w as u16, h as u16, [0, 0], &bitmap) {
            Ok(placed) => Some(placed),
            Err(AtlasError::Full) => {
                *atlas_full = true;
                None
            }
            Err(_) => None,
        }
    }
}

/// Combine a face id with a glyph style into a single u16 atlas key field.
/// Style occupies bits 8-9 so up to 256 face slots (plenty for primary +
/// fallback chain) and the four GlyphStyle variants coexist.
fn encode_face_style(font_face_id: u16, style: GlyphStyle) -> u16 {
    let style_bits: u16 = match style {
        GlyphStyle::Regular => 0,
        GlyphStyle::Bold => 1,
        GlyphStyle::Italic => 2,
        GlyphStyle::BoldItalic => 3,
    };
    (font_face_id & 0x00FF) | (style_bits << 8)
}

// --- Mouse event helpers for TerminalWidget ---

impl<Message: 'static> TerminalWidget<Message> {
    fn hit_test(
        &self,
        screen: &muxdock_core::vt::screen::ScreenBuffer,
        buffer_row: u32,
        visible_col: u16,
        allow_bare_directory: bool,
    ) -> Option<LinkHit> {
        use muxdock_core::pathlink;
        let target = self.link_target.as_ref()?;
        let scrollback_rows = u32::try_from(screen.scrollback_rows()).unwrap_or(u32::MAX);
        // Assemble the logical line: a path may soft-wrap across rows, so walk
        // up to the first row of the wrapped run and concatenate down to the
        // last, tracking the clicked cell's offset within the concatenation.
        // (Reading a single physical row would truncate a wrapped path.)
        let mut start = buffer_row;
        while start > 0 && row_wrapped_at(screen, start - 1) {
            start -= 1;
        }
        let total_rows = scrollback_rows.saturating_add(u32::from(screen.size().rows));
        let mut cells: Vec<muxdock_core::vt::screen::Cell> = Vec::new();
        let mut offset = 0usize;
        let mut r = start;
        loop {
            let row = row_cells_at(screen, r);
            if r < buffer_row {
                offset += row.len();
            }
            let wrapped = row_wrapped_at(screen, r);
            cells.extend(row);
            if !wrapped || r + 1 >= total_rows {
                break;
            }
            r += 1;
        }
        if cells.is_empty() {
            return None;
        }
        let logical_col = offset + usize::from(visible_col);
        let (token, bare_directory_candidate, directory_candidates) = if let Some(cell) =
            cells.get(logical_col)
            && cell.link_id != 0
        {
            (
                pathlink::token_from_uri(screen.hyperlink_uri(cell.link_id)),
                false,
                Vec::new(),
            )
        } else {
            let (line, idx) = pathlink::line_from_cells(&cells, logical_col);
            let local_directory_probe =
                allow_bare_directory && matches!(target, pathlink::LinkTarget::Local { .. });
            let spaced_tokens = if local_directory_probe {
                pathlink::find_spaced_path_candidates(&line, idx)
            } else {
                Vec::new()
            };
            let directory_candidates = spaced_tokens
                .iter()
                .filter_map(|token| match pathlink::resolve(token, target) {
                    pathlink::ResolvedOpen::LocalPath(path) => Some(path),
                    _ => None,
                })
                .collect();
            if let Some(token) = pathlink::find_token(&line, idx) {
                (Some(token), false, directory_candidates)
            } else if let Some(token) = spaced_tokens.first().cloned() {
                // Clicking the suffix after the first space has no ordinary
                // token. Keep the hit only if the filesystem probe confirms it.
                (Some(token), true, directory_candidates)
            } else if local_directory_probe {
                (
                    pathlink::find_bare_directory_candidate(&line, idx),
                    true,
                    directory_candidates,
                )
            } else {
                (None, false, directory_candidates)
            }
        };
        let token = token?;
        let resolved = pathlink::resolve(&token, target);
        if matches!(resolved, pathlink::ResolvedOpen::Unsupported) {
            None
        } else {
            let search = muxdock_core::pathfind::search_hint(&token);
            Some(LinkHit {
                resolved,
                search,
                bare_directory_candidate,
                directory_candidates,
            })
        }
    }

    fn on_left_press(
        &self,
        state: &mut TerminalState,
        points: MousePoints,
        modes: &muxdock_core::vt::screen::ModeState,
        extend_selection: bool,
    ) -> Vec<MouseAction<Message>> {
        state.begin_left_gesture();
        // Forward to PTY if any mouse mode is active.
        // Shift bypasses mouse reporting so the user can drag-select locally
        // even while a TUI has the mouse grabbed (standard terminal behavior).
        //
        // Even when the press is forwarded, we ALSO start a local selection
        // drag in parallel so Copy / Ctrl+C work on what the user visually
        // selects (the agent paints its own highlight; muxdock tracks the same
        // drag for the clipboard). The local selection is silent — its quads
        // are only painted on release if the agent didn't already (it always
        // does here), but the selection state persists for copy.
        let forwarding = mouse_tracking_enabled(modes) && !self.shift_held;
        let mut actions = Vec::new();
        if forwarding
            && let Some(bytes) = encode_mouse_report(
                muxdock_core::vt::mouse::MouseButton::Left,
                muxdock_core::vt::mouse::MouseAction::Press,
                points.report,
                modes,
            )
        {
            state.reported_left_button = true;
            state.last_reported_mouse_point = Some(points.report);
            actions.push(MouseAction::Publish((self.on_event)(
                TerminalEvent::WriteToPty(bytes),
            )));
        } else {
            state.reported_left_button = false;
            state.last_reported_mouse_point = None;
        }

        let now = std::time::Instant::now();
        let extension_anchor = extend_selection.then(|| state.selection_anchor()).flatten();
        let kind = if extension_anchor.is_some() {
            ClickKind::Single
        } else {
            state.classify_click(now, points.buffer)
        };
        let screen = self.inner.screen.lock_or_recover();
        state.begin_selection(screen.eviction_counter(), screen.on_alt_screen());

        state.drag = Some(DragState {
            initiated_at: extension_anchor.unwrap_or(points.buffer),
            click_kind: kind,
            auto_scroll: None,
            last_col: points.buffer.col,
            moved: false,
        });
        // Seed selection for double/triple click immediately.
        state.selection = match (extension_anchor, kind) {
            (Some(anchor), _) => Some(Selection::Linear {
                anchor,
                head: points.buffer,
                mode: SelectMode::Char,
            }),
            (None, ClickKind::Single) => None,
            (None, ClickKind::Double) => Some(seed_word_selection(&screen, points.buffer)),
            (None, ClickKind::Triple) => Some(seed_line_selection(state, points.buffer)),
        };
        drop(screen);
        actions.push(MouseAction::Redraw);
        actions
    }

    fn on_motion(
        &self,
        state: &mut TerminalState,
        points: MousePoints,
        bounds: Rectangle,
        cursor_y: f32,
        modes: &muxdock_core::vt::screen::ModeState,
    ) -> Vec<MouseAction<Message>> {
        let mut actions = Vec::new();
        if !self.shift_held
            && state.last_reported_mouse_point != Some(points.report)
            && let Some(button) = reported_motion_button(modes, state.reported_left_button)
            && let Some(bytes) = encode_mouse_report(
                button,
                muxdock_core::vt::mouse::MouseAction::Move,
                points.report,
                modes,
            )
        {
            state.last_reported_mouse_point = Some(points.report);
            actions.push(MouseAction::Publish((self.on_event)(
                TerminalEvent::MouseMotion(bytes),
            )));
        }

        // Extend the local selection whenever a drag is active — including the
        // forwarded case (reported_left_button), so muxdock tracks the same
        // selection the agent is painting and Copy/Ctrl+C have something to
        // act on.
        if let Some(drag) = state.drag.as_mut() {
            drag.moved = true;
            drag.last_col = points.buffer.col;
            drag.auto_scroll = auto_scroll_direction(cursor_y, bounds.height);
            let kind = drag.click_kind;
            let anchor = drag.initiated_at;
            let selection = if matches!(kind, ClickKind::Double) {
                let screen = self.inner.screen.lock_or_recover();
                word_snapped_selection(&screen, anchor, points.buffer)
            } else {
                build_selection(kind, anchor, points.buffer)
            };
            state.selection = Some(selection);
            state.selection_snapshot = None;
            actions.push(MouseAction::Redraw);
        }
        actions
    }

    fn on_left_release(
        &self,
        state: &mut TerminalState,
        report_point: Point,
        modes: &muxdock_core::vt::screen::ModeState,
    ) -> Vec<MouseAction<Message>> {
        let mut actions = Vec::new();
        let forwarded_release = std::mem::take(&mut state.reported_left_button);
        if forwarded_release {
            state.last_reported_mouse_point = Some(report_point);
            if let Some(bytes) = encode_mouse_report(
                muxdock_core::vt::mouse::MouseButton::Left,
                muxdock_core::vt::mouse::MouseAction::Release,
                report_point,
                modes,
            ) {
                actions.push(MouseAction::Publish((self.on_event)(
                    TerminalEvent::WriteToPty(bytes),
                )));
            }
        }
        // Finalize the local selection regardless of whether the release was
        // forwarded: a moved drag OR a double/triple-click that seeded a
        // word/line selection leaves something copyable, and on release we
        // copy it (release-to-copy / copy-on-select). We do NOT require
        // `drag.moved` — a plain double-click that selects a word must
        // auto-copy too, not force a right-click → Copy. The selection is
        // NOT cleared, so right-click → Copy and Ctrl+C keep working after.
        if state.drag.take().is_some()
            && let Some(ref sel) = state.selection
        {
            let screen = self.inner.screen.lock_or_recover();
            let text =
                crate::selection_text::render_selection_to_string(&screen, sel, self.wysiwyg_copy);
            drop(screen);
            if !text.is_empty() {
                state.selection_snapshot = Some(text.clone());
                actions.push(MouseAction::Publish((self.on_event)(
                    TerminalEvent::CopyToClipboard(text),
                )));
                return actions;
            }
        }
        actions.push(MouseAction::Redraw);
        actions
    }

    fn on_wheel(
        &self,
        state: &mut TerminalState,
        modes: &muxdock_core::vt::screen::ModeState,
        on_alt_screen: bool,
        lines: i32,
        point: Point,
    ) -> MouseAction<Message> {
        let extend_selection_scroll = self.ctrl_held && selection_drag_active(state);
        if !extend_selection_scroll
            && let Some(bytes) =
                wheel_input_bytes(modes, on_alt_screen, self.shift_held, lines, point)
        {
            return MouseAction::Publish((self.on_event)(TerminalEvent::WriteToPty(bytes)));
        }
        // Scroll the scrollback view.
        let screen = self.inner.screen.lock_or_recover();
        let max_scroll = state.sync_viewport(&screen).max_scroll();
        drop(screen);
        state.scroll_back = scroll_back_after_wheel(state.scroll_back, max_scroll, lines);
        MouseAction::Redraw
    }
}

// --- Selection seed helpers ---

/// Column range `[start, end)` of the word containing `point` on its row,
/// read from the live screen / scrollback. Falls back to the single cell
/// at `point.col` for an empty or out-of-range row.
fn word_bounds_at(screen: &muxdock_core::vt::screen::ScreenBuffer, point: Point) -> (u16, u16) {
    let cells = row_cells_at(screen, point.row);
    let cols = u16::try_from(cells.len()).unwrap_or(u16::MAX);
    if cols == 0 {
        return (point.col, point.col.saturating_add(1));
    }
    let read = |c: u16| cells.get(c as usize).copied().unwrap_or_default();
    crate::terminal_state::word_range(point, read, cols)
}

/// Build a word-granular selection spanning the word under `anchor_pt`
/// through the word under `head_pt` (in either drag direction). Used both
/// for the double-click seed (anchor == head) and word-by-word drag extend.
fn word_snapped_selection(
    screen: &muxdock_core::vt::screen::ScreenBuffer,
    anchor_pt: Point,
    head_pt: Point,
) -> Selection {
    let (a_start, a_end) = word_bounds_at(screen, anchor_pt);
    let (h_start, h_end) = word_bounds_at(screen, head_pt);
    // Keep the outer edges of both words so the union covers them fully,
    // regardless of which end the drag head is on.
    let (anchor_col, head_col) = if (head_pt.row, head_pt.col) < (anchor_pt.row, anchor_pt.col) {
        (a_end, h_start)
    } else {
        (a_start, h_end)
    };
    Selection::Linear {
        anchor: Point {
            row: anchor_pt.row,
            col: anchor_col,
        },
        head: Point {
            row: head_pt.row,
            col: head_col,
        },
        mode: crate::terminal_state::SelectMode::Word,
    }
}

/// Build a word-boundary selection anchored at `point` (double-click seed).
fn seed_word_selection(screen: &muxdock_core::vt::screen::ScreenBuffer, point: Point) -> Selection {
    word_snapped_selection(screen, point, point)
}

/// Build a full-line selection anchored at `point`.
fn seed_line_selection(state: &TerminalState, point: Point) -> Selection {
    let _ = state;
    Selection::Linear {
        anchor: Point {
            row: point.row,
            col: 0,
        },
        head: Point {
            row: point.row,
            col: u16::MAX,
        },
        mode: crate::terminal_state::SelectMode::Line,
    }
}

/// Build a selection from a drag: `kind` determines char/word/line mode.
fn build_selection(kind: ClickKind, anchor: Point, head: Point) -> Selection {
    match kind {
        ClickKind::Single => Selection::Linear {
            anchor,
            head,
            mode: crate::terminal_state::SelectMode::Char,
        },
        ClickKind::Double => Selection::Linear {
            anchor,
            head,
            mode: crate::terminal_state::SelectMode::Word,
        },
        ClickKind::Triple => Selection::Linear {
            anchor: Point {
                row: anchor.row,
                col: 0,
            },
            head: Point {
                row: head.row,
                col: u16::MAX,
            },
            mode: crate::terminal_state::SelectMode::Line,
        },
    }
}

/// Read buffer-space row `row`'s cells from scrollback or the live screen.
/// Mirrors `selection_text::row_cells`; kept local to avoid a cross-module
/// pub. Empty for out-of-range rows.
fn row_cells_at(
    screen: &muxdock_core::vt::screen::ScreenBuffer,
    row: u32,
) -> Vec<muxdock_core::vt::screen::Cell> {
    let scrollback = screen.scrollback_rows();
    let size = screen.size();
    if (row as usize) < scrollback {
        screen.scrollback_row(row as usize).to_vec()
    } else {
        let r = row as usize - scrollback;
        if r >= size.rows as usize {
            return Vec::new();
        }
        #[allow(clippy::cast_possible_truncation)]
        (0..size.cols).map(|c| *screen.cell(r as u16, c)).collect()
    }
}

/// Whether buffer-space row `row` soft-wrapped into the next row (its logical
/// line continues below). Mirrors `selection_text::row_wrapped`. Out-of-range
/// rows report not-wrapped.
fn row_wrapped_at(screen: &muxdock_core::vt::screen::ScreenBuffer, row: u32) -> bool {
    let scrollback = screen.scrollback_rows();
    if (row as usize) < scrollback {
        screen.scrollback_row_wrapped(row as usize)
    } else {
        #[allow(clippy::cast_possible_truncation)]
        let r = (row - scrollback as u32) as u16;
        screen.row_wrapped(r)
    }
}

/// Build persistent link affordances for the visible terminal rows.
///
/// Detection is row-local for rendering; click hit-testing still assembles
/// soft-wrapped logical lines, so a very long path split across rows remains
/// openable even if only its independently recognizable pieces are underlined.
fn visible_link_underlines(
    screen: &muxdock_core::vt::screen::ScreenBuffer,
    viewport: TerminalViewport,
    target: &muxdock_core::pathlink::LinkTarget,
) -> Vec<crate::quad_builder::LinkUnderline> {
    use muxdock_core::pathlink::{
        ResolvedOpen, links_from_cells, resolve, shows_persistent_underline,
    };

    let size = screen.size();
    let mut out = Vec::new();
    for visible_row in 0..viewport.visible_rows(size.rows) {
        let Some(buffer_row) = viewport.buffer_row(visible_row) else {
            continue;
        };
        let cells = row_cells_at(screen, buffer_row);
        for link in links_from_cells(&cells, |id| screen.hyperlink_uri(id).to_string()) {
            if !shows_persistent_underline(&link.token) {
                continue;
            }
            if matches!(resolve(&link.token, target), ResolvedOpen::Unsupported) {
                continue;
            }
            let Ok(start_col) = u16::try_from(link.start_col) else {
                continue;
            };
            let Ok(end_col) = u16::try_from(link.end_col) else {
                continue;
            };
            out.push(crate::quad_builder::LinkUnderline {
                row: visible_row,
                start_col,
                end_col,
            });
        }
    }
    out
}

#[cfg(test)]
mod synchronized_frame_tests {
    #![allow(clippy::unwrap_used)]

    use muxdock_core::vt::{ScreenSize, VtParser};
    use muxdock_render::glyph_rasterizer::{CellMetrics, GlyphRasterizer, RasterizedGlyph};

    use super::*;

    struct TestRasterizer {
        height: f32,
    }

    impl GlyphRasterizer for TestRasterizer {
        fn rasterize(&mut self, _: u16, _: u16, _: f32) -> Option<RasterizedGlyph> {
            Some(RasterizedGlyph {
                bitmap: vec![255; 4],
                width: 1,
                height: 1,
                bearing_x: 0,
                bearing_y: 0,
                advance: 8.0,
            })
        }

        fn rasterize_char(
            &mut self,
            ch: char,
            face: u16,
            size: f32,
        ) -> Option<(u16, RasterizedGlyph)> {
            Some((
                u16::try_from(u32::from(ch)).unwrap_or(1),
                self.rasterize(1, face, size)?,
            ))
        }

        fn cell_metrics(&self, _: f32) -> CellMetrics {
            CellMetrics {
                width: 8.0,
                height: self.height,
                baseline: self.height * 0.75,
            }
        }
    }

    fn source(cols: u16, rows: u16) -> (TerminalFrameSource, TerminalFrameGeometry) {
        source_with_height(cols, rows, 16)
    }

    fn source_with_height(
        cols: u16,
        rows: u16,
        height: u16,
    ) -> (TerminalFrameSource, TerminalFrameGeometry) {
        let cell_h = f32::from(height);
        let screen = Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize { cols, rows })));
        let mut state = TerminalState::default();
        state.codex_inline_anchor = true;
        state.retain_synchronized_frames = true;
        let source = TerminalFrameSource {
            widget_id: screen.lock_or_recover().render_identity(),
            screen: Arc::clone(&screen),
            registry: Arc::new(Mutex::new(FontFaceRegistry::new(
                Box::new(TestRasterizer { height: cell_h }),
                14.0,
            ))),
            atlas: Arc::new(Mutex::new(GlyphAtlas::new(512, 512).unwrap())),
            theme: muxdock_theme::dark_plus(),
            cell_w: 8.0,
            cell_h,
            state: Arc::new(Mutex::new(state)),
            cursor_overlay_mode: CursorOverlayMode::Full,
            canonical_grid: false,
            codex_input_surface: false,
            link_target: None,
        };
        let geometry = TerminalFrameGeometry {
            bounds: Rectangle::new(
                iced::Point::ORIGIN,
                iced::Size::new(f32::from(cols) * 8.0, f32::from(rows) * cell_h),
            ),
            surface_bounds: None,
            physical_scale: 1.0,
            physical_viewport: [u32::from(cols) * 8, u32::from(rows) * u32::from(height)],
        };
        (source, geometry)
    }

    #[test]
    fn controlled_codex_trims_only_blank_backgrounds_at_native_scale() {
        let (mut source, geometry) = source(40, 10);
        source.canonical_grid = true;
        source.codex_input_surface = true;
        let mut parser = VtParser::new(muxdock_core::vt::shared_screen::SharedScreen::new(
            Arc::clone(&source.screen),
        ));
        parser.feed(
            concat!(
                "\x1b[?1049h\x1b[?1003h\x1b[7;1H\x1b[48;2;60;60;60m\x1b[2K",
                "\x1b[8;1H\x1b[2K› 测试\x1b[9;1H\x1b[2K",
                "\x1b[0m\x1b[10;1H  model · example · ready\x1b[8;7H"
            )
            .as_bytes(),
        );
        let viewer = source.build_with_atlas(geometry, |frame, _| frame);
        source
            .state
            .lock_or_recover()
            .set_relay_host_follows_pane(true);
        let control = source.build_with_atlas(geometry, |frame, _| frame);
        assert_eq!(control.uniforms.cell_size, [8.0, 16.0]);
        assert!((control.uniforms.gamma_params[1] - 1.0).abs() < 0.001);
        let bands = |frame: &BuiltTerminalFrame| {
            frame
                .instances
                .iter()
                .filter(|q| {
                    q.flags_kind[1] == muxdock_render::ShadingType::Background as u32
                        && q.size[0] == 320
                })
                .map(|q| (q.position[1], q.size[1]))
                .collect::<Vec<_>>()
        };
        assert_eq!(bands(&viewer), [(96, 16), (112, 16), (128, 16)]);
        assert_eq!(bands(&control), [(104, 8), (112, 16), (128, 8)]);
        let ink = |frame: &BuiltTerminalFrame| {
            frame
                .instances
                .iter()
                .filter(|q| q.flags_kind[1] != muxdock_render::ShadingType::Background as u32)
                .copied()
                .collect::<Vec<_>>()
        };
        assert_eq!(ink(&viewer), ink(&control));
        source.codex_input_surface = false;
        let shell = source.build_with_atlas(geometry, |frame, _| frame);
        assert_eq!(bands(&shell), bands(&viewer));
    }

    #[test]
    fn controlled_codex_keeps_the_same_background_when_shortcuts_toggle() {
        let (mut source, geometry) = source_with_height(40, 11, 27);
        source.canonical_grid = true;
        source.codex_input_surface = true;
        source
            .state
            .lock_or_recover()
            .set_relay_host_follows_pane(true);
        let mut parser = VtParser::new(muxdock_core::vt::shared_screen::SharedScreen::new(
            Arc::clone(&source.screen),
        ));
        parser.feed(
            concat!(
                "\x1b[?1049h\x1b[?1003h\x1b[7;1H\x1b[48;2;60;60;60m\x1b[2K",
                "\x1b[9;1H\x1b[2K\x1b[0m\x1b[10;1H  model · example · ready",
            )
            .as_bytes(),
        );
        let empty = concat!(
            "\x1b[8;1H\x1b[48;2;60;60;60m\x1b[2K› Ask Codex to do anything",
            "\x1b[0m\x1b[11;1H  ← for agents · ? for shortcuts\x1b[8;3H",
        );
        let typed = concat!(
            "\x1b[8;1H\x1b[48;2;60;60;60m\x1b[2K› 第一个",
            "\x1b[0m\x1b[11;1H\x1b[2K\x1b[8;9H",
        );
        for update in [empty, typed, empty] {
            parser.feed(update.as_bytes());
            let frame = source.build_with_atlas(geometry, |frame, _| frame);
            let bands: Vec<_> = frame
                .instances
                .iter()
                .filter(|q| {
                    q.flags_kind[1] == muxdock_render::ShadingType::Background as u32
                        && q.size[0] == 320
                })
                .map(|q| (q.position[1], q.size[1]))
                .collect();
            // The 27 px text row keeps 14 px of background on each side.
            assert_eq!(bands, [(175, 14), (189, 27), (216, 14)]);
        }
    }

    #[test]
    fn zoomed_relay_frame_wraps_a_long_row_instead_of_cutting_it() {
        let (mut source, geometry) = source(40, 10);
        source.canonical_grid = true;
        let mut parser = VtParser::new(muxdock_core::vt::shared_screen::SharedScreen::new(
            Arc::clone(&source.screen),
        ));
        parser.feed(b"0123456789abcdefghijABCDEFGHIJ!@#$%^&*()\r\n> in");
        let unzoomed = source.build_with_atlas(geometry, |frame, _| frame);
        assert!(
            source.state.lock_or_recover().relay_wrap().is_none(),
            "at the fit nothing wraps"
        );

        source.state.lock_or_recover().zoom_relay(15);
        let frame = source.build_with_atlas(geometry, |frame, _| frame);
        let wrap = source.state.lock_or_recover().relay_wrap().cloned();
        assert!(
            wrap.is_some(),
            "a zoomed relay pane on the primary screen wraps"
        );
        let wrap = wrap.unwrap();
        let pane_width = i32::from(wrap.cols()) * 8;
        let glyphs: Vec<[i32; 2]> = frame
            .instances
            .iter()
            .filter(|q| q.flags_kind[1] == muxdock_render::ShadingType::Glyph as u32)
            .map(|q| q.position)
            .collect();
        let unzoomed_glyphs = unzoomed
            .instances
            .iter()
            .filter(|q| q.flags_kind[1] == muxdock_render::ShadingType::Glyph as u32)
            .count();
        assert_eq!(
            glyphs.len(),
            unzoomed_glyphs,
            "every character is still drawn"
        );
        assert!(
            glyphs.iter().all(|position| position[0] < pane_width),
            "no character past the right edge (pane {pane_width}px): {glyphs:?}"
        );
        let rows: std::collections::BTreeSet<i32> = glyphs.iter().map(|p| p[1]).collect();
        assert!(
            rows.len() >= 3,
            "the 40-character row continues on later rows: {rows:?}"
        );
    }

    /// ADR-0243 through the real frame path: in a pane twice as wide as the
    /// host's aspect, the unzoomed primary screen spans the pane width, while
    /// a full-screen program on the alternate screen still fits whole.
    #[test]
    fn unzoomed_relay_frame_spans_the_width_on_the_primary_screen_only() {
        let (mut source, mut geometry) = source(40, 10);
        source.canonical_grid = true;
        geometry.bounds.width *= 2.0;
        geometry.physical_viewport[0] *= 2;
        let (pane_width, pane_height) = (f32::from(40_u16 * 8 * 2), f32::from(10_u16 * 16));
        let mut parser = VtParser::new(muxdock_core::vt::shared_screen::SharedScreen::new(
            Arc::clone(&source.screen),
        ));
        // Glyph quads are laid out in base cells; the drawn cell size carries
        // the fit and zoom.
        let drawn_grid = |frame: &BuiltTerminalFrame| {
            let [cell_w, cell_h] = frame.uniforms.cell_size;
            (40.0 * cell_w, 10.0 * cell_h)
        };

        parser.feed(b"0123456789abcdefghijABCDEFGHIJ!@#$%^&*()\r\n> in");
        let primary = source.build_with_atlas(geometry, |frame, _| frame);
        assert!(
            source.state.lock_or_recover().relay_wrap().is_none(),
            "the fit itself never wraps"
        );
        let (width, height) = drawn_grid(&primary);
        assert!(
            (width - pane_width).abs() < 1.0,
            "the host width spans the {pane_width}px pane: {width}"
        );
        assert!(height > pane_height, "rows are cropped instead: {height}");

        parser.feed(b"\x1b[?1049h0123456789abcdefghijABCDEFGHIJ!@#$%^&*()");
        let alternate = source.build_with_atlas(geometry, |frame, _| frame);
        let (width, height) = drawn_grid(&alternate);
        assert!(
            height <= pane_height + 0.01 && width <= pane_width / 2.0 + 0.01,
            "the whole alternate screen fits in the pane: {width}x{height}"
        );
    }

    #[test]
    fn real_codex_repaint_keeps_last_complete_quads_until_sync_reset() {
        let (source, geometry) = source(140, 40);
        let mut parser = VtParser::new(muxdock_core::vt::shared_screen::SharedScreen::new(
            Arc::clone(&source.screen),
        ));
        let bytes = include_bytes!("../tests/fixtures/codex-inline-0.164-conpty.ansi");
        let mut retained = 0;
        for chunk in bytes.chunks(37) {
            parser.feed(chunk);
            let before = source.state.lock_or_recover().committed_frame.clone();
            let synchronized = source.screen.lock_or_recover().modes().synchronized_output;
            let frame = source.build_with_atlas(geometry, |frame, _| frame);
            if synchronized
                && let Some((_, before)) = before
                && before.request_key.bottom_padding > 0
            {
                assert_eq!(
                    frame.instances, before.instances,
                    "a non-PTY wake exposed an incomplete Codex frame"
                );
                retained += 1;
            }
        }
        assert!(
            retained > 10,
            "fixture exercises many fragmented repaint batches"
        );
        assert!(!source.screen.lock_or_recover().modes().synchronized_output);
        let final_frame = source.build_with_atlas(geometry, |frame, _| frame);
        assert!(final_frame.request_key.bottom_padding > 0);
        assert_eq!(
            final_frame.request_key.visual_revision,
            source.screen.lock_or_recover().revision().visual_revision(),
            "reset must publish the completed current screen"
        );
        assert!(
            source
                .screen
                .lock_or_recover()
                .visible_rows()
                .iter()
                .any(|row| row.contains("OK"))
        );
    }

    fn use_native_codex_layout(source: &TerminalFrameSource) {
        // Exercise the same public configuration used by the desktop pane,
        // including a pre-existing state with the old inline offset enabled.
        let _ = TerminalShader::new(
            Arc::clone(&source.screen),
            Arc::clone(&source.registry),
            Arc::clone(&source.atlas),
            source.cell_w,
            source.cell_h,
            source.theme.clone(),
            Arc::clone(&source.state),
        )
        .with_codex_frame_retention(true);
    }

    #[test]
    fn input_surface_uses_the_retained_complete_frame_during_synchronized_output() {
        let (mut source, geometry) = source(80, 12);
        source.codex_input_surface = true;
        use_native_codex_layout(&source);
        let mut parser = VtParser::new(muxdock_core::vt::shared_screen::SharedScreen::new(
            Arc::clone(&source.screen),
        ));
        parser.feed("output\x1b[5;1H› draft\x1b[7;1H  model · project · ready\x1b[5;4H".as_bytes());
        let completed = source.build_with_atlas(geometry, |frame, _| frame);
        assert!(
            completed
                .instances
                .iter()
                .any(|quad| quad.flags_kind[1] == muxdock_render::ShadingType::Background as u32)
        );
        parser.feed(b"\x1b[?2026h\x1b[5;1H\x1b[2K");
        let partial = source.build_with_atlas(geometry, |frame, _| frame);
        assert!(Arc::ptr_eq(&completed.instances, &partial.instances));
    }

    #[test]
    fn native_codex_glyphs_do_not_jump_when_cursor_visibility_changes_outside_sync() {
        let (mut source, geometry) = source(140, 40);
        source.codex_input_surface = true;
        use_native_codex_layout(&source);
        let mut parser = VtParser::new(muxdock_core::vt::shared_screen::SharedScreen::new(
            Arc::clone(&source.screen),
        ));
        parser
            .feed("banner\x1b[8;1H› draft\x1b[10;1H  model · project · ready\x1b[8;4H".as_bytes());
        let before = source.build_with_atlas(geometry, |frame, _| frame);
        parser.feed(b"\x1b[?25l");
        let hidden = source.build_with_atlas(geometry, |frame, _| frame);
        parser.feed(b"\x1b[?25h");
        let shown = source.build_with_atlas(geometry, |frame, _| frame);
        let glyphs = |frame: &BuiltTerminalFrame| {
            frame
                .instances
                .iter()
                .filter(|quad| quad.flags_kind[1] == 1)
                .copied()
                .collect::<Vec<_>>()
        };
        assert_eq!(
            glyphs(&hidden),
            glyphs(&before),
            "cursor-only updates must not relocate content"
        );
        assert_eq!(glyphs(&shown), glyphs(&before));
        assert_eq!(before.request_key.bottom_padding, 0);
        assert_eq!(hidden.request_key.bottom_padding, 0);
        assert_eq!(shown.request_key.bottom_padding, 0);
        assert!(
            before.instances.iter().any(|quad| quad.position[1] < 16),
            "the startup banner stays at the top"
        );
    }

    #[test]
    fn real_codex_frames_use_native_coordinates_with_synchronized_retention() {
        let (source, geometry) = source(140, 40);
        use_native_codex_layout(&source);
        let mut parser = VtParser::new(muxdock_core::vt::shared_screen::SharedScreen::new(
            Arc::clone(&source.screen),
        ));
        let mut retained = 0;
        for chunk in include_bytes!("../tests/fixtures/codex-inline-0.164-conpty.ansi").chunks(37) {
            parser.feed(chunk);
            let before = source.state.lock_or_recover().committed_frame.clone();
            let synchronized = source.screen.lock_or_recover().modes().synchronized_output;
            let frame = source.build_with_atlas(geometry, |frame, _| frame);
            assert_eq!(
                frame.request_key.bottom_padding, 0,
                "native and shifted layouts must never alternate"
            );
            if synchronized && let Some((_, before)) = before {
                assert_eq!(frame.instances, before.instances);
                retained += 1;
            }
        }
        assert!(retained > 10);
        let mut state = source.state.lock_or_recover();
        let screen = source.screen.lock_or_recover();
        let view = state.sync_viewport(&screen);
        drop(state);
        assert_eq!(
            view.live_row(screen.cursor_row()),
            Some(screen.cursor_row())
        );
    }

    #[test]
    fn completed_frame_cache_rejects_other_owners_geometry_and_replaced_atlases() {
        let (mut source, geometry) = source(140, 40);
        let mut parser = VtParser::new(muxdock_core::vt::shared_screen::SharedScreen::new(
            Arc::clone(&source.screen),
        ));
        parser.feed(b"complete");
        let complete = source.build_with_atlas(geometry, |frame, _| frame);
        parser.feed(b"\x1b[?2026h\x1b[H\x1b[Jpartial");
        let mut resized = geometry;
        resized.bounds.width += 8.0;
        assert!(!Arc::ptr_eq(
            &complete,
            &source.build_with_atlas(resized, |frame, _| frame)
        ));
        source.widget_id += 1;
        assert!(!Arc::ptr_eq(
            &complete,
            &source.build_with_atlas(geometry, |frame, _| frame)
        ));
        source.widget_id -= 1;
        source.atlas.lock_or_recover().reset();
        assert!(!Arc::ptr_eq(
            &complete,
            &source.build_with_atlas(geometry, |frame, _| frame)
        ));
    }

    #[test]
    fn other_providers_do_not_retain_codex_frames() {
        let (source, geometry) = source(140, 40);
        let mut parser = VtParser::new(muxdock_core::vt::shared_screen::SharedScreen::new(
            Arc::clone(&source.screen),
        ));
        parser.feed(b"complete");
        let complete = source.build_with_atlas(geometry, |frame, _| frame);
        source.state.lock_or_recover().codex_inline_anchor = false;
        source.state.lock_or_recover().retain_synchronized_frames = false;
        parser.feed(b"\x1b[?2026h\x1b[H\x1b[Jpartial");
        assert!(!Arc::ptr_eq(
            &complete,
            &source.build_with_atlas(geometry, |frame, _| frame)
        ));
        assert!(source.state.lock_or_recover().committed_frame.is_none());
    }

    #[test]
    fn alternate_screen_does_not_reuse_primary_codex_frame() {
        let (source, geometry) = source(140, 40);
        let mut parser = VtParser::new(muxdock_core::vt::shared_screen::SharedScreen::new(
            Arc::clone(&source.screen),
        ));
        parser.feed(b"primary");
        let complete = source.build_with_atlas(geometry, |frame, _| frame);
        parser.feed(b"\x1b[?1049h\x1b[?2026halternate");
        let alternate = source.build_with_atlas(geometry, |frame, _| frame);
        assert!(!Arc::ptr_eq(&complete, &alternate));
        assert_eq!(alternate.active_screen, TerminalScreenKind::Alternate);
        assert!(source.state.lock_or_recover().committed_frame.is_none());
    }
}

#[cfg(test)]
mod retained_surface_lifecycle_tests {
    use std::time::Duration;

    use super::{
        EVICT_ENTRY_AFTER_UNSEEN, RELEASE_SURFACE_AFTER_UNSEEN, WidgetTrimAction,
        widget_trim_action,
    };

    #[test]
    fn interleaved_window_trims_do_not_release_a_recent_widget() {
        assert_eq!(RELEASE_SURFACE_AFTER_UNSEEN, Duration::from_secs(1));
        assert_eq!(
            widget_trim_action(Duration::ZERO, false),
            WidgetTrimAction::Keep
        );
        assert_eq!(
            widget_trim_action(Duration::from_millis(999), false),
            WidgetTrimAction::Keep
        );
    }

    #[test]
    fn truly_hidden_widgets_release_then_eventually_evict() {
        assert_eq!(EVICT_ENTRY_AFTER_UNSEEN, Duration::from_secs(30));
        assert_eq!(
            widget_trim_action(RELEASE_SURFACE_AFTER_UNSEEN, false),
            WidgetTrimAction::ReleaseSurface
        );
        assert_eq!(
            widget_trim_action(RELEASE_SURFACE_AFTER_UNSEEN, true),
            WidgetTrimAction::Keep
        );
        assert_eq!(
            widget_trim_action(Duration::from_millis(29_999), true),
            WidgetTrimAction::Keep
        );
        assert_eq!(
            widget_trim_action(EVICT_ENTRY_AFTER_UNSEEN, true),
            WidgetTrimAction::Evict
        );
    }
}

#[cfg(test)]
mod gpu_limit_tests {
    use super::wgpu;

    const CRYOGLYPH_SHADER: &str = include_str!("../../../vendor/cryoglyph-0.1.0/src/shader.wgsl");

    #[test]
    fn downlevel_adapter_without_compute_clamps_iced_device_request() {
        let mut adapter = wgpu::Limits::downlevel_defaults();
        adapter.max_compute_workgroup_storage_size = 0;
        adapter.max_compute_invocations_per_workgroup = 0;
        adapter.max_compute_workgroup_size_x = 0;
        adapter.max_compute_workgroup_size_y = 0;
        adapter.max_compute_workgroup_size_z = 0;
        adapter.max_compute_workgroups_per_dimension = 0;
        adapter.max_non_sampler_bindings = 1_024;

        let requested = iced_wgpu::supported_device_limits(
            wgpu::Limits {
                max_bind_groups: 2,
                max_non_sampler_bindings: 2_048,
                ..wgpu::Limits::downlevel_defaults()
            },
            &adapter,
        );

        assert!(requested.check_limits(&adapter));
        assert_eq!(requested.max_compute_workgroups_per_dimension, 0);
        assert_eq!(requested.max_non_sampler_bindings, 1_024);
    }

    #[test]
    fn cryoglyph_position_is_not_invariant_on_angle_gles() {
        assert!(!CRYOGLYPH_SHADER.contains("@invariant"));
    }
}

#[cfg(test)]
mod ime_tests {
    use super::{
        handle_preedit_key, reconcile_focused_terminal_preedit, stable_preedit, updated_preedit,
    };
    use crate::terminal_state::{Preedit, new_state_handle};
    use iced::keyboard;
    use muxdock_core::MutexExt;
    use std::sync::Arc;

    #[test]
    fn preedit_updates_keep_the_first_cursor_anchor() {
        let first = stable_preedit(None, "n".into(), 1, (12, 30));
        let updated = stable_preedit(Some(&first), "ni".into(), 2, (4, 7));

        assert_eq!((updated.anchor_row, updated.anchor_col), (12, 30));
        assert_eq!(updated.content, "ni");
        assert_eq!(updated.caret, 2);
        assert!(!updated.ambiguous_empty);
    }

    #[test]
    fn a_new_preedit_uses_the_current_cursor() {
        let next = stable_preedit(None, "s".into(), 1, (6, 9));
        assert_eq!((next.anchor_row, next.anchor_col), (6, 9));
    }

    #[test]
    fn transient_empty_marker_keeps_the_live_composition() {
        let first = stable_preedit(None, "汉".into(), 3, (12, 30));
        let retained = updated_preedit(Some(&first), String::new(), None, (4, 7));

        assert_eq!(
            retained.as_ref().map(|preedit| (
                preedit.content.as_str(),
                preedit.anchor_row,
                preedit.anchor_col,
            )),
            Some((first.content.as_str(), first.anchor_row, first.anchor_col))
        );
        assert!(retained.is_some_and(|preedit| preedit.ambiguous_empty));
    }

    #[test]
    fn explicit_empty_preedit_clears_the_live_composition() {
        let first = stable_preedit(None, "汉".into(), 3, (12, 30));
        let selection = 0..0;
        let cleared = updated_preedit(Some(&first), String::new(), Some(&selection), (4, 7));

        assert_eq!(cleared, None);
    }

    #[test]
    fn escape_releases_an_ambiguous_empty_preedit_for_terminal_forwarding() {
        let mut preedit = updated_preedit(
            Some(&stable_preedit(None, "汉".into(), 3, (12, 30))),
            String::new(),
            None,
            (4, 7),
        );

        let outcome = handle_preedit_key(
            &mut preedit,
            &keyboard::Key::Named(keyboard::key::Named::Escape),
            false,
            None,
        );
        assert!(!outcome.capture);
        assert!(outcome.redraw);
        assert_eq!(preedit, None);
    }

    #[test]
    fn escape_cancels_a_live_preedit_and_consumes_that_press() {
        let mut preedit = Some(stable_preedit(None, "han".into(), 3, (12, 30)));

        let outcome = handle_preedit_key(
            &mut preedit,
            &keyboard::Key::Named(keyboard::key::Named::Escape),
            false,
            None,
        );
        assert!(outcome.capture);
        assert!(outcome.redraw);
        assert_eq!(preedit, None);
    }

    #[test]
    fn non_escape_stays_owned_by_a_live_preedit() {
        let mut preedit = Some(stable_preedit(None, "han".into(), 3, (12, 30)));

        let outcome = handle_preedit_key(
            &mut preedit,
            &keyboard::Key::Character("a".into()),
            false,
            Some("a"),
        );
        assert!(outcome.capture);
        assert!(!outcome.redraw);
        assert!(preedit.is_some());
    }

    #[test]
    fn unicode_keyboard_text_releases_an_ambiguous_empty_preedit() {
        let mut preedit = updated_preedit(
            Some(&stable_preedit(None, "汉".into(), 3, (12, 30))),
            String::new(),
            None,
            (4, 7),
        );

        let outcome = handle_preedit_key(
            &mut preedit,
            &keyboard::Key::Character("“".into()),
            false,
            Some("“"),
        );

        assert!(!outcome.capture);
        assert!(outcome.redraw);
        assert_eq!(preedit, None);
    }

    #[test]
    fn ascii_keyboard_text_releases_an_ambiguous_empty_preedit() {
        let mut preedit = updated_preedit(
            Some(&stable_preedit(None, "汉".into(), 3, (12, 30))),
            String::new(),
            None,
            (4, 7),
        );

        let outcome = handle_preedit_key(
            &mut preedit,
            &keyboard::Key::Character("a".into()),
            false,
            Some("a"),
        );

        assert!(!outcome.capture);
        assert!(outcome.redraw);
        assert_eq!(preedit, None);
    }

    #[test]
    fn shortcut_control_text_releases_an_ambiguous_empty_preedit() {
        let mut preedit = updated_preedit(
            Some(&stable_preedit(None, "汉".into(), 3, (12, 30))),
            String::new(),
            None,
            (4, 7),
        );

        let outcome = handle_preedit_key(
            &mut preedit,
            &keyboard::Key::Character("t".into()),
            false,
            Some("\u{14}"),
        );

        assert!(!outcome.capture);
        assert!(outcome.redraw);
        assert_eq!(preedit, None);
    }

    #[test]
    fn textless_key_stays_owned_by_an_ambiguous_empty_preedit() {
        let mut preedit = updated_preedit(
            Some(&stable_preedit(None, "汉".into(), 3, (12, 30))),
            String::new(),
            None,
            (4, 7),
        );

        let outcome = handle_preedit_key(
            &mut preedit,
            &keyboard::Key::Named(keyboard::key::Named::Process),
            false,
            None,
        );

        assert!(outcome.capture);
        assert!(!outcome.redraw);
        assert!(preedit.is_some());
    }

    #[test]
    fn unicode_keyboard_text_stays_owned_by_a_visibly_live_preedit() {
        let mut preedit = Some(stable_preedit(None, "han".into(), 3, (12, 30)));

        let outcome = handle_preedit_key(
            &mut preedit,
            &keyboard::Key::Character("“".into()),
            false,
            Some("“"),
        );

        assert!(outcome.capture);
        assert!(!outcome.redraw);
        assert!(preedit.is_some());
    }

    #[test]
    fn physical_escape_recovers_an_ime_process_key() {
        let mut preedit = updated_preedit(
            Some(&stable_preedit(None, "汉".into(), 3, (12, 30))),
            String::new(),
            None,
            (4, 7),
        );

        let outcome = handle_preedit_key(
            &mut preedit,
            &keyboard::Key::Named(keyboard::key::Named::Process),
            true,
            None,
        );
        assert!(!outcome.capture);
        assert!(outcome.redraw);
        assert_eq!(preedit, None);
    }

    #[test]
    fn focus_change_and_reused_tab_slot_end_old_preedit_ownership() {
        let terminal_a = new_state_handle();
        let terminal_b = new_state_handle();
        let mut focused_terminal = None;

        terminal_a.lock_or_recover().preedit = Some(Preedit::default());
        assert!(reconcile_focused_terminal_preedit(
            &mut focused_terminal,
            &terminal_a,
            true,
        ));
        assert!(terminal_a.lock_or_recover().preedit.is_none());
        assert!(
            focused_terminal
                .as_ref()
                .is_some_and(|owner| Arc::ptr_eq(owner, &terminal_a))
        );

        terminal_a.lock_or_recover().preedit = Some(Preedit::default());
        assert!(!reconcile_focused_terminal_preedit(
            &mut focused_terminal,
            &terminal_a,
            true,
        ));
        assert!(terminal_a.lock_or_recover().preedit.is_some());

        terminal_b.lock_or_recover().preedit = Some(Preedit::default());
        assert!(reconcile_focused_terminal_preedit(
            &mut focused_terminal,
            &terminal_b,
            true,
        ));
        assert!(terminal_a.lock_or_recover().preedit.is_none());
        assert!(terminal_b.lock_or_recover().preedit.is_none());
        assert!(
            focused_terminal
                .as_ref()
                .is_some_and(|owner| Arc::ptr_eq(owner, &terminal_b))
        );

        terminal_b.lock_or_recover().preedit = Some(Preedit::default());
        assert!(reconcile_focused_terminal_preedit(
            &mut focused_terminal,
            &terminal_b,
            false,
        ));
        assert!(terminal_b.lock_or_recover().preedit.is_none());
        assert!(focused_terminal.is_none());
    }
}

#[cfg(test)]
mod word_selection_tests {
    use super::{seed_word_selection, word_snapped_selection};
    use crate::terminal_state::{Point, SelectMode, Selection};
    use muxdock_core::vt::{ScreenBuffer, ScreenSize, VtParser};

    fn screen_from(cols: u16, rows: u16, bytes: &str) -> ScreenBuffer {
        let mut p = VtParser::new(ScreenBuffer::new(ScreenSize { cols, rows }));
        p.feed(bytes.as_bytes());
        p.into_sink()
    }

    #[test]
    fn double_click_seeds_the_whole_word_not_a_single_cell() {
        let screen = screen_from(20, 1, "hello world");
        // Click anywhere inside "world" (col 7).
        let sel = seed_word_selection(&screen, Point { row: 0, col: 7 });
        let (start, end) = sel.normalized();
        assert_eq!((start.col, end.col), (6, 11), "selects all of 'world'");
        assert!(matches!(
            sel,
            Selection::Linear {
                mode: SelectMode::Word,
                ..
            }
        ));
    }

    #[test]
    fn double_click_on_whitespace_is_a_single_cell() {
        let screen = screen_from(20, 1, "hello world");
        // Col 5 is the space between the words.
        let sel = seed_word_selection(&screen, Point { row: 0, col: 5 });
        let (start, end) = sel.normalized();
        assert_eq!((start.col, end.col), (5, 6));
    }

    #[test]
    fn word_drag_extends_across_words_by_whole_words() {
        let screen = screen_from(20, 1, "hello world");
        // Anchor inside "hello" (col 1), head inside "world" (col 8).
        let sel =
            word_snapped_selection(&screen, Point { row: 0, col: 1 }, Point { row: 0, col: 8 });
        let (start, end) = sel.normalized();
        assert_eq!(
            (start.col, end.col),
            (0, 11),
            "spans start of 'hello' to end of 'world'"
        );
    }

    #[test]
    fn word_drag_backwards_still_covers_both_words() {
        let screen = screen_from(20, 1, "hello world");
        // Anchor inside "world" (col 8), head inside "hello" (col 1).
        let sel =
            word_snapped_selection(&screen, Point { row: 0, col: 8 }, Point { row: 0, col: 1 });
        let (start, end) = sel.normalized();
        assert_eq!((start.col, end.col), (0, 11));
    }

    #[test]
    fn double_click_selection_renders_the_word_for_copy() {
        // The copy-on-release path renders this selection to text; a
        // double-click must yield the whole word so auto-copy has content.
        let screen = screen_from(20, 1, "hello world");
        let sel = seed_word_selection(&screen, Point { row: 0, col: 7 });
        let text = crate::selection_text::render_selection_to_string(&screen, &sel, false);
        assert_eq!(text, "world");
    }
}

#[cfg(test)]
mod wheel_zoom_tests {
    use super::{
        ClickKind, DragState, Point, SelectMode, Selection, TerminalState, ctrl_wheel_is_zoom,
        reported_wheel_button, scroll_back_after_wheel, selection_drag_active, wheel_zoom_steps,
    };
    use muxdock_core::vt::mouse::MouseButton;

    // iced/winit wheel deltas describe content movement. Positive vertical
    // deltas reveal older content above; negative deltas reveal newer content
    // below. The OS backend already incorporates device/user preferences.

    #[test]
    fn semantic_wheel_direction_maps_to_terminal_buttons() {
        assert_eq!(reported_wheel_button(3), Some(MouseButton::WheelUp));
        assert_eq!(reported_wheel_button(-3), Some(MouseButton::WheelDown));
        assert_eq!(reported_wheel_button(0), None);
    }

    #[test]
    fn semantic_wheel_direction_drives_local_scrollback() {
        assert_eq!(scroll_back_after_wheel(4, 20, 3), 7);
        assert_eq!(scroll_back_after_wheel(4, 20, -3), 1);
        assert_eq!(scroll_back_after_wheel(4, 20, 0), 4);
        assert_eq!(scroll_back_after_wheel(19, 20, 3), 20);
        assert_eq!(scroll_back_after_wheel(1, 20, -3), 0);
    }

    #[test]
    fn semantic_wheel_direction_drives_zoom() {
        assert_eq!(wheel_zoom_steps(3), 3, "older content => zoom in");
        assert_eq!(wheel_zoom_steps(-2), -2, "newer content => zoom out");
        assert_eq!(wheel_zoom_steps(0), 0);
    }

    fn state_with_selection() -> TerminalState {
        let mut state = TerminalState::default();
        state.selection = Some(Selection::Linear {
            anchor: Point { row: 1, col: 0 },
            head: Point { row: 1, col: 5 },
            mode: SelectMode::Char,
        });
        state
    }

    fn left_drag() -> DragState {
        DragState {
            initiated_at: Point { row: 1, col: 0 },
            click_kind: ClickKind::Single,
            auto_scroll: None,
            last_col: 5,
            moved: true,
        }
    }

    #[test]
    fn ctrl_wheel_scrolls_only_while_dragging_a_selection() {
        assert!(ctrl_wheel_is_zoom(true, false));
        assert!(!ctrl_wheel_is_zoom(true, true));
        assert!(!ctrl_wheel_is_zoom(false, true));
    }

    #[test]
    fn finished_selection_does_not_block_ctrl_wheel_zoom() {
        let state = state_with_selection();
        assert!(!selection_drag_active(&state));
        assert!(ctrl_wheel_is_zoom(true, selection_drag_active(&state)));
    }

    #[test]
    fn selection_drag_in_progress_keeps_ctrl_wheel_as_scroll() {
        let mut state = state_with_selection();
        state.drag = Some(left_drag());
        assert!(selection_drag_active(&state));
        assert!(!ctrl_wheel_is_zoom(true, selection_drag_active(&state)));
    }

    #[test]
    fn press_without_a_selection_still_zooms() {
        let mut state = TerminalState::default();
        state.drag = Some(left_drag());
        assert!(!selection_drag_active(&state));
    }
}

#[cfg(test)]
mod reformat_tests {
    use super::reformat_nudge;

    #[test]
    fn reformat_nudge_shrinks_one_column() {
        assert_eq!(reformat_nudge(115, 32), Some((114, 32)));
        assert_eq!(reformat_nudge(2, 10), Some((1, 10)));
    }

    #[test]
    fn reformat_nudge_skips_degenerate_width() {
        assert_eq!(reformat_nudge(1, 24), None);
        assert_eq!(reformat_nudge(0, 24), None);
    }
}

#[cfg(test)]
mod mouse_reporting_tests {
    use super::{reported_motion_button, wheel_input_bytes};
    use crate::terminal_state::Point;
    use muxdock_core::vt::mouse::MouseButton;
    use muxdock_core::vt::screen::ModeState;

    #[test]
    fn button_and_any_event_modes_choose_the_correct_motion_button() {
        let button_modes = ModeState {
            mouse_button_event: true,
            ..ModeState::default()
        };
        assert_eq!(
            reported_motion_button(&button_modes, true),
            Some(MouseButton::Left)
        );
        assert_eq!(reported_motion_button(&button_modes, false), None);

        let any_modes = ModeState {
            mouse_any_event: true,
            ..ModeState::default()
        };
        assert_eq!(
            reported_motion_button(&any_modes, false),
            Some(MouseButton::NoButton)
        );

        let normal_modes = ModeState {
            mouse_normal: true,
            ..ModeState::default()
        };
        assert_eq!(reported_motion_button(&normal_modes, true), None);
    }

    #[test]
    fn mouse_tracking_precedes_alternate_scroll_and_uses_visible_coordinates() {
        let point = Point { row: 2, col: 4 };
        let tracking_modes = ModeState {
            mouse_any_event: true,
            mouse_sgr_encoding: true,
            ..ModeState::default()
        };
        assert_eq!(
            wheel_input_bytes(&tracking_modes, true, false, 3, point),
            Some(b"\x1b[<64;5;3M".to_vec())
        );

        let alternate_modes = ModeState::default();
        assert_eq!(
            wheel_input_bytes(&alternate_modes, true, false, 3, point),
            Some(b"\x1b[A".to_vec())
        );
        assert_eq!(
            wheel_input_bytes(&alternate_modes, true, true, 3, point),
            None
        );
        assert_eq!(
            wheel_input_bytes(&alternate_modes, false, false, 3, point),
            None
        );
    }
}

#[cfg(test)]
mod render_effect_tests {
    use iced::mouse::{Button, Event as MouseEvent};
    use iced::{Event, Point as IcedPoint, Rectangle, Size};

    use super::{
        LinkHit, MouseAction, WidgetState, auto_scroll_direction, cancel_left_gesture_on_unfocus,
        left_gesture_active, mouse_press_focuses_terminal, reconcile_widget_terminal_owner,
        terminal_mouse_position,
    };
    use crate::terminal_state::{
        AutoScrollDir, ClickKind, DragState, Point, Preedit, Selection, TerminalState,
        new_state_handle,
    };
    use std::sync::Arc;

    #[test]
    fn auto_scroll_arms_before_pointer_leaves_both_edges() {
        assert_eq!(auto_scroll_direction(0.0, 400.0), Some(AutoScrollDir::Up));
        assert_eq!(auto_scroll_direction(7.0, 400.0), Some(AutoScrollDir::Up));
        assert_eq!(
            auto_scroll_direction(393.0, 400.0),
            Some(AutoScrollDir::Down)
        );
        assert_eq!(
            auto_scroll_direction(400.0, 400.0),
            Some(AutoScrollDir::Down)
        );
        assert_eq!(auto_scroll_direction(200.0, 400.0), None);
    }

    #[test]
    fn published_mouse_actions_capture_the_event() {
        let action: MouseAction<()> = MouseAction::Publish(());

        assert!(action.captures_event());
    }

    #[test]
    fn redraw_only_actions_do_not_capture_the_event() {
        // Regression guard (drag-to-split, broke in 195c413): a bare repaint
        // must NOT capture the event. `event::listen()` only forwards
        // *uncaptured* events, and `DragEnd` resolves a tab dropped on a pane
        // body off the global ButtonReleased(Left) — which releases over the
        // terminal. A passive terminal (no PTY press of its own) emits only a
        // trailing Redraw; capturing it swallowed the release, so the pane
        // never split and the drop overlay never cleared.
        let action: MouseAction<()> = MouseAction::Redraw;

        assert!(!action.captures_event());
    }

    #[test]
    fn terminal_mouse_press_focuses_the_session() {
        assert!(mouse_press_focuses_terminal(&Event::Mouse(
            MouseEvent::ButtonPressed(Button::Left)
        )));
        assert!(mouse_press_focuses_terminal(&Event::Mouse(
            MouseEvent::ButtonPressed(Button::Right)
        )));
        assert!(!mouse_press_focuses_terminal(&Event::Mouse(
            MouseEvent::ButtonReleased(Button::Left)
        )));
    }

    #[test]
    fn outside_pointer_events_only_continue_an_active_left_gesture() {
        let bounds = Rectangle::new(IcedPoint::new(10.0, 20.0), Size::new(100.0, 80.0));
        let outside = IcedPoint::new(125.0, 115.0);

        assert_eq!(
            terminal_mouse_position(None, Some(outside), bounds, false),
            None
        );
        let continued = terminal_mouse_position(None, Some(outside), bounds, true);
        assert_eq!(
            continued.map(|(clamped, _)| clamped),
            Some(IcedPoint::new(100.0, 80.0))
        );
        assert!(continued.is_some_and(|(_, raw_y)| (raw_y - 95.0).abs() < f32::EPSILON));
    }

    #[test]
    fn right_press_finishes_any_remaining_left_gesture() {
        assert!(!left_gesture_active(false, false));
        assert!(left_gesture_active(true, false));
        assert!(left_gesture_active(false, true));
        assert!(left_gesture_active(true, true));
    }

    #[test]
    fn unfocus_without_cursor_cancels_transient_left_gesture_but_keeps_selection() {
        let selection = Selection::Block {
            anchor: Point { row: 3, col: 4 },
            head: Point { row: 7, col: 8 },
        };
        let mut state = TerminalState::default();
        state.selection = Some(selection.clone());
        state.preedit = Some(Preedit::default());
        state.drag = Some(DragState {
            initiated_at: Point { row: 3, col: 4 },
            click_kind: ClickKind::Single,
            auto_scroll: Some(AutoScrollDir::Up),
            last_col: 8,
            moved: true,
        });
        state.reported_left_button = true;
        state.last_reported_mouse_point = Some(Point { row: 1, col: 2 });
        let mut widget_state = WidgetState {
            focused_terminal: Some(new_state_handle()),
            pending_click_open: Some(LinkHit {
                resolved: muxdock_core::pathlink::ResolvedOpen::LocalPath("C:\\work".into()),
                search: None,
                bare_directory_candidate: false,
                directory_candidates: Vec::new(),
            }),
            ..WidgetState::default()
        };

        let cancelled = cancel_left_gesture_on_unfocus(
            &Event::Window(iced::window::Event::Unfocused),
            &mut state,
            &mut widget_state,
        );
        assert_eq!(
            cancelled.map(|cancelled| cancelled.reported_release_point),
            Some(Some(Point { row: 1, col: 2 }))
        );
        assert!(cancelled.is_some_and(|cancelled| cancelled.preedit_cleared));
        assert_eq!(state.selection, Some(selection));
        assert!(state.preedit.is_none());
        assert!(state.drag.is_none());
        assert!(!state.reported_left_button);
        assert!(state.last_reported_mouse_point.is_none());
        assert!(widget_state.focused_terminal.is_none());
        assert!(widget_state.pending_click_open.is_none());
    }

    #[test]
    fn non_unfocus_event_keeps_terminal_preedit_and_owner() {
        let owner = new_state_handle();
        let mut state = TerminalState::default();
        state.preedit = Some(Preedit::default());
        let mut widget_state = WidgetState {
            focused_terminal: Some(Arc::clone(&owner)),
            ..WidgetState::default()
        };

        assert!(
            cancel_left_gesture_on_unfocus(
                &Event::Window(iced::window::Event::Focused),
                &mut state,
                &mut widget_state,
            )
            .is_none()
        );
        assert!(state.preedit.is_some());
        assert!(
            widget_state
                .focused_terminal
                .as_ref()
                .is_some_and(|terminal| Arc::ptr_eq(terminal, &owner))
        );
    }

    #[test]
    fn reused_tab_widget_drops_the_previous_sessions_pending_link() {
        let mut owner = Some(11);
        let mut pending = Some(LinkHit {
            resolved: muxdock_core::pathlink::ResolvedOpen::LocalPath(r"C:\old".into()),
            search: None,
            bare_directory_candidate: false,
            directory_candidates: Vec::new(),
        });

        assert!(reconcile_widget_terminal_owner(
            &mut owner,
            22,
            &mut pending
        ));
        assert_eq!(owner, Some(22));
        assert!(pending.is_none());
        assert!(!reconcile_widget_terminal_owner(
            &mut owner,
            22,
            &mut pending
        ));
    }
}

#[cfg(test)]
mod atlas_compatibility_tests {
    use super::{GlyphAtlas, GlyphKey, primitive_atlas_is_compatible};

    #[test]
    fn unchanged_atlas_remains_compatible_with_a_built_primitive()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut atlas = GlyphAtlas::new(64, 64)?;
        let built_version = atlas.version();
        atlas.insert(
            GlyphKey {
                glyph_id: 1,
                font_face_id: 0,
                font_size_px: 14,
                cell_span: 1,
            },
            2,
            2,
            [0, 0],
            &[0x7f; 16],
        )?;
        assert!(primitive_atlas_is_compatible(&atlas, built_version));
        Ok(())
    }

    #[test]
    fn reset_or_grow_invalidates_primitive_atlas_coordinates()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut atlas = GlyphAtlas::new(64, 64)?;
        let before_reset = atlas.version();
        atlas.reset();
        assert!(!primitive_atlas_is_compatible(&atlas, before_reset));

        let before_grow = atlas.version();
        assert!(atlas.grow());
        assert!(!primitive_atlas_is_compatible(&atlas, before_grow));

        let replacement_version = atlas.version();
        let replacement = GlyphAtlas::new(
            u16::try_from(atlas.width_px())?,
            u16::try_from(atlas.height_px())?,
        )?;
        assert!(!primitive_atlas_is_compatible(
            &replacement,
            replacement_version
        ));
        Ok(())
    }
}

#[cfg(test)]
mod bounds_tests {
    use super::{
        RelayFit, bounds_to_grid, canonical_grid_render_scale, canonical_visible_cell,
        fully_visible_surface_bounds, grid_view, relay_view_params, relay_wheel_pan_cols,
        relay_wrap_layout, viewport_origin_row,
    };
    use crate::terminal_state::TerminalState;
    use iced::{Rectangle, mouse::ScrollDelta};
    use muxdock_core::vt::{ScreenBuffer, ScreenSize};

    #[test]
    fn divides_evenly() {
        assert_eq!(bounds_to_grid(800.0, 600.0, 10.0, 20.0), (80, 30));
    }

    #[test]
    fn floors_partial_cells() {
        assert_eq!(bounds_to_grid(805.0, 619.0, 10.0, 20.0), (80, 30));
    }

    #[test]
    fn six_pixel_chrome_loss_drops_a_row() {
        // Boundary case from the muxdock bug report: chrome estimate
        // over-counts by ~6 px, so the *estimate* says 31 rows fit
        // (cell_h=22) but the *true* canvas only fits 30. PTY at 31
        // rows → claude code's input row at row 31 is below the screen.
        let cell_h = 22.0;
        let true_h = 30.0 * cell_h; // 660 — fits 30 rows
        let estimate_h = true_h + 6.0; // 666 — would suggest 30.27 → 30
        assert_eq!(bounds_to_grid(800.0, true_h, 10.0, cell_h).1, 30);
        assert_eq!(bounds_to_grid(800.0, estimate_h, 10.0, cell_h).1, 30);
        // Adversarial case: chrome miscount + lucky alignment flips
        // the integer floor.
        let cell_h = 21.0;
        let true_h = 29.0 * cell_h + 15.0; // 624: floor = 29
        let estimate_h = true_h + 6.0; // 630: floor = 30
        assert_eq!(bounds_to_grid(800.0, true_h, 10.0, cell_h).1, 29);
        assert_eq!(bounds_to_grid(800.0, estimate_h, 10.0, cell_h).1, 30);
    }

    #[test]
    fn clamps_to_one_minimum() {
        assert_eq!(bounds_to_grid(0.0, 0.0, 10.0, 20.0), (1, 1));
        assert_eq!(bounds_to_grid(5.0, 5.0, 10.0, 20.0), (1, 1));
    }

    #[test]
    fn rejects_zero_cell_size() {
        assert_eq!(bounds_to_grid(800.0, 600.0, 0.0, 20.0), (1, 1));
        assert_eq!(bounds_to_grid(800.0, 600.0, 10.0, 0.0), (1, 1));
    }

    #[test]
    fn canonical_grid_crop_follows_the_bottom_row() {
        // A 30-row host grid inside a local pane that fits only 29 complete
        // rows must start at canonical row 1. Row 29 then renders at local row
        // 28 in full instead of becoming a clipped 30th row below the pane.
        assert_eq!(viewport_origin_row(true, 30, 29), 1);
        assert_eq!(viewport_origin_row(true, 30, 20), 10);
        assert_eq!(viewport_origin_row(true, 30, 31), 0);

        // Locally owned PTYs still resize/reflow to their pane and remain
        // top-aligned; the crop is relay-only.
        assert_eq!(viewport_origin_row(false, 30, 29), 0);
    }

    #[test]
    fn canonical_grid_auto_fit_shrinks_uniformly_to_show_every_host_cell() {
        let scale = canonical_grid_render_scale(
            Some(RelayFit::WholeGrid),
            120,
            40,
            1_000.0,
            600.0,
            10.0,
            20.0,
        );
        assert!((scale - 0.75).abs() < 0.000_01);

        let fitted = bounds_to_grid(1_000.0, 600.0, 10.0 * scale, 20.0 * scale);
        assert!(fitted.0 >= 120);
        assert!(fitted.1 >= 40);
        assert_eq!(viewport_origin_row(true, 40, fitted.1), 0);
    }

    #[test]
    fn canonical_grid_auto_fit_expands_uniformly_to_use_a_larger_viewport() {
        let scale = canonical_grid_render_scale(
            Some(RelayFit::WholeGrid),
            160,
            50,
            1_920.0,
            1_100.0,
            10.0,
            20.0,
        );

        assert!((scale - 1.1).abs() < 0.000_01);
        assert!((50.0 * 20.0 * scale - 1_100.0).abs() < 0.001);
        let fitted = bounds_to_grid(1_920.0, 1_100.0, 10.0 * scale, 20.0 * scale);
        assert!(fitted.0 >= 160);
        assert!(fitted.1 >= 50);
    }

    /// ADR-0243: with the whole-grid fit, a pane wider than the host's aspect
    /// kept an empty strip on the right, and the first zoom steps only grew
    /// the text toward the pane edge without wrapping. Viewers read that as
    /// "zoom does not wrap". On the primary screen the fit spans the width.
    #[test]
    fn primary_screen_fit_spans_the_pane_width_and_wraps_from_the_first_step() {
        let view = |state: &TerminalState, fit, content_rows| {
            grid_view(
                true,
                fit,
                120,
                40,
                content_rows,
                1_000.0,
                600.0,
                10.0,
                20.0,
                relay_view_params(state, true),
            )
        };
        let mut state = TerminalState::default();
        let width = view(&state, RelayFit::Width, 40);
        assert!((width.render_scale - 1_000.0 / 1_200.0).abs() < 0.000_1);
        assert_eq!(width.grid.0, 120, "the host width spans the pane exactly");
        assert!(width.grid.1 < 40, "a wide pane crops rows instead");
        assert_eq!(
            width.origin_row,
            40 - width.grid.1,
            "the input line stays on the last row"
        );
        // A short session keeps its top rows: blank rows are cropped first.
        assert_eq!(view(&state, RelayFit::Width, 8).origin_row, 0);

        // The whole-grid fit of the same pane leaves columns empty, so one
        // zoom step still shows every host column and nothing wraps.
        assert!(view(&state, RelayFit::WholeGrid, 40).grid.0 > 120);
        state.zoom_relay(1);
        assert!(view(&state, RelayFit::WholeGrid, 40).grid.0 >= 120);
        assert!(
            view(&state, RelayFit::Width, 40).grid.0 < 120,
            "the first step past the width fit wraps"
        );
    }

    #[test]
    fn a_pane_narrower_than_the_host_aspect_fits_the_same_either_way() {
        for fit in [RelayFit::Width, RelayFit::WholeGrid] {
            let scale = canonical_grid_render_scale(Some(fit), 120, 40, 600.0, 800.0, 10.0, 20.0);
            assert!((scale - 0.5).abs() < 0.000_01, "{fit:?}: {scale}");
        }
    }

    /// Layout of a full 120x40 host grid in a 1000x600 relay pane under the
    /// whole-grid (alternate-screen) fit, going through the same pane state
    /// the widget uses on every frame.
    fn relay_view(state: &TerminalState, cell: (f32, f32)) -> super::GridView {
        relay_view_with_content(state, cell, 40)
    }

    /// The same layout for a host grid whose content ends after
    /// `content_rows` rows.
    fn relay_view_with_content(
        state: &TerminalState,
        (cell_w, cell_h): (f32, f32),
        content_rows: u16,
    ) -> super::GridView {
        grid_view(
            true,
            RelayFit::WholeGrid,
            120,
            40,
            content_rows,
            1_000.0,
            600.0,
            cell_w,
            cell_h,
            relay_view_params(state, true),
        )
    }

    #[test]
    fn relay_view_ignores_the_global_terminal_font() {
        // Before ADR-0216 Ctrl+wheel in a relay pane changed the global font:
        // the relay stayed at its cap while local panes grew without limit.
        // The fit now comes from the current metrics, so any global font
        // shows the same relay presentation.
        let state = TerminalState::default();
        let at_ten = relay_view(&state, (10.0, 20.0));
        for cell in [(5.0, 10.0), (14.0, 28.0), (40.0, 80.0)] {
            let view = relay_view(&state, cell);
            assert!((cell.0 * view.render_scale - 10.0 * at_ten.render_scale).abs() < 0.001);
            assert_eq!(view.grid, at_ten.grid);
        }
        assert!(at_ten.grid.0 >= 120 && at_ten.grid.1 >= 40);
        assert_eq!((at_ten.origin_col, at_ten.origin_row), (0, 0));
    }

    #[test]
    fn relay_zoom_out_shrinks_and_zoom_in_overflows_into_a_pan() {
        let mut state = TerminalState::default();
        let fitted = relay_view(&state, (10.0, 20.0));

        state.zoom_relay(-4);
        let smaller = relay_view(&state, (10.0, 20.0));
        assert!(smaller.render_scale < fitted.render_scale - 0.05);

        // Zoom-in past the fit is allowed again. The bottom rows (input
        // line) stay in view; the hidden columns are reachable by panning.
        state.reset_relay_view();
        state.zoom_relay(8);
        let larger = relay_view(&state, (10.0, 20.0));
        assert!(larger.render_scale > fitted.render_scale * 1.4);
        assert!(larger.grid.0 < 120);
        assert!(larger.grid.1 < 40);
        assert_eq!(larger.origin_row, 40 - larger.grid.1);
        assert_eq!(larger.origin_col, 0);

        let max_origin = larger.max_origin_col(120);
        assert!(max_origin > 0);
        state.pan_relay(i32::from(u16::MAX), max_origin);
        let panned = relay_view(&state, (10.0, 20.0));
        assert_eq!(panned.origin_col, max_origin);
        // The last host column is reachable and lies on screen.
        assert_eq!(
            usize::from(panned.origin_col) + usize::from(panned.grid.0),
            120
        );
    }

    /// The bug behind ADR-0219: in a short session (a freshly started agent
    /// with its input box in the top rows), zoom-in cropped rows from the
    /// top of the host grid to keep its blank bottom rows in view, so the
    /// input box moved up and left the pane.
    #[test]
    fn relay_zoom_in_keeps_a_short_session_input_line_in_view() {
        let mut state = TerminalState::default();
        state.zoom_relay(8);
        let input_row = 7;
        let short = relay_view_with_content(&state, (10.0, 20.0), input_row + 1);
        assert!(short.grid.1 < 40, "the zoom must crop rows");
        assert_eq!(short.origin_row, 0);
        assert!(input_row < short.origin_row + short.grid.1);

        // Content taller than the zoomed pane: crop from the top down to the
        // lowest content row, which lands on the last visible row.
        state.zoom_relay(12);
        let taller = relay_view_with_content(&state, (10.0, 20.0), 30);
        assert!(taller.grid.1 < 30);
        assert_eq!(taller.origin_row, 30 - taller.grid.1);
        assert_eq!(taller.origin_row + taller.grid.1 - 1, 29);

        // Without a crop the content row count is irrelevant.
        state.reset_relay_view();
        assert_eq!(
            relay_view_with_content(&state, (10.0, 20.0), 3).origin_row,
            0
        );
    }

    #[test]
    fn relay_view_clamps_a_stale_pan_after_zooming_back_out() {
        let mut state = TerminalState::default();
        state.zoom_relay(8);
        let zoomed = relay_view(&state, (10.0, 20.0));
        state.pan_relay(i32::from(u16::MAX), zoomed.max_origin_col(120));
        assert!(state.relay_pan_col() > 0);

        state.zoom_relay(-8);
        let fitted = relay_view(&state, (10.0, 20.0));
        assert_eq!(fitted.origin_col, 0);
    }

    #[test]
    fn owned_panes_ignore_relay_zoom_and_pan() {
        let mut state = TerminalState::default();
        state.zoom_relay(6);
        state.pan_relay(10, 40);
        let view = grid_view(
            false,
            RelayFit::Width,
            120,
            40,
            40,
            600.0,
            400.0,
            10.0,
            20.0,
            relay_view_params(&state, false),
        );
        assert!((view.render_scale - 1.0).abs() < f32::EPSILON);
        assert_eq!(view.grid, (60, 20));
        assert_eq!((view.origin_col, view.origin_row), (0, 0));
    }

    #[test]
    fn relay_wheel_pans_only_horizontally_or_with_shift() {
        let up = ScrollDelta::Lines { x: 0.0, y: 1.0 };
        assert_eq!(relay_wheel_pan_cols(&up, false, 80, 10.0), 0);
        // Shift+wheel up reveals the left side; down moves right.
        assert_eq!(relay_wheel_pan_cols(&up, true, 80, 10.0), -10);
        let down = ScrollDelta::Lines { x: 0.0, y: -2.0 };
        assert_eq!(relay_wheel_pan_cols(&down, true, 80, 10.0), 20);
        // A narrow pane still pans at least 3 columns per notch.
        assert_eq!(relay_wheel_pan_cols(&down, true, 16, 10.0), 6);
        // A horizontal swipe pans without Shift, by pixels.
        let swipe = ScrollDelta::Pixels { x: -35.0, y: 0.0 };
        assert_eq!(relay_wheel_pan_cols(&swipe, false, 80, 10.0), 4);
    }

    /// ADR-0290: dragging the window of a shared-project tab in control
    /// made its text grow and shrink. The pane stretched the Host's old grid
    /// to each new width until the Host's resize came back.
    #[test]
    fn a_pane_its_host_follows_keeps_its_cell_size_until_the_resize_arrives() {
        let mut state = TerminalState::default();
        let view = |state: &TerminalState, width: f32| {
            grid_view(
                true,
                RelayFit::Width,
                80,
                20,
                20,
                width,
                600.0,
                10.0,
                20.0,
                relay_view_params(state, true),
            )
        };
        // A joined tab still fits the host grid to the pane.
        assert!((view(&state, 1_000.0).render_scale - 1.25).abs() < 0.001);
        assert!((view(&state, 600.0).render_scale - 0.75).abs() < 0.001);

        state.set_relay_host_follows_pane(true);
        let wider = view(&state, 1_000.0);
        assert!((wider.render_scale - 1.0).abs() < f32::EPSILON);
        assert_eq!(wider.grid, (100, 30));
        let narrower = view(&state, 600.0);
        assert!((narrower.render_scale - 1.0).abs() < f32::EPSILON);
        assert_eq!(narrower.grid, (60, 30));
        assert_eq!(narrower.origin_col, 0);

        // The pane's own zoom still scales it.
        assert!(state.zoom_relay(1));
        assert!((view(&state, 1_000.0).render_scale - state.relay_zoom()).abs() < 0.001);
    }

    /// ADR-0290: a tab that takes control reports its grid again, so the
    /// Host resizes to it instead of keeping the last controller's size.
    #[test]
    fn taking_control_reports_the_pane_grid_again() {
        let mut state = TerminalState::default();
        assert!(state.report_grid_change((80, 20)));
        assert!(!state.report_grid_change((80, 20)));
        state.set_relay_host_follows_pane(true);
        assert!(state.report_grid_change((80, 20)));
        state.set_relay_host_follows_pane(true);
        assert!(!state.report_grid_change((80, 20)));
        state.set_relay_host_follows_pane(false);
        assert!(!state.report_grid_change((80, 20)));
    }

    /// ADR-0290: while the Host catches up with a narrower pane, the pane
    /// crops for that moment; rewrapping every row would jump just as much.
    /// A zoomed pane still wraps (ADR-0237).
    #[test]
    fn a_pane_its_host_follows_crops_instead_of_wrapping_while_it_waits() {
        let screen = ScreenBuffer::new(ScreenSize { cols: 80, rows: 20 });
        let mut state = TerminalState::default();
        state.set_relay_host_follows_pane(true);
        let wrap = |state: &mut TerminalState| {
            let viewport = state.sync_viewport(&screen);
            let relay = relay_view_params(state, true);
            let view = grid_view(
                true,
                RelayFit::Width,
                80,
                20,
                20,
                600.0,
                600.0,
                10.0,
                20.0,
                relay,
            );
            relay_wrap_layout(true, &screen, viewport, &view, relay, 20, None).is_some()
        };
        assert!(!wrap(&mut state));
        assert!(state.zoom_relay(1));
        assert!(wrap(&mut state));
        state.reset_relay_view();
        state.set_relay_host_follows_pane(false);
        state.zoom_relay(1);
        assert!(wrap(&mut state));
    }

    #[test]
    fn canonical_grid_auto_fit_does_not_change_owned_terminals() {
        let owned = canonical_grid_render_scale(None, 120, 40, 600.0, 400.0, 10.0, 20.0);

        assert!((owned - 1.0).abs() < f32::EPSILON);
    }

    /// ADR-0281: the vendored iced_winit re-anchors the Windows IME at the
    /// caret cell's top after winit's own call. A re-vendor must keep it, or
    /// the candidate window covers the input line near the screen bottom.
    #[test]
    fn vendored_iced_winit_keeps_the_ime_caret_anchor() {
        let window = include_str!("../../../vendor/iced_winit-0.14.1/src/window.rs");
        assert!(window.contains("crate::ime_area::align_to_caret_cell(&self.raw, cursor);"));
        let area = include_str!("../../../vendor/iced_winit-0.14.1/src/ime_area.rs");
        assert!(area.contains("dwStyle: CFS_POINT"));
        assert!(area.contains("y: cell.top,"));
        assert!(area.contains("lfHeight: cell.bottom - cell.top,"));
    }

    /// ADR-0282: a relay tab of the orchard project drew a host grid shorter than its
    /// width-fitted pane from the top, leaving blank rows under the input.
    #[test]
    fn a_relay_pane_taller_than_the_host_grid_shows_history_above_it() {
        let view = |canonical: bool, fit: RelayFit, zoom: f32| {
            grid_view(
                canonical,
                fit,
                80,
                20,
                20,
                800.0,
                600.0,
                10.0,
                20.0,
                super::RelayView::fitted(zoom, 0),
            )
        };
        let taller = view(true, RelayFit::Width, 1.0);
        assert_eq!(taller.grid, (80, 30));
        assert_eq!((taller.origin_row, taller.top_rows), (0, 10));
        // The host grid's last row is the pane's last row.
        assert_eq!(canonical_visible_cell(&taller, 80, 20, 4, 29), (4, 29));
        assert_eq!(canonical_visible_cell(&taller, 80, 20, 4, 35), (4, 29));
        // Zoomed out, the extra rows grow with the pane's grid.
        assert_eq!(view(true, RelayFit::Width, 0.5).top_rows, 40);

        // The alternate screen has no history; owned panes size their own
        // grid; a pane narrower than the host wraps and anchors its bottom.
        assert_eq!(view(true, RelayFit::WholeGrid, 1.0).top_rows, 0);
        assert_eq!(view(false, RelayFit::Width, 1.0).top_rows, 0);
        let zoomed = view(true, RelayFit::Width, 2.0);
        assert!(zoomed.grid.0 < 80);
        assert_eq!(zoomed.top_rows, 0);
    }

    #[test]
    fn canonical_grid_crop_keeps_pointer_mapping_on_host_rows() {
        let view = |cols: u16, rows: u16, origin_col: u16| super::GridView {
            render_scale: 1.0,
            grid: (cols, rows),
            origin_col,
            origin_row: viewport_origin_row(true, 30, rows),
            top_rows: 0,
        };
        assert_eq!(
            canonical_visible_cell(&view(80, 29, 0), 80, 30, 4, 0),
            (4, 1)
        );
        assert_eq!(
            canonical_visible_cell(&view(80, 29, 0), 80, 30, 4, 28),
            (4, 29)
        );

        // Blank remainder / edge coordinates clamp to the host's real grid.
        assert_eq!(
            canonical_visible_cell(&view(100, 40, 0), 80, 30, 99, 39),
            (79, 29)
        );

        // A panned relay maps local column 0 to the first visible host column.
        assert_eq!(
            canonical_visible_cell(&view(40, 20, 25), 80, 30, 0, 19),
            (25, 29)
        );
        assert_eq!(
            canonical_visible_cell(&view(40, 20, 25), 80, 30, 39, 0),
            (64, 10)
        );
    }

    #[test]
    fn native_surface_covers_the_grid_bounds_only_when_fully_visible() {
        let bounds = Rectangle {
            x: 100.0,
            y: 50.0,
            width: 800.0,
            height: 600.0,
        };
        let full_viewport = Rectangle {
            x: 0.0,
            y: 0.0,
            width: 1_000.0,
            height: 800.0,
        };
        // The surface is exactly the grid bounds: no lane is cut off the
        // last column (ADR-0269).
        assert_eq!(
            fully_visible_surface_bounds(bounds, &full_viewport),
            Some(bounds)
        );
        assert_eq!(
            muxdock_platform::terminal_surface::PhysicalPaneRect::from_logical(
                bounds.x,
                bounds.y,
                bounds.width,
                bounds.height,
                1.25,
            ),
            Some(muxdock_platform::terminal_surface::PhysicalPaneRect {
                x: 125,
                y: 63,
                width: 1_000,
                height: 750,
            })
        );
        let clipped_viewport = Rectangle {
            x: 0.0,
            y: 0.0,
            width: 890.0,
            height: 800.0,
        };
        assert_eq!(
            fully_visible_surface_bounds(bounds, &clipped_viewport),
            None
        );
    }

    #[test]
    fn native_surface_rejects_unsafe_geometry() {
        let viewport = Rectangle {
            x: 0.0,
            y: 0.0,
            width: 1_000.0,
            height: 800.0,
        };
        let bounds = Rectangle {
            x: 100.0,
            y: 50.0,
            width: 800.0,
            height: 600.0,
        };
        for bad in [
            Rectangle {
                width: 0.0,
                ..bounds
            },
            Rectangle {
                height: 0.0,
                ..bounds
            },
            Rectangle {
                width: f32::NAN,
                ..bounds
            },
            Rectangle {
                x: f32::INFINITY,
                ..bounds
            },
        ] {
            assert_eq!(
                fully_visible_surface_bounds(bad, &viewport),
                None,
                "{bad:?}"
            );
        }
    }
}

#[cfg(test)]
mod click_open_tests {
    use super::*;

    fn local_hit(path: &str, bare_directory_candidate: bool) -> LinkHit {
        LinkHit {
            resolved: muxdock_core::pathlink::ResolvedOpen::LocalPath(path.into()),
            search: None,
            bare_directory_candidate,
            directory_candidates: Vec::new(),
        }
    }

    fn drag(kind: ClickKind, moved: bool) -> DragState {
        DragState {
            initiated_at: Point { row: 0, col: 0 },
            click_kind: kind,
            auto_scroll: None,
            last_col: 0,
            moved,
        }
    }

    #[test]
    fn clean_single_click_opens() {
        // Press→release with no movement, no Shift, no selection → open.
        assert!(release_opens_link(
            Some(&drag(ClickKind::Single, false)),
            false,
            false
        ));
    }

    #[test]
    fn dragged_single_does_not_open() {
        // A moved single click is a range selection, not an open.
        assert!(!release_opens_link(
            Some(&drag(ClickKind::Single, true)),
            false,
            false
        ));
    }

    #[test]
    fn double_and_triple_clicks_do_not_open() {
        // Double = word select, triple = line select — neither opens.
        assert!(!release_opens_link(
            Some(&drag(ClickKind::Double, false)),
            false,
            false
        ));
        assert!(!release_opens_link(
            Some(&drag(ClickKind::Triple, false)),
            false,
            false
        ));
    }

    #[test]
    fn shift_selection_or_no_drag_does_not_open() {
        // Shift is the select-bypass modifier → never a plain-click open.
        assert!(!release_opens_link(
            Some(&drag(ClickKind::Single, false)),
            true,
            false
        ));
        // A live selection means the user selected text, not clicked a link.
        assert!(!release_opens_link(
            Some(&drag(ClickKind::Single, false)),
            false,
            true
        ));
        // No drag recorded (e.g. a release with no matching press) → no open.
        assert!(!release_opens_link(None, false, false));
    }

    #[test]
    fn bare_directory_candidate_requires_an_existing_local_directory() {
        let expected = std::path::Path::new("project/重复文件_待确认_20260807");
        let hit = local_hit("project/重复文件_待确认_20260807", true);
        assert_eq!(
            confirm_local_directory_hit(Some(hit.clone()), |path| path == expected),
            Some(hit.clone())
        );
        assert_eq!(confirm_local_directory_hit(Some(hit), |_| false), None);
    }

    #[test]
    fn normal_links_do_not_need_the_directory_probe() {
        let probed = std::cell::Cell::new(false);
        let hit = local_hit("project/report.csv", false);
        assert_eq!(
            confirm_local_directory_hit(Some(hit.clone()), |_| {
                probed.set(true);
                false
            }),
            Some(hit)
        );
        assert!(!probed.get());
    }

    #[test]
    fn bare_remote_word_is_never_accepted_as_a_directory() {
        let probed = std::cell::Cell::new(false);
        let hit = LinkHit {
            resolved: muxdock_core::pathlink::ResolvedOpen::RemotePath {
                host_arg: "example".into(),
                port: None,
                remote_abs: "/project/output".into(),
            },
            search: None,
            bare_directory_candidate: true,
            directory_candidates: Vec::new(),
        };
        assert_eq!(
            confirm_local_directory_hit(Some(hit), |_| {
                probed.set(true);
                false
            }),
            None
        );
        assert!(!probed.get());
    }

    #[test]
    fn longest_existing_spaced_directory_replaces_the_truncated_path() {
        let expected = std::path::Path::new(r"C:\Users\me\Desktop\打印资料 yy");
        let mut hit = local_hit(r"C:\Users\me\Desktop\打印资料", false);
        hit.directory_candidates = vec![
            r"C:\Users\me\Desktop\打印资料 yy trailing".into(),
            expected.into(),
        ];

        let confirmed = confirm_local_directory_hit(Some(hit), |path| path == expected);
        assert_eq!(
            confirmed.as_ref().map(|hit| &hit.resolved),
            Some(&muxdock_core::pathlink::ResolvedOpen::LocalPath(
                expected.into()
            ))
        );
        assert!(confirmed.is_some_and(|hit| hit.search.is_none()));
    }

    #[test]
    fn missing_spaced_candidates_keep_the_normal_path_hit() {
        let mut hit = local_hit(r"C:\Users\me\Desktop\打印资料", false);
        hit.directory_candidates = vec![r"C:\Users\me\Desktop\打印资料 yy".into()];
        let expected = hit.clone();

        assert_eq!(
            confirm_local_directory_hit(Some(hit), |_| false),
            Some(expected)
        );
    }
}
