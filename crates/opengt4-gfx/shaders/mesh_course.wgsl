// Ultra-lean vertex-lit opaque course shader (32 B vertex, pure implicit-LOD `textureSample`).
// No DrawUniforms, no branches, no `discard`, no `dFdx/dFdy` / `textureGrad`.

struct FrameUniforms {
    view_proj: mat4x4<f32>,
    eye_pos: vec4<f32>,
    sun_dir: vec4<f32>,
    fog_range: vec4<f32>,
    fog_color: vec4<f32>,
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
    @location(0) lit_fog: vec4<f32>,
    @location(1) uv: vec2<f32>,
};

@vertex
fn vs_main(in: VsIn) -> VsOut {
    var clip = frame.view_proj * vec4<f32>(in.pos, 1.0);
    clip.z = clip.z * 0.5 + clip.w * 0.5;

    let n = in.normal.xyz;
    let ndotl = max(dot(n, frame.sun_dir.xyz), 0.0);
    let hemi = n.y * 0.5 + 0.5;
    let sky_mode = frame.params.z;
    var shd_tint = vec3<f32>(0.84, 0.89, 0.96);
    var lit_tint = vec3<f32>(1.18, 1.15, 1.07);
    if (sky_mode == 1) {
        shd_tint = vec3<f32>(0.72, 0.64, 0.78);
        lit_tint = vec3<f32>(1.26, 0.96, 0.76);
    } else if (sky_mode == 2) {
        shd_tint = vec3<f32>(0.58, 0.66, 0.86);
        lit_tint = vec3<f32>(0.92, 0.94, 1.04);
    } else if (sky_mode == 3) {
        shd_tint = vec3<f32>(0.84, 0.88, 0.93);
        lit_tint = vec3<f32>(1.00, 1.03, 1.06);
    }
    let sun_tint = mix(shd_tint, lit_tint, ndotl * 0.55 + hemi * 0.45);
    let vcol = in.color.rgb * (255.0 / 128.0) + vec3<f32>(frame.eye_pos.w);
    let to_eye = frame.eye_pos.xyz - in.pos;
    let dist = max(length(to_eye), 0.001);
    var vlit = vcol * sun_tint * max(frame.sun_dir.w, 0.5);
    if (sky_mode == 3 && n.y > 0.85) {
        let ndv = clamp(to_eye.y / dist, 0.0, 1.0);
        let omv = 1.0 - ndv;
        let fres = omv * omv * omv;
        vlit = vlit * 0.68 + (frame.fog_color.rgb * 1.12 + vec3<f32>(0.10, 0.12, 0.15)) * (fres * 0.86);
    } else if (sky_mode == 2 && n.y > 0.85) {
        let ndv = clamp(to_eye.y / dist, 0.0, 1.0);
        let omv = 1.0 - ndv;
        let fres = omv * omv * omv;
        vlit = vlit + vec3<f32>(0.42, 0.30, 0.22) * (fres * 0.42);
    }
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
    let fogged = mix(lit, frame.fog_color.rgb, in.lit_fog.w);
    let luma = dot(fogged, vec3<f32>(0.299, 0.587, 0.114));
    let graded = clamp(mix(vec3<f32>(luma), fogged, 1.05), vec3<f32>(0.0), vec3<f32>(1.0));
    return vec4<f32>(graded, 1.0);
}
