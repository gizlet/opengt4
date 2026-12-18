//! Batched dual OpenGL 3.3 Core / GLES 3.0 renderer for single-asset viewing,
//! showroom presentation, multi-car racing, particles, 2D HUD, and PPM capture.

use std::collections::{BTreeMap, HashSet};
use std::fs::File;
use std::io::Write;
use std::os::raw::c_void;
use std::path::Path;

use opengt4_formats::math::{normalize, Mat4, Vec3, Vec4};
use opengt4_formats::mdls::{CarAsset, CourseAsset, Material, ModelSet, SceneMesh, WheelPlacement};
use opengt4_formats::tex1::{DecodedTexture, WrapMode};

use crate::gl::*;
use crate::hud2d::Hud2D;
use crate::shader::{
    compile_program, HUD_FRAG_BODY, HUD_VERT_BODY, MESH_FRAG_BODY, MESH_VERT_BODY, SKY_FRAG_BODY,
    SKY_VERT_BODY,
};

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CarGpuHandle(pub usize);

#[derive(Debug, Clone, Copy)]
pub struct CarRender {
    pub handle: CarGpuHandle,
    pub body_matrix: Mat4,
    pub shadow_matrix: Mat4,
    pub steer_rad: f32,
    pub wheel_spin_rad: f32,
    pub braking: bool,
    pub hidden: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct ParticleRender {
    pub pos: Vec3,
    pub size: f32,
    pub color: Vec4,
}

struct GpuDraw {
    index_offset: usize,
    index_count: i32,
    texture: GLuint,
    alpha_mode: i32, // 0 = opaque, 1 = cutout, 2 = blend
    diffuse: Vec4,
    specular: Vec3,
    emissive: Vec3,
    unlit: bool,
}

struct GpuMesh {
    vao: GLuint,
    vbo: GLuint,
    ebo: GLuint,
    textures: Vec<GLuint>,
    draws: Vec<GpuDraw>,
    vram_tex_bytes: usize,
}

impl GpuMesh {
    fn destroy(self, gl: &Gl) {
        unsafe {
            if !self.textures.is_empty() {
                (gl.DeleteTextures)(self.textures.len() as GLsizei, self.textures.as_ptr());
            }
            if self.vbo != 0 {
                (gl.DeleteBuffers)(1, &self.vbo);
            }
            if self.ebo != 0 {
                (gl.DeleteBuffers)(1, &self.ebo);
            }
            if self.vao != 0 {
                (gl.DeleteVertexArrays)(1, &self.vao);
            }
        }
    }
}

struct CarGpu {
    body: GpuMesh,
    wheels: WheelPlacement,
    body_size: Vec3,
    body_min_y: f32,
    rear_z_edge: f32,
    rear_y_mid: f32,
    half_width: f32,
}

struct CourseGpu {
    world: GpuMesh,
    sky: Option<GpuMesh>,
    radius: f32,
}

pub struct Renderer {
    gl: Gl,
    mesh_prog: GLuint,
    sky_prog: GLuint,
    sky_vao: GLuint,
    u_view_proj: GLint,
    u_model: GLint,
    u_tex: GLint,
    u_use_tex: GLint,
    u_alpha_mode: GLint,
    u_mode: GLint,
    u_is_course: GLint,
    u_unlit: GLint,
    u_eye_pos: GLint,
    u_sun_dir: GLint,
    u_diffuse: GLint,
    u_specular: GLint,
    u_emissive: GLint,
    u_fog_range: GLint,
    u_sky_top: GLint,
    u_sky_bottom: GLint,
    u_sky_horizon: GLint,
    /// Shared procedural assets.
    unit_wheel: GpuMesh,
    unit_shadow: GpuMesh,
    unit_quad: GpuMesh,
    turntable: GpuMesh,
    /// Legacy single-scene viewer mesh.
    viewer_scene: Option<(GpuMesh, bool, f32)>,
    /// Active race world.
    course: Option<CourseGpu>,
    cars: Vec<Option<CarGpu>>,
    pub hud: Hud2D,
    pub shading: ShadingMode,
}

impl Renderer {
    pub fn new(gl: Gl, is_gles: bool) -> Result<Self, String> {
        let mesh_prog = compile_program(&gl, is_gles, MESH_VERT_BODY, MESH_FRAG_BODY)?;
        let sky_prog = compile_program(&gl, is_gles, SKY_VERT_BODY, SKY_FRAG_BODY)?;
        let hud_prog = compile_program(&gl, is_gles, HUD_VERT_BODY, HUD_FRAG_BODY)?;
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
        let u_alpha_mode = gl.uniform_loc(mesh_prog, "uAlphaMode");
        let u_mode = gl.uniform_loc(mesh_prog, "uMode");
        let u_is_course = gl.uniform_loc(mesh_prog, "uIsCourse");
        let u_unlit = gl.uniform_loc(mesh_prog, "uUnlit");
        let u_eye_pos = gl.uniform_loc(mesh_prog, "uEyePos");
        let u_sun_dir = gl.uniform_loc(mesh_prog, "uSunDir");
        let u_diffuse = gl.uniform_loc(mesh_prog, "uDiffuse");
        let u_specular = gl.uniform_loc(mesh_prog, "uSpecular");
        let u_emissive = gl.uniform_loc(mesh_prog, "uEmissive");
        let u_fog_range = gl.uniform_loc(mesh_prog, "uFogRange");
        let u_sky_top = gl.uniform_loc(sky_prog, "uTop");
        let u_sky_bottom = gl.uniform_loc(sky_prog, "uBottom");
        let u_sky_horizon = gl.uniform_loc(sky_prog, "uHorizon");

        let hud = Hud2D::new(&gl, hud_prog);
        let unit_wheel = build_procedural_wheel(&gl);
        let unit_shadow = build_procedural_shadow(&gl);
        let unit_quad = build_unit_quad(&gl);
        let turntable = build_turntable(&gl);

        Ok(Self {
            gl,
            mesh_prog,
            sky_prog,
            sky_vao,
            u_view_proj,
            u_model,
            u_tex,
            u_use_tex,
            u_alpha_mode,
            u_mode,
            u_is_course,
            u_unlit,
            u_eye_pos,
            u_sun_dir,
            u_diffuse,
            u_specular,
            u_emissive,
            u_fog_range,
            u_sky_top,
            u_sky_bottom,
            u_sky_horizon,
            unit_wheel,
            unit_shadow,
            unit_quad,
            turntable,
            viewer_scene: None,
            course: None,
            cars: Vec::new(),
            hud,
            shading: ShadingMode::Textured,
        })
    }

