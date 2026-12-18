//! Single-draw-call 2D HUD & menu renderer (pixel coordinates, origin top-left).
//! Uses `game_kit_host::font::FontAtlas` (dynamic CJK + Latin TTF glyph cache
//! discovering `$GIZLET_FONT_DIR` first, with embedded 8×8 ASCII fallback) and
//! its solid white corner texel so all shapes and text batch into 1 draw call.

use game_kit_gfx::{
    slice_as_bytes, upload_font_atlas_dirty, Bindings, BlendState, BufferDesc, BufferId,
    BufferKind, BufferUsage, CullMode, DepthState, Filter, GfxDevice, Pass, PipelineDesc,
    PipelineId, Primitive, SamplerDesc, ShaderId, TextureDesc, TextureFormat, TextureId,
    TextureMip, VertexAttr, VertexBufferLayout, VertexFormat, VertexStep, Wrap,
};
use game_kit_host::font::{FontAtlas, FontConfig};

use crate::shader::{HudUniforms, HUD};

const FLOATS_PER_VERT: usize = 8; // x, y, u, v, r, g, b, a

/// Batched 2D vertex stream (`x, y, u, v, r, g, b, a` = 8 floats per vertex).
pub struct Hud2D {
    verts: Vec<f32>,
    vbo: BufferId,
    vbo_cap_bytes: usize,
    shader: ShaderId,
    pipe: PipelineId,
    atlas: FontAtlas,
    atlas_tex: TextureId,
    white_uv: (f32, f32),
}

impl Hud2D {
    pub fn new(gpu: &mut GfxDevice, font_cfg: &FontConfig) -> Result<Self, String> {
        let shader = gpu.create_shader(&HUD)?;
        let layout = [VertexBufferLayout {
            stride: (FLOATS_PER_VERT * std::mem::size_of::<f32>()) as u32,
            step: VertexStep::PerVertex,
            attrs: &[
                VertexAttr { location: 0, offset: 0, format: VertexFormat::Float2 },
                VertexAttr { location: 1, offset: 8, format: VertexFormat::Float2 },
                VertexAttr { location: 2, offset: 16, format: VertexFormat::Float4 },
            ],
        }];
        let pipe = gpu.create_pipeline(&PipelineDesc {
            shader,
            vertex_buffers: &layout,
            primitive: Primitive::Triangles,
            cull: CullMode::None,
            depth: DepthState::DISABLED,
            blend: Some(BlendState::ALPHA),
            has_depth_attachment: true,
            label: "hud2d",
            ..Default::default()
        })?;
        let init_cap = 65_536 * std::mem::size_of::<f32>();
        let vbo = gpu.create_buffer(&BufferDesc {
            kind: BufferKind::Vertex,
            usage: BufferUsage::Stream,
            size: init_cap,
            data: None,
            label: "hud2d_vbo",
        })?;
        let mut atlas = FontAtlas::from_config(font_cfg);
        let (aw, ah) = atlas.atlas_dims();
        let init_rgba = atlas.initial_rgba();
        let _ = atlas.take_dirty_rows();
        let filter = if atlas.is_ttf() { Filter::Linear } else { Filter::Nearest };
        let atlas_tex = gpu.create_texture(&TextureDesc {
            width: aw as u32,
            height: ah as u32,
            format: TextureFormat::Rgba8,
            sampler: SamplerDesc {
                min_filter: filter,
                mag_filter: filter,
                mip_filter: None,
                wrap_u: Wrap::ClampToEdge,
                wrap_v: Wrap::ClampToEdge,
            },
            mips: &[TextureMip {
                width: aw as u32,
                height: ah as u32,
                data: &init_rgba,
            }],
            generate_mipmaps: false,
            label: "hud2d_font_atlas",
        })?;
        let white_uv = atlas.white_uv();
        Ok(Self {
            verts: Vec::with_capacity(65_536),
            vbo,
            vbo_cap_bytes: init_cap,
            shader,
            pipe,
            atlas,
            atlas_tex,
            white_uv,
        })
    }

    pub fn font_name(&self) -> &str {
        self.atlas.font_name()
    }

    pub fn is_ttf(&self) -> bool {
        self.atlas.is_ttf()
    }

    pub fn clear(&mut self) {
        self.atlas.begin_frame();
        self.verts.clear();
    }

    #[inline]
    fn push_uv(&mut self, x: f32, y: f32, u: f32, v: f32, c: [f32; 4]) {
        self.verts
            .extend_from_slice(&[x, y, u, v, c[0], c[1], c[2], c[3]]);
    }

