// Cell shader — DUAL-SOURCE (ClearType) variant of cell.wgsl (Phase 2 of N15).
//
// Identical vertex stage and layering to cell.wgsl, but the fragment stage
// emits TWO outputs for dual-source blending: `color` (src0) and `weights`
// (src1). The pipeline blends `dest*(1 - weights) + color`, so per-channel
// `weights` give subpixel (ClearType) coverage against whatever background is
// already drawn — without the shader reading the framebuffer.
//
// Requires the `dual_source_blending` WGSL extension + the matching wgpu
// feature (see SharedRenderResources::new / the vendored iced_wgpu patch).
// When the feature is unavailable, cell.wgsl (grayscale, single output) is
// used instead.
enable dual_source_blending;

struct Uniforms {
    viewport_size: vec2<f32>,  // physical pixels
    cell_size: vec2<f32>,      // physical pixels (unused by VS now; kept for layout/debug)
    atlas_size: vec2<f32>,     // atlas texels (unused; reserved)
    gamma_params: vec2<f32>,   // [enhanced_contrast, content_scale]
    gamma_ratios: vec4<f32>,   // DWrite alpha-correction ratios (default 1.8 gamma)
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

// Dual-source fragment output: src0 = color, src1 = per-channel coverage.
struct FragOut {
    @location(0) @blend_src(0) color: vec4<f32>,
    @location(0) @blend_src(1) weights: vec4<f32>,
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
// texels without bleeding into adjacent packed glyph rectangles.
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

// Opaque solid: dest*(1 - 1) + premultiplied = premultiplied. weights = alpha
// on every channel so `dest*(1-weights)` clears the background uniformly.
fn solid(c: vec4<f32>) -> FragOut {
    var out: FragOut;
    out.color = vec4<f32>(c.rgb * c.a, c.a);
    out.weights = vec4<f32>(c.a, c.a, c.a, c.a);
    return out;
}

// --- DirectWrite ClearType gamma helpers (ported from WT dwrite_helpers.hlsl) ---
// These reproduce DirectWrite's gamma-corrected subpixel blend so muxdock's
// dual-source path matches Windows Terminal instead of a straight coverage lerp.

// Light-on-dark contrast adjustment: scales enhanced contrast down as the
// foreground darkens (luminance via the 0.30/0.59/0.11 weights). `saturate` →
// `clamp(_, 0, 1)` (WGSL has no `saturate`).
fn dwrite_light_on_dark_contrast(enhanced_contrast: f32, color: vec3<f32>) -> f32 {
    let luma = dot(color, vec3<f32>(0.30, 0.59, 0.11) * -4.0);
    return enhanced_contrast * clamp(luma + 3.0, 0.0, 1.0);
}

// Per-channel contrast enhancement: alpha*(k+1)/(alpha*k+1), component-wise.
fn dwrite_enhance_contrast3(alpha: vec3<f32>, k: f32) -> vec3<f32> {
    return alpha * (k + 1.0) / (alpha * k + 1.0);
}

// Gamma alpha-correction: a + a*(1-a)*((g.x*f + g.y)*a + (g.z*f + g.w)), where
// `a` is contrasted coverage, `f` the foreground rgb, `g` the gamma ratios.
fn dwrite_apply_alpha_correction3(a: vec3<f32>, f: vec3<f32>, g: vec4<f32>) -> vec3<f32> {
    return a + a * (1.0 - a) * ((g.x * f + g.y) * a + (g.z * f + g.w));
}

@fragment
fn fs_main(input: VertexOutput) -> FragOut {
    switch input.shading_type {
        case SHADING_BACKGROUND: {
            return solid(input.color);
        }
        case SHADING_CURSOR: {
            let kind = input.flags & FLAG_CURSOR_MASK;
            let in_shape =
                (kind == FLAG_CURSOR_BLOCK) ||
                (kind == FLAG_CURSOR_UNDER && input.local_uv.y > 0.8) ||
                (kind == FLAG_CURSOR_BAR   && input.local_uv.x < 0.25);
            if (!in_shape) { return solid(vec4<f32>(0.0, 0.0, 0.0, 0.0)); }
            return solid(input.color);
        }
        case SHADING_UNDERLINE: {
            if (input.local_uv.y >= 0.88) {
                return solid(vec4<f32>(input.color.rgb, 1.0));
            }
            // A transparent result preserves the existing framebuffer while
            // still terminating this switch case for ANGLE's FXC compiler.
            return solid(vec4<f32>(0.0, 0.0, 0.0, 0.0));
        }
        case SHADING_LINK_UNDERLINE: {
            // A subtle 3px-on / 3px-off baseline in physical-pixel space.
            // Keep this distinct from IME's solid composition underline.
            let x = min(u32(input.local_uv.x * f32(max(input.size.x, 1u))), input.size.x - 1u);
            if (input.local_uv.y >= 0.90 && (x % 6u) < 3u) {
                return solid(vec4<f32>(input.color.rgb, 1.0));
            }
            return solid(vec4<f32>(0.0, 0.0, 0.0, 0.0));
        }
        case SHADING_GLYPH: {
            if ((input.flags & FLAG_NO_GLYPH) != 0u) {
                return solid(vec4<f32>(0.0, 0.0, 0.0, 0.0));
            }
            let w = max(input.size.x, 1u);
            let h = max(input.size.y, 1u);
            // Per-channel ClearType coverage, gamma-corrected to match
            // DirectWrite / Windows Terminal (ported from shader_ps.hlsl's
            // SHADING_TYPE_TEXT_CLEARTYPE branch). The pipeline blends
            //   dest*(1 - weights) + color
            // so per channel the framebuffer becomes dest*(1-w) + fg*w. We feed
            // it gamma-corrected coverage `w` instead of the raw atlas alpha:
            //   contrast  = light-on-dark-adjusted enhanced contrast (scalar)
            //   contrasted= EnhanceContrast3(cov, contrast)
            //   corrected = ApplyAlphaCorrection3(contrasted, fg.rgb, gammaRatios)
            //   weights   = corrected * fg.a
            // The default 1.8-gamma constants live in `uniforms.gamma_*` and
            // match the grayscale path's `g = 1.8`, keeping the two consistent.
            let cov = sample_glyph_coverage(input.atlas_origin_px, vec2<u32>(w, h), input.local_uv);
            // RGBA8 atlas endpoints stay exact through the native load and
            // bilinear interpolation. At 0 and 1 the DirectWrite contrast and
            // gamma functions are identities, so return the mathematically
            // identical blend without divisions/polynomials on the large
            // transparent and solid regions surrounding glyph strokes.
            let cov_max = max(cov.r, max(cov.g, cov.b));
            if (cov_max == 0.0) {
                return solid(vec4<f32>(0.0, 0.0, 0.0, 0.0));
            }
            let cov_min = min(cov.r, min(cov.g, cov.b));
            if (cov_min == 1.0) {
                let weights3 = vec3<f32>(input.color.a);
                let cov_a = input.color.a;
                var out: FragOut;
                out.color = vec4<f32>(input.color.rgb * weights3, cov_a);
                out.weights = vec4<f32>(weights3, cov_a);
                return out;
            }
            let enhanced_contrast = uniforms.gamma_params.x;
            let blend_contrast = dwrite_light_on_dark_contrast(enhanced_contrast, input.color.rgb);
            let contrasted = dwrite_enhance_contrast3(cov, blend_contrast);
            let corrected = dwrite_apply_alpha_correction3(contrasted, input.color.rgb, uniforms.gamma_ratios);
            let weights3 = corrected * input.color.a;
            // Keep muxdock's alpha convention: max3(weights) as the coverage alpha
            // so source-over against the opaque terminal background still works.
            // (WT uses weights.a = 1 because it composites differently; do NOT
            // copy that — muxdock's solid()/background layering depends on this.)
            let cov_a = max(weights3.r, max(weights3.g, weights3.b));
            var out: FragOut;
            out.color = vec4<f32>(input.color.rgb * weights3, cov_a);
            out.weights = vec4<f32>(weights3, cov_a);
            return out;
        }
        default: {
            return solid(vec4<f32>(0.0, 0.0, 0.0, 0.0));
        }
    }
}