    pub fn vram_texture_bytes(&self) -> usize {
        let mut total = self.viewer_scene.as_ref().map_or(0, |(m, _, _)| m.vram_tex_bytes);
        if let Some(c) = &self.course {
            total += c.world.vram_tex_bytes;
            if let Some(s) = &c.sky {
                total += s.vram_tex_bytes;
            }
        }
        for car in self.cars.iter().flatten() {
            total += car.body.vram_tex_bytes;
        }
        total
    }

    pub fn draw_call_count(&self) -> usize {
        if let Some((m, _, _)) = &self.viewer_scene {
            return m.draws.len();
        }
        self.course.as_ref().map_or(0, |c| c.world.draws.len())
    }

    pub fn clear_course(&mut self) {
        if let Some(c) = self.course.take() {
            c.world.destroy(&self.gl);
            if let Some(s) = c.sky {
                s.destroy(&self.gl);
            }
        }
    }

    pub fn clear_cars(&mut self) {
        for slot in self.cars.drain(..) {
            if let Some(car) = slot {
                car.body.destroy(&self.gl);
            }
        }
    }

    pub fn remove_car(&mut self, handle: CarGpuHandle) {
        if let Some(slot) = self.cars.get_mut(handle.0) {
            if let Some(car) = slot.take() {
                car.body.destroy(&self.gl);
            }
        }
    }

    pub fn upload_scene(&mut self, scene: &SceneMesh) {
        if let Some((old, _, _)) = self.viewer_scene.take() {
            old.destroy(&self.gl);
        }
        let empty = HashSet::new();
        let mesh = build_batched_mesh(
            &self.gl,
            &scene.model_sets,
            scene.is_course,
            scene.include_aux_passes,
            &empty,
            false,
        );
        self.viewer_scene = Some((mesh, scene.is_course, scene.bounds.radius().max(1.0)));
    }

    pub fn upload_course(&mut self, course: &CourseAsset) -> (usize, usize) {
        self.clear_course();
        let empty = HashSet::new();
        let world = build_batched_mesh(&self.gl, &course.world_sets, true, true, &empty, false);
        let sky = if !course.sky_sets.is_empty() {
            Some(build_batched_mesh(&self.gl, &course.sky_sets, true, true, &empty, true))
        } else {
            None
        };
        let draws = world.draws.len() + sky.as_ref().map_or(0, |s| s.draws.len());
        let vram = world.vram_tex_bytes + sky.as_ref().map_or(0, |s| s.vram_tex_bytes);
        self.course = Some(CourseGpu {
            world,
            sky,
            radius: course.bounds.radius().max(100.0),
        });
        (draws, vram)
    }

    pub fn upload_car(&mut self, car: &CarAsset) -> CarGpuHandle {
        let skip: HashSet<usize> = car.skip_body_shapes.iter().copied().collect();
        let body = build_batched_mesh(
            &self.gl,
            std::slice::from_ref(&car.body),
            false,
            false,
            &skip,
            false,
        );
        let sz = car.bounds.size();
        let gpu = CarGpu {
            body,
            wheels: car.wheels,
            body_size: sz,
            body_min_y: car.bounds.min[1],
            rear_z_edge: car.bounds.max[2],
            rear_y_mid: (car.bounds.min[1] + sz[1] * 0.44).clamp(0.42, 0.85),
            half_width: (sz[0] * 0.5).clamp(0.65, 1.15),
        };
        for (idx, slot) in self.cars.iter_mut().enumerate() {
            if slot.is_none() {
                *slot = Some(gpu);
                return CarGpuHandle(idx);
            }
        }
        let idx = self.cars.len();
        self.cars.push(Some(gpu));
        CarGpuHandle(idx)
    }

    pub fn render(&self, width: i32, height: i32, view: Mat4, proj: Mat4, eye: Vec3) {
        let is_course = self.viewer_scene.as_ref().is_some_and(|(_, c, _)| *c);
        self.begin_frame(width, height, is_course, false);
        if let Some((mesh, is_c, rad)) = &self.viewer_scene {
            let vp = proj.mul(view);
            self.begin_mesh_pass(vp, eye, *is_c, *rad);
            self.draw_gpu_mesh(mesh, Mat4::IDENTITY);
            self.end_mesh_pass();
        }
    }

