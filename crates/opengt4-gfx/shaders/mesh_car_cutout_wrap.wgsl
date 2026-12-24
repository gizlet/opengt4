// Alpha-tested car cutout variant (separated from opaque shader to preserve Early-Z).
struct FrameUniforms {
    view_proj: mat4x4<f32>,
    eye_pos: vec4<f32>,
    sun_dir: vec4<f32>,
    fog_range: vec4<f32>, // xy = near/far, z = max_fog, w = atlas max_grad.x
    fog_color: vec4<f32>, // xyz = fog RGB, w = atlas max_grad.y
    params: vec4<i32>,    // x = mode (0=tex,1=clay,2=normals), y = is_course
};

struct DrawUniforms {
    model: mat4x4<f32>,
    diffuse: vec4<f32>,
    specular: vec4<f32>, // xyz = spec tint, w = atlas max_grad.y
    emissive: vec4<f32>, // xyz = emissive RGB, w = atlas max_grad.x
    flags: vec4<i32>,    // x = use_tex, y = alpha_mode (0=opaque,2=blend), z = unlit
};

@group(0) @binding(0) var<uniform> frame: FrameUniforms;
@group(0) @binding(1) var<uniform> draw: DrawUniforms;
@group(1) @binding(0) var u_tex: texture_2d<f32>;
@group(1) @binding(1) var u_smp: sampler;
@group(1) @binding(2) var u_env_tex: texture_2d<f32>;
@group(1) @binding(3) var u_env_smp: sampler;

struct VsIn {
    @location(0) pos: vec3<f32>,
    @location(1) normal: vec4<f32>, // xyz = normal, w = per-vertex specular factor [0..1]
    @location(2) uv: vec2<f32>,
    @location(3) color: vec4<f32>,
    @location(4) uv_rect: vec4<f32>, // xy = tile origin, zw = +/- tile size (+ repeat, - clamp)
};

struct VsOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) view_dir_fog: vec4<f32>,
    @location(1) normal_spec: vec4<f32>,
    @location(2) uv: vec2<f32>,
    @location(3) color: vec4<f32>,
    @location(4) @interpolate(flat) uv_rect: vec4<f32>,
};

@vertex
fn vs_main(in: VsIn) -> VsOut {
    let wp = draw.model * vec4<f32>(in.pos, 1.0);
    let nmat = mat3x3<f32>(draw.model[0].xyz, draw.model[1].xyz, draw.model[2].xyz);
    var clip = frame.view_proj * wp;
    // Remap OpenGL-style [-1, 1] perspective Z into game-kit-gfx's [0, 1] clip depth.
    clip.z = clip.z * 0.5 + clip.w * 0.5;

    let to_eye = frame.eye_pos.xyz - wp.xyz;
    let dist = max(length(to_eye), 0.0001);
    var vdir = to_eye / dist;
    var wn = nmat * in.normal.xyz;
    if (draw.flags.w != 0) {
        wn.y = -wn.y;
        vdir.y = -vdir.y;
    }
    var fog = 0.0;
    if ((frame.params.y != 0 || frame.params.w != 0) && frame.fog_range.y > frame.fog_range.x) {
        let max_fog = select(0.55, frame.fog_range.z, frame.fog_range.z > 0.0);
        fog = clamp((dist - frame.fog_range.x) / (frame.fog_range.y - frame.fog_range.x), 0.0, max_fog);
    }

    // Recover PS2 [0..2.0) overbright RGB encoded as u8 / 128.0 via UByte4Norm.
    let col = vec4<f32>(in.color.rgb * (255.0 / 128.0), in.color.a);

    var out: VsOut;
    out.clip_pos = clip;
    out.view_dir_fog = vec4<f32>(vdir, fog);
    out.normal_spec = vec4<f32>(wn, max(in.normal.w, 0.0));
    out.uv = in.uv;
    out.color = col;
    out.uv_rect = in.uv_rect;
    return out;
}

