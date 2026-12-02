// Cell shader — layered terminal rendering (Phase 2 of N15).
// Each instance is one quad: background, glyph, cursor, or underline,
// selected by shading_type (mirrors ShadingType in cell_shader.rs).
// Quads carry signed physical-pixel geometry so glyph ink may overhang
// the cell box; the vertex stage maps pixels straight to NDC.
//
// This is the GRAYSCALE variant (single fragment output, ALPHA_BLENDING),
// used when the GPU lacks Features::DUAL_SOURCE_BLENDING. Its SIBLING
// `cell_dual_source.wgsl` duplicates the vertex stage, the VertexInput/Output
// layouts, and the SHADING_*/FLAG_* constants verbatim — keep the two in
// lockstep: any change to those shared parts (or the cursor/underline
// thresholds) must be mirrored there. Only the fragment output type and the
// glyph/solid branches differ between the two.

struct Uniforms {
    viewport_size: vec2<f32>,  // physical pixels
    cell_size: vec2<f32>,      // physical pixels (unused by VS now; kept for layout/debug)
    atlas_size: vec2<f32>,     // atlas texels (unused; reserved)
    gamma_params: vec2<f32>,   // [enhanced_contrast, content_scale]
    gamma_ratios: vec4<f32>,   // DWrite alpha-correction ratios — ClearType only (unused here)
}
@group(0) @binding(0) var<uniform> uniforms: Uniforms;
@group(0) @binding(1) var atlas_texture: texture_2d<f32>;

// color carries the resolved colour for each shading type. Glyphs blend against
// the framebuffer's already-painted background, so no secondary colour crosses
// the instance or vertex boundary.
struct VertexInput {
    @builtin(vertex_index) vertex_index: u32,
    @location(0) position: vec2<i32>,   // top-left, physical px (signed: overhang)
    @location(1) size: vec2<u32>,       // extent, physical px
    @location(2) texcoord: vec2<u32>,   // atlas top-left texel
    @location(3) color: vec4<f32>,
    @location(4) flags_kind: vec2<u32>, // x = flags, y = shading_type
}

struct VertexOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) local_uv: vec2<f32>,                       // 0..1 across the quad
    @location(1) @interpolate(flat) atlas_origin_px: vec2<u32>,
    @location(2) @interpolate(flat) color: vec4<f32>,
    @location(3) @interpolate(flat) size: vec2<u32>,
    @location(4) @interpolate(flat) flags: u32,
    @location(5) @interpolate(flat) shading_type: u32,
}

const SHADING_BACKGROUND: u32 = 0u;
const SHADING_GLYPH: u32 = 1u;
const SHADING_CURSOR: u32 = 2u;
const SHADING_UNDERLINE: u32 = 3u;
const SHADING_LINK_UNDERLINE: u32 = 4u;

// flags bits (cursor shape + preedit) — unchanged meanings from pre-N15.
const FLAG_NO_GLYPH: u32 = 1u;
const FLAG_CURSOR_BLOCK: u32 = 2u;
const FLAG_CURSOR_UNDER: u32 = 4u;
const FLAG_CURSOR_BAR: u32 = 8u;
const FLAG_CURSOR_MASK: u32 = 14u;
const FLAG_PREEDIT: u32 = 16u;

// Sample inside one glyph's atlas rectangle. Native-scale terminals use one
// exact texel load; a scaled Live Share render blends neighbouring coverage
// texels rather than dropping/repeating strokes.
fn sample_glyph_coverage(
    atlas_origin: vec2<u32>,
    glyph_size: vec2<u32>,
    local_uv: vec2<f32>,
) -> vec3<f32> {
    let size = vec2<i32>(max(glyph_size, vec2<u32>(1u)));
    let maximum = size - vec2<i32>(1);
    let origin = vec2<i32>(atlas_origin);
    if (uniforms.gamma_params.y == 1.0) {
        let texel = clamp(
            vec2<i32>(local_uv * vec2<f32>(size)),
            vec2<i32>(0),
            maximum,
        );
        // CPU atlas bytes are BGRA; the GPU texture is portable RGBA8.
        return textureLoad(atlas_texture, origin + texel, 0).bgr;
    }
    let source = local_uv * vec2<f32>(size) - vec2<f32>(0.5);
    let base = vec2<i32>(floor(source));
    let fraction = fract(source);
    let p00 = clamp(base, vec2<i32>(0), maximum);
    let p10 = clamp(base + vec2<i32>(1, 0), vec2<i32>(0), maximum);
    let p01 = clamp(base + vec2<i32>(0, 1), vec2<i32>(0), maximum);
    let p11 = clamp(base + vec2<i32>(1), vec2<i32>(0), maximum);
    let top = mix(
        // CPU atlas bytes are BGRA; the GPU texture is portable RGBA8.
        textureLoad(atlas_texture, origin + p00, 0).bgr,
        textureLoad(atlas_texture, origin + p10, 0).bgr,
        fraction.x,
    );
    let bottom = mix(
        textureLoad(atlas_texture, origin + p01, 0).bgr,
        textureLoad(atlas_texture, origin + p11, 0).bgr,
        fraction.x,
    );
    return mix(top, bottom, fraction.y);
}

