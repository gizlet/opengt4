// Post-opaque fullscreen atmospheric sky dome & studio backdrop at z = 1.0 (Early-Z skipped
// behind all opaque geometry). Single triangle, zero texture samples, FP16-safe for GLES3.

struct SkyUniforms {
    top: vec4<f32>,       // xyz = zenith RGB, w = mode (0=day, 1=dusk, 2=night, 3=overcast, 4=showroom, 5=viewer)
    bottom: vec4<f32>,    // xyz = horizon RGB, w = cloud_amount (0..1)
    sun: vec4<f32>,       // xyz = world sun_dir, w = sun_intensity
    cam_right: vec4<f32>, // xyz = right * tan(fov_x / 2)
    cam_up: vec4<f32>,    // xyz = up * tan(fov_y / 2)
    cam_fwd: vec4<f32>,   // xyz = unit forward, w = 1.0 on GLES/handheld (lightweight sky)
};

@group(0) @binding(0) var<uniform> sky: SkyUniforms;

struct VsOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) ndc: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> VsOut {
    let x = select(-1.0, 3.0, vid == 1u);
    let y = select(-1.0, 3.0, vid == 2u);
    var out: VsOut;
    out.ndc = vec2<f32>(x, y);
    out.clip_pos = vec4<f32>(x, y, 1.0, 1.0);
    return out;
}

fn hash21(p: vec2<f32>) -> f32 {
    let q = fract(p * vec2<f32>(0.1031, 0.1030));
    let r = q + vec2<f32>(dot(q, q.yx + vec2<f32>(33.33)));
    return fract((r.x + r.y) * r.x);
}

