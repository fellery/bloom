struct VertexOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@group(0) @binding(0) var t_src: texture_2d<f32>;
@group(0) @binding(1) var s_src: sampler;

@vertex
fn vs_main(@builtin(vertex_index) vi: u32) -> VertexOutput {
    var quad = array<vec2<f32>, 4>(
        vec2<f32>(-1.0, -1.0), vec2<f32>(1.0, -1.0),
        vec2<f32>(-1.0,  1.0), vec2<f32>(1.0,  1.0)
    );
    let p = quad[vi];
    var out: VertexOutput;
    out.position = vec4<f32>(p, 0.0, 1.0);
    out.uv = vec2<f32>((p.x + 1.0) * 0.5, 1.0 - (p.y + 1.0) * 0.5);
    return out;
}

// Straight-alpha texels cannot be filtered by the sampler: averaging them lets
// the color of invisible texels bleed into visible edges. Filter premultiplied.
fn premul_texel(p: vec2<i32>, lvl: i32, dims: vec2<i32>) -> vec4<f32> {
    let c = textureLoad(t_src, clamp(p, vec2<i32>(0), dims - 1), lvl);
    return vec4<f32>(c.rgb * c.a, c.a);
}

fn premul_bilinear(uv: vec2<f32>, lvl: i32) -> vec4<f32> {
    let dims = vec2<i32>(textureDimensions(t_src, lvl));
    let f = uv * vec2<f32>(dims) - 0.5;
    let i = vec2<i32>(floor(f));
    let t = f - floor(f);
    let top = mix(premul_texel(i, lvl, dims), premul_texel(i + vec2<i32>(1, 0), lvl, dims), t.x);
    let bot = mix(
        premul_texel(i + vec2<i32>(0, 1), lvl, dims),
        premul_texel(i + vec2<i32>(1, 1), lvl, dims),
        t.x,
    );
    return mix(top, bot, t.y);
}

fn unpremul(p: vec4<f32>) -> vec4<f32> {
    if (p.a <= 0.0) {
        return vec4<f32>(0.0);
    }
    return vec4<f32>(p.rgb / p.a, p.a);
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    return unpremul(premul_bilinear(in.uv, 0));
}