    pub fn render_race_frame<F>(
        &mut self,
        width: i32,
        height: i32,
        view: Mat4,
        proj: Mat4,
        eye: Vec3,
        cars: &[CarRender],
        particles: &[ParticleRender],
        is_showroom: bool,
        draw_hud: F,
    ) where
        F: FnOnce(&mut Hud2D),
    {
        self.begin_frame(width, height, !is_showroom, is_showroom);
        let vp = proj.mul(view);

        if is_showroom {
            self.begin_mesh_pass(vp, eye, false, 20.0);
            self.draw_gpu_mesh(&self.turntable, Mat4::IDENTITY);
        } else {
            let rad = self.course.as_ref().map_or(800.0, |c| c.radius);
            self.begin_mesh_pass(vp, eye, true, rad);
            if let Some(course) = &self.course {
                if let Some(sky) = &course.sky {
                    unsafe {
                        (self.gl.Uniform2f)(self.u_fog_range, 0.0, 0.0);
                    }
                    self.draw_gpu_mesh(sky, Mat4::IDENTITY);
                    unsafe {
                        (self.gl.Uniform2f)(self.u_fog_range, rad * 1.1, rad * 4.5);
                    }
                }
                self.draw_gpu_mesh(&course.world, Mat4::IDENTITY);
            }
            // Switch lighting to glossy vehicle mode.
            unsafe {
                (self.gl.Uniform1i)(self.u_is_course, 0);
                (self.gl.Uniform2f)(self.u_fog_range, rad * 1.1, rad * 4.5);
            }
        }

        // Draw contact shadows first (depth-tested, no depth write).
        for inst in cars {
            if inst.hidden {
                continue;
            }
            let Some(Some(gpu)) = self.cars.get(inst.handle.0) else {
                continue;
            };
            let s = Mat4::scale([
                gpu.body_size[0].max(1.5) * 1.22,
                1.0,
                gpu.body_size[2].max(3.2) * 1.10,
            ]);
            self.draw_gpu_mesh(&self.unit_shadow, inst.shadow_matrix.mul(s));
        }

        // Draw opaque & glass car bodies + 4 spinning/steering wheels.
        for inst in cars {
            if inst.hidden {
                continue;
            }
            let Some(Some(gpu)) = self.cars.get(inst.handle.0) else {
                continue;
            };
            let wp = gpu.wheels;
            // Lift body slightly if its lowest vertex dips below tire contact patch.
            let body_lift = (0.14 - gpu.body_min_y).clamp(-0.08, 0.16);
            let body_xform = inst.body_matrix.mul(Mat4::translation([0.0, body_lift, 0.0]));

            // 4 wheels anchored to the car chassis (FL, FR, RL, RR).
            let wheel_specs = [
                (-wp.half_track, wp.radius_front, wp.front_z, wp.width_front, wp.radius_front, inst.steer_rad, true),
                (wp.half_track, wp.radius_front, wp.front_z, wp.width_front, wp.radius_front, inst.steer_rad, false),
                (-wp.half_track, wp.radius_rear, wp.rear_z, wp.width_rear, wp.radius_rear, 0.0, true),
                (wp.half_track, wp.radius_rear, wp.rear_z, wp.width_rear, wp.radius_rear, 0.0, false),
            ];
            for (wx, wy, wz, ww, wr, steer, is_left) in wheel_specs {
                // Rotate left wheels 180 deg around Y instead of negative X scale so normals stay
                // outward-facing on both sides of the car.
                let mut m = inst
                    .body_matrix
                    .mul(Mat4::translation([wx, wy, wz]))
                    .mul(Mat4::rotation_y(steer));
                if is_left {
                    m = m.mul(Mat4::rotation_y(std::f32::consts::PI));
                }
                let spin = if is_left { -inst.wheel_spin_rad } else { inst.wheel_spin_rad };
                m = m
                    .mul(Mat4::rotation_x(spin))
                    .mul(Mat4::scale([ww, wr, wr]));
                self.draw_gpu_mesh(&self.unit_wheel, m);
            }

            self.draw_gpu_mesh(&gpu.body, body_xform);

            // Subtle glowing brake lights on the rear corners when braking.
            if inst.braking {
                let bx = gpu.half_width * 0.62;
                let by = gpu.rear_y_mid + body_lift;
                let bz = gpu.rear_z_edge + 0.03;
                for &side in &[-bx, bx] {
                    let bm = inst
                        .body_matrix
                        .mul(Mat4::translation([side, by, bz]))
                        .mul(Mat4::scale([0.36, 0.14, 1.0]));
                    self.draw_tinted_quad(bm, [1.0, 0.12, 0.08, 0.85], [1.4, 0.15, 0.08], true);
                }
            }
        }

        // Draw billboarded tire smoke / dust particles.
        if !particles.is_empty() {
            let right = [view.0[0], view.0[4], view.0[8]];
            let up = [view.0[1], view.0[5], view.0[9]];
            let fwd = [view.0[2], view.0[6], view.0[10]];
            for p in particles {
                let s = p.size;
                let m = Mat4::from_cols(
                    [right[0] * s, right[1] * s, right[2] * s, 0.0],
                    [up[0] * s, up[1] * s, up[2] * s, 0.0],
                    [fwd[0] * s, fwd[1] * s, fwd[2] * s, 0.0],
                    [p.pos[0], p.pos[1], p.pos[2], 1.0],
                );
                self.draw_tinted_quad(m, p.color, [0.0; 3], false);
            }
        }

        self.end_mesh_pass();

        // 2D HUD overlay (single batched draw call).
        self.hud.clear();
        draw_hud(&mut self.hud);
        self.hud.flush(&self.gl, width, height);
    }

    pub fn render_race_to_ppm<F>(
        &mut self,
        width: i32,
        height: i32,
        view: Mat4,
        proj: Mat4,
        eye: Vec3,
        cars: &[CarRender],
        particles: &[ParticleRender],
        is_showroom: bool,
        out_path: &Path,
        draw_hud: F,
    ) -> Result<(), String>
    where
        F: FnOnce(&mut Hud2D),
    {
        let (fbo, color_tex, depth_rb) = self.create_fbo(width, height)?;
        self.render_race_frame(width, height, view, proj, eye, cars, particles, is_showroom, draw_hud);
        let res = self.read_fbo_ppm(width, height, out_path);
        self.destroy_fbo(fbo, color_tex, depth_rb);
        res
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
        let (fbo, color_tex, depth_rb) = self.create_fbo(width, height)?;
        self.render(width, height, view, proj, eye);
        let res = self.read_fbo_ppm(width, height, out_path);
        self.destroy_fbo(fbo, color_tex, depth_rb);
        res
    }

