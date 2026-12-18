//! Scene upload, batched rendering, and offscreen PPM screenshot capture.

use std::fs::File;
use std::io::Write;
use std::os::raw::c_void;
use std::path::Path;

use opengt4_formats::math::{normalize, Mat4, Vec3, Vec4};
use opengt4_formats::mdls::{Material, SceneMesh};
use opengt4_formats::tex1::{DecodedTexture, WrapMode};

use crate::gl::*;
use crate::shader::{compile_program, MESH_FRAG_BODY, MESH_VERT_BODY, SKY_FRAG_BODY, SKY_VERT_BODY};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShadingMode {
    Textured,
    Clay,
    Normals,
    Wireframe,
}

impl ShadingMode {
    pub fn next(self) -> Self {
        match self {
            Self::Textured => Self::Clay,
            Self::Clay => Self::Normals,
            Self::Normals => Self::Wireframe,
            Self::Wireframe => Self::Textured,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Textured => "textured",
            Self::Clay => "clay",
            Self::Normals => "normals",
            Self::Wireframe => "wireframe",
        }
    }
}

struct GpuDraw {
    index_offset: usize,
    index_count: i32,
    texture: GLuint,
    diffuse: Vec4,
    specular: Vec3,
    transparent: bool,
}

struct GpuScene {
    vao: GLuint,
    vbo: GLuint,
    ebo: GLuint,
    textures: Vec<GLuint>,
    draws: Vec<GpuDraw>,
    is_course: bool,
    scene_radius: f32,
    vram_tex_bytes: usize,
}

pub struct Renderer {
    gl: Gl,
    is_gles: bool,
    mesh_prog: GLuint,
    sky_prog: GLuint,
    sky_vao: GLuint,
    u_view_proj: GLint,
    u_model: GLint,
    u_tex: GLint,
    u_use_tex: GLint,
    u_mode: GLint,
    u_is_course: GLint,
    u_eye_pos: GLint,
    u_sun_dir: GLint,
    u_diffuse: GLint,
    u_specular: GLint,
    u_fog_range: GLint,
    u_sky_top: GLint,
    u_sky_bottom: GLint,
    scene: Option<GpuScene>,
    pub shading: ShadingMode,
}

impl Renderer {
    pub fn new(gl: Gl, is_gles: bool) -> Result<Self, String> {
        let mesh_prog = compile_program(&gl, is_gles, MESH_VERT_BODY, MESH_FRAG_BODY)?;
        let sky_prog = compile_program(&gl, is_gles, SKY_VERT_BODY, SKY_FRAG_BODY)?;
        let mut sky_vao = 0;
        unsafe {
            (gl.GenVertexArrays)(1, &mut sky_vao);
            (gl.Enable)(GL_DEPTH_TEST);
            (gl.DepthFunc)(GL_LEQUAL);
            (gl.PixelStorei)(GL_UNPACK_ALIGNMENT, 1);
            (gl.PixelStorei)(GL_PACK_ALIGNMENT, 1);
        }
        let u_view_proj = gl.uniform_loc(mesh_prog, "uViewProj");
        let u_model = gl.uniform_loc(mesh_prog, "uModel");
        let u_tex = gl.uniform_loc(mesh_prog, "uTex");
        let u_use_tex = gl.uniform_loc(mesh_prog, "uUseTex");
        let u_mode = gl.uniform_loc(mesh_prog, "uMode");
        let u_is_course = gl.uniform_loc(mesh_prog, "uIsCourse");
        let u_eye_pos = gl.uniform_loc(mesh_prog, "uEyePos");
        let u_sun_dir = gl.uniform_loc(mesh_prog, "uSunDir");
        let u_diffuse = gl.uniform_loc(mesh_prog, "uDiffuse");
        let u_specular = gl.uniform_loc(mesh_prog, "uSpecular");
        let u_fog_range = gl.uniform_loc(mesh_prog, "uFogRange");
        let u_sky_top = gl.uniform_loc(sky_prog, "uTop");
        let u_sky_bottom = gl.uniform_loc(sky_prog, "uBottom");

        Ok(Self {
            gl,
            is_gles,
            mesh_prog,
            sky_prog,
            sky_vao,
            u_view_proj,
            u_model,
            u_tex,
            u_use_tex,
            u_mode,
            u_is_course,
            u_eye_pos,
            u_sun_dir,
            u_diffuse,
            u_specular,
            u_fog_range,
            u_sky_top,
            u_sky_bottom,
            scene: None,
            shading: ShadingMode::Textured,
        })
    }

