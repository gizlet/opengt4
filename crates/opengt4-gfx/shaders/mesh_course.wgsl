// Ultra-lean vertex-lit opaque course shader:
// - No per-draw DrawUniforms binding (world transform is identity, diffuse baked in vertex color).
// - No branches, no `discard`, no `pow`/`reflect`/`normalize` in fragment stage.
// - Keeps hardware Early-Z / HSR active on Mali-G31 and PowerVR TBDR GPUs.

struct FrameUniforms {
    view_proj: mat4x4<f32>,
    eye_pos: vec4<f32>,
    sun_dir: vec4<f32>,
    fog_range: vec4<f32>, // xy = near/far, z = max_fog
    fog_color: vec4<f32>, // xyz = fog RGB
    params: vec4<i32>,
};

@group(0) @binding(0) var<uniform> frame: FrameUniforms;
@group(1) @binding(0) var u_tex: texture_2d<f32>;
@group(1) @binding(1) var u_smp: sampler;

struct VsIn {
    @location(0) pos: vec3<f32>,
    @location(1) normal: vec4<f32>,
    @location(2) uv: vec2<f32>,
    @location(3) color: vec4<f32>,
};

struct VsOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) lit_fog: vec4<f32>, // xyz = baked vertex light * color, w = fog factor
    @location(1) uv: vec2<f32>,
};

@vertex
fn vs_main(in: VsIn) -> VsOut {
    var clip = frame.view_proj * vec4<f32>(in.pos, 1.0);
    clip.z = clip.z * 0.5 + clip.w * 0.5;

    let n = in.normal.xyz;
    let ndotl = max(dot(n, frame.sun_dir.xyz), 0.0);
    let hemi = n.y * 0.5 + 0.5;
    let sun_tint = mix(vec3<f32>(0.84, 0.89, 0.96), vec3<f32>(1.18, 1.15, 1.07), ndotl * 0.55 + hemi * 0.45);
    let vcol = in.color.rgb * (255.0 / 128.0);
    let vlit = vcol * sun_tint * 1.62;

    let dist = length(frame.eye_pos.xyz - in.pos);
    let inv_span = 1.0 / max(frame.fog_range.y - frame.fog_range.x, 1.0);
    let fog = clamp((dist - frame.fog_range.x) * inv_span, 0.0, frame.fog_range.z);

    var out: VsOut;
    out.clip_pos = clip;
    out.lit_fog = vec4<f32>(vlit, fog);
    out.uv = in.uv;
    return out;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let tex = textureSample(u_tex, u_smp, in.uv);
    let raw = min(tex.rgb * in.lit_fog.rgb, vec3<f32>(1.0));
    let lit = raw * (vec3<f32>(1.20) - raw * 0.20);
    return vec4<f32>(mix(lit, frame.fog_color.rgb, in.lit_fog.w), 1.0);
}