@vertex
fn vs_main(input: VertexInput) -> VertexOutput {
    var output: VertexOutput;
    let x_offset = f32(input.vertex_index & 1u);
    let y_offset = f32(input.vertex_index >> 1u);

    // Expand the quad directly from pixel position + size (no grid math).
    // content_scale is normally 1; a Live Share viewer uses it to fit the
    // complete host-owned grid without resizing or reflowing the host PTY.
    let content_scale = max(uniforms.gamma_params.y, 0.0001);
    let pixel = (vec2<f32>(input.position)
        + vec2<f32>(x_offset, y_offset) * vec2<f32>(input.size)) * content_scale;
    let ndc_x = pixel.x / uniforms.viewport_size.x * 2.0 - 1.0;
    let ndc_y = 1.0 - pixel.y / uniforms.viewport_size.y * 2.0;

    output.position = vec4<f32>(ndc_x, ndc_y, 0.0, 1.0);
    output.local_uv = vec2<f32>(x_offset, y_offset);
    output.atlas_origin_px = input.texcoord;
    output.size = input.size;
    output.color = input.color;
    output.flags = input.flags_kind.x;
    output.shading_type = input.flags_kind.y;
    return output;
}

@fragment
fn fs_main(input: VertexOutput) -> @location(0) vec4<f32> {
    switch input.shading_type {
        case SHADING_BACKGROUND: {
            return input.color;
        }
        case SHADING_CURSOR: {
            let kind = input.flags & FLAG_CURSOR_MASK;
            // UNDER = bottom ~20% bar; BAR = left ~25% caret. The bar is wide
            // enough to stay visible on small cells (a 0.15 threshold lands at
            // ~1px on an 8px cell, too thin to see).
            let in_shape =
                (kind == FLAG_CURSOR_BLOCK) ||
                (kind == FLAG_CURSOR_UNDER && input.local_uv.y > 0.8) ||
                (kind == FLAG_CURSOR_BAR   && input.local_uv.x < 0.25);
            if (!in_shape) { return vec4<f32>(0.0, 0.0, 0.0, 0.0); }
            return input.color;
        }
        case SHADING_UNDERLINE: {
            // Bottom ~12% of the cell (matches the preedit/underline weight).
            if (input.local_uv.y >= 0.88) { return vec4<f32>(input.color.rgb, 1.0); }
            // A transparent result preserves the existing framebuffer while
            // still terminating this switch case for ANGLE's FXC compiler.
            return vec4<f32>(0.0, 0.0, 0.0, 0.0);
        }
        case SHADING_LINK_UNDERLINE: {
            // A subtle 3px-on / 3px-off baseline in physical-pixel space.
            // Unlike SHADING_UNDERLINE, this is reserved for clickable-path
            // affordances and must not change IME composition styling.
            let x = min(u32(input.local_uv.x * f32(max(input.size.x, 1u))), input.size.x - 1u);
            if (input.local_uv.y >= 0.90 && (x % 6u) < 3u) {
                return vec4<f32>(input.color.rgb, 1.0);
            }
            return vec4<f32>(0.0, 0.0, 0.0, 0.0);
        }
        case SHADING_GLYPH: {
            if ((input.flags & FLAG_NO_GLYPH) != 0u) {
                return vec4<f32>(0.0, 0.0, 0.0, 0.0);
            }
            let w = max(input.size.x, 1u);
            let h = max(input.size.y, 1u);
            // Grayscale AA: a single coverage alpha. The glyph composites OVER
            // whatever is already in the framebuffer — the background layer, or
            // a neighbouring glyph's ink overhanging into this cell — via
            // ALPHA_BLENDING. It must NOT paint its own background on uncovered
            // pixels: an ink box now overhangs the cell, so an opaque rectangle
            // would clobber the adjacent cell's glyph. The dual-source path can
            // blend per-channel coverage against the real framebuffer background.
            let cov = sample_glyph_coverage(input.atlas_origin_px, vec2<u32>(w, h), input.local_uv);
            let cov_a = max(cov.r, max(cov.g, cov.b));
            return vec4<f32>(input.color.rgb, input.color.a * cov_a);
        }
        default: {
            // Unknown shading_type (out of contract with cell_shader.rs ShadingType). Paint nothing.
            return vec4<f32>(0.0, 0.0, 0.0, 0.0);
        }
    }
}
