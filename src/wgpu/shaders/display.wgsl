struct DisplayUniforms {
    transform: mat4x4<f32>,
    crop_uv: vec4<f32>,
};

struct VertexOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@group(0) @binding(0) var<uniform> u: DisplayUniforms;
@group(0) @binding(1) var t_image: texture_2d<f32>;
@group(0) @binding(2) var s_image: sampler;

@vertex
fn vs_main(@builtin(vertex_index) vi: u32) -> VertexOutput {
    var quad = array<vec2<f32>, 4>(
        vec2<f32>(-1.0, -1.0), vec2<f32>(1.0, -1.0),
        vec2<f32>(-1.0,  1.0), vec2<f32>(1.0,  1.0)
    );

    let clip_pos = (u.transform * vec4<f32>(quad[vi], 0.0, 1.0)).xy;

    var out: VertexOutput;
    out.position = vec4<f32>(clip_pos, 0.0, 1.0);
    out.uv = vec2<f32>((quad[vi].x + 1.0) * 0.5, 1.0 - (quad[vi].y + 1.0) * 0.5);
    return out;
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    let uv = u.crop_uv.xy + in.uv * (u.crop_uv.zw - u.crop_uv.xy);
    return textureSample(t_image, s_image, uv);
}

// Straight-alpha texels cannot be filtered by the sampler: averaging them lets
// the color of invisible texels bleed into visible edges. Filter premultiplied.
fn premul_texel(p: vec2<i32>, lvl: i32, dims: vec2<i32>) -> vec4<f32> {
    let c = textureLoad(t_image, clamp(p, vec2<i32>(0), dims - 1), lvl);
    return vec4<f32>(c.rgb * c.a, c.a);
}

fn premul_bilinear(uv: vec2<f32>, lvl: i32) -> vec4<f32> {
    let dims = vec2<i32>(textureDimensions(t_image, lvl));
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

// The sampler's own filtering, done premultiplied: bilinear on one level, or
// trilinear across mips when the texture has them.
@fragment
fn fs_filtered(in: VertexOutput) -> @location(0) vec4<f32> {
    let uv = u.crop_uv.xy + in.uv * (u.crop_uv.zw - u.crop_uv.xy);
    let size0 = vec2<f32>(textureDimensions(t_image, 0));
    let dx = dpdx(uv * size0);
    let dy = dpdy(uv * size0);
    let levels = i32(textureNumLevels(t_image));
    let rho = max(length(dx), length(dy));
    let lod = clamp(log2(max(rho, 1e-6)), 0.0, f32(levels - 1));
    let l0 = i32(floor(lod));
    let l1 = min(l0 + 1, levels - 1);
    let p = mix(premul_bilinear(uv, l0), premul_bilinear(uv, l1), lod - floor(lod));
    return unpremul(p);
}
