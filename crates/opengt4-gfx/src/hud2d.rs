//! Batched 2D HUD, menu, and sprite renderer (pixel coordinates, origin top-left).
//!
//! Uses `game_kit_host::font::FontAtlas` (dynamic CJK + Latin TTF glyph cache
//! discovering `$GIZLET_FONT_DIR` first, with embedded 8×8 ASCII fallback),
//! optional authentic PS2 disc fonts (`FT01` `race.fnt` / `menu.fnt` and
//! `KNJI` `tw_menu.kf` / `tw_race.kf` with built-in dark outlines), and
//! arbitrary RGBA sprite batches (used by `gpb2` UI packs and `.pss` video frames).

use std::collections::HashMap;

use game_kit_gfx::{
    slice_as_bytes, upload_font_atlas_dirty, Bindings, BlendState, BufferDesc, BufferId,
    BufferKind, BufferUsage, CullMode, DepthState, Filter, GfxDevice, Pass, PipelineDesc,
    PipelineId, Primitive, SamplerDesc, ShaderId, TextureDesc, TextureFormat, TextureId,
    TextureMip, VertexAttr, VertexBufferLayout, VertexFormat, VertexStep, Wrap,
};
use game_kit_host::font::{FontAtlas, FontConfig};
use opengt4_formats::font::{Ft01Face, Ft01Font, KnjiFont};

use crate::shader::{HudUniforms, HUD};

const FLOATS_PER_VERT: usize = 8; // x, y, u, v, r, g, b, a
const KNJI_ATLAS_DIM: u32 = 512;

struct UploadedFt01Face {
    face: Ft01Face,
    tex: TextureId,
}

struct KnjiGpuCache {
    font: KnjiFont,
    tex: TextureId,
    rgba: Vec<u8>,
    slots: HashMap<char, (u32, u32, u32, u32)>,
    cursor_x: u32,
    cursor_y: u32,
    row_h: u32,
    dirty_min_y: u32,
    dirty_max_y: u32,
}

impl KnjiGpuCache {
    fn new(gpu: &mut GfxDevice, font: KnjiFont) -> Result<Self, String> {
        let rgba = vec![0u8; (KNJI_ATLAS_DIM * KNJI_ATLAS_DIM * 4) as usize];
        let tex = gpu.create_texture(&TextureDesc {
            width: KNJI_ATLAS_DIM,
            height: KNJI_ATLAS_DIM,
            format: TextureFormat::Rgba8,
            sampler: SamplerDesc {
                min_filter: Filter::Linear,
                mag_filter: Filter::Linear,
                mip_filter: None,
                wrap_u: Wrap::ClampToEdge,
                wrap_v: Wrap::ClampToEdge,
            },
            mips: &[TextureMip {
                width: KNJI_ATLAS_DIM,
                height: KNJI_ATLAS_DIM,
                data: &rgba,
            }],
            generate_mipmaps: false,
            label: "hud2d_knji_atlas",
        })?;
        Ok(Self {
            font,
            tex,
            rgba,
            slots: HashMap::new(),
            cursor_x: 1,
            cursor_y: 1,
            row_h: 0,
            dirty_min_y: KNJI_ATLAS_DIM,
            dirty_max_y: 0,
        })
    }

    fn has_char(&self, ch: char) -> bool {
        self.font.glyph_index(ch).is_some()
    }

    fn get_or_raster(&mut self, ch: char) -> Option<(u32, u32, u32, u32)> {
        if let Some(&r) = self.slots.get(&ch) {
            return Some(r);
        }
        let (gw, gh, px) = self.font.render_glyph_rgba(ch)?;
        let pad = 1u32;
        if self.cursor_x + gw + pad > KNJI_ATLAS_DIM {
            self.cursor_x = 1;
            self.cursor_y += self.row_h + pad;
            self.row_h = 0;
        }
        if self.cursor_y + gh + pad > KNJI_ATLAS_DIM {
            // Sheet full — clear and start fresh for current screen.
            self.rgba.fill(0);
            self.slots.clear();
            self.cursor_x = 1;
            self.cursor_y = 1;
            self.row_h = 0;
            self.dirty_min_y = 0;
            self.dirty_max_y = KNJI_ATLAS_DIM;
        }
        let dx = self.cursor_x;
        let dy = self.cursor_y;
        for row in 0..gh {
            let s0 = (row * gw * 4) as usize;
            let d0 = (((dy + row) * KNJI_ATLAS_DIM + dx) * 4) as usize;
            self.rgba[d0..d0 + (gw * 4) as usize].copy_from_slice(&px[s0..s0 + (gw * 4) as usize]);
        }
        self.cursor_x += gw + pad;
        self.row_h = self.row_h.max(gh);
        self.dirty_min_y = self.dirty_min_y.min(dy);
        self.dirty_max_y = self.dirty_max_y.max(dy + gh);
        let rect = (dx, dy, gw, gh);
        self.slots.insert(ch, rect);
        Some(rect)
    }

