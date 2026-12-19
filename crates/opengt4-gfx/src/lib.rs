//! Backend-agnostic `game-kit-gfx` RHI viewer (OpenGL 3.3 Core / GLES 3.0 / Vulkan 1.3),
//! batched race renderer, CJK-capable 2D HUD, offscreen PPM capture, and streaming audio mixer.

pub mod audio;
pub use game_kit_gfx as gfx;
pub use game_kit_host::{font, input, sdl};
pub mod hud2d;
pub mod modelface;
pub mod renderer;
pub mod shader;

pub use audio::{AudioMixer, EngineAudioState, SfxEvent, SAMPLE_RATE};
pub use hud2d::Hud2D;
pub use modelface::{bake_model_face, BakedModelIcon};
pub use renderer::{
    mirror_rect_px, CarGpuHandle, CarRender, FrameStats, ParticleRender, QualityPreset, Renderer,
    ShadingMode,
};
