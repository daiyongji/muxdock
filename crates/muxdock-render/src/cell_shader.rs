//! wgpu cell rendering pipeline — draws terminal cells as instanced
//! textured quads sampling from the glyph atlas.
//!
//! The pipeline uses a single draw call over a sparse ordered quad list:
//! non-default background runs, glyph ink boxes, and overlays. Each instance
//! carries pixel geometry, atlas UV, and colours. The vertex shader expands
//! each instance into a triangle-strip quad; the fragment shader samples the
//! R8 atlas and alpha-blends glyphs over the pane-owned base background.
//!
//! Resources split into two halves:
//! - [`SharedRenderResources`] — pipeline, bind group layout, glyph
//!   atlas texture/view. One copy per `iced_wgpu` shader Pipeline.
//! - [`PerWidgetGpuState`] — uniform buffer, instance buffer, bind
//!   group. One copy per widget instance, since iced_wgpu keys
//!   pipelines by Primitive `TypeId` and would otherwise let the
//!   last widget's `prepare()` clobber the others.

use bytemuck::{Pod, Zeroable};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use wgpu::util::DeviceExt;

use crate::glyph_atlas::GlyphAtlas;

/// DirectWrite gamma-correction ratios for the default 1.8 display gamma.
///
/// Fed to the dual-source ClearType blend (`ApplyAlphaCorrection3`). These are
/// DirectWrite's documented defaults (see WT `dwrite_helpers.hlsl`); using them
/// keeps the subpixel path's gamma consistent with the grayscale path's
/// hardcoded `g = 1.8`. Order: `(x, y, z, w)` as consumed by the WGSL helper.
pub const GAMMA_RATIOS: [f32; 4] = [0.148_054_42, -0.894_594_55, 1.475_908, -0.324_668_26];

/// DirectWrite grayscale enhanced-contrast default (gamma 1.8), fed to the
/// light-on-dark contrast adjustment in the dual-source ClearType blend.
pub const ENHANCED_CONTRAST: f32 = 0.5;

/// GPU-side uniform block matching the WGSL `Uniforms` struct.
///
/// Layout is std140-compatible (uniform buffer): three leading `vec2` lanes,
/// then `gamma_params` (a repurposed `vec2`), then a 16-byte-aligned `vec4` of
/// `gamma_ratios` at offset 32. Total 48 bytes, no trailing pad. Must stay
/// byte-for-byte identical to the `Uniforms` struct in BOTH `cell.wgsl` and
/// `cell_dual_source.wgsl`.
#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq, Pod, Zeroable)]
pub struct Uniforms {
    /// Viewport width and height in pixels.
    pub viewport_size: [f32; 2],
    /// Cell width and height in pixels (unused by the pixel-geometry VS; kept for layout/debug).
    pub cell_size: [f32; 2],
    /// Atlas texture width and height in pixels (unused; reserved).
    pub atlas_size: [f32; 2],
    /// ClearType/render scalars packed into a `vec2`:
    /// `[enhanced_contrast, content_scale]`.
    /// (Replaces the dead `slot_size`; a lone `f32` would std140-pad to 16 bytes.)
    pub gamma_params: [f32; 2],
    /// DirectWrite alpha-correction ratios (see [`GAMMA_RATIOS`]). 16-byte aligned.
    pub gamma_ratios: [f32; 4],
}

/// Shading discriminant — mirrored in `cell.wgsl` as `SHADING_*` constants.
/// Phase 1 emits Background / Glyph / Cursor / Underline / LinkUnderline. Phase 2 splits
/// Glyph into grayscale vs ClearType.
#[repr(u32)]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ShadingType {
    Background = 0,
    Glyph = 1,
    Cursor = 2,
    Underline = 3,
    LinkUnderline = 4,
}

/// Per-instance quad in signed physical-pixel geometry.
///
/// `position`/`size` are pixels (same space as the atlas); `position` is
/// signed because a glyph's ink may overhang the cell box (italic tails,
/// swashes). The atlas sub-rect is `texcoord` (top-left texel) + `size`
/// (texel extent).
#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq, Pod, Zeroable)]
pub struct Quad {
    /// Top-left position in physical pixels. Signed so left/up overhang and
    /// off-viewport quads are representable.
    pub position: [i32; 2],
    /// Quad extent in physical pixels. For glyphs this is the ink-box size;
    /// for bg/cursor/underline it is the (span-scaled) cell size.
    pub size: [u32; 2],
    /// Atlas top-left texel of this quad's sub-rect (`[0,0]` for non-glyph).
    pub texcoord: [u32; 2],
    /// Primary colour: bg for Background, fg for Glyph, and overlay colour for
    /// Cursor/Underline/LinkUnderline.
    pub color: [f32; 4],
    /// `x` = flags bitmask. Bits (must match `cell.wgsl`):
    /// - `0x01` (1)  `FLAG_NO_GLYPH`     — skip atlas sample, paint bg only.
    /// - `0x02` (2)  `FLAG_CURSOR_BLOCK` — paint the whole cell in the cursor colour.
    /// - `0x04` (4)  `FLAG_CURSOR_UNDER` — bottom ~20% bar.
    /// - `0x08` (8)  `FLAG_CURSOR_BAR`   — left ~25% bar.
    /// - `0x10` (16) `FLAG_PREEDIT`      — IME composition underline.
    ///
    /// `y` = [`ShadingType`] discriminant.
    pub flags_kind: [u32; 2],
}

impl Quad {
    /// Vertex buffer layout describing per-instance attributes.
    #[must_use]
    pub fn vertex_buffer_layout() -> wgpu::VertexBufferLayout<'static> {
        static ATTRIBUTES: &[wgpu::VertexAttribute] = &[
            wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Sint32x2,
                offset: 0,
                shader_location: 0,
            },
            wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Uint32x2,
                offset: 8,
                shader_location: 1,
            },
            wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Uint32x2,
                offset: 16,
                shader_location: 2,
            },
            wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Float32x4,
                offset: 24,
                shader_location: 3,
            },
            wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Uint32x2,
                offset: 40,
                shader_location: 4,
            },
        ];

        wgpu::VertexBufferLayout {
            array_stride: size_of::<Self>() as wgpu::BufferAddress,
            step_mode: wgpu::VertexStepMode::Instance,
            attributes: ATTRIBUTES,
        }
    }
}

// The CPU atlas deliberately remains in GDI's native BGRA byte order. Use an
// RGBA texture on the GPU because wgpu's GLES backend uploads `Bgra8Unorm`
// through `GL_BGRA`, which ANGLE's GLES 3 path may accept without preserving
// the texels. Both cell shaders swizzle sampled `.bgr` back to logical RGB.
const GLYPH_ATLAS_TEXTURE_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

fn make_atlas_texture(device: &wgpu::Device, atlas: &GlyphAtlas) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some("glyph_atlas"),
        size: wgpu::Extent3d {
            width: atlas.width_px(),
            height: atlas.height_px(),
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: GLYPH_ATLAS_TEXTURE_FORMAT,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    })
}

fn initial_uniforms(atlas: &GlyphAtlas) -> Uniforms {
    Uniforms {
        viewport_size: [1.0, 1.0],
        cell_size: [1.0, 1.0],
        #[allow(clippy::cast_precision_loss)] // atlas dims are ≤ 4096, well within f32 precision
        atlas_size: [atlas.width_px() as f32, atlas.height_px() as f32],
        // The placeholder draw is unscaled. `prepare()` overwrites this with
        // the frame's client-local content scale.
        gamma_params: [ENHANCED_CONTRAST, 1.0],
        gamma_ratios: GAMMA_RATIOS,
    }
}

/// Glyph blending strategy, selected by GPU capability.
///
/// `DualSource` uses wgpu dual-source blending for per-channel (subpixel)
/// ClearType coverage against the already-drawn background. `Grayscale` is the
/// fallback for adapters without `Features::DUAL_SOURCE_BLENDING`: a single
/// coverage alpha (no subpixel fringing), via ordinary alpha blending.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum BlendMode {
    DualSource,
    Grayscale,
}

/// Pick the blend mode from whether the device supports dual-source blending.
#[must_use]
pub fn blend_mode_for(dual_source_supported: bool) -> BlendMode {
    if dual_source_supported {
        BlendMode::DualSource
    } else {
        BlendMode::Grayscale
    }
}

struct SurfaceBlitResources {
    pipeline: wgpu::RenderPipeline,
    bind_group_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    format: wgpu::TextureFormat,
}

fn make_surface_blit_resources(
    device: &wgpu::Device,
    format: wgpu::TextureFormat,
) -> SurfaceBlitResources {
    let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("terminal_surface_blit_bind_group_layout"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::NonFiltering),
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: false },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 2,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            },
        ],
    });
    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("terminal_surface_blit_pipeline_layout"),
        bind_group_layouts: &[Some(&bind_group_layout)],
        immediate_size: 0,
    });
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("terminal_surface_blit_shader"),
        source: wgpu::ShaderSource::Wgsl(include_str!("terminal_blit.wgsl").into()),
    });
    let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("terminal_surface_blit_pipeline"),
        layout: Some(&pipeline_layout),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_main"),
            buffers: &[],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        },
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleList,
            ..wgpu::PrimitiveState::default()
        },
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fs_main"),
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend: None,
                write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        }),
        multiview_mask: None,
        cache: None,
    });
    let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
        label: Some("terminal_surface_blit_sampler"),
        address_mode_u: wgpu::AddressMode::ClampToEdge,
        address_mode_v: wgpu::AddressMode::ClampToEdge,
        address_mode_w: wgpu::AddressMode::ClampToEdge,
        mag_filter: wgpu::FilterMode::Nearest,
        min_filter: wgpu::FilterMode::Nearest,
        mipmap_filter: wgpu::MipmapFilterMode::Nearest,
        ..wgpu::SamplerDescriptor::default()
    });
    SurfaceBlitResources {
        pipeline,
        bind_group_layout,
        sampler,
        format,
    }
}

/// GPU resources shared across every widget that uses the cell shader
/// pipeline.
///
/// Owns the pipeline, the bind group layout, and the glyph atlas
/// texture/view. Per-widget bind groups reference `atlas_view`, so
/// callers must invoke [`PerWidgetGpuState::rebuild_bind_group`] on
/// each per-widget state after [`Self::recreate_atlas`].
pub struct SharedRenderResources {
    pipeline: wgpu::RenderPipeline,
    bind_group_layout: wgpu::BindGroupLayout,
    atlas_texture: wgpu::Texture,
    atlas_view: wgpu::TextureView,
    surface_blit: SurfaceBlitResources,
}

