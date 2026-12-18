//! Minimal dual OpenGL 3.3 Core (macOS) / OpenGL ES 3.0 (Linux AArch64) viewer
//! and offscreen PPM renderer backed by raw C-ABI SDL2.

pub mod gl;
pub mod renderer;
pub mod sdl;
pub mod shader;

pub use renderer::{Renderer, ShadingMode};
