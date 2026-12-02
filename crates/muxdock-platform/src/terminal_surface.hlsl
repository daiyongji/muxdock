// Native D3D11 terminal-pane renderer.
//
// The input ABI mirrors muxdock_render::Quad and the constant buffer mirrors
// muxdock_render::Uniforms. Keep shared shading constants and shape thresholds
// in lockstep with muxdock-render/src/cell.wgsl.

cbuffer Uniforms : register(b0)
{
    float2 viewport_size;
    float2 cell_size;
    float2 atlas_size;
    float2 gamma_params;
    float4 gamma_ratios;
};

Texture2D<float4> atlas_texture : register(t0);

struct VertexInput
{
    int2 position : INSTANCE_POSITION;
    uint2 size : INSTANCE_SIZE;
    uint2 texcoord : INSTANCE_TEXCOORD;
    float4 color : INSTANCE_COLOR;
    uint2 flags_kind : INSTANCE_FLAGS_KIND;
    uint vertex_id : SV_VertexID;
};

struct VertexOutput
{
    float4 position : SV_Position;
    float2 local_uv : TEXCOORD0;
    nointerpolation uint2 atlas_origin_px : TEXCOORD1;
    nointerpolation float4 color : COLOR0;
    nointerpolation uint2 size : TEXCOORD2;
    nointerpolation uint flags : TEXCOORD3;
    nointerpolation uint shading_type : TEXCOORD4;
};

static const uint SHADING_BACKGROUND = 0;
static const uint SHADING_GLYPH = 1;
static const uint SHADING_CURSOR = 2;
static const uint SHADING_UNDERLINE = 3;
static const uint SHADING_LINK_UNDERLINE = 4;

static const uint FLAG_NO_GLYPH = 1;
static const uint FLAG_CURSOR_BLOCK = 2;
static const uint FLAG_CURSOR_UNDER = 4;
static const uint FLAG_CURSOR_BAR = 8;
static const uint FLAG_CURSOR_MASK = 14;

float3 sample_glyph_coverage(
    uint2 atlas_origin,
    uint2 glyph_size,
    float2 local_uv)
{
    const int2 size = int2(max(glyph_size, uint2(1, 1)));
    const int2 maximum = size - int2(1, 1);
    const int2 origin = int2(atlas_origin);

    if (gamma_params.y == 1.0)
    {
        const int2 texel = clamp(
            int2(local_uv * float2(size)),
            int2(0, 0),
            maximum);
        // The native texture is DXGI_FORMAT_B8G8R8A8_UNORM, so D3D exposes
        // the CPU atlas's logical RGB coverage without the WGSL path's swizzle.
        return atlas_texture.Load(int3(origin + texel, 0)).rgb;
    }

    const float2 source = local_uv * float2(size) - float2(0.5, 0.5);
    const int2 base = int2(floor(source));
    const float2 fraction = frac(source);
    const int2 p00 = clamp(base, int2(0, 0), maximum);
    const int2 p10 = clamp(base + int2(1, 0), int2(0, 0), maximum);
    const int2 p01 = clamp(base + int2(0, 1), int2(0, 0), maximum);
    const int2 p11 = clamp(base + int2(1, 1), int2(0, 0), maximum);
    const float3 top = lerp(
        atlas_texture.Load(int3(origin + p00, 0)).rgb,
        atlas_texture.Load(int3(origin + p10, 0)).rgb,
        fraction.x);
    const float3 bottom = lerp(
        atlas_texture.Load(int3(origin + p01, 0)).rgb,
        atlas_texture.Load(int3(origin + p11, 0)).rgb,
        fraction.x);
    return lerp(top, bottom, fraction.y);
}

VertexOutput vs_main(VertexInput input)
{
    VertexOutput output;
    const float x_offset = float(input.vertex_id & 1);
    const float y_offset = float(input.vertex_id >> 1);
    const float content_scale = max(gamma_params.y, 0.0001);
    const float2 pixel =
        (float2(input.position) + float2(x_offset, y_offset) * float2(input.size))
        * content_scale;
    const float ndc_x = pixel.x / viewport_size.x * 2.0 - 1.0;
    const float ndc_y = 1.0 - pixel.y / viewport_size.y * 2.0;

    output.position = float4(ndc_x, ndc_y, 0.0, 1.0);
    output.local_uv = float2(x_offset, y_offset);
    output.atlas_origin_px = input.texcoord;
    output.color = input.color;
    output.size = input.size;
    output.flags = input.flags_kind.x;
    output.shading_type = input.flags_kind.y;
    return output;
}

float4 ps_main(VertexOutput input) : SV_Target0
{
    switch (input.shading_type)
    {
        case SHADING_BACKGROUND:
            return input.color;

        case SHADING_CURSOR:
        {
            const uint kind = input.flags & FLAG_CURSOR_MASK;
            const bool in_shape =
                kind == FLAG_CURSOR_BLOCK ||
                (kind == FLAG_CURSOR_UNDER && input.local_uv.y > 0.8) ||
                (kind == FLAG_CURSOR_BAR && input.local_uv.x < 0.25);
            return in_shape ? input.color : float4(0.0, 0.0, 0.0, 0.0);
        }

        case SHADING_UNDERLINE:
            return input.local_uv.y >= 0.88
                ? float4(input.color.rgb, 1.0)
                : float4(0.0, 0.0, 0.0, 0.0);

        case SHADING_LINK_UNDERLINE:
        {
            const uint width = max(input.size.x, 1);
            const uint x = min(uint(input.local_uv.x * float(width)), width - 1);
            const bool painted = input.local_uv.y >= 0.90 && (x % 6) < 3;
            return painted
                ? float4(input.color.rgb, 1.0)
                : float4(0.0, 0.0, 0.0, 0.0);
        }

        case SHADING_GLYPH:
        {
            if ((input.flags & FLAG_NO_GLYPH) != 0)
            {
                return float4(0.0, 0.0, 0.0, 0.0);
            }
            const float3 coverage = sample_glyph_coverage(
                input.atlas_origin_px,
                max(input.size, uint2(1, 1)),
                input.local_uv);
            const float alpha =
                input.color.a * max(coverage.r, max(coverage.g, coverage.b));
            return float4(input.color.rgb, alpha);
        }

        default:
            return float4(0.0, 0.0, 0.0, 0.0);
    }
}
