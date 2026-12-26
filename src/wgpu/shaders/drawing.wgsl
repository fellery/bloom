struct DrawingUniforms {
    proc_origin: vec2<f32>,
    proc_size: vec2<f32>,
    src_origin: vec2<f32>,
    src_size: vec2<f32>,
}

struct VertexOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@group(0) @binding(0) var<uniform> u: DrawingUniforms;
@group(0) @binding(1) var t_image: texture_2d<f32>;
@group(0) @binding(2) var t_layer: texture_2d<f32>;
@group(0) @binding(3) var s_image: sampler;

@vertex
fn vs_main(@builtin(vertex_index) vi: u32) -> VertexOutput {
    var quad = array<vec2<f32>, 4>(
        vec2<f32>(-1.0, -1.0), vec2<f32>(1.0, -1.0),
        vec2<f32>(-1.0,  1.0), vec2<f32>(1.0,  1.0)
    );
    var out: VertexOutput;
    out.position = vec4<f32>(quad[vi], 0.0, 1.0);
    out.uv = vec2<f32>((quad[vi].x + 1.0) * 0.5, 1.0 - (quad[vi].y + 1.0) * 0.5);
    return out;
}

// The layer is straight alpha with empty texels at (0,0,0,0); filtering it
// with the sampler would bleed that black into every stroke edge.
fn layer_texel(p: vec2<i32>, dims: vec2<i32>) -> vec4<f32> {
    let c = textureLoad(t_layer, clamp(p, vec2<i32>(0), dims - 1), 0);
    return vec4<f32>(c.rgb * c.a, c.a);
}

fn layer_bilinear(uv: vec2<f32>) -> vec4<f32> {
    let dims = vec2<i32>(textureDimensions(t_layer));
    let f = uv * vec2<f32>(dims) - 0.5;
    let i = vec2<i32>(floor(f));
    let t = f - floor(f);
    let top = mix(layer_texel(i, dims), layer_texel(i + vec2<i32>(1, 0), dims), t.x);
    let bot = mix(layer_texel(i + vec2<i32>(0, 1), dims), layer_texel(i + vec2<i32>(1, 1), dims), t.x);
    let p = mix(top, bot, t.y);
    if (p.a <= 0.0) {
        return vec4<f32>(0.0);
    }
    return vec4<f32>(p.rgb / p.a, p.a);
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    let full_uv = u.proc_origin + in.uv * u.proc_size;
    let src_uv = (full_uv - u.src_origin) / u.src_size;
    let base = textureSample(t_image, s_image, src_uv);
    let paint = layer_bilinear(clamp(full_uv, vec2<f32>(0.0), vec2<f32>(1.0)));

    let sa = paint.a;
    let da = base.a;
    let out_a = sa + da * (1.0 - sa);
    if (out_a <= 0.0) {
        return vec4<f32>(0.0);
    }
    let rgb = (paint.rgb * sa + base.rgb * da * (1.0 - sa)) / out_a;
    return vec4<f32>(rgb, out_a);
}