impl SharedRenderResources {
    /// Create the shared pipeline + atlas texture. `format` is the
    /// surface texture format (e.g. `Bgra8UnormSrgb`). `dual_source` selects
    /// the ClearType (dual-source) shader+blend when the device supports
    /// `Features::DUAL_SOURCE_BLENDING`, else the grayscale fallback.
    #[must_use]
    #[allow(clippy::too_many_lines)]
    pub fn new(
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
        atlas: &GlyphAtlas,
        dual_source: bool,
    ) -> Self {
        let mode = blend_mode_for(dual_source);
        let shader_source = match mode {
            BlendMode::DualSource => include_str!("cell_dual_source.wgsl"),
            BlendMode::Grayscale => include_str!("cell.wgsl"),
        };
        let shader_module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("cell_shader"),
            source: wgpu::ShaderSource::Wgsl(shader_source.into()),
        });

        let atlas_texture = make_atlas_texture(device, atlas);
        let atlas_view = atlas_texture.create_view(&wgpu::TextureViewDescriptor::default());
        let surface_blit = make_surface_blit_resources(device, format);

        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("cell_bind_group_layout"),
            entries: &[
                // binding 0: uniforms
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                // binding 1: atlas texture
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
            ],
        });

        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("cell_pipeline_layout"),
            bind_group_layouts: &[Some(&bind_group_layout)],
            immediate_size: 0,
        });

        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("cell_pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader_module,
                entry_point: Some("vs_main"),
                buffers: &[Some(Quad::vertex_buffer_layout())],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            },
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleStrip,
                strip_index_format: None,
                front_face: wgpu::FrontFace::Ccw,
                cull_mode: None,
                unclipped_depth: false,
                polygon_mode: wgpu::PolygonMode::Fill,
                conservative: false,
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader_module,
                entry_point: Some("fs_main"),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(match mode {
                        // Dual-source: dest*(1 - weights) + color, where the PS
                        // emits color (premultiplied fg) as src0 and the
                        // per-channel coverage as src1. This is the ClearType
                        // lerp against whatever background is already drawn.
                        BlendMode::DualSource => wgpu::BlendState {
                            color: wgpu::BlendComponent {
                                src_factor: wgpu::BlendFactor::One,
                                dst_factor: wgpu::BlendFactor::OneMinusSrc1,
                                operation: wgpu::BlendOperation::Add,
                            },
                            alpha: wgpu::BlendComponent {
                                src_factor: wgpu::BlendFactor::One,
                                dst_factor: wgpu::BlendFactor::OneMinusSrc1,
                                operation: wgpu::BlendOperation::Add,
                            },
                        },
                        BlendMode::Grayscale => wgpu::BlendState::ALPHA_BLENDING,
                    }),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            }),
            multiview_mask: None,
            cache: None,
        });

        Self {
            pipeline,
            bind_group_layout,
            atlas_texture,
            atlas_view,
            surface_blit,
        }
    }

    /// Access the atlas texture (for direct writes from the shader widget).
    #[must_use]
    pub fn atlas_texture(&self) -> &wgpu::Texture {
        &self.atlas_texture
    }

    /// Upload the full atlas pixel data to the GPU texture. The atlas
    /// already maintains its row stride at the wgpu 256-byte alignment,
    /// so we hand its bytes off verbatim.
    pub fn upload_atlas(&self, queue: &wgpu::Queue, atlas: &GlyphAtlas) {
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &self.atlas_texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            atlas.pixels(),
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(atlas.bytes_per_row()),
                rows_per_image: Some(atlas.height_px()),
            },
            wgpu::Extent3d {
                width: atlas.width_px(),
                height: atlas.height_px(),
                depth_or_array_layers: 1,
            },
        );
    }

    /// Recreate the atlas texture and view (e.g. after atlas resize).
    /// Per-widget bind groups still reference the old view — call
    /// [`PerWidgetGpuState::rebuild_bind_group`] on each one after this.
    pub fn recreate_atlas(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        atlas: &GlyphAtlas,
    ) {
        self.atlas_texture = make_atlas_texture(device, atlas);
        self.atlas_view = self
            .atlas_texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        self.upload_atlas(queue, atlas);
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum TerminalScreenKind {
    Primary,
    Alternate,
}

/// One parser-observed movement of terminal contents. A negative delta moves
/// contents toward row zero (the ordinary line-feed scroll direction).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct TerminalScrollDamageEvent {
    pub revision: u64,
    pub screen: TerminalScreenKind,
    pub top: u32,
    pub bottom_exclusive: u32,
    pub delta_rows: i32,
}

/// Non-consuming view of the parser's bounded scroll-damage journal.
#[derive(Copy, Clone, Debug)]
pub struct TerminalScrollDamageSnapshot<'a> {
    pub revision: u64,
    /// Revisions older than this value crossed a barrier or fell out of the
    /// bounded journal and therefore cannot be replayed safely.
    pub valid_after: u64,
    pub events: &'a [TerminalScrollDamageEvent],
}

/// Viewport context needed to decide whether journal events describe the
/// pixels represented by this primitive.
#[derive(Copy, Clone, Debug)]
pub struct TerminalScrollDamageFrame<'a> {
    pub snapshot: TerminalScrollDamageSnapshot<'a>,
    pub active_screen: TerminalScreenKind,
    pub viewport_at_live_bottom: bool,
    pub visible_rows: u32,
}

/// Per-frame input for a retained terminal surface.
pub struct TerminalSurfaceFrame<'a> {
    pub instances: &'a [Quad],
    pub uniforms: Uniforms,
    /// Widget width/height in physical pixels. They may be fractional because
    /// iced preserves fractional DPI-scaled bounds; the backing texture uses
    /// the corresponding ceil-rounded integer extent.
    pub physical_size: [f32; 2],
    /// Unscaled physical cell height used by quad positions. Canonical-grid
    /// rendering applies `uniforms.gamma_params[1]` in the vertex shader.
    pub cell_height: u32,
    pub background: [f32; 4],
    /// Changes only when atlas pixels may have been replaced in-place (reset or
    /// fresh atlas), not for ordinary additive glyph inserts.
    pub atlas_epoch: u64,
    pub scroll_damage: TerminalScrollDamageFrame<'a>,
}

#[derive(Copy, Clone, Debug, PartialEq)]
struct SurfaceRenderKey {
    physical_size: [f32; 2],
    cell_size: [f32; 2],
    gamma_params: [f32; 2],
    gamma_ratios: [f32; 4],
    cell_height: u32,
    background: [f32; 4],
    atlas_epoch: u64,
}

struct RetainedTerminalSurface {
    _texture: wgpu::Texture,
    view: wgpu::TextureView,
    ratio_buffer: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
    pixel_size: [u32; 2],
    physical_size: [f32; 2],
    render_key: Option<SurfaceRenderKey>,
    /// Physical texture row containing logical terminal row zero.
    row_origin: u32,
    /// Complete logical rows participating in the ring. Pixels below this
    /// height are padding and remain identity-mapped.
    ring_rows: u32,
    ring_height: u32,
    /// False while an update is waiting to be encoded. Keeping this separate
    /// from the CPU render key prevents a culled primitive from treating an
    /// update that never reached iced's frame encoder as resident GPU pixels.
    valid: AtomicBool,
}

impl RetainedTerminalSurface {
    fn new(
        device: &wgpu::Device,
        shared: &SharedRenderResources,
        pixel_size: [u32; 2],
        physical_size: [f32; 2],
    ) -> Self {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("terminal_retained_surface"),
            size: wgpu::Extent3d {
                width: pixel_size[0],
                height: pixel_size[1],
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: shared.surface_blit.format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let ratio = surface_mapping(physical_size, pixel_size, 0, 0);
        let ratio_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("terminal_surface_ratio"),
            contents: bytemuck::cast_slice(&ratio),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("terminal_surface_blit_bind_group"),
            layout: &shared.surface_blit.bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::Sampler(&shared.surface_blit.sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: ratio_buffer.as_entire_binding(),
                },
            ],
        });
        Self {
            _texture: texture,
            view,
            ratio_buffer,
            bind_group,
            pixel_size,
            physical_size,
            render_key: None,
            row_origin: 0,
            ring_rows: 0,
            ring_height: 0,
            valid: AtomicBool::new(false),
        }
    }

    fn update_mapping(
        &mut self,
        queue: &wgpu::Queue,
        physical_size: [f32; 2],
        row_origin: u32,
        ring_rows: u32,
        ring_height: u32,
    ) {
        if self.physical_size.map(f32::to_bits) == physical_size.map(f32::to_bits)
            && self.row_origin == row_origin
            && self.ring_rows == ring_rows
            && self.ring_height == ring_height
        {
            return;
        }
        self.physical_size = physical_size;
        self.row_origin = row_origin;
        self.ring_rows = ring_rows;
        self.ring_height = ring_height;
        let row_height = ring_height.checked_div(ring_rows).unwrap_or(0);
        let ratio = surface_mapping(
            physical_size,
            self.pixel_size,
            row_origin.saturating_mul(row_height),
            ring_height,
        );
        queue.write_buffer(&self.ratio_buffer, 0, bytemuck::cast_slice(&ratio));
    }
}