// Note: NO `discard` in this shader so Mali/PowerVR GPUs keep hardware Early-Z / HSR enabled
// for all opaque car & showroom geometry. Cutout car parts use `mesh_car_cutout_wrap.wgsl`.
@fragment
fn fs_main(in: VsOut, @builtin(front_facing) front_facing: bool) -> @location(0) vec4<f32> {
    // Compute derivatives & wrapped atlas sample in uniform control flow.
    let sz = abs(in.uv_rect.zw);
    let lu = select(clamp(in.uv.x, 0.0, 1.0), fract(in.uv.x), in.uv_rect.z >= 0.0);
    let lv = select(clamp(in.uv.y, 0.0, 1.0), fract(in.uv.y), in.uv_rect.w >= 0.0);
    let auv = in.uv_rect.xy + vec2<f32>(lu, lv) * sz;
    let mg = vec2<f32>(draw.emissive.w, draw.specular.w);
    let dx = clamp(dpdx(in.uv) * sz, -mg, mg);
    let dy = clamp(dpdy(in.uv) * sz, -mg, mg);
    let tex = textureSampleGrad(u_tex, u_smp, auv, dx, dy);

    var n = normalize(in.normal_spec.xyz);
    if (!front_facing) {
        n = -n;
    }
    let mode = frame.params.x;
    let is_course = frame.params.y != 0;
    if (mode == 2) {
        return vec4<f32>(n * 0.5 + vec3<f32>(0.5), 1.0);
    }

    let use_tex = draw.flags.x != 0;
    let alpha_mode = draw.flags.y;
    let unlit = draw.flags.z != 0;

    var base = vec3<f32>(0.80, 0.82, 0.86);
    var out_alpha = 1.0;
    if (mode == 0) {
        if (use_tex && tex.a < 0.20) {
            discard;
        }
        base = in.color.rgb * draw.diffuse.rgb;
        if (use_tex) {
            base = base * tex.rgb;
            if (alpha_mode == 2) {
                out_alpha = in.color.a * draw.diffuse.a * tex.a;
            }
        } else if (alpha_mode != 0) {
            out_alpha = in.color.a * draw.diffuse.a;
        }
    }

    var lit: vec3<f32>;
    if (unlit) {
        lit = base + draw.emissive.rgb;
    } else {
        let env_mode = frame.params.z;
        let is_outdoor = frame.params.w != 0;
        let l = frame.sun_dir.xyz;
        let ndotl = max(dot(n, l), 0.0);
        let fill = max(dot(n, vec3<f32>(-l.x * 0.94, 0.34, -l.z * 0.94)), 0.0);
        let hemi = n.y * 0.5 + 0.5;
        var sky_col = select(vec3<f32>(0.42, 0.46, 0.52), vec3<f32>(0.62, 0.70, 0.82), is_course);
        var gnd_col = select(vec3<f32>(0.17, 0.18, 0.21), vec3<f32>(0.36, 0.34, 0.31), is_course);
        var sun_col = select(vec3<f32>(0.94, 0.91, 0.86) * 0.82, vec3<f32>(1.06, 1.02, 0.95) * 0.98, is_course);
        var fill_col = select(vec3<f32>(0.36, 0.39, 0.44) * 0.24, vec3<f32>(0.42, 0.48, 0.58) * 0.30, is_course);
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
        let ambient = mix(gnd_col, sky_col, hemi);
        lit = base * (ambient + sun_col * ndotl + fill_col * fill);
        if (!is_course && mode == 0) {
            let v = in.view_dir_fog.xyz;
            let h = normalize(l + v);
            let spec_rgb = draw.specular.rgb * in.normal_spec.w;
            let spec_lum = max(spec_rgb.r, max(spec_rgb.g, spec_rgb.b));
            let ndh = max(dot(n, h), 0.0);
            let ndh2 = ndh * ndh;
            let ndh4 = ndh2 * ndh2;
            let ndh8 = ndh4 * ndh4;
            let ndh16 = ndh8 * ndh8;
            let ndh64 = ndh16 * ndh16 * ndh16 * ndh16;
            let omv = 1.0 - max(dot(n, v), 0.0);
            let fresnel = omv * omv * omv;
            let rv = reflect(-v, n);
            let p = rv.x / (abs(rv.x) + abs(rv.z) + 0.0001);
            let env_u = select(0.75 - p * 0.25, 0.25 + p * 0.25, rv.z >= 0.0);
            let env_v = clamp(0.5 - rv.y * 0.48, 0.02, 0.98);
            let env_refl = textureSample(u_env_tex, u_env_smp, vec2<f32>(env_u, env_v)).rgb;
            let coat = smoothstep(0.14, 0.85, spec_lum);
            let refl_gain = (0.14 + fresnel * 0.72) * (0.04 + coat * 0.96);
            lit = lit
                + base * spec_lum * ndh8 * 0.20
                + spec_rgb * ndh64 * 1.18
                + env_refl * refl_gain;
        }
        lit = lit + draw.emissive.rgb;
        if (!is_course) {
            let peak = max(lit.r, max(lit.g, lit.b));
            if (peak > 0.72) {
                let over = peak - 0.72;
                let compressed = 0.72 + over / (1.0 + over * 1.45);
                lit = lit * (compressed / peak);
            }
        }
        if (is_course || is_outdoor) {
            let fog_w = in.view_dir_fog.w * select(1.0, 0.65, !is_course);
            lit = mix(lit, frame.fog_color.rgb, fog_w);
        }
    }

    let clamped = clamp(lit, vec3<f32>(0.0), vec3<f32>(1.0));
    let luma = dot(clamped, vec3<f32>(0.299, 0.587, 0.114));
    let sat = select(1.06, 1.0, unlit);
    let graded = clamp(mix(vec3<f32>(luma), clamped, sat), vec3<f32>(0.0), vec3<f32>(1.0));
    return vec4<f32>(graded, clamp(out_alpha, 0.0, 1.0));
}
