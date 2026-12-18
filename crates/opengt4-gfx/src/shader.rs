//! Precompiled `game-kit-gfx` shader bundles (SPIR-V, GLSL 330 core, GLSL 300 es) generated from
//! `shaders/{mesh,sky,hud}.wgsl` via `game-kit-shader`, plus std140-aligned uniform structs.

#[rustfmt::skip]
#[path = "shaders_gen.rs"]
mod generated;

pub use generated::{HUD, MESH, SKY};

#[derive(Clone, Copy)]
#[repr(C)]
pub struct FrameUniforms {
    pub view_proj: [f32; 16],
    pub eye_pos: [f32; 4],
    pub sun_dir: [f32; 4],
    pub fog_range: [f32; 4],
    pub params: [i32; 4], // [mode, is_course, 0, 0]
}

#[derive(Clone, Copy)]
#[repr(C)]
pub struct DrawUniforms {
    pub model: [f32; 16],
    pub diffuse: [f32; 4],
    pub specular: [f32; 4],
    pub emissive: [f32; 4],
    pub flags: [i32; 4], // [use_tex, alpha_mode, unlit, 0]
}

#[derive(Clone, Copy)]
#[repr(C)]
pub struct SkyUniforms {
    pub top: [f32; 4],
    pub bottom_horizon: [f32; 4],
}

#[derive(Clone, Copy)]
#[repr(C)]
pub struct HudUniforms {
    pub screen: [f32; 4],
}

game_kit_gfx::impl_gfx_pod!(FrameUniforms, DrawUniforms, SkyUniforms, HudUniforms);