    pub fn vram_texture_bytes(&self) -> usize {
        self.scene.as_ref().map_or(0, |s| s.vram_tex_bytes)
    }

    pub fn draw_call_count(&self) -> usize {
        self.scene.as_ref().map_or(0, |s| s.draws.len())
    }

    fn clear_scene(&mut self) {
        if let Some(s) = self.scene.take() {
            unsafe {
                if !s.textures.is_empty() {
                    (self.gl.DeleteTextures)(s.textures.len() as GLsizei, s.textures.as_ptr());
                }
                (self.gl.DeleteBuffers)(1, &s.vbo);
                (self.gl.DeleteBuffers)(1, &s.ebo);
                (self.gl.DeleteVertexArrays)(1, &s.vao);
            }
        }
    }

    pub fn upload_scene(&mut self, scene: &SceneMesh) {
        self.clear_scene();
        let mut all_verts: Vec<f32> = Vec::new();
        let mut all_indices: Vec<u32> = Vec::new();
        let mut textures: Vec<GLuint> = Vec::new();
        let mut draws: Vec<GpuDraw> = Vec::new();
        let mut vram_tex_bytes = 0usize;

        for ms in &scene.model_sets {
            // Upload each Tex1 set's textures.
            let mut tex_handles: Vec<Vec<(GLuint, bool)>> = Vec::with_capacity(ms.texture_sets.len());
            for ts in &ms.texture_sets {
                let mut set_handles = Vec::with_capacity(ts.textures.len());
                for dt in &ts.textures {
                    if dt.is_all_zero || dt.rgba.is_empty() {
                        set_handles.push((0, false));
                    } else {
                        let id = self.upload_texture(dt);
                        textures.push(id);
                        vram_tex_bytes += dt.rgba.len();
                        set_handles.push((id, dt.has_alpha));
                    }
                }
                tex_handles.push(set_handles);
            }

            // Pick a clean default fallback set (first non-empty Tex1) if a shape's texset is empty.
            let fallback_ts = tex_handles
                .iter()
                .position(|h| !h.is_empty())
                .unwrap_or(0);

            for shape in &ms.shapes {
                if !scene.is_course && !scene.include_aux_passes {
                    // Skip PS2 auxiliary multi-pass geometry on default car preview:
                    // - 0x4002: additive runtime environment-map reflection overlay
                    // - 0x4105: stencil/projected shadow volume hull
                    // - 0x4005: light-flare / billboard quads & flat shadow cards
                    if matches!(shape.format, 0x4002 | 0x4105 | 0x4005) {
                        continue;
                    }
                }
                for pkt in &shape.packets {
                    if pkt.indices.is_empty() {
                        continue;
                    }
                    let base_vert = (all_verts.len() / 12) as u32;
                    for v in &pkt.vertices {
                        all_verts.extend_from_slice(&[
                            v.pos[0], v.pos[1], v.pos[2], v.normal[0], v.normal[1], v.normal[2],
                            v.uv[0], v.uv[1], v.color[0], v.color[1], v.color[2], v.color[3],
                        ]);
                    }
                    let index_offset = all_indices.len();
                    for &idx in &pkt.indices {
                        all_indices.push(base_vert + idx);
                    }

                    // 0x4000 on cars stores color-coded reflection/window mask textures;
                    // shade as sleek tinted glass until the multi-pass shader arrives in M2.
                    let is_car_mask = !scene.is_course && !scene.include_aux_passes && shape.format == 0x4000;
                    let (tex_handle, has_alpha) = if !is_car_mask && pkt.tex_id > 0 {
                        let ti = (pkt.tex_id - 1) as usize;
                        tex_handles
                            .get(pkt.texset_id)
                            .and_then(|s| s.get(ti))
                            .copied()
                            .filter(|&(h, _)| h != 0)
                            .or_else(|| {
                                if pkt.texset_id == 0 {
                                    tex_handles
                                        .get(fallback_ts)
                                        .and_then(|s| s.get(ti))
                                        .copied()
                                } else {
                                    None
                                }
                            })
                            .unwrap_or((0, false))
                    } else {
                        (0, false)
                    };

                    let mat: Material = ms
                        .materials
                        .get(pkt.material_id as usize)
                        .copied()
                        .unwrap_or_default();
                    let mut diffuse = mat.diffuse;
                    if is_car_mask {
                        diffuse = [0.09, 0.12, 0.16, 0.78];
                    } else if diffuse[0].max(diffuse[1]).max(diffuse[2]) < 0.02 {
                        diffuse = [0.75, 0.78, 0.82, 1.0];
                    } else if tex_handle == 0 && !scene.is_course && pkt.tex_id > 0 {
                        diffuse = [0.68, 0.70, 0.74, 1.0];
                    }
                    let specular = [
                        mat.specular[0].clamp(0.15, 1.0),
                        mat.specular[1].clamp(0.15, 1.0),
                        mat.specular[2].clamp(0.15, 1.0),
                    ];
                    let transparent = !scene.is_course && (diffuse[3] < 0.92 || has_alpha);

                    draws.push(GpuDraw {
                        index_offset,
                        index_count: pkt.indices.len() as i32,
                        texture: tex_handle,
                        diffuse,
                        specular,
                        transparent,
                    });
                }
            }
        }

        // Draw opaque first, then transparent (sorted by texture inside each bucket).
        draws.sort_by_key(|d| (d.transparent, d.texture));

        let (mut vao, mut vbo, mut ebo) = (0, 0, 0);
        unsafe {
            (self.gl.GenVertexArrays)(1, &mut vao);
            (self.gl.BindVertexArray)(vao);
            (self.gl.GenBuffers)(1, &mut vbo);
            (self.gl.BindBuffer)(GL_ARRAY_BUFFER, vbo);
            (self.gl.BufferData)(
                GL_ARRAY_BUFFER,
                (all_verts.len() * std::mem::size_of::<f32>()) as GLsizeiptr,
                all_verts.as_ptr() as *const c_void,
                GL_STATIC_DRAW,
            );
            (self.gl.GenBuffers)(1, &mut ebo);
            (self.gl.BindBuffer)(GL_ELEMENT_ARRAY_BUFFER, ebo);
            (self.gl.BufferData)(
                GL_ELEMENT_ARRAY_BUFFER,
                (all_indices.len() * std::mem::size_of::<u32>()) as GLsizeiptr,
                all_indices.as_ptr() as *const c_void,
                GL_STATIC_DRAW,
            );
            let stride = (12 * std::mem::size_of::<f32>()) as GLsizei;
            // aPos
            (self.gl.EnableVertexAttribArray)(0);
            (self.gl.VertexAttribPointer)(0, 3, GL_FLOAT, GL_FALSE, stride, std::ptr::null());
            // aNormal
            (self.gl.EnableVertexAttribArray)(1);
            (self.gl.VertexAttribPointer)(1, 3, GL_FLOAT, GL_FALSE, stride, (3 * 4) as *const c_void);
            // aUv
            (self.gl.EnableVertexAttribArray)(2);
            (self.gl.VertexAttribPointer)(2, 2, GL_FLOAT, GL_FALSE, stride, (6 * 4) as *const c_void);
            // aColor
            (self.gl.EnableVertexAttribArray)(3);
            (self.gl.VertexAttribPointer)(3, 4, GL_FLOAT, GL_FALSE, stride, (8 * 4) as *const c_void);
            (self.gl.BindVertexArray)(0);
        }

        self.scene = Some(GpuScene {
            vao,
            vbo,
            ebo,
            textures,
            draws,
            is_course: scene.is_course,
            scene_radius: scene.bounds.radius().max(1.0),
            vram_tex_bytes,
        });
    }