fn cloud_noise(p: vec2<f32>) -> f32 {
    let i = floor(p);
    let f = fract(p);
    let u = f * f * (vec2<f32>(3.0) - f * 2.0);
    let a = hash21(i);
    let b = hash21(i + vec2<f32>(1.0, 0.0));
    let c = hash21(i + vec2<f32>(0.0, 1.0));
    let d = hash21(i + vec2<f32>(1.0, 1.0));
    return mix(mix(a, b, u.x), mix(c, d, u.x), u.y);
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let mode = i32(sky.top.w + 0.5);

    // Showroom studio backdrop: authentic PS2 GT4 neutral charcoal-silver photography cyclorama.
    if (mode == 4) {
        let uv = in.ndc * 0.5 + vec2<f32>(0.5);
        let wall_t = smoothstep(0.36, 0.96, uv.y);
        var col = mix(sky.bottom.rgb, sky.top.rgb, wall_t);
        let d_spot = (uv - vec2<f32>(0.52, 0.56)) * vec2<f32>(1.15, 1.55);
        let spot = clamp(1.0 - dot(d_spot, d_spot) * 1.08, 0.0, 1.0);
        let cove = smoothstep(0.32, 0.58, uv.y);
        col = col + vec3<f32>(0.21, 0.215, 0.225) * (spot * spot * cove);
        let vig = clamp(1.0 - dot(in.ndc * vec2<f32>(0.58, 0.48), in.ndc * vec2<f32>(0.58, 0.48)) * 0.42, 0.54, 1.0);
        return vec4<f32>(clamp(col * vig, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
    }

    // Viewer neutral studio gradient.
    if (mode == 5) {
        let uv = in.ndc * 0.5 + vec2<f32>(0.5);
        var col = mix(sky.bottom.rgb, sky.top.rgb, clamp(uv.y, 0.0, 1.0));
        let r2 = dot(in.ndc, in.ndc);
        let glow = clamp(1.0 - r2 * 0.55, 0.0, 1.0);
        col = col + vec3<f32>(0.05, 0.07, 0.10) * glow;
        return vec4<f32>(clamp(col, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
    }

    let rd = normalize(sky.cam_fwd.xyz + in.ndc.x * sky.cam_right.xyz + in.ndc.y * sky.cam_up.xyz);
    let elev = clamp(rd.y, 0.0, 1.0);
    var col = mix(sky.bottom.rgb, sky.top.rgb, sqrt(elev));

    // Soft bright atmospheric scattering band right at the horizon.
    let haze = 1.0 - clamp(elev * 4.8, 0.0, 1.0);
    let haze_k = select(0.20, 0.30, mode == 1);
    col = col + sky.bottom.rgb * (haze * haze * haze_k);

    // Sun halo + disc for clear day and golden-hour dusk skies.
    let sun_int = sky.sun.w;
    if (sun_int > 0.01 && (mode == 0 || mode == 1)) {
        let sd = max(dot(rd, sky.sun.xyz), 0.0);
        let sd2 = sd * sd;
        let sd4 = sd2 * sd2;
        let sd8 = sd4 * sd4;
        let sd32 = sd8 * sd8 * sd8 * sd8;
        let halo_col = select(vec3<f32>(1.0, 0.92, 0.78), vec3<f32>(1.0, 0.54, 0.24), mode == 1);
        let disc_col = select(vec3<f32>(1.0, 0.98, 0.90), vec3<f32>(1.0, 0.84, 0.56), mode == 1);
        let d_sun = rd - sky.sun.xyz;
        let ang2 = dot(d_sun, d_sun);
        let disc = (1.0 - smoothstep(0.0008, 0.0028, ang2)) * smoothstep(-0.02, 0.04, rd.y);
        col = col + halo_col * (sd8 * 0.22 + sd32 * 0.42) * sun_int + disc_col * disc * (1.25 * sun_int);
    }

    // Layered wispy clouds on a flat dome projection (day / dusk / overcast).
    let cloud_amt = sky.bottom.w;
    if (cloud_amt > 0.01 && rd.y > 0.02 && mode != 2) {
        let cp = rd.xz * (2.6 / (rd.y + 0.22)) + vec2<f32>(4.2, -1.7);
        let n1 = cloud_noise(cp * 0.85);
        var fbm = n1;
        if (sky.cam_fwd.w < 0.5) {
            let n2 = cloud_noise(cp * 1.95 + vec2<f32>(n1 * 0.9, -0.6));
            fbm = n1 * 0.65 + n2 * 0.35;
        }
        let lo_th = select(0.54, 0.36, mode == 3);
        let hi_th = select(0.84, 0.76, mode == 3);
        let mask = smoothstep(lo_th, hi_th, fbm) * smoothstep(0.02, 0.22, rd.y) * cloud_amt;
        var c_col = vec3<f32>(0.96, 0.97, 0.99);
        if (mode == 1) {
            c_col = vec3<f32>(0.86, 0.54, 0.40);
        } else if (mode == 3) {
            c_col = mix(vec3<f32>(0.50, 0.54, 0.60), vec3<f32>(0.78, 0.81, 0.85), n1);
        }
        col = mix(col, c_col, mask * select(0.55, 0.72, mode == 3));
    }

    // Night sky: subtle warm city-glow along horizon + sparse starfield overhead.
    if (mode == 2) {
        let city = 1.0 - clamp(elev * 6.5, 0.0, 1.0);
        col = col + vec3<f32>(0.14, 0.09, 0.05) * (city * city);
        if (rd.y > select(0.14, 0.26, sky.cam_fwd.w > 0.5)) {
            let sp = rd.xz * (55.0 / (rd.y + 0.45));
            let cell = floor(sp);
            let f = fract(sp) - vec2<f32>(0.5);
            let rnd = hash21(cell);
            if (rnd > 0.985) {
                let d2 = dot(f, f);
                let star = clamp(1.0 - d2 * 28.0, 0.0, 1.0) * smoothstep(0.14, 0.42, rd.y);
                let bright = (rnd - 0.985) * 66.0;
                col = col + vec3<f32>(0.85, 0.90, 1.0) * (star * star * bright * 0.85);
            }
        }
    }

    // Pitch-accurate dark-ground fade at/below horizon so sub-pixel road seams never flash bright.
    if (rd.y < 0.02) {
        let g = smoothstep(0.02, -0.07, rd.y);
        var gnd = vec3<f32>(0.18, 0.19, 0.20);
        if (mode == 2) {
            gnd = vec3<f32>(0.03, 0.03, 0.05);
        } else if (mode == 1) {
            gnd = vec3<f32>(0.09, 0.08, 0.09);
        }
        col = mix(col, gnd, g);
    }

    return vec4<f32>(clamp(col, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}
