struct SkyUniforms {
    top: vec4<f32>,
    bottom_horizon: vec4<f32>, // xyz = bottom, w = horizon
};

@group(0) @binding(0) var<uniform> sky: SkyUniforms;

struct VsOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> VsOut {
    let x = select(-1.0, 3.0, vid == 1u);
    let y = select(-1.0, 3.0, vid == 2u);
    var out: VsOut;
    out.uv = vec2<f32>(x, y) * 0.5 + vec2<f32>(0.5);
    out.clip_pos = vec4<f32>(x, y, 1.0, 1.0);
    return out;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let h = sky.bottom_horizon.w;
    let span = max(1.0 - h, 0.01);
    let t = clamp((in.uv.y - h) / span, 0.0, 1.0);
    var col = mix(sky.bottom_horizon.rgb, sky.top.rgb, sqrt(t));
    // Fade strictly below the daytime horizon to neutral dark ground so sub-pixel road
    // decimation cracks cannot flash bright horizon sky.
    if (h > 0.1) {
        let g = clamp((h - 0.06 - in.uv.y) * 8.0, 0.0, 1.0);
        col = mix(col, vec3<f32>(0.22, 0.23, 0.24), g);
    }
    return vec4<f32>(col, 1.0);
}
