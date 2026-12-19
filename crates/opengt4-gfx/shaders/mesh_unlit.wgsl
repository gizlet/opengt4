// Ultra-lean unlit textured mesh shader (batched quads: shadows, skidmarks, brake glows,
// particles, plus non-wrapped sky dome & horizon layers).
// Zero normals, zero lighting branches, zero EnvMap fetch, zero discard.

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
    @location(1) normal: vec4<f32>,
    @location(2) uv: vec2<f32>,
    @location(3) color: vec4<f32>,
};

struct VsOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) col: vec4<f32>,
    @location(1) uv: vec2<f32>,
};

@vertex
fn vs_main(in: VsIn) -> VsOut {
    let wp = draw.model * vec4<f32>(in.pos, 1.0);
    var clip = frame.view_proj * wp;
    clip.z = clip.z * 0.5 + clip.w * 0.5;
    let vcol = vec4<f32>(in.color.rgb * (255.0 / 128.0), in.color.a) * draw.diffuse;

    var out: VsOut;
    out.clip_pos = clip;
    out.col = vcol;
    out.uv = in.uv;
    return out;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let tex = textureSample(u_tex, u_smp, in.uv);
    let rgb = clamp(tex.rgb * in.col.rgb + draw.emissive.rgb, vec3<f32>(0.0), vec3<f32>(1.0));
    let alpha = select(1.0, clamp(tex.a * in.col.a, 0.0, 1.0), draw.flags.y != 0);
    return vec4<f32>(rgb, alpha);
}
