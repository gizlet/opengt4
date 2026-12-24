// Ultra-lean vertex-lit opaque shader for racing wheels, drivers, distant AI car LODs,
// and rear-view mirror cars. Computes diffuse + hemisphere ambient + vertex Blinn-Phong sheen
// + fog in the vertex stage so Mali-G31 fragment cost drops to 1 textureSample + 2 FMAs.
// Zero `discard`, zero `normalize`/`reflect`, zero EnvMap bind.

struct FrameUniforms {
    view_proj: mat4x4<f32>,
    eye_pos: vec4<f32>,
    sun_dir: vec4<f32>,
    fog_range: vec4<f32>,
    fog_color: vec4<f32>,
    params: vec4<i32>,
};

struct DrawUniforms {
    model: mat4x4<f32>,
    diffuse: vec4<f32>,
    specular: vec4<f32>,
    emissive: vec4<f32>,
    flags: vec4<i32>,
};

@group(0) @binding(0) var<uniform> frame: FrameUniforms;
@group(0) @binding(1) var<uniform> draw: DrawUniforms;
@group(1) @binding(0) var u_tex: texture_2d<f32>;
@group(1) @binding(1) var u_smp: sampler;

struct VsIn {
    @location(0) pos: vec3<f32>,
    @location(1) normal: vec4<f32>, // xyz = normal, w = per-vertex specular factor [0..1]
    @location(2) uv: vec2<f32>,
    @location(3) color: vec4<f32>,
};

struct VsOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) lit_fog: vec4<f32>,
    @location(1) spec_add: vec3<f32>,
    @location(2) uv: vec2<f32>,
};

@vertex
fn vs_main(in: VsIn) -> VsOut {
    let wp = draw.model * vec4<f32>(in.pos, 1.0);
    let nmat = mat3x3<f32>(draw.model[0].xyz, draw.model[1].xyz, draw.model[2].xyz);
    var clip = frame.view_proj * wp;
    clip.z = clip.z * 0.5 + clip.w * 0.5;

    let to_eye = frame.eye_pos.xyz - wp.xyz;
    let dist = max(length(to_eye), 0.0001);
    let v = to_eye / dist;
    let wn = normalize(nmat * in.normal.xyz + vec3<f32>(0.0, 0.0001, 0.0));

    let env_mode = frame.params.z;
    let is_outdoor = frame.params.w != 0;
    let l = frame.sun_dir.xyz;
    let ndotl = max(dot(wn, l), 0.0);
    let fill = max(dot(wn, vec3<f32>(-l.x * 0.94, 0.34, -l.z * 0.94)), 0.0);
    let hemi = wn.y * 0.5 + 0.5;

    var sky_col = vec3<f32>(0.42, 0.46, 0.52);
    var gnd_col = vec3<f32>(0.17, 0.18, 0.21);
    var sun_col = vec3<f32>(0.94, 0.91, 0.86) * 0.82;
    var fill_col = vec3<f32>(0.36, 0.39, 0.44) * 0.24;
    if (is_outdoor && env_mode == 1) {
        sky_col = vec3<f32>(0.40, 0.38, 0.52);
        gnd_col = vec3<f32>(0.21, 0.18, 0.18);
        sun_col = vec3<f32>(1.16, 0.82, 0.58) * 0.86;
        fill_col = vec3<f32>(0.44, 0.35, 0.48) * 0.28;
    } else if (is_outdoor && env_mode == 2) {
        sky_col = vec3<f32>(0.24, 0.29, 0.44);
        gnd_col = vec3<f32>(0.11, 0.12, 0.16);
        sun_col = vec3<f32>(0.64, 0.70, 0.84) * 0.72;
        fill_col = vec3<f32>(0.54, 0.42, 0.30) * 0.30;
    } else if (is_outdoor && env_mode == 3) {
        sky_col = vec3<f32>(0.52, 0.55, 0.59);
        gnd_col = vec3<f32>(0.26, 0.28, 0.30);
        sun_col = vec3<f32>(0.84, 0.88, 0.92) * 0.68;
        fill_col = vec3<f32>(0.44, 0.47, 0.51) * 0.30;
    }

    let base_col = in.color.rgb * (255.0 / 128.0) * draw.diffuse.rgb;
    let ambient = mix(gnd_col, sky_col, hemi);
    let vlit = base_col * (ambient + sun_col * ndotl + fill_col * fill);

    // Lightweight vertex Blinn-Phong sheen + Fresnel rim matching M16 close-up lacquer.
    let h = normalize(l + v);
    let ndh = max(dot(wn, h), 0.0);
    let ndh2 = ndh * ndh;
    let ndh4 = ndh2 * ndh2;
    let ndh16 = ndh4 * ndh4 * ndh4 * ndh4;
    let omv = 1.0 - max(dot(wn, v), 0.0);
    let fres = omv * omv * omv;
    let sp = max(in.normal.w, 0.0);
    let env_rim = mix(gnd_col, sky_col * 1.45, hemi) * (0.14 + fres * 0.42) * sp;
    let spec_add = draw.specular.rgb * (sp * ndh16 * 0.85) + env_rim + draw.emissive.rgb;

    var fog = 0.0;
    if (is_outdoor && frame.fog_range.y > frame.fog_range.x) {
        let max_fog = select(0.55, frame.fog_range.z, frame.fog_range.z > 0.0);
        fog = clamp((dist - frame.fog_range.x) / (frame.fog_range.y - frame.fog_range.x), 0.0, max_fog) * 0.65;
    }

    var out: VsOut;
    out.clip_pos = clip;
    out.lit_fog = vec4<f32>(vlit, fog);
    out.spec_add = spec_add;
    out.uv = in.uv;
    return out;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let tex = textureSample(u_tex, u_smp, in.uv);
    let lit = clamp(tex.rgb * in.lit_fog.rgb + in.spec_add, vec3<f32>(0.0), vec3<f32>(1.0));
    return vec4<f32>(mix(lit, frame.fog_color.rgb, in.lit_fog.w), 1.0);
}