    #[inline]
    fn push(&mut self, x: f32, y: f32, c: [f32; 4]) {
        let (u, v) = self.white_uv;
        self.push_uv(x, y, u, v, c);
    }

    pub fn rect(&mut self, x: f32, y: f32, w: f32, h: f32, c: [f32; 4]) {
        if w <= 0.0 || h <= 0.0 || c[3] <= 0.001 {
            return;
        }
        let x1 = x + w;
        let y1 = y + h;
        self.push(x, y, c);
        self.push(x1, y, c);
        self.push(x1, y1, c);
        self.push(x, y, c);
        self.push(x1, y1, c);
        self.push(x, y1, c);
    }

    pub fn rect_vgrad(&mut self, x: f32, y: f32, w: f32, h: f32, top: [f32; 4], bot: [f32; 4]) {
        let x1 = x + w;
        let y1 = y + h;
        self.push(x, y, top);
        self.push(x1, y, top);
        self.push(x1, y1, bot);
        self.push(x, y, top);
        self.push(x1, y1, bot);
        self.push(x, y1, bot);
    }

    pub fn rect_outline(&mut self, x: f32, y: f32, w: f32, h: f32, t: f32, c: [f32; 4]) {
        self.rect(x, y, w, t, c);
        self.rect(x, y + h - t, w, t, c);
        self.rect(x, y + t, t, (h - 2.0 * t).max(0.0), c);
        self.rect(x + w - t, y + t, t, (h - 2.0 * t).max(0.0), c);
    }

