// 1/8-res PS2-style highlight extraction (per-tap LDR soft threshold BEFORE averaging so thin
// glowing elements like taillights, cyan LED rings & Hong Kong neon extract full velvety bloom).

struct BlitUniforms {
    // x = flip_v (1.0 on GL/GLES RT), y = threshold (~0.56-0.72),
    // z = 1.0 / src_w, w = 1.0 / src_h.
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

fn extract_tap(c: vec3<f32>, thresh: f32) -> vec3<f32> {
    let peak = max(c.r, max(c.g, c.b));
    let luma = dot(c, vec3<f32>(0.299, 0.587, 0.114));
    let m = mix(luma, peak, 0.72);
    let w = smoothstep(thresh, thresh + 0.24, m);
    return c * w;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let dx = blit.params.z * 2.0;
    let dy = blit.params.w * 2.0;
    let th = blit.params.y;
    let b0 = extract_tap(textureSample(u_tex, u_smp, in.uv + vec2<f32>(-dx, -dy)).rgb, th);
    let b1 = extract_tap(textureSample(u_tex, u_smp, in.uv + vec2<f32>(dx, -dy)).rgb, th);
    let b2 = extract_tap(textureSample(u_tex, u_smp, in.uv + vec2<f32>(-dx, dy)).rgb, th);
    let b3 = extract_tap(textureSample(u_tex, u_smp, in.uv + vec2<f32>(dx, dy)).rgb, th);
    let avg = (b0 + b1 + b2 + b3) * 0.25;
    let hi = max(max(b0, b1), max(b2, b3));
    let out_c = mix(avg, hi, 0.35);
    return vec4<f32>(clamp(out_c, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}
