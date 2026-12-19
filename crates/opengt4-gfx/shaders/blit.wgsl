struct BlitUniforms {
    // x = 1.0 flip V (GL RT), y = 1.0 flip U (rearview mirror),
    // z = soft highlight bloom intensity (0.0 disables post grading/bloom, e.g. mirror PiP),
    // w = diagonal bloom tap radius in UV units (~1.6 / render_w).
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
    let u_raw = x * 0.5 + 0.5;
    let u = select(u_raw, 1.0 - u_raw, blit.params.y > 0.5);
    let v_top_down = 0.5 - y * 0.5;
    let v = select(v_top_down, 1.0 - v_top_down, blit.params.x > 0.5);
    var out: VsOut;
    out.uv = vec2<f32>(u, v);
    out.clip_pos = vec4<f32>(x, y, 0.0, 1.0);
    return out;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    var col = textureSample(u_tex, u_smp, in.uv).rgb;
    let bloom_k = blit.params.z;
    if (bloom_k > 0.005) {
        let d = blit.params.w;
        if (d > 0.0001) {
            let s0 = textureSample(u_tex, u_smp, in.uv + vec2<f32>(d, d)).rgb;
            let s1 = textureSample(u_tex, u_smp, in.uv + vec2<f32>(-d, d)).rgb;
            let s2 = textureSample(u_tex, u_smp, in.uv + vec2<f32>(d, -d)).rgb;
            let s3 = textureSample(u_tex, u_smp, in.uv + vec2<f32>(-d, -d)).rgb;
            let avg = (s0 + s1 + s2 + s3) * 0.25;
            let bright = max(avg - vec3<f32>(0.78), vec3<f32>(0.0));
            col = col + bright * bloom_k;
        }
        // Subtle broadcast filmic S-curve: clean blacks + smooth highlight shoulder.
        let c = clamp(col, vec3<f32>(0.0), vec3<f32>(1.0));
        let scurve = c * c * (vec3<f32>(3.0) - c * 2.0);
        col = mix(c, scurve, 0.14);
    }
    return vec4<f32>(clamp(col, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}