    fn upload_texture(&self, dt: &DecodedTexture) -> GLuint {
        let mut id = 0;
        unsafe {
            (self.gl.GenTextures)(1, &mut id);
            (self.gl.BindTexture)(GL_TEXTURE_2D, id);
            (self.gl.TexImage2D)(
                GL_TEXTURE_2D,
                0,
                GL_RGBA8 as GLint,
                dt.width as GLsizei,
                dt.height as GLsizei,
                0,
                GL_RGBA,
                GL_UNSIGNED_BYTE,
                dt.rgba.as_ptr() as *const c_void,
            );
            (self.gl.GenerateMipmap)(GL_TEXTURE_2D);
            (self.gl.TexParameteri)(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR_MIPMAP_LINEAR);
            (self.gl.TexParameteri)(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
            let ws = match dt.wrap_s {
                WrapMode::Repeat => GL_REPEAT,
                WrapMode::Clamp => GL_CLAMP_TO_EDGE,
            };
            let wt = match dt.wrap_t {
                WrapMode::Repeat => GL_REPEAT,
                WrapMode::Clamp => GL_CLAMP_TO_EDGE,
            };
            (self.gl.TexParameteri)(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, ws);
            (self.gl.TexParameteri)(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, wt);
        }
        id
    }

    pub fn render(&self, width: i32, height: i32, view: Mat4, proj: Mat4, eye: Vec3) {
        let is_course = self.scene.as_ref().is_some_and(|s| s.is_course);
        unsafe {
            (self.gl.Viewport)(0, 0, width, height);
            (self.gl.DepthMask)(GL_TRUE);
            (self.gl.ClearColor)(0.09, 0.11, 0.15, 1.0);
            (self.gl.Clear)(GL_COLOR_BUFFER_BIT | GL_DEPTH_BUFFER_BIT);

            // Sky / studio backdrop gradient.
            if let Some(pm) = self.gl.PolygonMode {
                pm(GL_FRONT_AND_BACK, GL_FILL);
            }
            (self.gl.Disable)(GL_DEPTH_TEST);
            (self.gl.Disable)(GL_CULL_FACE);
            (self.gl.Disable)(GL_BLEND);
            (self.gl.UseProgram)(self.sky_prog);
            if is_course {
                (self.gl.Uniform3f)(self.u_sky_top, 0.24, 0.49, 0.82);
                (self.gl.Uniform3f)(self.u_sky_bottom, 0.74, 0.84, 0.94);
            } else {
                (self.gl.Uniform3f)(self.u_sky_top, 0.18, 0.22, 0.29);
                (self.gl.Uniform3f)(self.u_sky_bottom, 0.07, 0.08, 0.11);
            }
            (self.gl.BindVertexArray)(self.sky_vao);
            (self.gl.DrawArrays)(GL_TRIANGLES, 0, 3);
            (self.gl.Enable)(GL_DEPTH_TEST);

            let Some(scene) = &self.scene else {
                return;
            };

            if self.shading == ShadingMode::Wireframe {
                if let Some(pm) = self.gl.PolygonMode {
                    pm(GL_FRONT_AND_BACK, GL_LINE);
                }
            }

            let vp = proj.mul(view);
            let sun = normalize([-0.52, 0.76, -0.46]);
            (self.gl.UseProgram)(self.mesh_prog);
            (self.gl.UniformMatrix4fv)(self.u_view_proj, 1, GL_FALSE, vp.0.as_ptr());
            (self.gl.UniformMatrix4fv)(self.u_model, 1, GL_FALSE, Mat4::IDENTITY.0.as_ptr());
            (self.gl.Uniform1i)(self.u_tex, 0);
            (self.gl.Uniform1i)(self.u_is_course, if scene.is_course { 1 } else { 0 });
            (self.gl.Uniform3f)(self.u_eye_pos, eye[0], eye[1], eye[2]);
            (self.gl.Uniform3f)(self.u_sun_dir, sun[0], sun[1], sun[2]);
            (self.gl.Uniform2f)(self.u_fog_range, scene.scene_radius * 0.9, scene.scene_radius * 3.8);
            let mode_i = match self.shading {
                ShadingMode::Textured => 0,
                ShadingMode::Clay => 1,
                ShadingMode::Normals => 2,
                ShadingMode::Wireframe => 1,
            };
            (self.gl.Uniform1i)(self.u_mode, mode_i);

            (self.gl.BindVertexArray)(scene.vao);
            (self.gl.ActiveTexture)(GL_TEXTURE0);

            let mut cur_tex = u32::MAX;
            let mut in_blend = false;
            for d in &scene.draws {
                if d.transparent != in_blend {
                    in_blend = d.transparent;
                    if in_blend {
                        (self.gl.Enable)(GL_BLEND);
                        (self.gl.BlendFunc)(GL_SRC_ALPHA, GL_ONE_MINUS_SRC_ALPHA);
                        (self.gl.DepthMask)(GL_FALSE);
                    } else {
                        (self.gl.Disable)(GL_BLEND);
                        (self.gl.DepthMask)(GL_TRUE);
                    }
                }
                if d.texture != cur_tex {
                    cur_tex = d.texture;
                    if cur_tex != 0 {
                        (self.gl.BindTexture)(GL_TEXTURE_2D, cur_tex);
                        (self.gl.Uniform1i)(self.u_use_tex, 1);
                    } else {
                        (self.gl.Uniform1i)(self.u_use_tex, 0);
                    }
                }
                (self.gl.Uniform4f)(
                    self.u_diffuse,
                    d.diffuse[0],
                    d.diffuse[1],
                    d.diffuse[2],
                    d.diffuse[3],
                );
                (self.gl.Uniform3f)(self.u_specular, d.specular[0], d.specular[1], d.specular[2]);
                let byte_off = (d.index_offset * std::mem::size_of::<u32>()) as *const c_void;
                (self.gl.DrawElements)(GL_TRIANGLES, d.index_count, GL_UNSIGNED_INT, byte_off);
            }

            (self.gl.DepthMask)(GL_TRUE);
            (self.gl.Disable)(GL_BLEND);
            (self.gl.BindVertexArray)(0);
            if self.shading == ShadingMode::Wireframe {
                if let Some(pm) = self.gl.PolygonMode {
                    pm(GL_FRONT_AND_BACK, GL_FILL);
                }
            }
        }
    }

    pub fn render_to_ppm(
        &self,
        width: i32,
        height: i32,
        view: Mat4,
        proj: Mat4,
        eye: Vec3,
        out_path: &Path,
    ) -> Result<(), String> {
        let _ = self.is_gles;
        unsafe {
            let (mut fbo, mut color_tex, mut depth_rb) = (0, 0, 0);
            (self.gl.GenFramebuffers)(1, &mut fbo);
            (self.gl.BindFramebuffer)(GL_FRAMEBUFFER, fbo);

            (self.gl.GenTextures)(1, &mut color_tex);
            (self.gl.BindTexture)(GL_TEXTURE_2D, color_tex);
            (self.gl.TexImage2D)(
                GL_TEXTURE_2D,
                0,
                GL_RGBA8 as GLint,
                width,
                height,
                0,
                GL_RGBA,
                GL_UNSIGNED_BYTE,
                std::ptr::null(),
            );
            (self.gl.TexParameteri)(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
            (self.gl.TexParameteri)(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
            (self.gl.FramebufferTexture2D)(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, color_tex, 0);

            (self.gl.GenRenderbuffers)(1, &mut depth_rb);
            (self.gl.BindRenderbuffer)(GL_RENDERBUFFER, depth_rb);
            (self.gl.RenderbufferStorage)(GL_RENDERBUFFER, GL_DEPTH_COMPONENT24, width, height);
            (self.gl.FramebufferRenderbuffer)(GL_FRAMEBUFFER, GL_DEPTH_ATTACHMENT, GL_RENDERBUFFER, depth_rb);

            let status = (self.gl.CheckFramebufferStatus)(GL_FRAMEBUFFER);
            if status != GL_FRAMEBUFFER_COMPLETE {
                (self.gl.BindFramebuffer)(GL_FRAMEBUFFER, 0);
                (self.gl.DeleteRenderbuffers)(1, &depth_rb);
                (self.gl.DeleteTextures)(1, &color_tex);
                (self.gl.DeleteFramebuffers)(1, &fbo);
                return Err(format!("offscreen framebuffer incomplete: {status:#x}"));
            }

            self.render(width, height, view, proj, eye);

            let mut pixels = vec![0u8; (width * height * 4) as usize];
            (self.gl.ReadPixels)(0, 0, width, height, GL_RGBA, GL_UNSIGNED_BYTE, pixels.as_mut_ptr() as *mut c_void);

            (self.gl.BindFramebuffer)(GL_FRAMEBUFFER, 0);
            (self.gl.DeleteRenderbuffers)(1, &depth_rb);
            (self.gl.DeleteTextures)(1, &color_tex);
            (self.gl.DeleteFramebuffers)(1, &fbo);

            let mut file = File::create(out_path)
                .map_err(|e| format!("failed to create {}: {e}", out_path.display()))?;
            write!(file, "P6\n{width} {height}\n255\n")
                .map_err(|e| format!("failed to write PPM header: {e}"))?;
            let w = width as usize;
            let mut rgb_row = vec![0u8; w * 3];
            for y in (0..height as usize).rev() {
                let row_start = y * w * 4;
                for x in 0..w {
                    rgb_row[x * 3] = pixels[row_start + x * 4];
                    rgb_row[x * 3 + 1] = pixels[row_start + x * 4 + 1];
                    rgb_row[x * 3 + 2] = pixels[row_start + x * 4 + 2];
                }
                file.write_all(&rgb_row)
                    .map_err(|e| format!("failed to write PPM row: {e}"))?;
            }
            Ok(())
        }
    }
}

impl Drop for Renderer {
    fn drop(&mut self) {
        self.clear_scene();
        unsafe {
            (self.gl.DeleteVertexArrays)(1, &self.sky_vao);
            (self.gl.DeleteProgram)(self.mesh_prog);
            (self.gl.DeleteProgram)(self.sky_prog);
        }
    }
}