    pub fn line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, thickness: f32, c: [f32; 4]) {
        let dx = x1 - x0;
        let dy = y1 - y0;
        let len = (dx * dx + dy * dy).sqrt();
        if len < 1e-3 {
            return;
        }
        let nx = -dy / len * (thickness * 0.5);
        let ny = dx / len * (thickness * 0.5);
        self.push(x0 + nx, y0 + ny, c);
        self.push(x0 - nx, y0 - ny, c);
        self.push(x1 - nx, y1 - ny, c);
        self.push(x0 + nx, y0 + ny, c);
        self.push(x1 - nx, y1 - ny, c);
        self.push(x1 + nx, y1 + ny, c);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn tri(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, x2: f32, y2: f32, c: [f32; 4]) {
        if c[3] <= 0.001 {
            return;
        }
        self.push(x0, y0, c);
        self.push(x1, y1, c);
        self.push(x2, y2, c);
    }

    pub fn circle(&mut self, cx: f32, cy: f32, r: f32, segs: usize, c: [f32; 4]) {
        let n = segs.max(6);
        for i in 0..n {
            let a0 = (i as f32) * std::f32::consts::TAU / n as f32;
            let a1 = ((i + 1) as f32) * std::f32::consts::TAU / n as f32;
            self.push(cx, cy, c);
            self.push(cx + a0.cos() * r, cy + a0.sin() * r, c);
            self.push(cx + a1.cos() * r, cy + a1.sin() * r, c);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn arc_ring(
        &mut self,
        cx: f32,
        cy: f32,
        r_in: f32,
        r_out: f32,
        a_start: f32,
        a_end: f32,
        segs: usize,
        c: [f32; 4],
    ) {
        if (a_end - a_start).abs() < 1e-4 {
            return;
        }
        let n = segs.max(2);
        for i in 0..n {
            let t0 = i as f32 / n as f32;
            let t1 = (i + 1) as f32 / n as f32;
            let a0 = a_start + (a_end - a_start) * t0;
            let a1 = a_start + (a_end - a_start) * t1;
            let (s0, c0) = a0.sin_cos();
            let (s1, c1) = a1.sin_cos();
            self.push(cx + c0 * r_in, cy + s0 * r_in, c);
            self.push(cx + c0 * r_out, cy + s0 * r_out, c);
            self.push(cx + c1 * r_out, cy + s1 * r_out, c);
            self.push(cx + c0 * r_in, cy + s0 * r_in, c);
            self.push(cx + c1 * r_out, cy + s1 * r_out, c);
            self.push(cx + c1 * r_in, cy + s1 * r_in, c);
        }
    }

    #[inline]
    fn map_scale(&self, scale: f32) -> f32 {
        // Legacy UI coordinates were tuned for a 5×7 font (7 px cap height per scale unit).
        if self.atlas.is_ttf() {
            (scale * 0.72).max(0.5)
        } else {
            (scale * 0.86).max(0.5)
        }
    }

    pub fn text_width(&self, s: &str, scale: f32) -> f32 {
        self.atlas.measure_text(s, self.map_scale(scale))
    }

    pub fn truncate_text(&self, s: &str, scale: f32, max_px: f32) -> String {
        self.atlas.truncate_to_width(s, self.map_scale(scale), max_px)
    }

    pub fn text(&mut self, s: &str, x: f32, y: f32, scale: f32, c: [f32; 4]) {
        if s.is_empty() || c[3] <= 0.001 {
            return;
        }
        let fs = self.map_scale(scale);
        let y_off = if self.atlas.is_ttf() { -scale * 1.1 } else { 0.0 };
        let verts = &mut self.verts;
        self.atlas
            .layout_text(x, y + y_off, fs, s, |x0, y0, x1, y1, u0, v0, u1, v1| {
                verts.extend_from_slice(&[
                    x0, y0, u0, v0, c[0], c[1], c[2], c[3],
                    x1, y0, u1, v0, c[0], c[1], c[2], c[3],
                    x1, y1, u1, v1, c[0], c[1], c[2], c[3],
                    x0, y0, u0, v0, c[0], c[1], c[2], c[3],
                    x1, y1, u1, v1, c[0], c[1], c[2], c[3],
                    x0, y1, u0, v1, c[0], c[1], c[2], c[3],
                ]);
            });
    }

    pub fn text_shadow(&mut self, s: &str, x: f32, y: f32, scale: f32, c: [f32; 4]) {
        let off = (scale * 0.55).clamp(1.0, 3.0);
        self.text(s, x + off, y + off, scale, [0.0, 0.0, 0.0, c[3] * 0.80]);
        self.text(s, x, y, scale, c);
    }

    pub fn text_center(&mut self, s: &str, cx: f32, y: f32, scale: f32, c: [f32; 4]) {
        let w = self.text_width(s, scale);
        self.text_shadow(s, cx - w * 0.5, y, scale, c);
    }

    pub fn text_right(&mut self, s: &str, rx: f32, y: f32, scale: f32, c: [f32; 4]) {
        let w = self.text_width(s, scale);
        self.text_shadow(s, rx - w, y, scale, c);
    }

    /// Upload dirty font atlas rows and queued HUD vertices before starting a render pass.
    pub fn upload(&mut self, gpu: &mut GfxDevice) -> u32 {
        upload_font_atlas_dirty(gpu, &mut self.atlas, self.atlas_tex);
        let count = (self.verts.len() / FLOATS_PER_VERT) as u32;
        if count > 0 {
            let bytes = slice_as_bytes(&self.verts);
            if bytes.len() > self.vbo_cap_bytes {
                let next_cap = bytes.len().next_power_of_two().max(self.vbo_cap_bytes * 2);
                gpu.destroy_buffer(self.vbo);
                if let Ok(buf) = gpu.create_buffer(&BufferDesc {
                    kind: BufferKind::Vertex,
                    usage: BufferUsage::Stream,
                    size: next_cap,
                    data: None,
                    label: "hud2d_vbo",
                }) {
                    self.vbo = buf;
                    self.vbo_cap_bytes = next_cap;
                }
            }
            gpu.update_buffer(self.vbo, bytes);
        }
        self.verts.clear();
        count
    }

    /// Emit the previously uploaded HUD batch inside an active render pass.
    pub fn draw(&self, pass: &mut Pass<'_>, vertex_count: u32, width: i32, height: i32) {
        if vertex_count == 0 {
            return;
        }
        pass.set_pipeline(self.pipe);
        pass.set_uniform(
            0,
            &HudUniforms {
                screen: [width.max(1) as f32, height.max(1) as f32, 0.0, 0.0],
            },
        );
        pass.set_bindings(&Bindings {
            vertex_buffers: &[self.vbo],
            textures: &[self.atlas_tex],
            ..Default::default()
        });
        pass.draw(0, vertex_count, 1);
    }

    pub fn destroy(&mut self, gpu: &mut GfxDevice) {
        gpu.destroy_buffer(self.vbo);
        gpu.destroy_texture(self.atlas_tex);
        gpu.destroy_pipeline(self.pipe);
        gpu.destroy_shader(self.shader);
        self.vbo = BufferId::INVALID;
        self.atlas_tex = TextureId::INVALID;
        self.pipe = PipelineId::INVALID;
        self.shader = ShaderId::INVALID;
    }
}
