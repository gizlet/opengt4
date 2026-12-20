// Final scene composite: 1 scene sample + 1 L1-cached 1/8-res Bloom sample + filmic broadcast curve.

struct BlitUniforms {
    // x = 1.0 flip V (GL RT), y = 1.0 flip U (rearview mirror),
    // z = additive 1/8-res bloom strength (0.0 disables bloom, e.g. mirror PiP),
    // w = 1.0 enables smooth filmic highlight shoulder & contrast punch.
    params: vec4<f32>,
};

@group(0) @binding(0) var<uniform> blit: BlitUniforms;
@group(1) @binding(0) var u_tex: texture_2d<f32>;
@group(1) @binding(1) var u_smp: sampler;
@group(1) @binding(2) var u_bloom_tex: texture_2d<f32>;
@group(1) @binding(3) var u_bloom_smp: sampler;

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
        let bloom = textureSample(u_bloom_tex, u_bloom_smp, in.uv).rgb;
        col = col + bloom * bloom_k;
    }
    if (blit.params.w > 0.5) {
        // Photographic highlight roll-off + tunnel-exit eye-adaptation exposure gain +
        // gentle PS2 broadcast contrast & saturation lift (computed once per output pixel).
        // Interpolate the shoulder followed by the contrast curve at five
        // Chebyshev extrema on [0, 1/0.94]. Maximum fit error before rounding
        // is 0.000121. Saturate at the original curve's white point.
        let x = min(col * blit.params.w, vec3<f32>(1.0 / 0.94));
        let p = x * 0.08823954 - vec3<f32>(0.40318629);
        let q = x * p + vec3<f32>(0.33760939);
        let contrasted = x * (x * q + vec3<f32>(0.93090269));
        let luma = dot(contrasted, vec3<f32>(0.299, 0.587, 0.114));
        col = mix(vec3<f32>(luma), contrasted, 1.05);
    }
    return vec4<f32>(clamp(col, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}
