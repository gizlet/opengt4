//! Precompiled `game-kit-gfx` shader bundles (SPIR-V, GLSL 330 core, GLSL 300 es) generated from
//! `shaders/{mesh,sky,hud,blit}.wgsl` via `game-kit-shader`, plus std140-aligned uniform structs.

#[rustfmt::skip]
#[path = "shaders_gen.rs"]
mod generated;

pub use generated::{
    BLIT, BLOOM_BLUR, BLOOM_EXTRACT, HUD, MESH, MESH_CAR_CUTOUT, MESH_CAR_CUTOUT_WRAP,
    MESH_CAR_FAST, MESH_COURSE, MESH_COURSE_BLEND, MESH_COURSE_BLEND_WRAP, MESH_COURSE_WRAP,
    MESH_CUTOUT, MESH_CUTOUT_WRAP, MESH_UNLIT, MESH_WRAP, SKY,
};

#[derive(Clone, Copy)]
#[repr(C)]
pub struct FrameUniforms {
    pub view_proj: [f32; 16],
    pub eye_pos: [f32; 4],   // [x, y, z, shadow_floor]
    pub sun_dir: [f32; 4],   // [x, y, z, course_gain]
    pub fog_range: [f32; 4], // [near, far, max_fog, max_grad_x]
    pub fog_color: [f32; 4], // [r, g, b, max_grad_y]
    pub params: [i32; 4],    // [mode, is_course, sky_mode, is_outdoor]
}

#[derive(Clone, Copy)]
#[repr(C)]
pub struct DrawUniforms {
    pub model: [f32; 16],
    pub diffuse: [f32; 4],
    pub specular: [f32; 4],  // [r, g, b, max_grad_y]
    pub emissive: [f32; 4],  // [r, g, b, max_grad_x]
    pub flags: [i32; 4], // [use_tex, alpha_mode, unlit, 0]
}

#[derive(Clone, Copy)]
#[repr(C)]
pub struct SkyUniforms {
    pub top: [f32; 4],       // xyz = zenith RGB, w = mode (0=day, 1=dusk, 2=night, 3=overcast, 4=showroom, 5=viewer)
    pub bottom: [f32; 4],    // xyz = horizon RGB, w = cloud_amount (0..1)
    pub sun: [f32; 4],       // xyz = world sun_dir, w = sun_intensity
    pub cam_right: [f32; 4], // xyz = right * tan(fov_x / 2)
    pub cam_up: [f32; 4],    // xyz = up * tan(fov_y / 2)
    pub cam_fwd: [f32; 4],   // xyz = unit forward, w = 1.0 on GLES/handheld (lightweight sky)
}

#[derive(Clone, Copy)]
#[repr(C)]
pub struct HudUniforms {
    pub screen: [f32; 4],
}

#[derive(Clone, Copy)]
#[repr(C)]
pub struct BlitUniforms {
    pub params: [f32; 4], // [flip_v, 0, 0, 0]
}

game_kit_gfx::impl_gfx_pod!(FrameUniforms, DrawUniforms, SkyUniforms, HudUniforms, BlitUniforms);
