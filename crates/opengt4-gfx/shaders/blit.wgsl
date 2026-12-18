struct BlitUniforms {
    params: vec4<f32>, // x = 1.0 to flip V (GL render targets), 0.0 otherwise (Vulkan)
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
    let v_top_down = 0.5 - y * 0.5;
    let v = select(v_top_down, 1.0 - v_top_down, blit.params.x > 0.5);
    var out: VsOut;
    out.uv = vec2<f32>(u, v);
    out.clip_pos = vec4<f32>(x, y, 0.0, 1.0);
    return out;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    return vec4<f32>(textureSample(u_tex, u_smp, in.uv).rgb, 1.0);
}
