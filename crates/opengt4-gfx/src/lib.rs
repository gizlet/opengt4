//! Minimal dual OpenGL 3.3 Core (macOS) / OpenGL ES 3.0 (Linux AArch64) viewer,
//! batched race renderer, 2D HUD, offscreen PPM capture, and software audio mixer.

pub mod audio;
pub mod gl;
pub mod hud2d;
pub mod renderer;
pub mod sdl;
pub mod shader;

pub use audio::{AudioMixer, EngineAudioState, SfxEvent, SAMPLE_RATE};
pub use hud2d::Hud2D;
pub use renderer::{CarGpuHandle, CarRender, ParticleRender, Renderer, ShadingMode};
