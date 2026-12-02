var<private> uvs: array<vec2<f32>, 6> = array<vec2<f32>, 6>(
    vec2<f32>(0.0, 0.0),
    vec2<f32>(1.0, 0.0),
    vec2<f32>(1.0, 1.0),
    vec2<f32>(0.0, 0.0),
    vec2<f32>(0.0, 1.0),
    vec2<f32>(1.0, 1.0),
);

@group(0) @binding(0) var surface_sampler: sampler;
@group(0) @binding(1) var surface_texture: texture_2d<f32>;
@group(0) @binding(2) var<uniform> surface_ratio: vec4<f32>;

struct VertexOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

@vertex
fn vs_main(@builtin(vertex_index) vertex_index: u32) -> VertexOutput {
    let uv = uvs[vertex_index];
    var output: VertexOutput;
    output.position = vec4<f32>(
        uv * vec2<f32>(2.0, -2.0) + vec2<f32>(-1.0, 1.0),
        0.0,
        1.0,
    );
    output.uv = uv * surface_ratio.xy;
    return output;
}

@fragment
fn fs_main(input: VertexOutput) -> @location(0) vec4<f32> {
    let dimensions = textureDimensions(surface_texture);
    let max_texel = dimensions - vec2<u32>(1u);
    var texel = min(
        vec2<u32>(input.uv * vec2<f32>(dimensions)),
        max_texel,
    );
    let origin_pixels = u32(surface_ratio.z);
    let ring_height = u32(surface_ratio.w);
    if (origin_pixels > 0u && texel.y < ring_height) {
        var shifted = texel.y + origin_pixels;
        if (shifted >= ring_height) {
            shifted -= ring_height;
        }
        texel.y = shifted;
    }
    return textureLoad(surface_texture, vec2<i32>(texel), 0);
}
