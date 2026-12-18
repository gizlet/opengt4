struct FrameUniforms {
    view_proj: mat4x4<f32>,
    eye_pos: vec4<f32>,
    sun_dir: vec4<f32>,
    fog_range: vec4<f32>, // xy = near/far, z = max_fog
    fog_color: vec4<f32>, // xyz = fog RGB
    params: vec4<i32>,    // x = mode (0=tex,1=clay,2=normals), y = is_course
};

struct DrawUniforms {
    model: mat4x4<f32>,
    diffuse: vec4<f32>,
    specular: vec4<f32>,
    emissive: vec4<f32>,
    flags: vec4<i32>, // x = use_tex, y = alpha_mode (0=opaque,1=cutout,2=blend), z = unlit
};

@group(0) @binding(0) var<uniform> frame: FrameUniforms;
@group(0) @binding(1) var<uniform> draw: DrawUniforms;
@group(1) @binding(0) var u_tex: texture_2d<f32>;
@group(1) @binding(1) var u_smp: sampler;

struct VsIn {
    @location(0) pos: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) uv: vec2<f32>,
    @location(3) color: vec4<f32>,
};

struct VsOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) view_dir_fog: vec4<f32>, // xyz = unit view dir (highp), w = fog factor [0..max]
    @location(1) normal: vec3<f32>,
    @location(2) uv: vec2<f32>,
    @location(3) color: vec4<f32>,
};

@vertex
fn vs_main(in: VsIn) -> VsOut {
    let wp = draw.model * vec4<f32>(in.pos, 1.0);
    let nmat = mat3x3<f32>(draw.model[0].xyz, draw.model[1].xyz, draw.model[2].xyz);
    var clip = frame.view_proj * wp;
    // Remap opengt4's OpenGL-style [-1, 1] perspective Z into game-kit-gfx's [0, 1] clip depth.
    clip.z = clip.z * 0.5 + clip.w * 0.5;

    // Compute view direction and distance fog in highp vertex stage so GLES 3.0 mediump
    // fragments (FP16 ceiling 65,504) never overflow length() on courses > 255 m across.
    let to_eye = frame.eye_pos.xyz - wp.xyz;
    let dist = max(length(to_eye), 0.0001);
    let vdir = to_eye / dist;
    var fog = 0.0;
    if (frame.params.y != 0 && frame.fog_range.y > frame.fog_range.x) {
        let max_fog = select(0.42, frame.fog_range.z, frame.fog_range.z > 0.0);
        fog = clamp((dist - frame.fog_range.x) / (frame.fog_range.y - frame.fog_range.x), 0.0, max_fog);
    }

    var out: VsOut;
    out.clip_pos = clip;
    out.view_dir_fog = vec4<f32>(vdir, fog);
    out.normal = nmat * in.normal;
    out.uv = in.uv;
    out.color = in.color;
    return out;
}

@fragment
fn fs_main(in: VsOut, @builtin(front_facing) front_facing: bool) -> @location(0) vec4<f32> {
    var n = normalize(in.normal);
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

    // Sample unconditionally outside non-uniform branches for strict WGSL/Vulkan compliance.
    let tex = textureSample(u_tex, u_smp, in.uv);

    var base = vec3<f32>(0.80, 0.82, 0.86);
    var out_alpha = 1.0;
    if (mode == 0) {
        base = in.color.rgb * draw.diffuse.rgb;
        if (use_tex) {
            base = base * tex.rgb;
            if (alpha_mode == 1) {
                if (tex.a < 0.25) {
                    discard;
                }
            } else if (alpha_mode == 2) {
                out_alpha = in.color.a * draw.diffuse.a * tex.a;
            }
        } else if (alpha_mode != 0) {
            out_alpha = in.color.a * draw.diffuse.a;
        }
    }

    var lit: vec3<f32>;
    if (unlit) {
        lit = base + draw.emissive.rgb;
    } else if (is_course && mode == 0) {
        // Fast path for course fragments (~85% of screen pixels): skip specular/Fresnel/pow.
        let l = frame.sun_dir.xyz;
        let ndotl = max(dot(n, l), 0.0);
        let hemi = n.y * 0.5 + 0.5;
        let sun_tint = mix(vec3<f32>(0.84, 0.89, 0.96), vec3<f32>(1.18, 1.15, 1.07), ndotl * 0.55 + hemi * 0.45);
        let raw = clamp(base * sun_tint * 1.62 + draw.emissive.rgb, vec3<f32>(0.0), vec3<f32>(1.0));
        // Cheap quadratic approximation of pow(raw, 0.88) for Mali-G31 FP16 ALU speed.
        lit = raw * (vec3<f32>(1.20) - raw * 0.20);
        lit = mix(lit, frame.fog_color.rgb, in.view_dir_fog.w);
    } else {
        let l = frame.sun_dir.xyz;
        let ndotl = max(dot(n, l), 0.0);
        let fill = max(dot(n, vec3<f32>(-l.x * 0.94, 0.34, -l.z * 0.94)), 0.0);
        let hemi = n.y * 0.5 + 0.5;
        let sky_col = select(vec3<f32>(0.56, 0.62, 0.72), vec3<f32>(0.62, 0.70, 0.82), is_course);
        let gnd_col = select(vec3<f32>(0.24, 0.25, 0.29), vec3<f32>(0.36, 0.34, 0.31), is_course);
        let ambient = mix(gnd_col, sky_col, hemi);
        lit = base * (ambient + vec3<f32>(1.06, 1.02, 0.95) * ndotl * 0.98 + vec3<f32>(0.42, 0.48, 0.58) * fill * 0.30);
        if (!is_course && mode == 0) {
            let v = in.view_dir_fog.xyz;
            let h = normalize(l + v);
            let spec = pow(max(dot(n, h), 0.0), 48.0);
            let omv = 1.0 - max(dot(n, v), 0.0);
            let fresnel = omv * omv * omv;
            let spec_lum = max(draw.specular.r, max(draw.specular.g, draw.specular.b));
            let refl_y = clamp(reflect(-v, n).y * 0.5 + 0.5, 0.0, 1.0);
            let env_refl = mix(vec3<f32>(0.18, 0.20, 0.25), vec3<f32>(0.80, 0.90, 1.0), refl_y);
            lit = lit + draw.specular.rgb * spec * 0.80 + env_refl * fresnel * (0.42 * spec_lum);
        }
        lit = lit + draw.emissive.rgb;
        if (is_course) {
            lit = mix(lit, frame.fog_color.rgb, in.view_dir_fog.w);
        }
    }

    return vec4<f32>(clamp(lit, vec3<f32>(0.0), vec3<f32>(1.0)), clamp(out_alpha, 0.0, 1.0));
}
