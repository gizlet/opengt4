//! Minimal dual OpenGL 3.3 Core (macOS) / OpenGL ES 3.0 (Linux AArch64) viewer,
//! and offscreen PPM capture backed by `game-kit-host`, plus batched race renderer,
//! 2D HUD, and procedural software audio mixer.

pub mod audio;
pub use game_kit_host::{gl, sdl};
pub mod hud2d;
pub mod renderer;
pub mod shader;

pub use audio::{AudioMixer, EngineAudioState, SfxEvent, SAMPLE_RATE};
pub use hud2d::Hud2D;
pub use renderer::{CarGpuHandle, CarRender, ParticleRender, Renderer, ShadingMode};