    fn create_fbo(&self, width: i32, height: i32) -> Result<(GLuint, GLuint, GLuint), String> {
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
                self.destroy_fbo(fbo, color_tex, depth_rb);
                return Err(format!("offscreen framebuffer incomplete: {status:#x}"));
            }
            Ok((fbo, color_tex, depth_rb))
        }
    }

    fn destroy_fbo(&self, fbo: GLuint, color_tex: GLuint, depth_rb: GLuint) {
        unsafe {
            (self.gl.BindFramebuffer)(GL_FRAMEBUFFER, 0);
            (self.gl.DeleteRenderbuffers)(1, &depth_rb);
            (self.gl.DeleteTextures)(1, &color_tex);
            (self.gl.DeleteFramebuffers)(1, &fbo);
        }
    }

    fn read_fbo_ppm(&self, width: i32, height: i32, out_path: &Path) -> Result<(), String> {
        let mut pixels = vec![0u8; (width * height * 4) as usize];
        unsafe {
            (self.gl.ReadPixels)(
                0,
                0,
                width,
                height,
                GL_RGBA,
                GL_UNSIGNED_BYTE,
                pixels.as_mut_ptr() as *mut c_void,
            );
        }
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

    fn begin_frame(&self, width: i32, height: i32, is_day_sky: bool, is_showroom: bool) {
        unsafe {
            (self.gl.Viewport)(0, 0, width, height);
            (self.gl.DepthMask)(GL_TRUE);
            (self.gl.ClearColor)(0.06, 0.08, 0.12, 1.0);
            (self.gl.Clear)(GL_COLOR_BUFFER_BIT | GL_DEPTH_BUFFER_BIT);
            if let Some(pm) = self.gl.PolygonMode {
                pm(GL_FRONT_AND_BACK, GL_FILL);
            }
            (self.gl.Disable)(GL_DEPTH_TEST);
            (self.gl.Disable)(GL_CULL_FACE);
            (self.gl.Disable)(GL_BLEND);
            (self.gl.UseProgram)(self.sky_prog);
            if is_day_sky {
                (self.gl.Uniform3f)(self.u_sky_top, 0.16, 0.44, 0.86);
                (self.gl.Uniform3f)(self.u_sky_bottom, 0.82, 0.90, 0.98);
                (self.gl.Uniform1f)(self.u_sky_horizon, 0.44);
            } else if is_showroom {
                (self.gl.Uniform3f)(self.u_sky_top, 0.09, 0.14, 0.24);
                (self.gl.Uniform3f)(self.u_sky_bottom, 0.20, 0.24, 0.30);
                (self.gl.Uniform1f)(self.u_sky_horizon, 0.0);
            } else {
                (self.gl.Uniform3f)(self.u_sky_top, 0.16, 0.20, 0.27);
                (self.gl.Uniform3f)(self.u_sky_bottom, 0.06, 0.08, 0.11);
                (self.gl.Uniform1f)(self.u_sky_horizon, 0.0);
            }
            (self.gl.BindVertexArray)(self.sky_vao);
            (self.gl.DrawArrays)(GL_TRIANGLES, 0, 3);
            (self.gl.Enable)(GL_DEPTH_TEST);
            (self.gl.DepthFunc)(GL_LEQUAL);
        }
    }

    fn begin_mesh_pass(&self, vp: Mat4, eye: Vec3, is_course: bool, scene_radius: f32) {
        unsafe {
            if self.shading == ShadingMode::Wireframe {
                if let Some(pm) = self.gl.PolygonMode {
                    pm(GL_FRONT_AND_BACK, GL_LINE);
                }
            }
            let sun = normalize([-0.48, 0.78, -0.40]);
            (self.gl.UseProgram)(self.mesh_prog);
            (self.gl.UniformMatrix4fv)(self.u_view_proj, 1, GL_FALSE, vp.0.as_ptr());
            (self.gl.Uniform1i)(self.u_tex, 0);
            (self.gl.Uniform1i)(self.u_is_course, if is_course { 1 } else { 0 });
            (self.gl.Uniform3f)(self.u_eye_pos, eye[0], eye[1], eye[2]);
            (self.gl.Uniform3f)(self.u_sun_dir, sun[0], sun[1], sun[2]);
            (self.gl.Uniform2f)(self.u_fog_range, scene_radius * 1.1, scene_radius * 4.5);
            let mode_i = match self.shading {
                ShadingMode::Textured => 0,
                ShadingMode::Clay | ShadingMode::Wireframe => 1,
                ShadingMode::Normals => 2,
            };
            (self.gl.Uniform1i)(self.u_mode, mode_i);
            (self.gl.ActiveTexture)(GL_TEXTURE0);
        }
    }

    fn end_mesh_pass(&self) {
        unsafe {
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

    fn draw_gpu_mesh(&self, mesh: &GpuMesh, model: Mat4) {
        unsafe {
            (self.gl.UniformMatrix4fv)(self.u_model, 1, GL_FALSE, model.0.as_ptr());
            (self.gl.BindVertexArray)(mesh.vao);
            let mut cur_tex = u32::MAX;
            let mut cur_blend = false;
            for d in &mesh.draws {
                let want_blend = d.alpha_mode == 2;
                if want_blend != cur_blend {
                    cur_blend = want_blend;
                    if cur_blend {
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
                (self.gl.Uniform1i)(self.u_alpha_mode, d.alpha_mode);
                (self.gl.Uniform1i)(self.u_unlit, if d.unlit { 1 } else { 0 });
                (self.gl.Uniform4f)(self.u_diffuse, d.diffuse[0], d.diffuse[1], d.diffuse[2], d.diffuse[3]);
                (self.gl.Uniform3f)(self.u_specular, d.specular[0], d.specular[1], d.specular[2]);
                (self.gl.Uniform3f)(self.u_emissive, d.emissive[0], d.emissive[1], d.emissive[2]);
                let byte_off = (d.index_offset * std::mem::size_of::<u32>()) as *const c_void;
                (self.gl.DrawElements)(GL_TRIANGLES, d.index_count, GL_UNSIGNED_INT, byte_off);
            }
            if cur_blend {
                (self.gl.Disable)(GL_BLEND);
                (self.gl.DepthMask)(GL_TRUE);
            }
        }
    }

    fn draw_tinted_quad(&self, model: Mat4, color: Vec4, emissive: Vec3, additive: bool) {
        unsafe {
            (self.gl.Enable)(GL_BLEND);
            if additive {
                (self.gl.BlendFunc)(GL_SRC_ALPHA, GL_ONE);
            } else {
                (self.gl.BlendFunc)(GL_SRC_ALPHA, GL_ONE_MINUS_SRC_ALPHA);
            }
            (self.gl.DepthMask)(GL_FALSE);
            (self.gl.UniformMatrix4fv)(self.u_model, 1, GL_FALSE, model.0.as_ptr());
            (self.gl.BindVertexArray)(self.unit_quad.vao);
            (self.gl.BindTexture)(GL_TEXTURE_2D, self.unit_quad.textures[0]);
            (self.gl.Uniform1i)(self.u_use_tex, 1);
            (self.gl.Uniform1i)(self.u_alpha_mode, 2);
            (self.gl.Uniform1i)(self.u_unlit, 1);
            (self.gl.Uniform4f)(self.u_diffuse, color[0], color[1], color[2], color[3]);
            (self.gl.Uniform3f)(self.u_specular, 0.0, 0.0, 0.0);
            (self.gl.Uniform3f)(self.u_emissive, emissive[0], emissive[1], emissive[2]);
            (self.gl.DrawElements)(GL_TRIANGLES, 6, GL_UNSIGNED_INT, std::ptr::null());
            (self.gl.DepthMask)(GL_TRUE);
            (self.gl.Disable)(GL_BLEND);
        }
    }
}

impl Drop for Renderer {
    fn drop(&mut self) {
        if let Some((m, _, _)) = self.viewer_scene.take() {
            m.destroy(&self.gl);
        }
        self.clear_course();
        self.clear_cars();
        let gl = &self.gl;
        unsafe {
            if self.unit_wheel.vao != 0 {
                (gl.DeleteBuffers)(1, &self.unit_wheel.vbo);
                (gl.DeleteBuffers)(1, &self.unit_wheel.ebo);
                (gl.DeleteVertexArrays)(1, &self.unit_wheel.vao);
            }
            if !self.unit_shadow.textures.is_empty() {
                (gl.DeleteTextures)(self.unit_shadow.textures.len() as GLsizei, self.unit_shadow.textures.as_ptr());
            }
            if self.unit_shadow.vao != 0 {
                (gl.DeleteBuffers)(1, &self.unit_shadow.vbo);
                (gl.DeleteBuffers)(1, &self.unit_shadow.ebo);
                (gl.DeleteVertexArrays)(1, &self.unit_shadow.vao);
            }
            if !self.unit_quad.textures.is_empty() {
                (gl.DeleteTextures)(self.unit_quad.textures.len() as GLsizei, self.unit_quad.textures.as_ptr());
            }
            if self.unit_quad.vao != 0 {
                (gl.DeleteBuffers)(1, &self.unit_quad.vbo);
                (gl.DeleteBuffers)(1, &self.unit_quad.ebo);
                (gl.DeleteVertexArrays)(1, &self.unit_quad.vao);
            }
            if self.turntable.vao != 0 {
                (gl.DeleteBuffers)(1, &self.turntable.vbo);
                (gl.DeleteBuffers)(1, &self.turntable.ebo);
                (gl.DeleteVertexArrays)(1, &self.turntable.vao);
            }
            (gl.DeleteVertexArrays)(1, &self.sky_vao);
            (gl.DeleteProgram)(self.mesh_prog);
            (gl.DeleteProgram)(self.sky_prog);
        }
        self.hud.destroy(&self.gl);
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct BatchKey {
    alpha_mode: i32,
    texture: GLuint,
    diff_q: [u8; 4],
    spec_q: [u8; 3],
    unlit: bool,
}

#[derive(Default)]
struct BatchBuf {
    verts: Vec<f32>,
    indices: Vec<u32>,
    diffuse: Vec4,
    specular: Vec3,
}

fn q8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

fn build_batched_mesh(
    gl: &Gl,
    model_sets: &[ModelSet],
    is_course: bool,
    include_aux: bool,
    skip_shapes: &HashSet<usize>,
    unlit_all: bool,
) -> GpuMesh {
    let mut textures: Vec<GLuint> = Vec::new();
    let mut vram_tex_bytes = 0usize;
    let mut buckets: BTreeMap<BatchKey, BatchBuf> = BTreeMap::new();

    for ms in model_sets {
        let mut tex_handles: Vec<Vec<(GLuint, bool, bool)>> = Vec::with_capacity(ms.texture_sets.len());
        for ts in &ms.texture_sets {
            let mut set_h = Vec::with_capacity(ts.textures.len());
            for dt in &ts.textures {
                if dt.is_all_zero || dt.rgba.is_empty() {
                    set_h.push((0, false, false));
                } else {
                    let id = upload_gl_texture(gl, dt);
                    textures.push(id);
                    vram_tex_bytes += dt.rgba.len();
                    set_h.push((id, dt.has_alpha, dt.has_translucent));
                }
            }
            tex_handles.push(set_h);
        }

        let fallback_ts = tex_handles.iter().position(|h| !h.is_empty()).unwrap_or(0);

        for (si, shape) in ms.shapes.iter().enumerate() {
            if skip_shapes.contains(&si) {
                continue;
            }
            let low_fmt = shape.format & 0x0F;
            if !is_course && !include_aux && matches!(low_fmt, 2 | 5) {
                continue;
            }
            let is_car_glass = !is_course && !include_aux && low_fmt == 0;

            for pkt in &shape.packets {
                if pkt.indices.is_empty() {
                    continue;
                }
                let (tex_handle, has_alpha, has_translucent) = if !is_car_glass && pkt.tex_id > 0 {
                    let ti = (pkt.tex_id - 1) as usize;
                    tex_handles
                        .get(pkt.texset_id)
                        .and_then(|s| s.get(ti))
                        .copied()
                        .filter(|&(h, _, _)| h != 0)
                        .or_else(|| {
                            if pkt.texset_id == 0 {
                                tex_handles.get(fallback_ts).and_then(|s| s.get(ti)).copied()
                            } else {
                                None
                            }
                        })
                        .unwrap_or((0, false, false))
                } else {
                    (0, false, false)
                };

                let mat: Material = ms
                    .materials
                    .get(pkt.material_id as usize)
                    .copied()
                    .unwrap_or_default();
                let mut diffuse = mat.diffuse;
                if is_car_glass {
                    diffuse = [0.06, 0.09, 0.14, 0.86];
                } else if diffuse[0].max(diffuse[1]).max(diffuse[2]) < 0.02 {
                    diffuse = [0.76, 0.79, 0.83, 1.0];
                } else if tex_handle == 0 && !is_course && pkt.tex_id > 0 {
                    diffuse = [0.68, 0.71, 0.75, 1.0];
                }
                let specular = if is_car_glass {
                    [0.95, 0.98, 1.0]
                } else {
                    [
                        mat.specular[0].clamp(0.18, 1.0),
                        mat.specular[1].clamp(0.18, 1.0),
                        mat.specular[2].clamp(0.18, 1.0),
                    ]
                };

                // On cars, keep 0x4001 body panels strictly opaque (PS2 texture alpha encodes
                // gloss/mask rather than translucency). On courses, smooth semi-transparent decals
                // (skidmarks, rubber grooves, shadows) blend; binary cutout foliage/fences discard.
                let alpha_mode = if is_car_glass || (!is_course && diffuse[3] < 0.90) {
                    2
                } else if is_course && has_translucent {
                    2
                } else if is_course && has_alpha {
                    1
                } else {
                    0
                };

                let key = BatchKey {
                    alpha_mode,
                    texture: tex_handle,
                    diff_q: [q8(diffuse[0]), q8(diffuse[1]), q8(diffuse[2]), q8(diffuse[3])],
                    spec_q: [q8(specular[0]), q8(specular[1]), q8(specular[2])],
                    unlit: unlit_all,
                };
                let bucket = buckets.entry(key).or_insert_with(|| BatchBuf {
                    verts: Vec::new(),
                    indices: Vec::new(),
                    diffuse,
                    specular,
                });
                let base_v = (bucket.verts.len() / 12) as u32;
                for v in &pkt.vertices {
                    bucket.verts.extend_from_slice(&[
                        v.pos[0], v.pos[1], v.pos[2], v.normal[0], v.normal[1], v.normal[2],
                        v.uv[0], v.uv[1], v.color[0], v.color[1], v.color[2], v.color[3],
                    ]);
                }
                for &idx in &pkt.indices {
                    bucket.indices.push(base_v + idx);
                }
            }
        }
    }

    let mut all_verts = Vec::new();
    let mut all_indices = Vec::new();
    let mut draws = Vec::with_capacity(buckets.len());

    for (key, buf) in buckets {
        let base_v = (all_verts.len() / 12) as u32;
        all_verts.extend_from_slice(&buf.verts);
        let index_offset = all_indices.len();
        for idx in buf.indices {
            all_indices.push(base_v + idx);
        }
        draws.push(GpuDraw {
            index_offset,
            index_count: (all_indices.len() - index_offset) as i32,
            texture: key.texture,
            alpha_mode: key.alpha_mode,
            diffuse: buf.diffuse,
            specular: buf.specular,
            emissive: [0.0; 3],
            unlit: key.unlit,
        });
    }

    upload_raw_mesh(gl, &all_verts, &all_indices, textures, draws, vram_tex_bytes)
}

fn upload_raw_mesh(
    gl: &Gl,
    verts: &[f32],
    indices: &[u32],
    textures: Vec<GLuint>,
    draws: Vec<GpuDraw>,
    vram_tex_bytes: usize,
) -> GpuMesh {
    let (mut vao, mut vbo, mut ebo) = (0, 0, 0);
    unsafe {
        (gl.GenVertexArrays)(1, &mut vao);
        (gl.BindVertexArray)(vao);
        (gl.GenBuffers)(1, &mut vbo);
        (gl.BindBuffer)(GL_ARRAY_BUFFER, vbo);
        (gl.BufferData)(
            GL_ARRAY_BUFFER,
            (verts.len() * std::mem::size_of::<f32>()) as GLsizeiptr,
            verts.as_ptr() as *const c_void,
            GL_STATIC_DRAW,
        );
        (gl.GenBuffers)(1, &mut ebo);
        (gl.BindBuffer)(GL_ELEMENT_ARRAY_BUFFER, ebo);
        (gl.BufferData)(
            GL_ELEMENT_ARRAY_BUFFER,
            (indices.len() * std::mem::size_of::<u32>()) as GLsizeiptr,
            indices.as_ptr() as *const c_void,
            GL_STATIC_DRAW,
        );
        let stride = (12 * std::mem::size_of::<f32>()) as GLsizei;
        (gl.EnableVertexAttribArray)(0);
        (gl.VertexAttribPointer)(0, 3, GL_FLOAT, GL_FALSE, stride, std::ptr::null());
        (gl.EnableVertexAttribArray)(1);
        (gl.VertexAttribPointer)(1, 3, GL_FLOAT, GL_FALSE, stride, 12 as *const c_void);
        (gl.EnableVertexAttribArray)(2);
        (gl.VertexAttribPointer)(2, 2, GL_FLOAT, GL_FALSE, stride, 24 as *const c_void);
        (gl.EnableVertexAttribArray)(3);
        (gl.VertexAttribPointer)(3, 4, GL_FLOAT, GL_FALSE, stride, 32 as *const c_void);
        (gl.BindVertexArray)(0);
    }
    GpuMesh {
        vao,
        vbo,
        ebo,
        textures,
        draws,
        vram_tex_bytes,
    }
}

fn upload_gl_texture(gl: &Gl, dt: &DecodedTexture) -> GLuint {
    upload_rgba_texture(
        gl,
        dt.width,
        dt.height,
        &dt.rgba,
        dt.wrap_s == WrapMode::Clamp,
        dt.wrap_t == WrapMode::Clamp,
        true,
    )
}

fn upload_rgba_texture(
    gl: &Gl,
    w: u32,
    h: u32,
    rgba: &[u8],
    clamp_s: bool,
    clamp_t: bool,
    mipmaps: bool,
) -> GLuint {
    let mut id = 0;
    unsafe {
        (gl.GenTextures)(1, &mut id);
        (gl.BindTexture)(GL_TEXTURE_2D, id);
        (gl.TexImage2D)(
            GL_TEXTURE_2D,
            0,
            GL_RGBA8 as GLint,
            w as GLsizei,
            h as GLsizei,
            0,
            GL_RGBA,
            GL_UNSIGNED_BYTE,
            rgba.as_ptr() as *const c_void,
        );
        if mipmaps {
            (gl.GenerateMipmap)(GL_TEXTURE_2D);
            (gl.TexParameteri)(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR_MIPMAP_LINEAR);
        } else {
            (gl.TexParameteri)(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
        }
        (gl.TexParameteri)(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
        (gl.TexParameteri)(
            GL_TEXTURE_2D,
            GL_TEXTURE_WRAP_S,
            if clamp_s { GL_CLAMP_TO_EDGE } else { GL_REPEAT },
        );
        (gl.TexParameteri)(
            GL_TEXTURE_2D,
            GL_TEXTURE_WRAP_T,
            if clamp_t { GL_CLAMP_TO_EDGE } else { GL_REPEAT },
        );
    }
    id
}

fn push_v(verts: &mut Vec<f32>, p: Vec3, n: Vec3, uv: [f32; 2], c: Vec4) {
    verts.extend_from_slice(&[
        p[0], p[1], p[2], n[0], n[1], n[2], uv[0], uv[1], c[0], c[1], c[2], c[3],
    ]);
}

/// Procedural unit wheel (axis = X, width in `[-0.5, 0.5]`, radius `1.0`, right-side outer = `+X`).
/// Dark rubber tire + metallic lip + dark barrel + 6 sculpted alloy spokes + brake disc.
fn build_procedural_wheel(gl: &Gl) -> GpuMesh {
    let mut verts = Vec::new();
    let mut indices = Vec::new();
    let segs = 24usize;
    let r_out = 1.0f32;
    let r_rim = 0.68f32;
    let r_inner = 0.60f32;
    let r_hub = 0.22f32;
    let hw = 0.5f32;

    let tire_c = [0.11, 0.11, 0.12, 1.0];
    let sidewall_c = [0.15, 0.15, 0.16, 1.0];
    let rim_c = [0.80, 0.83, 0.87, 1.0];
    let rotor_c = [0.36, 0.38, 0.42, 1.0];
    let barrel_c = [0.10, 0.11, 0.13, 1.0];

    fn add_ring_cyl(
        verts: &mut Vec<f32>,
        indices: &mut Vec<u32>,
        segs: usize,
        r: f32,
        x0: f32,
        x1: f32,
        col: Vec4,
        outward: bool,
    ) {
        let base = (verts.len() / 12) as u32;
        let sgn = if outward { 1.0 } else { -1.0 };
        for i in 0..=segs {
            let a = (i as f32) * std::f32::consts::TAU / segs as f32;
            let (sa, ca) = a.sin_cos();
            let n = [0.0, ca * sgn, sa * sgn];
            push_v(verts, [x0, ca * r, sa * r], n, [0.0, 0.0], col);
            push_v(verts, [x1, ca * r, sa * r], n, [1.0, 0.0], col);
        }
        for i in 0..segs as u32 {
            let a = base + i * 2;
            indices.extend_from_slice(&[a, a + 1, a + 3, a, a + 3, a + 2]);
        }
    }

    fn add_annulus(
        verts: &mut Vec<f32>,
        indices: &mut Vec<u32>,
        segs: usize,
        x: f32,
        r0: f32,
        r1: f32,
        nx: f32,
        col: Vec4,
    ) {
        let base = (verts.len() / 12) as u32;
        for i in 0..=segs {
            let a = (i as f32) * std::f32::consts::TAU / segs as f32;
            let (sa, ca) = a.sin_cos();
            push_v(verts, [x, ca * r0, sa * r0], [nx, 0.0, 0.0], [0.0, 0.0], col);
            push_v(verts, [x, ca * r1, sa * r1], [nx, 0.0, 0.0], [1.0, 0.0], col);
        }
        for i in 0..segs as u32 {
            let a = base + i * 2;
            indices.extend_from_slice(&[a, a + 1, a + 3, a, a + 3, a + 2]);
        }
    }

    // Matte rubber: tire tread, sidewalls, and dark inner barrel.
    add_ring_cyl(&mut verts, &mut indices, segs, r_out, -hw, hw, tire_c, true);
    add_annulus(&mut verts, &mut indices, segs, hw, r_rim, r_out, 1.0, sidewall_c);
    add_annulus(&mut verts, &mut indices, segs, -hw, 0.25, r_out, -1.0, tire_c);
    add_ring_cyl(&mut verts, &mut indices, segs, r_inner, -hw * 0.4, hw + 0.01, barrel_c, false);
    let rubber_count = indices.len();

    // Metallic alloy rim lip, brake rotor, center hub cap, and 6 spokes.
    add_annulus(&mut verts, &mut indices, segs, hw + 0.01, r_inner, r_rim, 1.0, rim_c);
    add_annulus(&mut verts, &mut indices, segs, 0.05, 0.16, 0.50, 1.0, rotor_c);
    add_annulus(&mut verts, &mut indices, segs, hw - 0.02, 0.0, r_hub, 1.0, rim_c);
    add_annulus(&mut verts, &mut indices, segs, hw + 0.005, 0.0, 0.11, 1.0, [0.18, 0.19, 0.22, 1.0]);

    // 6 alloy spokes.
    let spokes = 6usize;
    for s in 0..spokes {
        let a = (s as f32) * std::f32::consts::TAU / spokes as f32;
        let (sa, ca) = a.sin_cos();
        let (ty, tz) = (-sa, ca);
        let w0 = 0.085f32;
        let w1 = 0.058f32;
        let x_hub = hw - 0.03;
        let x_rim = hw - 0.07;
        let base = (verts.len() / 12) as u32;
        let p0 = [x_hub, ca * r_hub + ty * w0, sa * r_hub + tz * w0];
        let p1 = [x_hub, ca * r_hub - ty * w0, sa * r_hub - tz * w0];
        let p2 = [x_rim, ca * r_inner - ty * w1, sa * r_inner - tz * w1];
        let p3 = [x_rim, ca * r_inner + ty * w1, sa * r_inner + tz * w1];
        push_v(&mut verts, p0, [1.0, 0.0, 0.0], [0.0, 0.0], rim_c);
        push_v(&mut verts, p1, [1.0, 0.0, 0.0], [0.0, 0.0], rim_c);
        push_v(&mut verts, p2, [1.0, 0.0, 0.0], [0.0, 0.0], rim_c);
        push_v(&mut verts, p3, [1.0, 0.0, 0.0], [0.0, 0.0], rim_c);
        indices.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    }

    let draws = vec![
        GpuDraw {
            index_offset: 0,
            index_count: rubber_count as i32,
            texture: 0,
            alpha_mode: 0,
            diffuse: [1.0; 4],
            specular: [0.02, 0.02, 0.02],
            emissive: [0.0; 3],
            unlit: false,
        },
        GpuDraw {
            index_offset: rubber_count,
            index_count: (indices.len() - rubber_count) as i32,
            texture: 0,
            alpha_mode: 0,
            diffuse: [1.0; 4],
            specular: [0.85, 0.88, 0.92],
            emissive: [0.0; 3],
            unlit: false,
        },
    ];
    upload_raw_mesh(gl, &verts, &indices, Vec::new(), draws, 0)
}

fn build_soft_disc_rgba(size: usize, r: u8, g: u8, b: u8, max_a: f32) -> Vec<u8> {
    let mut out = vec![0u8; size * size * 4];
    let half = (size as f32) * 0.5;
    for y in 0..size {
        for x in 0..size {
            let dx = (x as f32 + 0.5 - half) / half;
            let dy = (y as f32 + 0.5 - half) / half;
            let d = (dx * dx + dy * dy).sqrt().min(1.0);
            let s = 1.0 - d * d * (3.0 - 2.0 * d);
            let a = (s * s * max_a * 255.0).round().clamp(0.0, 255.0) as u8;
            let i = (y * size + x) * 4;
            out[i] = r;
            out[i + 1] = g;
            out[i + 2] = b;
            out[i + 3] = a;
        }
    }
    out
}

fn build_procedural_shadow(gl: &Gl) -> GpuMesh {
    let rgba = build_soft_disc_rgba(64, 0, 0, 0, 0.72);
    let tex = upload_rgba_texture(gl, 64, 64, &rgba, true, true, false);
    let mut verts = Vec::new();
    push_v(&mut verts, [-0.5, 0.03, -0.5], [0.0, 1.0, 0.0], [0.0, 0.0], [1.0; 4]);
    push_v(&mut verts, [0.5, 0.03, -0.5], [0.0, 1.0, 0.0], [1.0, 0.0], [1.0; 4]);
    push_v(&mut verts, [0.5, 0.03, 0.5], [0.0, 1.0, 0.0], [1.0, 1.0], [1.0; 4]);
    push_v(&mut verts, [-0.5, 0.03, 0.5], [0.0, 1.0, 0.0], [0.0, 1.0], [1.0; 4]);
    let indices = vec![0, 1, 2, 0, 2, 3];
    let draws = vec![GpuDraw {
        index_offset: 0,
        index_count: 6,
        texture: tex,
        alpha_mode: 2,
        diffuse: [1.0; 4],
        specular: [0.0; 3],
        emissive: [0.0; 3],
        unlit: true,
    }];
    upload_raw_mesh(gl, &verts, &indices, vec![tex], draws, rgba.len())
}

fn build_unit_quad(gl: &Gl) -> GpuMesh {
    let rgba = build_soft_disc_rgba(64, 255, 255, 255, 1.0);
    let tex = upload_rgba_texture(gl, 64, 64, &rgba, true, true, false);
    let mut verts = Vec::new();
    push_v(&mut verts, [-0.5, -0.5, 0.0], [0.0, 0.0, 1.0], [0.0, 0.0], [1.0; 4]);
    push_v(&mut verts, [0.5, -0.5, 0.0], [0.0, 0.0, 1.0], [1.0, 0.0], [1.0; 4]);
    push_v(&mut verts, [0.5, 0.5, 0.0], [0.0, 0.0, 1.0], [1.0, 1.0], [1.0; 4]);
    push_v(&mut verts, [-0.5, 0.5, 0.0], [0.0, 0.0, 1.0], [0.0, 1.0], [1.0; 4]);
    let indices = vec![0, 1, 2, 0, 2, 3];
    upload_raw_mesh(gl, &verts, &indices, vec![tex], Vec::new(), rgba.len())
}

fn build_turntable(gl: &Gl) -> GpuMesh {
    let mut verts = Vec::new();
    let mut indices = Vec::new();
    let segs = 64usize;
    let mut add_disc = |y: f32, r0: f32, r1: f32, c0: Vec4, c1: Vec4| {
        let base = (verts.len() / 12) as u32;
        for i in 0..=segs {
            let a = (i as f32) * std::f32::consts::TAU / segs as f32;
            let (sa, ca) = a.sin_cos();
            push_v(&mut verts, [ca * r0, y, sa * r0], [0.0, 1.0, 0.0], [0.0, 0.0], c0);
            push_v(&mut verts, [ca * r1, y, sa * r1], [0.0, 1.0, 0.0], [1.0, 0.0], c1);
        }
        for i in 0..segs as u32 {
            let a = base + i * 2;
            indices.extend_from_slice(&[a, a + 1, a + 3, a, a + 3, a + 2]);
        }
    };
    add_disc(0.0, 0.0, 3.05, [0.22, 0.25, 0.30, 1.0], [0.14, 0.16, 0.21, 1.0]);
    add_disc(0.004, 3.05, 3.22, [0.20, 0.56, 0.96, 1.0], [0.12, 0.36, 0.68, 1.0]);
    add_disc(-0.08, 3.22, 18.0, [0.10, 0.12, 0.16, 1.0], [0.07, 0.09, 0.12, 1.0]);
    let draws = vec![GpuDraw {
        index_offset: 0,
        index_count: indices.len() as i32,
        texture: 0,
        alpha_mode: 0,
        diffuse: [1.0; 4],
        specular: [0.16, 0.19, 0.24],
        emissive: [0.0; 3],
        unlit: false,
    }];
    upload_raw_mesh(gl, &verts, &indices, Vec::new(), draws, 0)
}
