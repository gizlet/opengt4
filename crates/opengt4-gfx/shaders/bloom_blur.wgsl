// 5-tap bilinear separable Gaussian blur (9-tap equivalent) on tiny 1/8-res bloom target.

struct BlitUniforms {
    // x = flip_v (1.0 on GL/GLES RT), y = unused, z = step_u, w = step_v.
    params: vec4<f32>,
};

@group(0) @binding(0) var<uniform> blit: BlitUniforms;
@group(1) @binding(0) var u_tex: texture_2d<f32>;
@group(1) @binding(1) var u_smp: sampler;

struct VsOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> VsOut {
    let x = select(-1.0, 3.0, vid == 1u);
    let y = select(-1.0, 3.0, vid == 2u);
    let u = x * 0.5 + 0.5;
    let v_td = 0.5 - y * 0.5;
    let v = select(v_td, 1.0 - v_td, blit.params.x > 0.5);
    var out: VsOut;
    out.uv = vec2<f32>(u, v);
    out.clip_pos = vec4<f32>(x, y, 0.0, 1.0);
    return out;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let step = vec2<f32>(blit.params.z, blit.params.w);
    var acc = textureSample(u_tex, u_smp, in.uv).rgb * 0.227027;
    let o1 = step * 1.384615;
    let o2 = step * 3.230769;
    acc = acc + (textureSample(u_tex, u_smp, in.uv + o1).rgb
               + textureSample(u_tex, u_smp, in.uv - o1).rgb) * 0.316216;
    acc = acc + (textureSample(u_tex, u_smp, in.uv + o2).rgb
               + textureSample(u_tex, u_smp, in.uv - o2).rgb) * 0.070270;
    return vec4<f32>(clamp(acc, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}
