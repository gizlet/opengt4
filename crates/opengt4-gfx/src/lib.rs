//! Backend-agnostic `game-kit-gfx` RHI viewer (OpenGL 3.3 Core / GLES 3.0 / Vulkan 1.3),
//! batched race renderer, 2D HUD, offscreen PPM capture, and procedural software audio mixer.

pub mod audio;
pub use game_kit_gfx as gfx;
pub use game_kit_host::sdl;
pub mod hud2d;
pub mod renderer;
pub mod shader;

pub use audio::{AudioMixer, EngineAudioState, SfxEvent, SAMPLE_RATE};
pub use hud2d::Hud2D;
pub use renderer::{CarGpuHandle, CarRender, ParticleRender, Renderer, ShadingMode};