    fn upload_dirty(&mut self, gpu: &mut GfxDevice) {
        if self.dirty_min_y >= self.dirty_max_y {
            return;
        }
        let y0 = self.dirty_min_y.min(KNJI_ATLAS_DIM - 1);
        let y1 = self.dirty_max_y.min(KNJI_ATLAS_DIM);
        let h = y1 - y0;
        let s0 = (y0 * KNJI_ATLAS_DIM * 4) as usize;
        let s1 = (y1 * KNJI_ATLAS_DIM * 4) as usize;
        gpu.update_texture_region(self.tex, 0, y0, KNJI_ATLAS_DIM, h, &self.rgba[s0..s1]);
        self.dirty_min_y = KNJI_ATLAS_DIM;
        self.dirty_max_y = 0;
    }
}

/// Batched 2D vertex stream (`x, y, u, v, r, g, b, a` = 8 floats per vertex)
/// grouped into contiguous per-texture draw batches.
pub struct Hud2D {
    verts: Vec<f32>,
    batches: Vec<(TextureId, u32, u32)>,
    uploaded_batches: Vec<(TextureId, u32, u32)>,
    vbo: BufferId,
    vbo_cap_bytes: usize,
    shader: ShaderId,
    pipe: PipelineId,
    atlas: FontAtlas,
    atlas_tex: TextureId,
    white_uv: (f32, f32),
    race_faces: Vec<UploadedFt01Face>,
    menu_faces: Vec<UploadedFt01Face>,
    knji: Option<KnjiGpuCache>,
    pub use_disc_knji: bool,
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
            batches: Vec::with_capacity(32),
            uploaded_batches: Vec::with_capacity(32),
            vbo,
            vbo_cap_bytes: init_cap,
            shader,
            pipe,
            atlas,
            atlas_tex,
            white_uv,
            race_faces: Vec::new(),
            menu_faces: Vec::new(),
            knji: None,
            use_disc_knji: true,
        })
    }

    pub fn load_disc_fonts(
        &mut self,
        gpu: &mut GfxDevice,
        race_fnt: Option<Ft01Font>,
        menu_fnt: Option<Ft01Font>,
        knji_font: Option<KnjiFont>,
    ) {
        for f in self.race_faces.drain(..) {
            gpu.destroy_texture(f.tex);
        }
        for f in self.menu_faces.drain(..) {
            gpu.destroy_texture(f.tex);
        }
        if let Some(old) = self.knji.take() {
            gpu.destroy_texture(old.tex);
        }
        if let Some(rf) = race_fnt {
            for (i, face) in rf.faces.into_iter().enumerate() {
                if let Ok(tex) = create_ui_tex(gpu, face.tex_width, face.tex_height, &face.tex_rgba, &format!("ft01_race_{i}")) {
                    self.race_faces.push(UploadedFt01Face { face, tex });
                }
            }
        }
        if let Some(mf) = menu_fnt {
            for (i, face) in mf.faces.into_iter().enumerate() {
                if let Ok(tex) = create_ui_tex(gpu, face.tex_width, face.tex_height, &face.tex_rgba, &format!("ft01_menu_{i}")) {
                    self.menu_faces.push(UploadedFt01Face { face, tex });
                }
            }
        }
        if let Some(kf) = knji_font {
            if let Ok(cache) = KnjiGpuCache::new(gpu, kf) {
                self.knji = Some(cache);
            }
        }
    }

    pub fn has_disc_race_font(&self) -> bool {
        !self.race_faces.is_empty()
    }

    pub fn has_disc_knji(&self) -> bool {
        self.knji.is_some()
    }

    pub fn create_rgba_texture(
        gpu: &mut GfxDevice,
        width: u32,
        height: u32,
        rgba: &[u8],
        label: &str,
    ) -> Result<TextureId, String> {
        create_ui_tex(gpu, width, height, rgba, label)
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
        self.batches.clear();
    }

    #[inline]
    fn begin_verts(&mut self, tex: TextureId, count: u32) {
        let first = (self.verts.len() / FLOATS_PER_VERT) as u32;
        if let Some(last) = self.batches.last_mut() {
            if last.0 == tex && last.1 + last.2 == first {
                last.2 += count;
                return;
            }
        }
        self.batches.push((tex, first, count));
    }

    #[inline]
    fn push_raw(&mut self, x: f32, y: f32, u: f32, v: f32, c: [f32; 4]) {
        self.verts
            .extend_from_slice(&[x, y, u, v, c[0], c[1], c[2], c[3]]);
    }

    #[inline]
    fn push(&mut self, x: f32, y: f32, c: [f32; 4]) {
        let (u, v) = self.white_uv;
        self.push_raw(x, y, u, v, c);
    }

    /// Draw an arbitrary RGBA sprite texture (e.g. decoded `gpb2` `Tex1` UI or `.pss` video frame).
    #[allow(clippy::too_many_arguments)]
    pub fn sprite(
        &mut self,
        tex: TextureId,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        u0: f32,
        v0: f32,
        u1: f32,
        v1: f32,
        tint: [f32; 4],
    ) {
        if !tex.is_valid() || w <= 0.0 || h <= 0.0 || tint[3] <= 0.001 {
            return;
        }
        self.begin_verts(tex, 6);
        let x1 = x + w;
        let y1 = y + h;
        self.push_raw(x, y, u0, v0, tint);
        self.push_raw(x1, y, u1, v0, tint);
        self.push_raw(x1, y1, u1, v1, tint);
        self.push_raw(x, y, u0, v0, tint);
        self.push_raw(x1, y1, u1, v1, tint);
        self.push_raw(x, y1, u0, v1, tint);
    }

    /// Draw an arbitrary RGBA sprite rotated by `angle_rad` around its center `(cx, cy)`.
    #[allow(clippy::too_many_arguments)]
    pub fn sprite_rotated(
        &mut self,
        tex: TextureId,
        cx: f32,
        cy: f32,
        w: f32,
        h: f32,
        angle_rad: f32,
        tint: [f32; 4],
    ) {
        if !tex.is_valid() || w <= 0.0 || h <= 0.0 || tint[3] <= 0.001 {
            return;
        }
        let hw = w * 0.5;
        let hh = h * 0.5;
        let (s, c) = angle_rad.sin_cos();
        let rot = |lx: f32, ly: f32| (cx + lx * c - ly * s, cy + lx * s + ly * c);
        let (x0, y0) = rot(-hw, -hh);
        let (x1, y1) = rot(hw, -hh);
        let (x2, y2) = rot(hw, hh);
        let (x3, y3) = rot(-hw, hh);
        self.begin_verts(tex, 6);
        self.push_raw(x0, y0, 0.0, 0.0, tint);
        self.push_raw(x1, y1, 1.0, 0.0, tint);
        self.push_raw(x2, y2, 1.0, 1.0, tint);
        self.push_raw(x0, y0, 0.0, 0.0, tint);
        self.push_raw(x2, y2, 1.0, 1.0, tint);
        self.push_raw(x3, y3, 0.0, 1.0, tint);
    }

    pub fn rect(&mut self, x: f32, y: f32, w: f32, h: f32, c: [f32; 4]) {
        if w <= 0.0 || h <= 0.0 || c[3] <= 0.001 {
            return;
        }
        self.begin_verts(self.atlas_tex, 6);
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
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        self.begin_verts(self.atlas_tex, 6);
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
        self.begin_verts(self.atlas_tex, 6);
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
        self.begin_verts(self.atlas_tex, 3);
        self.push(x0, y0, c);
        self.push(x1, y1, c);
        self.push(x2, y2, c);
    }

    pub fn circle(&mut self, cx: f32, cy: f32, r: f32, segs: usize, c: [f32; 4]) {
        let n = segs.max(6);
        self.begin_verts(self.atlas_tex, (n * 3) as u32);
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
        self.begin_verts(self.atlas_tex, (n * 6) as u32);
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

    /// Measure width of a string rendered with `font/race.fnt` face `face_idx` scaled to `height_px`.
    pub fn race_num_width(&self, face_idx: usize, s: &str, height_px: f32) -> f32 {
        let Some(uf) = self.race_faces.get(face_idx).or_else(|| self.race_faces.first()) else {
            return self.text_width(s, height_px / 8.0);
        };
        let sc = height_px / uf.face.cell_h as f32;
        let mut w = 0.0f32;
        for ch in s.chars() {
            if let Some(g) = uf.face.glyph(ch) {
                w += f32::from(g.advance.max(g.width)) * sc;
            } else {
                w += f32::from(uf.face.cell_w) * 0.45 * sc;
            }
        }
        w
    }

    /// Draw numerals/labels using authentic PS2 `font/race.fnt` `FT01` sprite sheet.
    /// Automatically falls back to the TTF atlas if `race.fnt` is unavailable.
    pub fn race_num(&mut self, face_idx: usize, s: &str, x: f32, y: f32, height_px: f32, c: [f32; 4]) {
        if s.is_empty() || c[3] <= 0.001 {
            return;
        }
        let idx = if face_idx < self.race_faces.len() {
            face_idx
        } else if !self.race_faces.is_empty() {
            0
        } else {
            self.text_shadow(s, x, y, (height_px / 8.0).max(0.8), c);
            return;
        };
        let tex = self.race_faces[idx].tex;
        let tw = self.race_faces[idx].face.tex_width as f32;
        let th = self.race_faces[idx].face.tex_height as f32;
        let cell_w = f32::from(self.race_faces[idx].face.cell_w);
        let cell_h = f32::from(self.race_faces[idx].face.cell_h);
        let sc = height_px / cell_h;
        let mut pen_x = x;
        for ch in s.chars() {
            let g_opt = self.race_faces[idx].face.glyph(ch).copied();
            if let Some(g) = g_opt {
                if g.width > 0 && g.height > 0 {
                    let gx = pen_x + f32::from(g.bearing_x) * sc;
                    let gy = y + (cell_h - f32::from(g.height)) * 0.5 * sc;
                    let gw = f32::from(g.width) * sc;
                    let gh = f32::from(g.height) * sc;
                    let u0 = f32::from(g.tex_x) / tw;
                    let v0 = f32::from(g.tex_y) / th;
                    let u1 = (f32::from(g.tex_x) + f32::from(g.width)) / tw;
                    let v1 = (f32::from(g.tex_y) + f32::from(g.height)) / th;
                    self.sprite(tex, gx + 1.5, gy + 1.5, gw, gh, u0, v0, u1, v1, [0.0, 0.0, 0.0, c[3] * 0.72]);
                    self.sprite(tex, gx, gy, gw, gh, u0, v0, u1, v1, c);
                }
                pen_x += f32::from(g.advance.max(g.width)) * sc;
            } else if ch == ' ' {
                pen_x += cell_w * 0.42 * sc;
            } else {
                // Render unsupported punctuation (e.g. '/', ':', '.') via TTF cleanly.
                let mut tmp = [0u8; 4];
                let sub = ch.encode_utf8(&mut tmp);
                let t_sc = (height_px / 8.2).max(0.8);
                self.text_shadow(sub, pen_x, y + height_px * 0.08, t_sc, c);
                pen_x += self.text_width(sub, t_sc);
            }
        }
    }

    pub fn race_num_center(&mut self, face_idx: usize, s: &str, cx: f32, y: f32, height_px: f32, c: [f32; 4]) {
        let w = self.race_num_width(face_idx, s, height_px);
        self.race_num(face_idx, s, cx - w * 0.5, y, height_px, c);
    }

    pub fn race_num_right(&mut self, face_idx: usize, s: &str, rx: f32, y: f32, height_px: f32, c: [f32; 4]) {
        let w = self.race_num_width(face_idx, s, height_px);
        self.race_num(face_idx, s, rx - w, y, height_px, c);
    }

    #[inline]
    fn map_scale(&self, scale: f32) -> f32 {
        if self.atlas.is_ttf() {
            (scale * 0.72).max(0.5)
        } else {
            (scale * 0.86).max(0.5)
        }
    }

    #[inline]
    fn knji_glyph_px(&self, scale: f32) -> f32 {
        (scale * 8.8).max(9.0)
    }

    #[inline]
    fn can_use_knji_for(&self, s: &str) -> bool {
        if !self.use_disc_knji || s.is_ascii() {
            return false;
        }
        let Some(k) = self.knji.as_ref() else {
            return false;
        };
        let mut any_non_ascii = false;
        for ch in s.chars() {
            if !ch.is_ascii() {
                any_non_ascii = true;
                if !k.has_char(ch) {
                    return false;
                }
            }
        }
        any_non_ascii
    }

    pub fn text_width(&self, s: &str, scale: f32) -> f32 {
        if !self.can_use_knji_for(s) {
            return self.atlas.measure_text(s, self.map_scale(scale));
        }
        let fs = self.map_scale(scale);
        let kp = self.knji_glyph_px(scale);
        let mut total = 0.0f32;
        let mut run = String::new();
        for ch in s.chars() {
            if !ch.is_ascii() {
                if !run.is_empty() {
                    total += self.atlas.measure_text(&run, fs);
                    run.clear();
                }
                total += kp;
            } else {
                run.push(ch);
            }
        }
        if !run.is_empty() {
            total += self.atlas.measure_text(&run, fs);
        }
        total
    }

    pub fn truncate_text(&self, s: &str, scale: f32, max_px: f32) -> String {
        if !self.can_use_knji_for(s) {
            return self.atlas.truncate_to_width(s, self.map_scale(scale), max_px);
        }
        if self.text_width(s, scale) <= max_px {
            return s.to_string();
        }
        let ell = "...";
        let ell_w = self.text_width(ell, scale);
        let budget = (max_px - ell_w).max(0.0);
        let mut out = String::new();
        for ch in s.chars() {
            let mut next = out.clone();
            next.push(ch);
            if self.text_width(&next, scale) > budget {
                break;
            }
            out = next;
        }
        out.push_str(ell);
        out
    }

    fn draw_ttf_run(&mut self, s: &str, x: f32, y: f32, scale: f32, c: [f32; 4]) -> f32 {
        let fs = self.map_scale(scale);
        let y_off = if self.atlas.is_ttf() { -scale * 1.1 } else { 0.0 };
        let start_verts = self.verts.len() / FLOATS_PER_VERT;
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
        let added = (self.verts.len() / FLOATS_PER_VERT) - start_verts;
        if added > 0 {
            let tex = self.atlas_tex;
            if let Some(last) = self.batches.last_mut() {
                if last.0 == tex && last.1 + last.2 == start_verts as u32 {
                    last.2 += added as u32;
                } else {
                    self.batches.push((tex, start_verts as u32, added as u32));
                }
            } else {
                self.batches.push((tex, start_verts as u32, added as u32));
            }
        }
        self.atlas.measure_text(s, fs)
    }

    fn text_inner(&mut self, s: &str, x: f32, y: f32, scale: f32, c: [f32; 4], is_shadow: bool) {
        if s.is_empty() || c[3] <= 0.001 {
            return;
        }
        if !self.can_use_knji_for(s) {
            let _ = self.draw_ttf_run(s, x, y, scale, c);
            return;
        }
        let kp = self.knji_glyph_px(scale);
        let mut pen_x = x;
        let mut run = String::new();
        for ch in s.chars() {
            if !ch.is_ascii() {
                if !run.is_empty() {
                    pen_x += self.draw_ttf_run(&run, pen_x, y, scale, c);
                    run.clear();
                }
                // `KNJI` glyphs carry a crisp baked 1-px black border, so skip shadow pass.
                if !is_shadow {
                    if let Some((tex, rect)) = self.knji.as_mut().and_then(|k| {
                        let t = k.tex;
                        k.get_or_raster(ch).map(|r| (t, r))
                    }) {
                        let inv = 1.0 / KNJI_ATLAS_DIM as f32;
                        let u0 = rect.0 as f32 * inv;
                        let v0 = rect.1 as f32 * inv;
                        let u1 = (rect.0 + rect.2) as f32 * inv;
                        let v1 = (rect.1 + rect.3) as f32 * inv;
                        self.sprite(tex, pen_x, y - scale * 0.9, kp, kp, u0, v0, u1, v1, c);
                    }
                }
                pen_x += kp;
            } else {
                run.push(ch);
            }
        }
        if !run.is_empty() {
            let _ = self.draw_ttf_run(&run, pen_x, y, scale, c);
        }
    }

    pub fn text(&mut self, s: &str, x: f32, y: f32, scale: f32, c: [f32; 4]) {
        self.text_inner(s, x, y, scale, c, false);
    }

    pub fn text_shadow(&mut self, s: &str, x: f32, y: f32, scale: f32, c: [f32; 4]) {
        let off = (scale * 0.55).clamp(1.0, 3.0);
        self.text_inner(s, x + off, y + off, scale, [0.0, 0.0, 0.0, c[3] * 0.80], true);
        self.text_inner(s, x, y, scale, c, false);
    }

    pub fn text_center(&mut self, s: &str, cx: f32, y: f32, scale: f32, c: [f32; 4]) {
        let w = self.text_width(s, scale);
        self.text_shadow(s, cx - w * 0.5, y, scale, c);
    }

    pub fn text_right(&mut self, s: &str, rx: f32, y: f32, scale: f32, c: [f32; 4]) {
        let w = self.text_width(s, scale);
        self.text_shadow(s, rx - w, y, scale, c);
    }

    /// Measure text strictly using the smooth alpha TTF atlas (bypassing dark-outlined `KNJI`).
    pub fn text_width_ttf(&self, s: &str, scale: f32) -> f32 {
        self.atlas.measure_text(s, self.map_scale(scale))
    }

    /// Draw clean unshadowed text via the smooth alpha TTF atlas — ideal for dark ink on
    /// bright GT4 silver/light-grey surfaces (where black-outlined `KNJI` bitmaps look muddy).
    pub fn text_plain_ttf(&mut self, s: &str, x: f32, y: f32, scale: f32, c: [f32; 4]) {
        if !s.is_empty() && c[3] > 0.001 {
            let _ = self.draw_ttf_run(s, x, y, scale, c);
        }
    }

    pub fn text_center_plain_ttf(&mut self, s: &str, cx: f32, y: f32, scale: f32, c: [f32; 4]) {
        let w = self.text_width_ttf(s, scale);
        self.text_plain_ttf(s, cx - w * 0.5, y, scale, c);
    }

    pub fn text_right_plain_ttf(&mut self, s: &str, rx: f32, y: f32, scale: f32, c: [f32; 4]) {
        let w = self.text_width_ttf(s, scale);
        self.text_plain_ttf(s, rx - w, y, scale, c);
    }

    /// Upload dirty font atlas rows and queued HUD vertices before starting a render pass.
    pub fn upload(&mut self, gpu: &mut GfxDevice) -> u32 {
        upload_font_atlas_dirty(gpu, &mut self.atlas, self.atlas_tex);
        if let Some(ref mut k) = self.knji {
            k.upload_dirty(gpu);
        }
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
        self.uploaded_batches.clear();
        self.uploaded_batches.append(&mut self.batches);
        self.verts.clear();
        count
    }

    /// Emit all uploaded HUD & sprite batches inside an active render pass.
    pub fn draw(&self, pass: &mut Pass<'_>, vertex_count: u32, width: i32, height: i32) {
        if vertex_count == 0 || self.uploaded_batches.is_empty() {
            return;
        }
        pass.set_pipeline(self.pipe);
        pass.set_uniform(
            0,
            &HudUniforms {
                screen: [width.max(1) as f32, height.max(1) as f32, 0.0, 0.0],
            },
        );
        for &(tex, first, cnt) in &self.uploaded_batches {
            if cnt == 0 || !tex.is_valid() {
                continue;
            }
            pass.set_bindings(&Bindings {
                vertex_buffers: &[self.vbo],
                textures: &[tex],
                ..Default::default()
            });
            pass.draw(first, cnt, 1);
        }
    }

    pub fn destroy(&mut self, gpu: &mut GfxDevice) {
        for f in self.race_faces.drain(..) {
            gpu.destroy_texture(f.tex);
        }
        for f in self.menu_faces.drain(..) {
            gpu.destroy_texture(f.tex);
        }
        if let Some(old) = self.knji.take() {
            gpu.destroy_texture(old.tex);
        }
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

fn create_ui_tex(
    gpu: &mut GfxDevice,
    width: u32,
    height: u32,
    rgba: &[u8],
    label: &str,
) -> Result<TextureId, String> {
    gpu.create_texture(&TextureDesc {
        width: width.max(1),
        height: height.max(1),
        format: TextureFormat::Rgba8,
        sampler: SamplerDesc {
            min_filter: Filter::Linear,
            mag_filter: Filter::Linear,
            mip_filter: None,
            wrap_u: Wrap::ClampToEdge,
            wrap_v: Wrap::ClampToEdge,
        },
        mips: &[TextureMip {
            width: width.max(1),
            height: height.max(1),
            data: rgba,
        }],
        generate_mipmaps: false,
        label,
    })
}
