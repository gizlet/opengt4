//! Single-draw-call 2D HUD & menu renderer (pixel coordinates, origin top-left).
//! Uses an embedded 5×7 bitmap font so zero external font files are needed on
//! macOS or ARM64 handhelds.

use game_kit_gfx::{
    slice_as_bytes, Bindings, BlendState, BufferDesc, BufferId, BufferKind, BufferUsage, CullMode,
    DepthState, GfxDevice, Pass, PipelineDesc, PipelineId, Primitive, ShaderId, VertexAttr,
    VertexBufferLayout, VertexFormat, VertexStep,
};

use crate::shader::{HudUniforms, HUD};

/// Batched 2D vertex stream (`x, y, r, g, b, a` = 6 floats per vertex).
pub struct Hud2D {
    verts: Vec<f32>,
    vbo: BufferId,
    shader: ShaderId,
    pipe: PipelineId,
}

impl Hud2D {
    pub fn new(gpu: &mut GfxDevice) -> Result<Self, String> {
        let shader = gpu.create_shader(&HUD)?;
        let layout = [VertexBufferLayout {
            stride: (6 * std::mem::size_of::<f32>()) as u32,
            step: VertexStep::PerVertex,
            attrs: &[
                VertexAttr {
                    location: 0,
                    offset: 0,
                    format: VertexFormat::Float2,
                },
                VertexAttr {
                    location: 1,
                    offset: 8,
                    format: VertexFormat::Float4,
                },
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
        let vbo = gpu.create_buffer(&BufferDesc {
            kind: BufferKind::Vertex,
            usage: BufferUsage::Stream,
            size: 65_536 * std::mem::size_of::<f32>(),
            data: None,
            label: "hud2d_vbo",
        })?;
        Ok(Self {
            verts: Vec::with_capacity(65_536),
            vbo,
            shader,
            pipe,
        })
    }

    pub fn clear(&mut self) {
        self.verts.clear();
    }

    #[inline]
    fn push(&mut self, x: f32, y: f32, c: [f32; 4]) {
        self.verts.extend_from_slice(&[x, y, c[0], c[1], c[2], c[3]]);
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

    pub fn text_width(s: &str, scale: f32) -> f32 {
        let chars = s.chars().count();
        if chars == 0 {
            0.0
        } else {
            (chars as f32 * 6.0 - 1.0) * scale
        }
    }

    pub fn text(&mut self, s: &str, mut x: f32, y: f32, scale: f32, c: [f32; 4]) {
        for ch in s.chars() {
            let bits = glyph_5x7(ch);
            for (row, &mask) in bits.iter().enumerate() {
                if mask == 0 {
                    continue;
                }
                for col in 0..5 {
                    if (mask & (1 << (4 - col))) != 0 {
                        self.rect(x + col as f32 * scale, y + row as f32 * scale, scale, scale, c);
                    }
                }
            }
            x += 6.0 * scale;
        }
    }

    pub fn text_shadow(&mut self, s: &str, x: f32, y: f32, scale: f32, c: [f32; 4]) {
        let off = (scale * 0.65).max(1.0);
        self.text(s, x + off, y + off, scale, [0.0, 0.0, 0.0, c[3] * 0.78]);
        self.text(s, x, y, scale, c);
    }

    pub fn text_center(&mut self, s: &str, cx: f32, y: f32, scale: f32, c: [f32; 4]) {
        let w = Self::text_width(s, scale);
        self.text_shadow(s, cx - w * 0.5, y, scale, c);
    }

    pub fn text_right(&mut self, s: &str, rx: f32, y: f32, scale: f32, c: [f32; 4]) {
        let w = Self::text_width(s, scale);
        self.text_shadow(s, rx - w, y, scale, c);
    }

    /// Upload queued HUD vertices before starting a render pass; returns vertex count to draw.
    pub fn upload(&mut self, gpu: &mut GfxDevice) -> u32 {
        let count = (self.verts.len() / 6) as u32;
        if count > 0 {
            gpu.update_buffer(self.vbo, slice_as_bytes(&self.verts));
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
            ..Default::default()
        });
        pass.draw(0, vertex_count, 1);
    }

    pub fn destroy(&mut self, gpu: &mut GfxDevice) {
        gpu.destroy_buffer(self.vbo);
        gpu.destroy_pipeline(self.pipe);
        gpu.destroy_shader(self.shader);
        self.vbo = BufferId::INVALID;
        self.pipe = PipelineId::INVALID;
        self.shader = ShaderId::INVALID;
    }
}

/// Crisp 5×7 uppercase-folded bitmap font (7 rows, MSB = left column).
fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch.to_ascii_uppercase() {
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x08, 0x1F],
        '3' => [0x1F, 0x02, 0x04, 0x02, 0x01, 0x11, 0x0E],
        '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '6' => [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
        'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'B' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
        'C' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
        'D' => [0x1C, 0x12, 0x11, 0x11, 0x11, 0x12, 0x1C],
        'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        'F' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10],
        'G' => [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F],
        'H' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'I' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        'J' => [0x07, 0x02, 0x02, 0x02, 0x02, 0x12, 0x0C],
        'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
        'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        'N' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
        'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'P' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
        'Q' => [0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D],
        'R' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
        'S' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        'T' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04],
        'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x1B, 0x11],
        'X' => [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11],
        'Y' => [0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04],
        'Z' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1F],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x0C, 0x0C],
        ',' => [0x00, 0x00, 0x00, 0x00, 0x06, 0x04, 0x08],
        ':' => [0x00, 0x0C, 0x0C, 0x00, 0x0C, 0x0C, 0x00],
        ';' => [0x00, 0x0C, 0x0C, 0x00, 0x0C, 0x04, 0x08],
        '!' => [0x04, 0x04, 0x04, 0x04, 0x04, 0x00, 0x04],
        '?' => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x00, 0x04],
        '-' => [0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00],
        '_' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x1F],
        '+' => [0x00, 0x04, 0x04, 0x1F, 0x04, 0x04, 0x00],
        '/' => [0x01, 0x02, 0x02, 0x04, 0x08, 0x08, 0x10],
        '\\' => [0x10, 0x08, 0x08, 0x04, 0x02, 0x02, 0x01],
        '(' => [0x02, 0x04, 0x08, 0x08, 0x08, 0x04, 0x02],
        ')' => [0x08, 0x04, 0x02, 0x02, 0x02, 0x04, 0x08],
        '[' => [0x0E, 0x08, 0x08, 0x08, 0x08, 0x08, 0x0E],
        ']' => [0x0E, 0x02, 0x02, 0x02, 0x02, 0x02, 0x0E],
        '<' => [0x02, 0x04, 0x08, 0x10, 0x08, 0x04, 0x02],
        '>' => [0x08, 0x04, 0x02, 0x01, 0x02, 0x04, 0x08],
        '=' => [0x00, 0x00, 0x1F, 0x00, 0x1F, 0x00, 0x00],
        '\'' | '`' => [0x04, 0x04, 0x08, 0x00, 0x00, 0x00, 0x00],
        '"' => [0x0A, 0x0A, 0x00, 0x00, 0x00, 0x00, 0x00],
        '#' => [0x0A, 0x1F, 0x0A, 0x0A, 0x1F, 0x0A, 0x00],
        '%' => [0x18, 0x19, 0x02, 0x04, 0x08, 0x13, 0x03],
        '|' => [0x04, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        '*' => [0x00, 0x0A, 0x04, 0x1F, 0x04, 0x0A, 0x00],
        _ => [0x00; 7],
    }
}