fn surface_mapping(
    physical_size: [f32; 2],
    pixel_size: [u32; 2],
    origin_pixels: u32,
    ring_height: u32,
) -> [f32; 4] {
    #[allow(clippy::cast_precision_loss)]
    let ratio_x = physical_size[0] / pixel_size[0] as f32;
    #[allow(clippy::cast_precision_loss)]
    let ratio_y = physical_size[1] / pixel_size[1] as f32;
    #[allow(clippy::cast_precision_loss)]
    let origin_pixels = origin_pixels as f32;
    #[allow(clippy::cast_precision_loss)]
    let ring_height = ring_height as f32;
    [ratio_x, ratio_y, origin_pixels, ring_height]
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn surface_pixel_size(physical_size: [f32; 2]) -> [u32; 2] {
    [
        physical_size[0].ceil().max(1.0) as u32,
        physical_size[1].ceil().max(1.0) as u32,
    ]
}

const MIN_CONTENT_SCALE: f32 = 0.0001;

fn retained_surface_eligible(
    background: [f32; 4],
    physical_size: [f32; 2],
    pixel_size: [u32; 2],
    max_texture_dimension: u32,
) -> bool {
    background[3] >= 1.0
        && physical_size[0].is_finite()
        && physical_size[0] > 0.0
        && physical_size[1].is_finite()
        && physical_size[1] > 0.0
        && pixel_size[0] <= max_texture_dimension
        && pixel_size[1] <= max_texture_dimension
}

fn quad_row_range(
    quad: &Quad,
    row_count: usize,
    cell_height: u32,
) -> Option<std::ops::Range<usize>> {
    if row_count == 0 || cell_height == 0 || quad.size[1] == 0 {
        return None;
    }
    let top = i64::from(quad.position[1]);
    let bottom = top + i64::from(quad.size[1]);
    let cell_height = i64::from(cell_height);
    #[allow(clippy::cast_possible_wrap)]
    let viewport_bottom = row_count as i64 * cell_height;
    if bottom <= 0 || top >= viewport_bottom {
        return None;
    }
    let first = top.max(0) / cell_height;
    let last = (bottom.min(viewport_bottom) - 1) / cell_height;
    let first = usize::try_from(first).ok()?;
    let last = usize::try_from(last).ok()?.checked_add(1)?;
    Some(first..last)
}

fn snapshot_rows(instances: &[Quad], row_count: usize, cell_height: u32) -> Vec<Vec<Quad>> {
    let mut rows = vec![Vec::new(); row_count];
    for quad in instances {
        if let Some(range) = quad_row_range(quad, row_count, cell_height) {
            for row in &mut rows[range] {
                row.push(*quad);
            }
        }
    }
    rows
}

fn changed_rows(previous: &[Vec<Quad>], next: &[Vec<Quad>]) -> Vec<bool> {
    let row_count = previous.len().max(next.len());
    (0..row_count)
        .map(|row| previous.get(row) != next.get(row))
        .collect()
}

/// True when every row that contains terminal paint in either frame changed.
///
/// Blank padding below a terminal grid must not hide a full-grid scroll. A
/// one-line prompt is intentionally considered full damage too: the original
/// sparse path is cheaper than maintaining and blitting a pane-sized texture
/// for that frame.
fn all_rendered_rows_dirty(
    previous: &[Vec<Quad>],
    next: &[Vec<Quad>],
    dirty_rows: &[bool],
) -> bool {
    let mut saw_rendered_row = false;
    for (row, dirty) in dirty_rows.iter().enumerate() {
        let rendered = previous.get(row).is_some_and(|quads| !quads.is_empty())
            || next.get(row).is_some_and(|quads| !quads.is_empty());
        if rendered {
            saw_rendered_row = true;
            if !dirty {
                return false;
            }
        }
    }
    saw_rendered_row
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum RowDamageKind {
    Unchanged,
    Partial,
    Full,
}

fn classify_row_damage(previous: &[Vec<Quad>], next: &[Vec<Quad>]) -> (RowDamageKind, Vec<bool>) {
    let dirty_rows = changed_rows(previous, next);
    let kind = if dirty_rows.iter().all(|dirty| !dirty) {
        RowDamageKind::Unchanged
    } else if all_rendered_rows_dirty(previous, next, &dirty_rows) {
        RowDamageKind::Full
    } else {
        RowDamageKind::Partial
    };
    (kind, dirty_rows)
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
struct ScrollHint {
    delta_rows: i32,
}

fn scroll_hint(
    damage: TerminalScrollDamageFrame<'_>,
    previous_revision: Option<u64>,
) -> Option<ScrollHint> {
    let previous_revision = previous_revision?;
    let snapshot = damage.snapshot;
    if snapshot.revision <= previous_revision
        || previous_revision < snapshot.valid_after
        || !damage.viewport_at_live_bottom
        || damage.visible_rows == 0
    {
        return None;
    }

    let mut delta_rows = 0_i32;
    let mut direction = 0_i32;
    let mut saw_event = false;
    for event in snapshot
        .events
        .iter()
        .filter(|event| event.revision > previous_revision)
    {
        let incompatible_region = event.screen != damage.active_screen
            || event.top != 0
            || event.bottom_exclusive != damage.visible_rows;
        if event.revision > snapshot.revision || event.delta_rows == 0 || incompatible_region {
            return None;
        }
        let event_direction = event.delta_rows.signum();
        if direction != 0 && direction != event_direction {
            return None;
        }
        direction = event_direction;
        delta_rows = delta_rows.checked_add(event.delta_rows)?;
        saw_event = true;
    }
    (saw_event && delta_rows != 0).then_some(ScrollHint { delta_rows })
}

fn translated_row_matches(previous: &[Quad], next: &[Quad], delta_pixels: i32) -> bool {
    previous.len() == next.len()
        && previous.iter().zip(next).all(|(before, after)| {
            let Some(y) = before.position[1].checked_add(delta_pixels) else {
                return false;
            };
            let mut translated = *before;
            translated.position[1] = y;
            translated == *after
        })
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ScrollRowPlan {
    delta: i32,
    dirty: Vec<bool>,
    reused: usize,
    reused_painted: usize,
}

fn plan_scroll_rows(
    previous: &[Vec<Quad>],
    next: &[Vec<Quad>],
    row_count: usize,
    cell_height: u32,
    delta_rows: i32,
) -> Option<ScrollRowPlan> {
    if row_count == 0 || previous.len() < row_count || next.len() < row_count || delta_rows == 0 {
        return None;
    }
    let magnitude = usize::try_from(delta_rows.unsigned_abs()).ok()?;
    if magnitude >= row_count {
        return None;
    }
    let delta_pixels_i64 = i64::from(delta_rows) * i64::from(cell_height);
    let delta_pixels = i32::try_from(delta_pixels_i64).ok()?;
    let mut dirty_rows = vec![true; row_count];
    let mut reused_rows = 0;
    let mut reused_painted_rows = 0;

    for destination in 0..row_count {
        let source = if delta_rows < 0 {
            destination.checked_add(magnitude)
        } else {
            destination.checked_sub(magnitude)
        };
        let Some(source) = source.filter(|source| *source < row_count) else {
            continue;
        };
        if translated_row_matches(&previous[source], &next[destination], delta_pixels) {
            dirty_rows[destination] = false;
            reused_rows += 1;
            if !previous[source].is_empty() || !next[destination].is_empty() {
                reused_painted_rows += 1;
            }
        }
    }

    Some(ScrollRowPlan {
        delta: delta_rows,
        dirty: dirty_rows,
        reused: reused_rows,
        reused_painted: reused_painted_rows,
    })
}

fn ring_row(row_origin: u32, logical_row: u32, row_count: u32) -> Option<u32> {
    (row_count != 0).then(|| (row_origin + logical_row) % row_count)
}

fn advanced_ring_origin(row_origin: u32, delta_rows: i32, row_count: u32) -> Option<u32> {
    if row_count == 0 {
        return None;
    }
    let row_count = i64::from(row_count);
    let origin = (i64::from(row_origin) - i64::from(delta_rows)).rem_euclid(row_count);
    u32::try_from(origin).ok()
}

fn has_paint_below_grid(instances: &[Quad], ring_height: u32) -> bool {
    let ring_height = i64::from(ring_height);
    instances
        .iter()
        .any(|quad| i64::from(quad.position[1]) + i64::from(quad.size[1]) > ring_height)
}

fn rows_have_paint_below_grid(rows: &[Vec<Quad>], ring_height: u32) -> bool {
    let ring_height = i64::from(ring_height);
    rows.iter()
        .flatten()
        .any(|quad| i64::from(quad.position[1]) + i64::from(quad.size[1]) > ring_height)
}

fn complete_grid_fits_surface(ring_height: u32, pixel_height: u32, physical_height: f32) -> bool {
    #[allow(clippy::cast_precision_loss)] // texture dimensions are far below f32 integer limits
    let ring_height_f32 = ring_height as f32;
    ring_height <= pixel_height && ring_height_f32 <= physical_height
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum ScrollRetentionMode {
    Disabled,
    Auto,
    Force,
}

fn scroll_retention_mode() -> ScrollRetentionMode {
    static MODE: OnceLock<ScrollRetentionMode> = OnceLock::new();
    *MODE.get_or_init(
        || match std::env::var("MUXDOCK_SCROLL_RETAINED").as_deref() {
            Ok("0") => ScrollRetentionMode::Disabled,
            Ok("1") => ScrollRetentionMode::Force,
            Ok(_) | Err(_) => ScrollRetentionMode::Auto,
        },
    )
}

const HIGH_COST_SCROLL_SURFACE_PIXELS: u64 = 4_000_000;

fn scroll_policy_allows(
    mode: ScrollRetentionMode,
    pixel_size: [u32; 2],
    previous: &[Vec<Quad>],
    next: &[Vec<Quad>],
    row_count: usize,
    plan: &ScrollRowPlan,
) -> bool {
    match mode {
        ScrollRetentionMode::Disabled => false,
        ScrollRetentionMode::Force => true,
        ScrollRetentionMode::Auto => {
            let physical_pixels = u64::from(pixel_size[0]) * u64::from(pixel_size[1]);
            let painted_rows = (0..row_count)
                .filter(|row| !previous[*row].is_empty() || !next[*row].is_empty())
                .count();
            physical_pixels >= HIGH_COST_SCROLL_SURFACE_PIXELS
                && painted_rows.saturating_mul(2) >= row_count
                && plan.reused_painted.saturating_mul(4) >= painted_rows.saturating_mul(3)
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum SurfaceCacheState {
    Missing,
    Ready,
    InvalidatedByFullDamage,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum SurfaceAction {
    Keep,
    UpdatePartial,
    UpdateScroll,
    RebuildFull,
    DrawDirectKeepAllocation,
}

struct SurfaceStats {
    started_at: Instant,
    frames: u64,
    ineligible: u64,
    keep: u64,
    partial: u64,
    scroll: u64,
    rebuild: u64,
    direct: u64,
    physical_pixels: u64,
    instances: u64,
    dirty_rows: u64,
    reused_scroll_rows: u64,
    redrawn_scroll_rows: u64,
}

impl SurfaceStats {
    fn new() -> Self {
        Self {
            started_at: Instant::now(),
            frames: 0,
            ineligible: 0,
            keep: 0,
            partial: 0,
            scroll: 0,
            rebuild: 0,
            direct: 0,
            physical_pixels: 0,
            instances: 0,
            dirty_rows: 0,
            reused_scroll_rows: 0,
            redrawn_scroll_rows: 0,
        }
    }
}

fn record_surface_stats(
    action: Option<SurfaceAction>,
    pixel_size: [u32; 2],
    instance_count: usize,
    dirty_row_count: usize,
    reused_scroll_rows: usize,
) {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    static STATS: OnceLock<Mutex<SurfaceStats>> = OnceLock::new();

    if !*ENABLED.get_or_init(|| std::env::var_os("MUXDOCK_RENDER_STATS").is_some()) {
        return;
    }

    let Ok(mut stats) = STATS.get_or_init(|| Mutex::new(SurfaceStats::new())).lock() else {
        return;
    };
    stats.frames += 1;
    match action {
        None => stats.ineligible += 1,
        Some(SurfaceAction::Keep) => stats.keep += 1,
        Some(SurfaceAction::UpdatePartial) => stats.partial += 1,
        Some(SurfaceAction::UpdateScroll) => stats.scroll += 1,
        Some(SurfaceAction::RebuildFull) => stats.rebuild += 1,
        Some(SurfaceAction::DrawDirectKeepAllocation) => stats.direct += 1,
    }
    stats.physical_pixels += u64::from(pixel_size[0]) * u64::from(pixel_size[1]);
    stats.instances += u64::try_from(instance_count).unwrap_or(u64::MAX);
    stats.dirty_rows += u64::try_from(dirty_row_count).unwrap_or(u64::MAX);
    stats.reused_scroll_rows += u64::try_from(reused_scroll_rows).unwrap_or(u64::MAX);
    if action == Some(SurfaceAction::UpdateScroll) {
        stats.redrawn_scroll_rows += u64::try_from(dirty_row_count).unwrap_or(u64::MAX);
    }

    let elapsed = stats.started_at.elapsed();
    if elapsed >= Duration::from_secs(1) {
        let seconds = elapsed.as_secs_f64();
        eprintln!(
            "MUXDOCK_RENDER_STATS surfaces frames={:.1}/s ineligible={} keep={} partial={} scroll={} rebuild={} direct={} physical_mpix={:.1}/s instances={} dirty_rows={} scroll_reused_rows={} scroll_redrawn_rows={}",
            f64::from(u32::try_from(stats.frames).unwrap_or(u32::MAX)) / seconds,
            stats.ineligible,
            stats.keep,
            stats.partial,
            stats.scroll,
            stats.rebuild,
            stats.direct,
            f64::from(u32::try_from(stats.physical_pixels).unwrap_or(u32::MAX))
                / 1_000_000.0
                / seconds,
            stats.instances,
            stats.dirty_rows,
            stats.reused_scroll_rows,
            stats.redrawn_scroll_rows,
        );
        *stats = SurfaceStats::new();
    }
}

const fn choose_surface_action(cache: SurfaceCacheState, damage: RowDamageKind) -> SurfaceAction {
    match (cache, damage) {
        (SurfaceCacheState::Ready, RowDamageKind::Unchanged) => SurfaceAction::Keep,
        (SurfaceCacheState::Ready, RowDamageKind::Partial) => SurfaceAction::UpdatePartial,
        (
            SurfaceCacheState::Ready | SurfaceCacheState::InvalidatedByFullDamage,
            RowDamageKind::Full,
        ) => SurfaceAction::DrawDirectKeepAllocation,
        (SurfaceCacheState::InvalidatedByFullDamage, RowDamageKind::Unchanged) => {
            SurfaceAction::DrawDirectKeepAllocation
        }
        (
            SurfaceCacheState::Missing | SurfaceCacheState::InvalidatedByFullDamage,
            RowDamageKind::Partial,
        )
        | (SurfaceCacheState::Missing, RowDamageKind::Unchanged | RowDamageKind::Full) => {
            SurfaceAction::RebuildFull
        }
    }
}

const fn scroll_retention_can_improve(damage: RowDamageKind) -> bool {
    !matches!(damage, RowDamageKind::Unchanged)
}

fn retained_instances(
    instances: &[Quad],
    source_size: [u32; 2],
    background: [f32; 4],
) -> Vec<Quad> {
    let mut retained = Vec::with_capacity(instances.len() + 1);
    retained.push(Quad {
        position: [0, 0],
        size: source_size,
        texcoord: [0, 0],
        color: background,
        flags_kind: [0, ShadingType::Background as u32],
    });
    retained.extend_from_slice(instances);
    retained
}

fn dirty_row_scissors(
    dirty_rows: &[bool],
    cell_height: u32,
    content_scale: f32,
    pixel_height: u32,
) -> Vec<[u32; 2]> {
    let mut scissors = Vec::new();
    let mut row = 0;
    while row < dirty_rows.len() {
        if !dirty_rows[row] {
            row += 1;
            continue;
        }
        let start = row;
        while row < dirty_rows.len() && dirty_rows[row] {
            row += 1;
        }
        let Ok(start_row) = u32::try_from(start) else {
            break;
        };
        let Ok(end_row) = u32::try_from(row) else {
            break;
        };
        let source_top = start_row.saturating_mul(cell_height);
        let source_bottom = end_row.saturating_mul(cell_height);
        let physical_top = f64::from(source_top) * f64::from(content_scale);
        let physical_bottom = f64::from(source_bottom) * f64::from(content_scale);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let top = physical_top.floor().max(0.0) as u32;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let bottom = (physical_bottom.ceil().max(0.0) as u32).min(pixel_height);
        if bottom > top {
            scissors.push([top, bottom - top]);
        }
    }
    scissors
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SurfaceRowDraw {
    scissor_top: u32,
    scissor_height: u32,
    instances: std::ops::Range<u32>,
}

fn ring_row_draws(
    rows: &[Vec<Quad>],
    dirty_rows: &[bool],
    row_origin: u32,
    row_count: u32,
    cell_height: u32,
    source_width: u32,
    background: [f32; 4],
) -> Option<(Vec<Quad>, Vec<SurfaceRowDraw>)> {
    if row_count == 0
        || rows.len() < usize::try_from(row_count).ok()?
        || dirty_rows.len() < usize::try_from(row_count).ok()?
    {
        return None;
    }
    let mut instances = Vec::new();
    let mut draws = Vec::new();
    for logical_row in 0..row_count {
        if !dirty_rows[usize::try_from(logical_row).ok()?] {
            continue;
        }
        let physical_row = ring_row(row_origin, logical_row, row_count)?;
        let physical_top = physical_row.checked_mul(cell_height)?;
        let logical_top = logical_row.checked_mul(cell_height)?;
        let translation = i64::from(physical_top) - i64::from(logical_top);
        let translation = i32::try_from(translation).ok()?;
        let start = u32::try_from(instances.len()).ok()?;
        instances.push(Quad {
            position: [0, i32::try_from(physical_top).ok()?],
            size: [source_width, cell_height],
            texcoord: [0, 0],
            color: background,
            flags_kind: [0, ShadingType::Background as u32],
        });
        for quad in &rows[usize::try_from(logical_row).ok()?] {
            let mut translated = *quad;
            translated.position[1] = translated.position[1].checked_add(translation)?;
            instances.push(translated);
        }
        let end = u32::try_from(instances.len()).ok()?;
        draws.push(SurfaceRowDraw {
            scissor_top: physical_top,
            scissor_height: cell_height,
            instances: start..end,
        });
    }
    Some((instances, draws))
}

/// Per-widget GPU state: one retained terminal surface plus the uniform and
/// ordered-frame instance buffers used to update it.
///
/// The bind group binds this widget's uniform buffer and the shared
/// atlas view, so it must be rebuilt whenever the atlas view changes.
pub struct PerWidgetGpuState {
    uniform_buffer: wgpu::Buffer,
    last_uniforms: Option<Uniforms>,
    instance_buffer: Option<wgpu::Buffer>,
    /// Capacity of `instance_buffer` in number of `Quad`s. Used to
    /// reuse the buffer across frames when the instance count fits.
    instance_buffer_capacity: u32,
    instance_count: u32,
    /// CPU mirror of the bytes currently resident in `instance_buffer`.
    /// Retaining it lets a no-op iced redraw avoid a full queue upload and lets
    /// a localized terminal update upload only its changed contiguous range.
    last_instances: Vec<Quad>,
    bind_group: wgpu::BindGroup,
    surface: Option<RetainedTerminalSurface>,
    last_frame_rows: Vec<Vec<Quad>>,
    last_frame_render_key: Option<SurfaceRenderKey>,
    surface_invalidated_by_full_damage: bool,
    prepared_path: PreparedRenderPath,
    pending_surface_update: Option<PendingSurfaceUpdate>,
    last_scroll_revision: Option<u64>,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum PreparedRenderPath {
    Direct,
    Retained,
}

struct PendingSurfaceUpdate {
    dirty_rows: Vec<bool>,
    full_redraw: bool,
    physical_size: [f32; 2],
    cell_height: u32,
    content_scale: f32,
    background: [f32; 4],
    row_draws: Vec<SurfaceRowDraw>,
}

/// Return the part of `next` to copy over the GPU buffer holding `previous`.
///
/// Equal-length frames preserve both common ends; when the length
/// changes, only the common prefix stays at the same instance offsets.
#[must_use]
pub fn changed_instance_range(previous: &[Quad], next: &[Quad]) -> Option<std::ops::Range<usize>> {
    let prefix = previous
        .iter()
        .zip(next)
        .take_while(|(before, after)| before == after)
        .count();
    if previous.len() == next.len() {
        if prefix == next.len() {
            return None;
        }
        let suffix = previous[prefix..]
            .iter()
            .rev()
            .zip(next[prefix..].iter().rev())
            .take_while(|(before, after)| before == after)
            .count();
        Some(prefix..next.len() - suffix)
    } else {
        Some(prefix..next.len())
    }
}

impl PerWidgetGpuState {
    /// Create per-widget state. The initial uniforms are placeholders;
    /// `prepare()` overwrites them on the first frame.
    #[must_use]
    pub fn new(device: &wgpu::Device, shared: &SharedRenderResources, atlas: &GlyphAtlas) -> Self {
        let uniform_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("cell_uniforms"),
            contents: bytemuck::bytes_of(&initial_uniforms(atlas)),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });
        let bind_group = make_bind_group(device, shared, &uniform_buffer);
        Self {
            uniform_buffer,
            last_uniforms: None,
            instance_buffer: None,
            instance_buffer_capacity: 0,
            instance_count: 0,
            last_instances: Vec::new(),
            bind_group,
            surface: None,
            last_frame_rows: Vec::new(),
            last_frame_render_key: None,
            surface_invalidated_by_full_damage: false,
            prepared_path: PreparedRenderPath::Direct,
            pending_surface_update: None,
            last_scroll_revision: None,
        }
    }

    /// Rebuild the bind group against the current shared atlas view —
    /// must be called after [`SharedRenderResources::recreate_atlas`].
    pub fn rebuild_bind_group(&mut self, device: &wgpu::Device, shared: &SharedRenderResources) {
        self.bind_group = make_bind_group(device, shared, &self.uniform_buffer);
    }

    /// Synchronize the retained instance buffer with new cell data. Reuse the
    /// existing wgpu buffer while its capacity is enough; unchanged frames do
    /// not touch the queue, and equal-length localized changes upload only the
    /// differing middle range. Reallocate only when the instance count grows
    /// past capacity. This bounds both copy traffic and in-flight allocations.
    pub fn update_instances(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        instances: &[Quad],
    ) {
        if instances.is_empty() {
            self.instance_count = 0;
            self.last_instances.clear();
            return;
        }
        #[allow(clippy::cast_possible_truncation)] // terminal grid won't exceed u32::MAX cells
        let count = instances.len() as u32;

        let instances_changed = if let Some(ref buf) = self.instance_buffer
            && count <= self.instance_buffer_capacity
        {
            let changed = changed_instance_range(&self.last_instances, instances);
            let instances_changed = changed.is_some();
            if let Some(changed) = changed
                && !changed.is_empty()
            {
                #[allow(clippy::cast_possible_truncation)]
                let byte_offset = u64::from(changed.start as u32) * size_of::<Quad>() as u64;
                queue.write_buffer(buf, byte_offset, bytemuck::cast_slice(&instances[changed]));
            }
            instances_changed
        } else {
            // Grow with headroom so we don't reallocate on every cell-count tick.
            let new_capacity = count.max(self.instance_buffer_capacity * 2).max(256);
            let new_capacity_bytes = u64::from(new_capacity) * size_of::<Quad>() as u64;
            let buf = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("cell_instances"),
                size: new_capacity_bytes,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            queue.write_buffer(&buf, 0, bytemuck::cast_slice(instances));
            self.instance_buffer = Some(buf);
            self.instance_buffer_capacity = new_capacity;
            true
        };
        self.instance_count = count;
        if instances_changed {
            self.last_instances.clear();
            self.last_instances.extend_from_slice(instances);
        }
    }

    /// Write uniform values only when viewport/render geometry changed.
    pub fn update_uniforms(&mut self, queue: &wgpu::Queue, uniforms: &Uniforms) {
        if self.last_uniforms == Some(*uniforms) {
            return;
        }
        queue.write_buffer(&self.uniform_buffer, 0, bytemuck::bytes_of(uniforms));
        self.last_uniforms = Some(*uniforms);
    }

    /// Encode the surface update prepared by [`Self::update_retained_surface`]
    /// into iced's frame command encoder.
    ///
    /// This deliberately does not submit the queue. The caller composites the
    /// updated texture into the same encoder afterwards, preserving GPU order
    /// without an extra GL/ANGLE flush per dirty terminal widget.
    pub fn encode_pending_retained_surface_update(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        shared: &SharedRenderResources,
    ) {
        let Some(update) = self.pending_surface_update.as_ref() else {
            return;
        };
        let Some(surface) = self.surface.as_ref() else {
            return;
        };
        let pixel_size = surface.pixel_size;
        {
            let load = if update.full_redraw {
                wgpu::LoadOp::Clear(wgpu::Color {
                    r: f64::from(update.background[0]),
                    g: f64::from(update.background[1]),
                    b: f64::from(update.background[2]),
                    a: f64::from(update.background[3]),
                })
            } else {
                wgpu::LoadOp::Load
            };
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("terminal_retained_surface_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &surface.view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_viewport(
                0.0,
                0.0,
                update.physical_size[0],
                update.physical_size[1],
                0.0,
                1.0,
            );
            if update.full_redraw {
                pass.set_scissor_rect(0, 0, pixel_size[0], pixel_size[1]);
                self.render(shared, &mut pass);
            } else if !update.row_draws.is_empty() {
                for draw in &update.row_draws {
                    let height = draw
                        .scissor_height
                        .min(pixel_size[1].saturating_sub(draw.scissor_top));
                    if height == 0 {
                        continue;
                    }
                    pass.set_scissor_rect(0, draw.scissor_top, pixel_size[0], height);
                    self.render_instance_range(shared, &mut pass, draw.instances.clone());
                }
            } else {
                for [top, height] in dirty_row_scissors(
                    &update.dirty_rows,
                    update.cell_height,
                    update.content_scale,
                    pixel_size[1],
                ) {
                    pass.set_scissor_rect(0, top, pixel_size[0], height);
                    self.render(shared, &mut pass);
                }
            }
        }
        surface.valid.store(true, Ordering::Release);
    }

    /// Update only changed terminal rows in an opaque per-widget texture.
    ///
    /// The full quad list is still compared on the CPU so cursor, selection,
    /// IME and glyph-overhang changes are captured exactly. The GPU scissor for
    /// each damaged band replays a base underlay plus the complete ordered quad
    /// list, so cross-row ink cannot escape into or reorder a cached neighbour.
    /// Unchanged rows remain resident. This keeps visible TUI animations at
    /// native rate without re-running the cell fragment shader over the grid.
    #[allow(clippy::too_many_lines)] // state transition and GPU buffer sync stay atomic
    pub fn update_retained_surface(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        shared: &SharedRenderResources,
        frame: &TerminalSurfaceFrame<'_>,
    ) {
        self.pending_surface_update = None;
        let scroll_hint = scroll_hint(frame.scroll_damage, self.last_scroll_revision);
        // Consume the journal even when this frame is ineligible or the cache
        // is missing. Old events must never be replayed against newer pixels.
        self.last_scroll_revision = Some(frame.scroll_damage.snapshot.revision);
        let pixel_size = surface_pixel_size(frame.physical_size);
        if !retained_surface_eligible(
            frame.background,
            frame.physical_size,
            pixel_size,
            device.limits().max_texture_dimension_2d,
        ) {
            // A translucent terminal depends on the already-rendered iced
            // background and therefore cannot be cached as an independent
            // opaque surface. Oversized widgets likewise stay on the original
            // direct path instead of risking a texture-allocation failure.
            self.surface = None;
            self.last_frame_rows.clear();
            self.last_frame_render_key = None;
            self.surface_invalidated_by_full_damage = false;
            self.prepared_path = PreparedRenderPath::Direct;
            self.update_uniforms(queue, &frame.uniforms);
            self.update_instances(device, queue, frame.instances);
            record_surface_stats(None, pixel_size, frame.instances.len(), 0, 0);
            return;
        }

        let content_scale = frame.uniforms.gamma_params[1].max(MIN_CONTENT_SCALE);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let source_size = [
            (frame.physical_size[0] / content_scale).ceil().max(1.0) as u32,
            (frame.physical_size[1] / content_scale).ceil().max(1.0) as u32,
        ];
        let cell_height = frame.cell_height.max(1);
        #[allow(clippy::cast_possible_truncation)]
        let row_count = source_size[1].div_ceil(cell_height) as usize;
        let next_rows = snapshot_rows(frame.instances, row_count, cell_height);
        let render_key = SurfaceRenderKey {
            physical_size: frame.physical_size,
            cell_size: frame.uniforms.cell_size,
            gamma_params: frame.uniforms.gamma_params,
            gamma_ratios: frame.uniforms.gamma_ratios,
            cell_height,
            background: frame.background,
            atlas_epoch: frame.atlas_epoch,
        };

        if self
            .surface
            .as_ref()
            .is_some_and(|surface| surface.pixel_size != pixel_size)
        {
            self.surface = None;
            self.surface_invalidated_by_full_damage = false;
        }

        let (damage, dirty_rows) = classify_row_damage(&self.last_frame_rows, &next_rows);
        let cache = match self.surface.as_ref() {
            Some(surface)
                if surface.valid.load(Ordering::Acquire)
                    && surface.render_key == Some(render_key) =>
            {
                SurfaceCacheState::Ready
            }
            _ if self.surface_invalidated_by_full_damage
                && self.last_frame_render_key == Some(render_key) =>
            {
                SurfaceCacheState::InvalidatedByFullDamage
            }
            Some(_) | None => SurfaceCacheState::Missing,
        };
        let visible_rows = usize::try_from(frame.scroll_damage.visible_rows).ok();
        let ring_height = frame.scroll_damage.visible_rows.checked_mul(cell_height);
        let scroll_plan = match (
            cache,
            scroll_hint,
            visible_rows,
            ring_height,
            self.surface.as_ref(),
        ) {
            (
                SurfaceCacheState::Ready,
                Some(hint),
                Some(visible_rows),
                Some(ring_height),
                Some(surface),
            ) if content_scale.to_bits() == 1.0_f32.to_bits()
                && scroll_retention_can_improve(damage)
                && visible_rows > 0
                && visible_rows <= row_count
                && complete_grid_fits_surface(
                    ring_height,
                    pixel_size[1],
                    frame.physical_size[1],
                )
                && surface.ring_rows == frame.scroll_damage.visible_rows
                && surface.ring_height == ring_height
                && !has_paint_below_grid(frame.instances, ring_height)
                && !rows_have_paint_below_grid(&self.last_frame_rows, ring_height) =>
            {
                plan_scroll_rows(
                    &self.last_frame_rows,
                    &next_rows,
                    visible_rows,
                    cell_height,
                    hint.delta_rows,
                )
                .filter(|plan| {
                    scroll_policy_allows(
                        scroll_retention_mode(),
                        pixel_size,
                        &self.last_frame_rows,
                        &next_rows,
                        visible_rows,
                        plan,
                    )
                })
            }
            _ => None,
        };
        let prepared_scroll = scroll_plan.as_ref().and_then(|plan| {
            let surface = self.surface.as_ref()?;
            let row_count = surface.ring_rows;
            let new_origin = advanced_ring_origin(surface.row_origin, plan.delta, row_count)?;
            let (instances, row_draws) = ring_row_draws(
                &next_rows,
                &plan.dirty,
                new_origin,
                row_count,
                cell_height,
                source_size[0],
                frame.background,
            )?;
            Some((
                new_origin,
                row_count,
                surface.ring_height,
                instances,
                row_draws,
            ))
        });
        let action = if prepared_scroll.is_some() {
            SurfaceAction::UpdateScroll
        } else {
            choose_surface_action(cache, damage)
        };
        let active_scroll_plan = prepared_scroll.as_ref().and(scroll_plan.as_ref());
        let action_dirty_rows = active_scroll_plan.map_or_else(
            || dirty_rows.iter().filter(|dirty| **dirty).count(),
            |plan| plan.dirty.iter().filter(|dirty| **dirty).count(),
        );
        record_surface_stats(
            Some(action),
            pixel_size,
            frame.instances.len(),
            action_dirty_rows,
            active_scroll_plan.map_or(0, |plan| plan.reused),
        );

        match action {
            SurfaceAction::Keep => {
                self.prepared_path = PreparedRenderPath::Retained;
                self.update_uniforms(queue, &frame.uniforms);
            }
            SurfaceAction::UpdateScroll => {
                let Some((new_origin, ring_rows, ring_height, instances, row_draws)) =
                    prepared_scroll
                else {
                    unreachable!("UpdateScroll requires a prepared row-ring update");
                };
                if let Some(surface) = self.surface.as_mut() {
                    surface.update_mapping(
                        queue,
                        frame.physical_size,
                        new_origin,
                        ring_rows,
                        ring_height,
                    );
                    surface.render_key = Some(render_key);
                    surface.valid.store(false, Ordering::Release);
                }
                self.update_uniforms(queue, &frame.uniforms);
                self.update_instances(device, queue, &instances);
                self.prepared_path = PreparedRenderPath::Retained;
                self.pending_surface_update = Some(PendingSurfaceUpdate {
                    dirty_rows: Vec::new(),
                    full_redraw: false,
                    physical_size: frame.physical_size,
                    cell_height,
                    content_scale,
                    background: frame.background,
                    row_draws,
                });
                self.surface_invalidated_by_full_damage = false;
            }
            SurfaceAction::DrawDirectKeepAllocation => {
                // A full-grid scroll is cheaper through the original sparse
                // main-pass draw than through an offscreen redraw plus a
                // pane-sized blit. Keep the same-size allocation invalid so a
                // later localized frame can rebuild it without making ANGLE
                // repeatedly create and destroy a pane-sized texture.
                if let Some(surface) = self.surface.as_ref() {
                    surface.valid.store(false, Ordering::Release);
                }
                self.surface_invalidated_by_full_damage = true;
                self.prepared_path = PreparedRenderPath::Direct;
                self.update_uniforms(queue, &frame.uniforms);
                self.update_instances(device, queue, frame.instances);
            }
            SurfaceAction::UpdatePartial => {
                let ring_state = self.surface.as_ref().and_then(|surface| {
                    (surface.row_origin != 0).then_some((
                        surface.row_origin,
                        surface.ring_rows,
                        surface.ring_height,
                    ))
                });
                if let Some((row_origin, ring_rows, ring_height)) = ring_state {
                    let visible_rows = usize::try_from(ring_rows).ok();
                    let prepared = visible_rows
                        .filter(|visible_rows| {
                            content_scale.to_bits() == 1.0_f32.to_bits()
                                && *visible_rows <= dirty_rows.len()
                                && dirty_rows[*visible_rows..].iter().all(|dirty| !dirty)
                                && !has_paint_below_grid(frame.instances, ring_height)
                        })
                        .and_then(|_| {
                            ring_row_draws(
                                &next_rows,
                                &dirty_rows,
                                row_origin,
                                ring_rows,
                                cell_height,
                                source_size[0],
                                frame.background,
                            )
                        });
                    if let Some((instances, row_draws)) = prepared {
                        self.update_uniforms(queue, &frame.uniforms);
                        self.update_instances(device, queue, &instances);
                        if let Some(surface) = self.surface.as_mut() {
                            surface.render_key = Some(render_key);
                            surface.valid.store(false, Ordering::Release);
                        }
                        self.prepared_path = PreparedRenderPath::Retained;
                        self.pending_surface_update = Some(PendingSurfaceUpdate {
                            dirty_rows: Vec::new(),
                            full_redraw: false,
                            physical_size: frame.physical_size,
                            cell_height,
                            content_scale,
                            background: frame.background,
                            row_draws,
                        });
                        self.surface_invalidated_by_full_damage = false;
                    } else {
                        if let Some(surface) = self.surface.as_ref() {
                            surface.valid.store(false, Ordering::Release);
                        }
                        self.surface_invalidated_by_full_damage = true;
                        self.prepared_path = PreparedRenderPath::Direct;
                        self.update_uniforms(queue, &frame.uniforms);
                        self.update_instances(device, queue, frame.instances);
                    }
                } else {
                    self.update_uniforms(queue, &frame.uniforms);
                    let instances =
                        retained_instances(frame.instances, source_size, frame.background);
                    self.update_instances(device, queue, &instances);
                    if let Some(surface) = self.surface.as_mut() {
                        surface.render_key = Some(render_key);
                        surface.valid.store(false, Ordering::Release);
                    }
                    self.prepared_path = PreparedRenderPath::Retained;
                    self.pending_surface_update = Some(PendingSurfaceUpdate {
                        dirty_rows,
                        full_redraw: false,
                        physical_size: frame.physical_size,
                        cell_height,
                        content_scale,
                        background: frame.background,
                        row_draws: Vec::new(),
                    });
                    self.surface_invalidated_by_full_damage = false;
                }
            }
            SurfaceAction::RebuildFull => {
                if self.surface.is_none() {
                    self.surface = Some(RetainedTerminalSurface::new(
                        device,
                        shared,
                        pixel_size,
                        frame.physical_size,
                    ));
                }

                self.update_uniforms(queue, &frame.uniforms);
                // The render pass clears the complete target to the base
                // colour; a second pane-sized background quad is wasted.
                self.update_instances(device, queue, frame.instances);

                if let Some(surface) = self.surface.as_mut() {
                    let native_ring = ring_height
                        .filter(|ring_height| {
                            content_scale.to_bits() == 1.0_f32.to_bits()
                                && complete_grid_fits_surface(
                                    *ring_height,
                                    pixel_size[1],
                                    frame.physical_size[1],
                                )
                                && !has_paint_below_grid(frame.instances, *ring_height)
                        })
                        .map_or((0, 0), |ring_height| {
                            (frame.scroll_damage.visible_rows, ring_height)
                        });
                    surface.update_mapping(
                        queue,
                        frame.physical_size,
                        0,
                        native_ring.0,
                        native_ring.1,
                    );
                    surface.render_key = Some(render_key);
                    surface.valid.store(false, Ordering::Release);
                }
                self.prepared_path = PreparedRenderPath::Retained;
                self.pending_surface_update = Some(PendingSurfaceUpdate {
                    dirty_rows: vec![true; row_count],
                    full_redraw: true,
                    physical_size: frame.physical_size,
                    cell_height,
                    content_scale,
                    background: frame.background,
                    row_draws: Vec::new(),
                });
                self.surface_invalidated_by_full_damage = false;
            }
        }
        self.last_frame_rows = next_rows;
        self.last_frame_render_key = Some(render_key);
    }

    /// Whether this frame needs iced's complex-render path so the retained
    /// surface update and its target blit share one command encoder.
    #[must_use]
    pub fn has_pending_retained_surface_update(&self) -> bool {
        self.pending_surface_update.is_some()
    }

    /// Cancel any atlas-dependent direct/pending work and keep drawing only a
    /// retained texture whose commands have already been encoded. This is the
    /// fail-closed path when a primitive's atlas coordinates were invalidated
    /// after it was built by another pane growing or resetting the shared
    /// atlas.
    ///
    /// Returns `false` when no proven-complete retained texture exists; the
    /// caller must then drop this widget state rather than sample a replacement
    /// atlas through stale instance buffers.
    pub fn hold_last_complete_retained_surface(&mut self) -> bool {
        self.pending_surface_update = None;
        let complete = self
            .surface
            .as_ref()
            .is_some_and(|surface| surface.valid.load(Ordering::Acquire));
        if complete {
            self.surface_invalidated_by_full_damage = false;
            self.prepared_path = PreparedRenderPath::Retained;
        }
        complete
    }

    /// Drop only the pane-sized cache while retaining the small reusable
    /// uniform/instance buffers for a tab that may become visible again.
    pub fn release_retained_surface(&mut self) {
        self.surface = None;
        self.pending_surface_update = None;
        self.surface_invalidated_by_full_damage = false;
        self.prepared_path = PreparedRenderPath::Direct;
    }

    /// Draw the path selected during prepare into iced's current render pass.
    pub fn render_prepared(&self, shared: &SharedRenderResources, pass: &mut wgpu::RenderPass<'_>) {
        match self.prepared_path {
            PreparedRenderPath::Direct => self.render(shared, pass),
            PreparedRenderPath::Retained => self.render_retained_surface(shared, pass),
        }
    }

    /// Composite the retained opaque terminal texture into iced's current
    /// primitive viewport with one nearest-sampled fullscreen triangle pair.
    pub fn render_retained_surface(
        &self,
        shared: &SharedRenderResources,
        pass: &mut wgpu::RenderPass<'_>,
    ) {
        let Some(surface) = self.surface.as_ref() else {
            self.render(shared, pass);
            return;
        };
        pass.set_pipeline(&shared.surface_blit.pipeline);
        pass.set_bind_group(0, &surface.bind_group, &[]);
        pass.draw(0..6, 0..1);
    }

    /// Record draw commands into the given render pass.
    pub fn render(&self, shared: &SharedRenderResources, pass: &mut wgpu::RenderPass<'_>) {
        if self.instance_count == 0 {
            return;
        }
        if let Some(ref buf) = self.instance_buffer {
            pass.set_pipeline(&shared.pipeline);
            pass.set_bind_group(0, &self.bind_group, &[]);
            pass.set_vertex_buffer(0, buf.slice(..));
            pass.draw(0..4, 0..self.instance_count);
        }
    }

    fn render_instance_range(
        &self,
        shared: &SharedRenderResources,
        pass: &mut wgpu::RenderPass<'_>,
        instances: std::ops::Range<u32>,
    ) {
        if instances.is_empty() {
            return;
        }
        if let Some(ref buf) = self.instance_buffer {
            pass.set_pipeline(&shared.pipeline);
            pass.set_bind_group(0, &self.bind_group, &[]);
            pass.set_vertex_buffer(0, buf.slice(..));
            pass.draw(0..4, instances);
        }
    }
}

fn make_bind_group(
    device: &wgpu::Device,
    shared: &SharedRenderResources,
    uniform_buffer: &wgpu::Buffer,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("cell_bind_group"),
        layout: &shared.bind_group_layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform_buffer.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::TextureView(&shared.atlas_view),
            },
        ],
    })
}

#[cfg(test)]
mod quad_tests {
    #![allow(clippy::panic, clippy::expect_used)] // test helpers carry detail in their panics
    use super::*;

    #[test]
    fn blend_mode_follows_capability_flag() {
        assert_eq!(blend_mode_for(true), BlendMode::DualSource);
        assert_eq!(blend_mode_for(false), BlendMode::Grayscale);
    }

    #[test]
    fn atlas_texture_uses_angle_portable_rgba_format() {
        assert_eq!(GLYPH_ATLAS_TEXTURE_FORMAT, wgpu::TextureFormat::Rgba8Unorm);
    }

    fn quad_at(x: i32) -> Quad {
        Quad {
            position: [x, 0],
            size: [8, 16],
            texcoord: [0, 0],
            color: [1.0; 4],
            flags_kind: [0, ShadingType::Glyph as u32],
        }
    }

    fn quad_in_row(x: i32, row: i32) -> Quad {
        let mut quad = quad_at(x);
        quad.position[1] = row * 16;
        quad
    }

    #[test]
    fn unchanged_instances_need_no_gpu_upload() {
        let previous = [quad_at(0), quad_at(8)];
        assert_eq!(changed_instance_range(&previous, &previous), None);
    }

    #[test]
    fn same_length_update_uploads_only_the_changed_middle() {
        let previous = [quad_at(0), quad_at(8), quad_at(16), quad_at(24)];
        let next = [quad_at(0), quad_at(9), quad_at(17), quad_at(24)];
        assert_eq!(changed_instance_range(&previous, &next), Some(1..3));
    }

    #[test]
    fn length_change_keeps_only_the_common_prefix() {
        let previous = [quad_at(0), quad_at(8), quad_at(16)];
        let inserted = [quad_at(0), quad_at(4), quad_at(8), quad_at(16)];
        let shortened = [quad_at(0), quad_at(16)];
        let prefix_only = [quad_at(0), quad_at(8)];

        assert_eq!(changed_instance_range(&previous, &inserted), Some(1..4));
        assert_eq!(changed_instance_range(&previous, &shortened), Some(1..2));
        assert_eq!(changed_instance_range(&previous, &prefix_only), Some(2..2));
    }

    #[test]
    fn row_snapshot_includes_glyph_overhang_on_each_touched_row() {
        let mut overhang = quad_at(0);
        overhang.position[1] = 14;
        overhang.size[1] = 5;
        let rows = snapshot_rows(&[overhang], 3, 16);
        assert_eq!(rows[0], vec![overhang]);
        assert_eq!(rows[1], vec![overhang]);
        assert!(rows[2].is_empty());
    }

    #[test]
    fn retained_instances_keep_base_underlay_before_global_paint_order() {
        let mut row0 = quad_at(0);
        let mut row1 = quad_at(8);
        let mut row2 = quad_at(16);
        row0.position[1] = 0;
        row1.position[1] = 16;
        row2.position[1] = 32;
        let retained = retained_instances(&[row0, row1, row2], [80, 48], [0.1, 0.2, 0.3, 1.0]);

        assert_eq!(retained.len(), 4);
        assert_eq!(retained[0].position, [0, 0]);
        assert_eq!(retained[0].size, [80, 48]);
        assert_eq!(retained[0].flags_kind[1], ShadingType::Background as u32);
        assert_eq!(&retained[1..], &[row0, row1, row2]);
    }

    #[test]
    fn removing_the_last_quad_marks_a_scissored_underlay_replay() {
        let mut removed = quad_at(0);
        removed.position[1] = 16;
        let previous = snapshot_rows(&[removed], 3, 16);
        let next = snapshot_rows(&[], 3, 16);
        let dirty = changed_rows(&previous, &next);
        assert_eq!(dirty, vec![false, true, false]);

        assert_eq!(dirty_row_scissors(&dirty, 16, 1.0, 48), vec![[16, 16]]);
        let retained = retained_instances(&[], [80, 48], [0.0, 0.0, 0.0, 1.0]);
        assert_eq!(retained.len(), 1);
        assert_eq!(retained[0].size, [80, 48]);
    }

    #[test]
    fn full_row_damage_ignores_unchanged_blank_padding() {
        let before_top = quad_at(0);
        let mut before_bottom = quad_at(8);
        before_bottom.position[1] = 16;
        let mut after_top = before_top;
        let mut after_bottom = before_bottom;
        after_top.color[0] = 0.5;
        after_bottom.color[0] = 0.5;

        let previous = vec![vec![before_top], vec![before_bottom], Vec::new()];
        let next = vec![vec![after_top], vec![after_bottom], Vec::new()];
        let (kind, dirty_rows) = classify_row_damage(&previous, &next);

        assert_eq!(kind, RowDamageKind::Full);
        assert_eq!(dirty_rows, vec![true, true, false]);
    }

    #[test]
    fn an_unchanged_rendered_row_keeps_damage_partial() {
        let stable = quad_at(0);
        let mut changed_before = quad_at(8);
        changed_before.position[1] = 16;
        let mut changed_after = changed_before;
        changed_after.color[0] = 0.5;

        let previous = vec![vec![stable], vec![changed_before]];
        let next = vec![vec![stable], vec![changed_after]];
        let (kind, dirty_rows) = classify_row_damage(&previous, &next);

        assert_eq!(kind, RowDamageKind::Partial);
        assert_eq!(dirty_rows, vec![false, true]);
    }

    #[test]
    fn translated_row_match_recognizes_an_upward_scroll() {
        let previous = vec![
            vec![quad_in_row(0, 0)],
            vec![quad_in_row(8, 1)],
            vec![quad_in_row(16, 2)],
        ];
        let next = vec![
            vec![quad_in_row(8, 0)],
            vec![quad_in_row(16, 1)],
            vec![quad_in_row(24, 2)],
        ];

        let plan = plan_scroll_rows(&previous, &next, 3, 16, -1).expect("valid scroll");
        assert_eq!(plan.dirty, vec![false, false, true]);
        assert_eq!(plan.reused, 2);
        assert_eq!(plan.reused_painted, 2);
    }

    #[test]
    fn translated_row_mismatch_redraws_changed_overlay() {
        let previous = vec![
            vec![quad_in_row(0, 0)],
            vec![quad_in_row(8, 1)],
            vec![quad_in_row(16, 2)],
        ];
        let mut next = vec![
            vec![quad_in_row(8, 0)],
            vec![quad_in_row(16, 1)],
            vec![quad_in_row(24, 2)],
        ];
        next[1][0].color[0] = 0.5;

        let plan = plan_scroll_rows(&previous, &next, 3, 16, -1).expect("valid scroll");
        assert_eq!(plan.dirty, vec![false, true, true]);
        assert_eq!(plan.reused, 1);
    }

    #[test]
    fn translated_row_match_supports_downward_scroll() {
        let previous = vec![
            vec![quad_in_row(0, 0)],
            vec![quad_in_row(8, 1)],
            vec![quad_in_row(16, 2)],
        ];
        let next = vec![
            vec![quad_in_row(24, 0)],
            vec![quad_in_row(0, 1)],
            vec![quad_in_row(8, 2)],
        ];

        let plan = plan_scroll_rows(&previous, &next, 3, 16, 1).expect("valid scroll");
        assert_eq!(plan.dirty, vec![true, false, false]);
        assert_eq!(plan.reused, 2);
    }

    #[test]
    fn scroll_hint_requires_fresh_compatible_full_grid_events() {
        let events = [TerminalScrollDamageEvent {
            revision: 7,
            screen: TerminalScreenKind::Primary,
            top: 0,
            bottom_exclusive: 40,
            delta_rows: -1,
        }];
        let frame = TerminalScrollDamageFrame {
            snapshot: TerminalScrollDamageSnapshot {
                revision: 7,
                valid_after: 5,
                events: &events,
            },
            active_screen: TerminalScreenKind::Primary,
            viewport_at_live_bottom: true,
            visible_rows: 40,
        };

        assert_eq!(
            scroll_hint(frame, Some(6)),
            Some(ScrollHint { delta_rows: -1 })
        );
        assert_eq!(scroll_hint(frame, None), None);
        assert_eq!(scroll_hint(frame, Some(4)), None);

        let scrolled_back = TerminalScrollDamageFrame {
            viewport_at_live_bottom: false,
            ..frame
        };
        assert_eq!(scroll_hint(scrolled_back, Some(6)), None);
    }

    #[test]
    fn conflicting_scroll_events_fall_back() {
        let events = [
            TerminalScrollDamageEvent {
                revision: 7,
                screen: TerminalScreenKind::Primary,
                top: 0,
                bottom_exclusive: 40,
                delta_rows: -1,
            },
            TerminalScrollDamageEvent {
                revision: 8,
                screen: TerminalScreenKind::Primary,
                top: 0,
                bottom_exclusive: 40,
                delta_rows: 1,
            },
        ];
        let frame = TerminalScrollDamageFrame {
            snapshot: TerminalScrollDamageSnapshot {
                revision: 8,
                valid_after: 6,
                events: &events,
            },
            active_screen: TerminalScreenKind::Primary,
            viewport_at_live_bottom: true,
            visible_rows: 40,
        };
        assert_eq!(scroll_hint(frame, Some(6)), None);
    }

    #[test]
    fn compatible_scroll_events_coalesce_and_oversized_delta_falls_back() {
        let events = [
            TerminalScrollDamageEvent {
                revision: 7,
                screen: TerminalScreenKind::Primary,
                top: 0,
                bottom_exclusive: 4,
                delta_rows: -1,
            },
            TerminalScrollDamageEvent {
                revision: 8,
                screen: TerminalScreenKind::Primary,
                top: 0,
                bottom_exclusive: 4,
                delta_rows: -2,
            },
        ];
        let frame = TerminalScrollDamageFrame {
            snapshot: TerminalScrollDamageSnapshot {
                revision: 8,
                valid_after: 6,
                events: &events,
            },
            active_screen: TerminalScreenKind::Primary,
            viewport_at_live_bottom: true,
            visible_rows: 4,
        };
        assert_eq!(
            scroll_hint(frame, Some(6)),
            Some(ScrollHint { delta_rows: -3 })
        );

        let rows = vec![vec![quad_in_row(0, 0)]; 4];
        assert!(plan_scroll_rows(&rows, &rows, 4, 16, -4).is_none());
    }

    #[test]
    fn ring_origin_and_logical_mapping_wrap_without_copying() {
        assert_eq!(advanced_ring_origin(0, -1, 4), Some(1));
        assert_eq!(advanced_ring_origin(0, 1, 4), Some(3));
        assert_eq!(ring_row(3, 0, 4), Some(3));
        assert_eq!(ring_row(3, 1, 4), Some(0));
        assert_eq!(ring_row(0, 0, 0), None);
    }

    #[test]
    fn ring_row_draw_keeps_underlay_first_and_translates_to_wrapped_slot() {
        let rows = vec![
            vec![quad_in_row(0, 0)],
            vec![quad_in_row(8, 1)],
            vec![quad_in_row(16, 2)],
        ];
        let (instances, draws) = ring_row_draws(
            &rows,
            &[false, true, false],
            2,
            3,
            16,
            80,
            [0.1, 0.2, 0.3, 1.0],
        )
        .expect("valid row draw");

        assert_eq!(draws.len(), 1);
        assert_eq!(draws[0].scissor_top, 0);
        assert_eq!(draws[0].instances, 0..2);
        assert_eq!(instances[0].position, [0, 0]);
        assert_eq!(instances[0].flags_kind[1], ShadingType::Background as u32);
        assert_eq!(instances[1].position, [8, 0]);
    }

    #[test]
    fn paint_crossing_complete_grid_padding_disables_ring_reuse() {
        let mut crossing = quad_in_row(0, 2);
        crossing.size[1] = 17;
        assert!(has_paint_below_grid(&[crossing], 48));
        crossing.size[1] = 16;
        assert!(!has_paint_below_grid(&[crossing], 48));
    }

    #[test]
    fn complete_grid_must_fit_the_real_viewport_not_only_ceil_padding() {
        assert!(complete_grid_fits_surface(100, 101, 100.25));
        assert!(!complete_grid_fits_surface(101, 101, 100.25));
    }

    #[test]
    fn adaptive_scroll_policy_requires_large_dense_reuse_but_force_does_not() {
        let previous = vec![vec![quad_in_row(0, 0)]; 4];
        let next = previous.clone();
        let plan = ScrollRowPlan {
            delta: -1,
            dirty: vec![false, false, false, true],
            reused: 3,
            reused_painted: 3,
        };
        assert!(scroll_policy_allows(
            ScrollRetentionMode::Auto,
            [3840, 2160],
            &previous,
            &next,
            4,
            &plan,
        ));
        assert!(!scroll_policy_allows(
            ScrollRetentionMode::Auto,
            [1920, 1080],
            &previous,
            &next,
            4,
            &plan,
        ));
        assert!(scroll_policy_allows(
            ScrollRetentionMode::Force,
            [1, 1],
            &previous,
            &next,
            4,
            &plan,
        ));
        assert!(!scroll_policy_allows(
            ScrollRetentionMode::Disabled,
            [3840, 2160],
            &previous,
            &next,
            4,
            &plan,
        ));
    }

    #[test]
    fn full_damage_keeps_the_allocation_while_the_state_machine_stays_direct() {
        assert_eq!(
            choose_surface_action(SurfaceCacheState::Ready, RowDamageKind::Full),
            SurfaceAction::DrawDirectKeepAllocation
        );
        assert_eq!(
            choose_surface_action(
                SurfaceCacheState::InvalidatedByFullDamage,
                RowDamageKind::Unchanged
            ),
            SurfaceAction::DrawDirectKeepAllocation
        );
        assert_eq!(
            choose_surface_action(
                SurfaceCacheState::InvalidatedByFullDamage,
                RowDamageKind::Full
            ),
            SurfaceAction::DrawDirectKeepAllocation
        );
    }

    #[test]
    fn unchanged_surface_keeps_without_a_scroll_update() {
        assert!(!scroll_retention_can_improve(RowDamageKind::Unchanged));
        assert!(scroll_retention_can_improve(RowDamageKind::Partial));
        assert!(scroll_retention_can_improve(RowDamageKind::Full));
        assert_eq!(
            choose_surface_action(SurfaceCacheState::Ready, RowDamageKind::Unchanged),
            SurfaceAction::Keep
        );
    }

    #[test]
    fn invalidated_surface_rebuilds_only_after_damage_localizes() {
        assert_eq!(
            choose_surface_action(
                SurfaceCacheState::InvalidatedByFullDamage,
                RowDamageKind::Partial
            ),
            SurfaceAction::RebuildFull
        );
        assert_eq!(
            choose_surface_action(SurfaceCacheState::Missing, RowDamageKind::Unchanged),
            SurfaceAction::RebuildFull
        );
    }

    #[test]
    fn retained_surface_rounds_texture_up_and_limits_blit_uvs() {
        let physical = [100.25, 50.5];
        let pixels = surface_pixel_size(physical);
        assert_eq!(pixels, [101, 51]);
        let ratio = surface_mapping(physical, pixels, 0, 0);
        assert!(ratio[0] < 1.0 && ratio[1] < 1.0);
        assert_eq!(ratio[2..], [0.0, 0.0]);
        let ring = surface_mapping(physical, pixels, 32, 48);
        assert_eq!(ring[2..], [32.0, 48.0]);
    }

    #[test]
    fn retained_surface_requires_opaque_supported_extent() {
        assert!(retained_surface_eligible(
            [0.0, 0.0, 0.0, 1.0],
            [3840.0, 2160.0],
            [3840, 2160],
            8192
        ));
        assert!(!retained_surface_eligible(
            [0.0, 0.0, 0.0, 0.8],
            [3840.0, 2160.0],
            [3840, 2160],
            8192
        ));
        assert!(!retained_surface_eligible(
            [0.0, 0.0, 0.0, 1.0],
            [9000.0, 2160.0],
            [9000, 2160],
            8192
        ));
        assert!(!retained_surface_eligible(
            [0.0, 0.0, 0.0, 1.0],
            [0.0, 2160.0],
            [1, 2160],
            8192
        ));
    }

    #[test]
    fn dirty_row_scissors_merge_bands_and_scale_conservatively() {
        assert_eq!(
            dirty_row_scissors(&[false, true, true, false, true], 16, 0.75, 60),
            vec![[12, 24], [48, 12]]
        );
    }

    /// Parse + validate both WGSL shaders with naga (the same front-end the
    /// wgpu 27 runtime uses), so a shader syntax/validation error — including
    /// the feature-gated `@blend_src` / `enable dual_source_blending;` in the
    /// dual-source variant — fails `cargo test` instead of only at GPU device
    /// init, where there is no coverage in this headless environment.
    fn validate_wgsl(src: &str, label: &str) {
        let module = naga::front::wgsl::parse_str(src)
            .unwrap_or_else(|e| panic!("{label}: WGSL parse failed:\n{}", e.emit_to_string(src)));
        let mut validator = naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::DUAL_SOURCE_BLENDING,
        );
        validator
            .validate(&module)
            .unwrap_or_else(|e| panic!("{label}: WGSL validation failed: {e:?}"));
    }

    #[test]
    fn cell_shader_wgsl_is_valid() {
        validate_wgsl(include_str!("cell.wgsl"), "cell.wgsl");
    }

    #[test]
    fn cell_dual_source_wgsl_is_valid() {
        validate_wgsl(
            include_str!("cell_dual_source.wgsl"),
            "cell_dual_source.wgsl",
        );
    }

    #[test]
    fn terminal_surface_blit_wgsl_is_valid() {
        validate_wgsl(include_str!("terminal_blit.wgsl"), "terminal_blit.wgsl");
    }

    #[test]
    fn terminal_surface_blit_rotates_only_complete_grid_pixels() {
        let shader = include_str!("terminal_blit.wgsl");
        assert!(shader.contains("origin_pixels > 0u && texel.y < ring_height"));
        assert!(shader.contains("shifted -= ring_height"));
        assert!(!shader.contains("% ring_height"));
        assert!(shader.contains("textureLoad(surface_texture"));
    }

    #[test]
    fn cell_shaders_do_not_discard_inside_switch_cases() {
        for (label, shader) in [
            ("grayscale", include_str!("cell.wgsl")),
            ("dual-source", include_str!("cell_dual_source.wgsl")),
        ] {
            assert!(
                !shader.contains("discard;"),
                "{label} shader uses discard, which ANGLE translates into an FXC-invalid switch fall-through"
            );
        }
    }

    #[test]
    fn both_blend_paths_use_one_native_sample_and_filter_scaled_glyphs() {
        for (label, shader) in [
            ("grayscale", include_str!("cell.wgsl")),
            ("dual-source", include_str!("cell_dual_source.wgsl")),
        ] {
            assert!(
                shader.contains("fn sample_glyph_coverage("),
                "{label} shader lost scaled-glyph filtering"
            );
            assert!(
                shader.contains("if (uniforms.gamma_params.y == 1.0)"),
                "{label} shader lost the native-scale single-sample fast path"
            );
            assert!(
                shader.contains("return textureLoad(atlas_texture, origin + texel, 0).bgr;"),
                "{label} native-scale path must perform exactly one coverage load"
            );
            assert!(
                shader.contains("let source = local_uv * vec2<f32>(size) - vec2<f32>(0.5);"),
                "{label} shader no longer maps destination pixel centres to source texels"
            );
            assert!(
                shader.contains("let p11 = clamp("),
                "{label} shader must clamp every bilinear tap to the glyph rectangle"
            );
            assert!(
                shader.contains("let cov = sample_glyph_coverage("),
                "{label} glyph branch bypasses filtered coverage"
            );
        }
    }

    #[test]
    fn both_blend_paths_restore_rgb_from_bgra_atlas_bytes() {
        for (label, shader) in [
            ("grayscale", include_str!("cell.wgsl")),
            ("dual-source", include_str!("cell_dual_source.wgsl")),
        ] {
            assert_eq!(
                shader.matches("textureLoad(atlas_texture").count(),
                shader.matches(", 0).bgr").count(),
                "{label} shader must swizzle every RGBA texture load back from the CPU atlas's BGRA byte order"
            );
        }
    }

    #[test]
    fn per_instance_color_is_flat_interpolated() {
        for (label, shader) in [
            ("grayscale", include_str!("cell.wgsl")),
            ("dual-source", include_str!("cell_dual_source.wgsl")),
        ] {
            assert!(
                shader.contains("@location(2) @interpolate(flat) color: vec4<f32>"),
                "{label} shader interpolates a per-instance foreground"
            );
        }
    }

    #[test]
    fn dual_source_skips_gamma_for_exact_coverage_endpoints() {
        let shader = include_str!("cell_dual_source.wgsl");
        let empty = shader
            .find("if (cov_max == 0.0)")
            .expect("missing transparent-coverage fast path");
        let solid = shader
            .find("if (cov_min == 1.0)")
            .expect("missing solid-coverage fast path");
        let gamma = shader
            .find("let enhanced_contrast = uniforms.gamma_params.x;")
            .expect("missing DirectWrite gamma path");

        assert!(
            empty < gamma,
            "transparent fast path must precede gamma math"
        );
        assert!(solid < gamma, "solid fast path must precede gamma math");
    }

    /// Guard the documented sync hazard between the two shader variants: they
    /// must share identical `SHADING_*` / `FLAG_*` constants and identical
    /// `Uniforms` / `VertexInput` / `VertexOutput` declarations (WGSL has no
    /// include, so the dual-source variant duplicates them). Drift here is a
    /// silent rendering bug — the variants would disagree on the uniform buffer
    /// layout, instance layout, or flag meaning.
    #[test]
    fn shader_variants_share_constants_and_vertex_layout() {
        let gray = include_str!("cell.wgsl");
        let dual = include_str!("cell_dual_source.wgsl");

        // Every `const SHADING_*`/`FLAG_* = ...;` line must appear verbatim in both.
        for line in gray.lines().map(str::trim) {
            if line.starts_with("const SHADING_") || line.starts_with("const FLAG_") {
                assert!(
                    dual.lines().any(|l| l.trim() == line),
                    "cell_dual_source.wgsl is missing constant from cell.wgsl: {line:?}"
                );
            }
        }

        // The VertexInput and VertexOutput struct bodies must match between the
        // two shaders (location bindings + field order define the instance ABI).
        // Line comments are stripped first — they're per-file prose, not ABI.
        let extract = |src: &str, name: &str| -> String {
            let start = src
                .find(&format!("struct {name} {{"))
                .unwrap_or_else(|| panic!("{name} not found"));
            let end = src[start..]
                .find('}')
                .map(|e| start + e + 1)
                .expect("unterminated struct");
            src[start..end]
                .lines()
                .map(|l| l.split("//").next().unwrap_or(l)) // drop trailing comment
                .flat_map(str::split_whitespace)
                .collect::<Vec<_>>()
                .join(" ")
        };
        assert_eq!(
            extract(gray, "VertexInput"),
            extract(dual, "VertexInput"),
            "VertexInput differs between cell.wgsl and cell_dual_source.wgsl"
        );
        assert_eq!(
            extract(gray, "VertexOutput"),
            extract(dual, "VertexOutput"),
            "VertexOutput differs between cell.wgsl and cell_dual_source.wgsl"
        );
        // The Uniforms struct is a shared uniform-buffer ABI: both variants bind
        // the same buffer, so the field order/types must match byte-for-byte
        // (and match the #[repr(C)] Rust `Uniforms`).
        assert_eq!(
            extract(gray, "Uniforms"),
            extract(dual, "Uniforms"),
            "Uniforms differs between cell.wgsl and cell_dual_source.wgsl"
        );
    }

    #[test]
    fn shading_type_discriminants_are_stable() {
        // These values are mirrored as constants in cell.wgsl; changing them
        // is a shader-desync bug. Pin them.
        assert_eq!(ShadingType::Background as u32, 0);
        assert_eq!(ShadingType::Glyph as u32, 1);
        assert_eq!(ShadingType::Cursor as u32, 2);
        assert_eq!(ShadingType::Underline as u32, 3);
        assert_eq!(ShadingType::LinkUnderline as u32, 4);
    }

    #[test]
    fn quad_is_pod_and_sized() {
        // bytemuck cast must round-trip; layout must be tight (pixel geometry).
        let q = Quad {
            position: [-3, 12],
            size: [10, 24],
            texcoord: [40, 80],
            color: [0.1, 0.2, 0.3, 1.0],
            flags_kind: [0, ShadingType::Glyph as u32],
        };
        let bytes = bytemuck::bytes_of(&q);
        assert_eq!(size_of::<Quad>(), 48);
        let back: Quad = *bytemuck::from_bytes(bytes);
        assert_eq!(back.position, [-3, 12]);
        assert_eq!(back.size, [10, 24]);
        assert_eq!(back.texcoord, [40, 80]);
        assert_eq!(back.flags_kind[1], ShadingType::Glyph as u32);
    }
}
