//! Backend-agnostic `game-kit-gfx` renderer for single-asset viewing,
//! showroom presentation, multi-car racing, particles, 2D HUD, and PPM capture.

use std::collections::HashSet;
use std::path::Path;

use game_kit_gfx::{
    slice_as_bytes, BackendKind, Bindings, BlendState, BufferDesc, BufferId, BufferKind,
    BufferUsage, CullMode, DepthState, FillMode, Filter, FrontFace, GfxDevice, IndexType, Pass,
    PassAction, PipelineDesc, PipelineId, RenderTargetDesc, RenderTargetId, SamplerDesc,
    TextureDesc, TextureFormat, TextureId, TextureMip, VertexAttr, VertexBufferLayout,
    VertexFormat, VertexStep, Wrap,
};
use game_kit_host::font::FontConfig;
use opengt4_formats::math::{normalize, Aabb, Frustum, Mat4, Vec3, Vec4};
use opengt4_formats::mdls::{CarAsset, CourseAsset, CourseEnv, SceneMesh, WheelPlacement};
use opengt4_pack::bake::{
    bake_model_sets, bake_normalized_wheel, BakeOptions, BakedMesh, BakedTexture, BakedVertex,
};
use opengt4_pack::etc2::{decode_etc2_rgba, EncodedEtc2Texture, Etc2Format};
use opengt4_pack::v2::{BakedCarAsset, BakedCourseAsset, PackV2Reader, TexKeyRef};

use crate::hud2d::Hud2D;
use crate::shader::{
    BlitUniforms, DrawUniforms, FrameUniforms, SkyUniforms, BLIT, MESH, MESH_COURSE,
    MESH_COURSE_BLEND, MESH_CUTOUT, SKY,
};

/// Compact 32-byte GPU vertex (down from 48 B) cutting VBO memory & vertex-fetch bandwidth by 33%.
#[derive(Clone, Copy)]
#[repr(C)]
struct GpuVertex {
    pos: [f32; 3],
    normal: [i16; 4], // Short4Norm
    uv: [f32; 2],
    color: [u8; 4], // UByte4Norm (RGB encoded on PS2 u8/128.0 scale, unpacked in VS)
}

game_kit_gfx::impl_gfx_pod!(GpuVertex);

#[inline]
fn pack_snorm16(v: f32) -> i16 {
    (v.clamp(-1.0, 1.0) * 32767.0).round() as i16
}

#[derive(Debug, Clone, Copy, Default)]
pub struct FrameStats {
    pub draw_calls: u32,
    pub triangles: u32,
    pub culled_draws: u32,
    pub culled_triangles: u32,
    pub ubo_uploads: u32,
    pub vram_bytes: usize,
    pub render_w: u32,
    pub render_h: u32,
}

#[inline]
fn align16(px: u32) -> u32 {
    if px <= 16 {
        16
    } else {
        (px + 15) & !15
    }
}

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
    index_count: u32,
    texture: TextureId,
    alpha_mode: i32, // 0 = opaque, 1 = cutout, 2 = blend
    diffuse: Vec4,
    specular: Vec3,
    emissive: Vec3,
    unlit: bool,
    bounds: Aabb,
    bounds_center: Vec3,
    bounds_radius: f32,
    vls_mask: Vec<u64>,
}

struct GpuMesh {
    vbo: BufferId,
    ebo: BufferId,
    textures: Vec<TextureId>,
    draws: Vec<GpuDraw>,
    vram_tex_bytes: usize,
}

impl GpuMesh {
    fn indices_tris(&self) -> usize {
        self.draws.iter().map(|d| (d.index_count / 3) as usize).sum()
    }

    fn destroy(self, gpu: &mut GfxDevice) {
        for t in self.textures {
            if t.is_valid() {
                gpu.destroy_texture(t);
            }
        }
        gpu.destroy_buffer(self.vbo);
        gpu.destroy_buffer(self.ebo);
    }
}

struct CarGpu {
    body: GpuMesh,
    body_lod1: Option<GpuMesh>,
    wheel_front: Option<GpuMesh>,
    wheel_rear: Option<GpuMesh>,
    wheels: WheelPlacement,
    body_size: Vec3,
    body_min_y: f32,
    rear_z_edge: f32,
    rear_y_mid: f32,
    half_width: f32,
}

impl CarGpu {
    fn vram_tex_bytes(&self) -> usize {
        self.body.vram_tex_bytes
            + self.wheel_front.as_ref().map_or(0, |w| w.vram_tex_bytes)
            + self.wheel_rear.as_ref().map_or(0, |w| w.vram_tex_bytes)
    }

    fn destroy(self, gpu: &mut GfxDevice) {
        self.body.destroy(gpu);
        if let Some(mut lod) = self.body_lod1 {
            // `body_lod1` borrows `body`'s texture handles when loaded from a v2 pack.
            lod.textures.clear();
            lod.destroy(gpu);
        }
        if let Some(wf) = self.wheel_front {
            wf.destroy(gpu);
        }
        if let Some(wr) = self.wheel_rear {
            wr.destroy(gpu);
        }
    }
}

struct CourseGpu {
    world: GpuMesh,
    sky: Option<GpuMesh>,
    vls_coords: Vec<[f32; 2]>,
    radius: f32,
}

struct Pipelines {
    sky: PipelineId,
    blit: PipelineId,
    course_opaque: PipelineId,
    course_cutout: PipelineId,
    course_blend: PipelineId,
    mesh_opaque: PipelineId,
    mesh_opaque_2s: PipelineId,
    mesh_blend: PipelineId,
    mesh_additive: PipelineId,
    mesh_wire: PipelineId,
    white_tex: TextureId,
}

#[derive(Clone, Copy)]
pub struct EnvironmentStyle {
    pub sun_dir: Vec3,
    pub sky_top: Vec3,
    pub sky_bottom: Vec3,
    pub fog_color: Vec3,
    pub fog_max: f32,
}

impl Default for EnvironmentStyle {
    fn default() -> Self {
        Self {
            sun_dir: normalize([-0.48, 0.78, -0.40]),
            sky_top: [0.16, 0.44, 0.86],
            sky_bottom: [0.82, 0.90, 0.98],
            fog_color: [0.72, 0.82, 0.94],
            fog_max: 0.42,
        }
    }
}

impl EnvironmentStyle {
    /// Blend parsed `Env0` track lighting with crisp daylight defaults so each
    /// circuit reflects its native atmosphere without turning muddy.
    pub fn from_course_env(env: CourseEnv) -> Self {
        let base = Self::default();
        let lerp3 = |a: Vec3, b: Vec3, t: f32| -> Vec3 {
            [
                a[0] + (b[0] - a[0]) * t,
                a[1] + (b[1] - a[1]) * t,
                a[2] + (b[2] - a[2]) * t,
            ]
        };
        let sun = normalize([env.sun_dir[0], env.sun_dir[1].max(0.24), env.sun_dir[2]]);
        let fog_clamped = [
            env.fog_color[0].clamp(0.18, 0.96),
            env.fog_color[1].clamp(0.18, 0.96),
            env.fog_color[2].clamp(0.18, 0.96),
        ];
        let sky_clamped = [
            env.sky_horizon[0].clamp(0.35, 1.0),
            env.sky_horizon[1].clamp(0.35, 1.0),
            env.sky_horizon[2].clamp(0.35, 1.0),
        ];
        Self {
            sun_dir: sun,
            sky_top: base.sky_top,
            sky_bottom: lerp3(base.sky_bottom, sky_clamped, 0.35),
            fog_color: lerp3(base.fog_color, fog_clamped, 0.55),
            fog_max: base.fog_max,
        }
    }
}

pub struct Renderer {
    gpu: GfxDevice,
    pipes: Pipelines,
    /// Shared procedural assets.
    unit_wheel: GpuMesh,
    unit_shadow: GpuMesh,
    unit_quad: GpuMesh,
    turntable: GpuMesh,
    /// Optional 16px-aligned offscreen render target used when `render_scale < 1.0`.
    scale_rt: Option<(RenderTargetId, u32, u32)>,
    /// Legacy single-scene viewer mesh.
    viewer_scene: Option<(GpuMesh, bool, f32)>,
    /// Active race world.
    course: Option<CourseGpu>,
    cars: Vec<Option<CarGpu>>,
    last_stats: FrameStats,
    pub hud: Hud2D,
    pub shading: ShadingMode,
    pub render_scale: f32,
    /// Optional runtime texture dimension cap (`0` = unlimited).
    pub max_tex_dim: u32,
    /// Far draw distance (meters) used to align fog fade with the race camera far plane.
    pub draw_dist: f32,
    pub env: EnvironmentStyle,
}

impl Renderer {
    pub fn new(gpu: GfxDevice) -> Result<Self, String> {
        Self::new_with_font(gpu, &FontConfig::default())
    }

    pub fn new_with_font(mut gpu: GfxDevice, font_cfg: &FontConfig) -> Result<Self, String> {
        let mesh_shader = gpu.create_shader(&MESH)?;
        let course_shader = gpu.create_shader(&MESH_COURSE)?;
        let cutout_shader = gpu.create_shader(&MESH_CUTOUT)?;
        let course_blend_shader = gpu.create_shader(&MESH_COURSE_BLEND)?;
        let sky_shader = gpu.create_shader(&SKY)?;
        let blit_shader = gpu.create_shader(&BLIT)?;
        let mesh_layout = [VertexBufferLayout {
            stride: std::mem::size_of::<GpuVertex>() as u32,
            step: VertexStep::PerVertex,
            attrs: &[
                VertexAttr { location: 0, offset: 0, format: VertexFormat::Float3 },
                VertexAttr { location: 1, offset: 12, format: VertexFormat::Short4Norm },
                VertexAttr { location: 2, offset: 20, format: VertexFormat::Float2 },
                VertexAttr { location: 3, offset: 28, format: VertexFormat::UByte4Norm },
            ],
        }];
        let sky = gpu.create_pipeline(&PipelineDesc {
            shader: sky_shader,
            vertex_buffers: &[],
            cull: CullMode::None,
            // Drawn after opaque geometry at z = 1.0 so Early-Z skips covered sky pixels.
            depth: DepthState::LEQUAL_READ,
            has_depth_attachment: true,
            label: "sky",
            ..Default::default()
        })?;
        let blit = gpu.create_pipeline(&PipelineDesc {
            shader: blit_shader,
            vertex_buffers: &[],
            cull: CullMode::None,
            depth: DepthState::DISABLED,
            has_depth_attachment: true,
            label: "blit",
            ..Default::default()
        })?;
        let base_mesh = PipelineDesc {
            shader: mesh_shader,
            vertex_buffers: &mesh_layout,
            cull: CullMode::Back,
            front_face: FrontFace::Ccw,
            depth: DepthState::LEQUAL_WRITE,
            has_depth_attachment: true,
            ..Default::default()
        };
        let course_opaque = gpu.create_pipeline(&PipelineDesc {
            shader: course_shader,
            label: "course_opaque",
            ..base_mesh
        })?;
        let course_cutout = gpu.create_pipeline(&PipelineDesc {
            shader: cutout_shader,
            cull: CullMode::None,
            label: "course_cutout",
            ..base_mesh
        })?;
        let course_blend = gpu.create_pipeline(&PipelineDesc {
            shader: course_blend_shader,
            cull: CullMode::None,
            depth: DepthState::LEQUAL_READ,
            blend: Some(BlendState::ALPHA),
            label: "course_blend",
            ..base_mesh
        })?;
        let mesh_opaque = gpu.create_pipeline(&PipelineDesc {
            label: "mesh_opaque",
            ..base_mesh
        })?;
        let mesh_opaque_2s = gpu.create_pipeline(&PipelineDesc {
            cull: CullMode::None,
            label: "mesh_opaque_2s",
            ..base_mesh
        })?;
        let mesh_blend = gpu.create_pipeline(&PipelineDesc {
            cull: CullMode::None,
            depth: DepthState::LEQUAL_READ,
            blend: Some(BlendState::ALPHA),
            label: "mesh_blend",
            ..base_mesh
        })?;
        let mesh_additive = gpu.create_pipeline(&PipelineDesc {
            cull: CullMode::None,
            depth: DepthState::LEQUAL_READ,
            blend: Some(BlendState::ADDITIVE),
            label: "mesh_additive",
            ..base_mesh
        })?;
        let mesh_wire = gpu.create_pipeline(&PipelineDesc {
            cull: CullMode::None,
            fill: FillMode::Line,
            label: "mesh_wire",
            ..base_mesh
        })?;
        let white_px = [255u8; 4];
        let white_tex = gpu.create_texture(&TextureDesc {
            width: 1,
            height: 1,
            format: TextureFormat::Rgba8,
            sampler: SamplerDesc::nearest_clamp(),
            mips: &[TextureMip { width: 1, height: 1, data: &white_px }],
            generate_mipmaps: false,
            label: "white_1x1",
        })?;

        let hud = Hud2D::new(&mut gpu, font_cfg)?;
        let unit_wheel = build_procedural_wheel(&mut gpu);
        let unit_shadow = build_procedural_shadow(&mut gpu);
        let unit_quad = build_unit_quad(&mut gpu);
        let turntable = build_turntable(&mut gpu);
        let default_draw_dist = if gpu.caps().is_gles { 650.0 } else { 950.0 };

        Ok(Self {
            gpu,
            pipes: Pipelines {
                sky,
                blit,
                course_opaque,
                course_cutout,
                course_blend,
                mesh_opaque,
                mesh_opaque_2s,
                mesh_blend,
                mesh_additive,
                mesh_wire,
                white_tex,
            },
            unit_wheel,
            unit_shadow,
            unit_quad,
            turntable,
            scale_rt: None,
            viewer_scene: None,
            course: None,
            cars: Vec::new(),
            last_stats: FrameStats::default(),
            hud,
            shading: ShadingMode::Textured,
            render_scale: 1.0,
            max_tex_dim: 0,
            draw_dist: default_draw_dist,
            env: EnvironmentStyle::default(),
        })
    }

    pub fn backend_label(&self) -> &'static str {
        let caps = self.gpu.caps();
        match caps.backend {
            BackendKind::Vulkan => "VK1.3",
            BackendKind::Gl if caps.is_gles => "GLES3",
            BackendKind::Gl => "GL3.3",
        }
    }

    pub fn last_stats(&self) -> FrameStats {
        self.last_stats
    }

    pub fn gpu(&self) -> &GfxDevice {
        &self.gpu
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
            total += car.vram_tex_bytes();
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
            c.world.destroy(&mut self.gpu);
            if let Some(s) = c.sky {
                s.destroy(&mut self.gpu);
            }
        }
        self.env = EnvironmentStyle::default();
    }

    pub fn clear_cars(&mut self) {
        for slot in self.cars.drain(..) {
            if let Some(car) = slot {
                car.destroy(&mut self.gpu);
            }
        }
    }

    pub fn remove_car(&mut self, handle: CarGpuHandle) {
        if let Some(slot) = self.cars.get_mut(handle.0) {
            if let Some(car) = slot.take() {
                car.destroy(&mut self.gpu);
            }
        }
    }

    pub fn upload_scene(&mut self, scene: &SceneMesh) {
        if let Some((old, _, _)) = self.viewer_scene.take() {
            old.destroy(&mut self.gpu);
        }
        let empty = HashSet::new();
        let opts = BakeOptions {
            is_course: scene.is_course,
            include_aux: scene.include_aux_passes,
            skip_shapes: &empty,
            unlit_all: false,
            max_tex_dim: self.max_tex_dim,
            chunk_course: scene.is_course,
            vls: None,
            build_atlas: true,
        };
        let baked = bake_model_sets(&scene.model_sets, &opts);
        let mesh = upload_baked_rgba_mesh(&mut self.gpu, &baked.mesh, &baked.textures);
        self.env = EnvironmentStyle::default();
        self.viewer_scene = Some((mesh, scene.is_course, scene.bounds.radius().max(1.0)));
    }

    pub fn upload_course(&mut self, course: &CourseAsset) -> (usize, usize) {
        self.clear_course();
        let empty = HashSet::new();
        let opts = BakeOptions::course(&empty, self.max_tex_dim, course.vls.as_ref());
        let baked = bake_model_sets(&course.world_sets, &opts);
        let world = upload_baked_rgba_mesh(&mut self.gpu, &baked.mesh, &baked.textures);
        let sky = if !course.sky_sets.is_empty() {
            let mut s_opts = BakeOptions::course(&empty, self.max_tex_dim, None);
            s_opts.unlit_all = true;
            s_opts.chunk_course = false;
            let sb = bake_model_sets(&course.sky_sets, &s_opts);
            Some(upload_baked_rgba_mesh(&mut self.gpu, &sb.mesh, &sb.textures))
        } else {
            None
        };
        self.env = course
            .env
            .map(EnvironmentStyle::from_course_env)
            .unwrap_or_default();
        let vls_coords = course
            .vls
            .as_ref()
            .map(|v| v.nodes.iter().map(|n| [n.x, n.z]).collect())
            .unwrap_or_default();
        let draws = world.draws.len() + sky.as_ref().map_or(0, |s| s.draws.len());
        let vram = world.vram_tex_bytes + sky.as_ref().map_or(0, |s| s.vram_tex_bytes);
        self.course = Some(CourseGpu {
            world,
            sky,
            vls_coords,
            radius: course.bounds.radius().max(100.0),
        });
        (draws, vram)
    }

    pub fn upload_baked_course(
        &mut self,
        course: &BakedCourseAsset,
        pack: &PackV2Reader,
    ) -> (usize, usize) {
        self.clear_course();
        let (world_tex, vram) = upload_pack_textures(&mut self.gpu, &course.world_tex_keys, pack);
        let world = upload_baked_mesh_with_handles(&mut self.gpu, &course.world, world_tex, vram);
        self.env = course
            .env
            .map(EnvironmentStyle::from_course_env)
            .unwrap_or_default();
        let draws = world.draws.len();
        self.course = Some(CourseGpu {
            world,
            sky: None,
            vls_coords: course.vls_coords.clone(),
            radius: course.bounds.radius().max(100.0),
        });
        (draws, vram)
    }

    pub fn upload_car(&mut self, car: &CarAsset) -> CarGpuHandle {
        let skip: HashSet<usize> = car.skip_body_shapes.iter().copied().collect();
        let opts = BakeOptions::car(&skip, self.max_tex_dim);
        let baked = bake_model_sets(std::slice::from_ref(&car.body), &opts);
        let body = upload_baked_rgba_mesh(&mut self.gpu, &baked.mesh, &baked.textures);
        let wheel_front = car
            .wheel_front
            .as_ref()
            .and_then(|w| bake_normalized_wheel(w, self.max_tex_dim))
            .map(|wb| upload_baked_rgba_mesh(&mut self.gpu, &wb.mesh, &wb.textures));
        let wheel_rear = car
            .wheel_rear
            .as_ref()
            .and_then(|w| bake_normalized_wheel(w, self.max_tex_dim))
            .map(|wb| upload_baked_rgba_mesh(&mut self.gpu, &wb.mesh, &wb.textures));
        self.insert_car_gpu(body, None, wheel_front, wheel_rear, car.bounds, car.wheels)
    }

    pub fn upload_baked_car(
        &mut self,
        car: &BakedCarAsset,
        paint_idx: usize,
        pack: &PackV2Reader,
    ) -> CarGpuHandle {
        let paint = &car.paints[paint_idx % car.paints.len().max(1)];
        let (tex_handles, vram) = upload_pack_textures(&mut self.gpu, &paint.tex_keys, pack);
        let body = upload_baked_mesh_with_handles(
            &mut self.gpu,
            &paint.body,
            tex_handles.clone(),
            vram,
        );
        let body_lod1 = paint.body_lod1.as_ref().map(|lod| {
            // `body_lod1` borrows `body`'s texture handles (not owned / double-destroyed).
            upload_baked_mesh_with_handles(&mut self.gpu, lod, tex_handles.clone(), 0)
        });
        let upload_wh = |gpu: &mut GfxDevice, opt: &Option<(BakedMesh, Vec<TexKeyRef>)>| {
            opt.as_ref().map(|(m, keys)| {
                let (th, wv) = upload_pack_textures(gpu, keys, pack);
                upload_baked_mesh_with_handles(gpu, m, th, wv)
            })
        };
        let wheel_front = upload_wh(&mut self.gpu, &car.wheel_front);
        let wheel_rear = upload_wh(&mut self.gpu, &car.wheel_rear);
        self.insert_car_gpu(body, body_lod1, wheel_front, wheel_rear, car.bounds, car.wheels)
    }

    fn insert_car_gpu(
        &mut self,
        body: GpuMesh,
        body_lod1: Option<GpuMesh>,
        wheel_front: Option<GpuMesh>,
        wheel_rear: Option<GpuMesh>,
        bounds: Aabb,
        wheels: WheelPlacement,
    ) -> CarGpuHandle {
        let sz = bounds.size();
        let gpu = CarGpu {
            body,
            body_lod1,
            wheel_front,
            wheel_rear,
            wheels,
            body_size: sz,
            body_min_y: bounds.min[1],
            rear_z_edge: bounds.max[2],
            rear_y_mid: (bounds.min[1] + sz[1] * 0.44).clamp(0.42, 0.85),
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

    pub fn render(&mut self, width: i32, height: i32, view: Mat4, proj: Mat4, eye: Vec3) {
        self.gpu.resize(width.max(1) as u32, height.max(1) as u32);
        self.render_viewer_into(None, view, proj, eye);
        self.gpu.commit();
    }

    fn render_viewer_into(
        &mut self,
        target: Option<RenderTargetId>,
        view: Mat4,
        proj: Mat4,
        eye: Vec3,
    ) {
        let is_course = self.viewer_scene.as_ref().is_some_and(|(_, c, _)| *c);
        let shading = self.shading;
        let env = self.env;
        let pipes = &self.pipes;
        let viewer_scene = &self.viewer_scene;
        let mut stats = FrameStats::default();
        let mut pass = self
            .gpu
            .begin_pass(target, PassAction::clear([0.06, 0.08, 0.12, 1.0]));
        if let Some((mesh, is_c, rad)) = viewer_scene {
            let vp = proj.mul(view);
            let frustum = if *is_c { Some(Frustum::from_view_proj(vp)) } else { None };
            let frame = make_frame_uniforms(vp, eye, *is_c, (*rad * 1.1, *rad * 4.5), shading, env);
            pass.set_uniform(0, &frame);
            stats.ubo_uploads += 1;
            draw_gpu_mesh(&mut pass, pipes, mesh, Mat4::IDENTITY, shading, frustum.as_ref(), None, 1, !*is_c, &mut stats);
            draw_sky(&mut pass, pipes, is_course, false, env, &mut stats);
            pass.set_uniform(0, &frame);
            stats.ubo_uploads += 1;
            draw_gpu_mesh(&mut pass, pipes, mesh, Mat4::IDENTITY, shading, frustum.as_ref(), None, 2, true, &mut stats);
        } else {
            draw_sky(&mut pass, pipes, is_course, false, env, &mut stats);
        }
    }

    #[allow(clippy::too_many_arguments)]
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
    ) -> FrameStats
    where
        F: FnOnce(&mut Hud2D),
    {
        self.gpu.resize(width.max(1) as u32, height.max(1) as u32);
        let stats = self.render_race_into(
            None,
            width,
            height,
            view,
            proj,
            eye,
            cars,
            particles,
            is_showroom,
            draw_hud,
        );
        self.gpu.commit();
        self.last_stats = stats;
        stats
    }

    fn ensure_scale_rt(&mut self, rw: u32, rh: u32) -> Option<RenderTargetId> {
        if let Some((id, cw, ch)) = self.scale_rt {
            if cw == rw && ch == rh {
                return Some(id);
            }
            self.gpu.destroy_render_target(id);
            self.scale_rt = None;
        }
        let id = self
            .gpu
            .create_render_target(&RenderTargetDesc {
                width: rw,
                height: rh,
                with_depth: true,
                sampler: SamplerDesc::linear_clamp(),
                label: "scale_rt",
            })
            .ok()?;
        self.scale_rt = Some((id, rw, rh));
        Some(id)
    }

    #[allow(clippy::too_many_arguments)]
    fn render_race_into<F>(
        &mut self,
        target: Option<RenderTargetId>,
        width: i32,
        height: i32,
        view: Mat4,
        proj: Mat4,
        eye: Vec3,
        cars: &[CarRender],
        particles: &[ParticleRender],
        is_showroom: bool,
        draw_hud: F,
    ) -> FrameStats
    where
        F: FnOnce(&mut Hud2D),
    {
        // Build & upload HUD vertex stream before starting any render pass.
        self.hud.clear();
        draw_hud(&mut self.hud);
        let hud_verts = self.hud.upload(&mut self.gpu);

        let scale = self.render_scale.clamp(0.5, 1.0);
        let out_w = width.max(1) as u32;
        let out_h = height.max(1) as u32;
        let (scene_target, rw, rh) = if scale < 0.995 && !is_showroom {
            let sw = align16(((out_w as f32) * scale).round() as u32).min(out_w);
            let sh = align16(((out_h as f32) * scale).round() as u32).min(out_h);
            if sw < out_w || sh < out_h {
                if let Some(rt) = self.ensure_scale_rt(sw, sh) {
                    (Some(rt), sw, sh)
                } else {
                    (target, out_w, out_h)
                }
            } else {
                (target, out_w, out_h)
            }
        } else {
            (target, out_w, out_h)
        };
        let used_scale_rt = scene_target.is_some() && scene_target != target;
        let flip_v = !self.gpu.caps().origin_top_left;
        let scale_tex = if used_scale_rt {
            scene_target.map(|rt| self.gpu.render_target_texture(rt))
        } else {
            None
        };

        let mut stats = FrameStats {
            vram_bytes: self.vram_texture_bytes(),
            render_w: rw,
            render_h: rh,
            ..Default::default()
        };

        let shading = self.shading;
        let env = self.env;
        let draw_dist = self.draw_dist.max(150.0);
        let pipes = &self.pipes;
        let turntable = &self.turntable;
        let unit_shadow = &self.unit_shadow;
        let unit_wheel = &self.unit_wheel;
        let unit_quad = &self.unit_quad;
        let course_opt = &self.course;
        let car_list = &self.cars;
        let hud = &self.hud;

        {
            let mut pass = self
                .gpu
                .begin_pass(scene_target, PassAction::clear([0.06, 0.08, 0.12, 1.0]));
            let vp = proj.mul(view);
            let frustum = Frustum::from_view_proj(vp);

            let rad = course_opt.as_ref().map_or(800.0, |c| c.radius);
            let fog_near = (draw_dist * 0.48).min(rad * 1.05);
            let fog_far = draw_dist * 0.96;
            let mut world_env = env;
            if draw_dist < 1400.0 {
                world_env.fog_max = world_env.fog_max.max(0.78);
            }
            let world_frame = make_frame_uniforms(vp, eye, true, (fog_near, fog_far), shading, world_env);
            let car_frame = make_frame_uniforms(
                vp,
                eye,
                false,
                if is_showroom { (22.0, 90.0) } else { (fog_near, fog_far) },
                shading,
                env,
            );
            let vls_pair = course_opt
                .as_ref()
                .and_then(|c| nearest_vls_pair(&c.vls_coords, eye[0], eye[2], 220.0));
            let use_fast_course = shading == ShadingMode::Textured;

            // Pre-filter visible cars against the world-space frustum.
            let mut visible_cars: Vec<(usize, &CarGpu, f32)> = Vec::with_capacity(cars.len());
            for (ci, inst) in cars.iter().enumerate() {
                if inst.hidden {
                    continue;
                }
                let Some(Some(gpu)) = car_list.get(inst.handle.0) else {
                    continue;
                };
                let center = inst.body_matrix.transform_point([0.0, 0.7, 0.0]);
                if !is_showroom && !frustum.intersects_sphere(center, 3.6) {
                    stats.culled_draws += gpu.body.draws.len() as u32 + 5;
                    stats.culled_triangles += (gpu.body.indices_tris() + 800) as u32;
                    continue;
                }
                let dx = center[0] - eye[0];
                let dy = center[1] - eye[1];
                let dz = center[2] - eye[2];
                visible_cars.push((ci, gpu, dx * dx + dy * dy + dz * dz));
            }

            // Pass A: opaque + cutout geometry first (fills depth buffer with Early-Z / HSR).
            if is_showroom {
                pass.set_uniform(0, &car_frame);
                stats.ubo_uploads += 1;
                draw_gpu_mesh(&mut pass, pipes, turntable, Mat4::IDENTITY, shading, None, None, 1, true, &mut stats);
            } else if let Some(course) = course_opt {
                pass.set_uniform(0, &world_frame);
                stats.ubo_uploads += 1;
                if use_fast_course {
                    draw_course_fast(&mut pass, pipes, &course.world, &frustum, vls_pair, eye, 1, &mut stats);
                } else {
                    draw_gpu_mesh(&mut pass, pipes, &course.world, Mat4::IDENTITY, shading, Some(&frustum), vls_pair, 1, false, &mut stats);
                }
                pass.set_uniform(0, &car_frame);
                stats.ubo_uploads += 1;
            } else {
                pass.set_uniform(0, &car_frame);
                stats.ubo_uploads += 1;
            }

            for &(ci, gpu, dist_sq) in &visible_cars {
                let inst = &cars[ci];
                let wp = gpu.wheels;
                let body_lift = (0.14 - gpu.body_min_y).clamp(-0.08, 0.16);
                let body_xform = inst.body_matrix.mul(Mat4::translation([0.0, body_lift, 0.0]));

                if is_showroom || dist_sq <= 85.0 * 85.0 {
                    let use_simple = !is_showroom && dist_sq > 42.0 * 42.0;
                    let wf_mesh = if use_simple {
                        unit_wheel
                    } else {
                        gpu.wheel_front.as_ref().unwrap_or(unit_wheel)
                    };
                    let wr_mesh = if use_simple {
                        unit_wheel
                    } else {
                        gpu.wheel_rear
                            .as_ref()
                            .or(gpu.wheel_front.as_ref())
                            .unwrap_or(unit_wheel)
                    };
                    let wheel_specs = [
                        (-wp.half_track, wp.radius_front, wp.front_z, wp.width_front, wp.radius_front, inst.steer_rad, true, wf_mesh),
                        (wp.half_track, wp.radius_front, wp.front_z, wp.width_front, wp.radius_front, inst.steer_rad, false, wf_mesh),
                        (-wp.half_track, wp.radius_rear, wp.rear_z, wp.width_rear, wp.radius_rear, 0.0, true, wr_mesh),
                        (wp.half_track, wp.radius_rear, wp.rear_z, wp.width_rear, wp.radius_rear, 0.0, false, wr_mesh),
                    ];
                    for (wx, wy, wz, ww, wr, steer, is_left, wmesh) in wheel_specs {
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
                        draw_gpu_mesh(&mut pass, pipes, wmesh, m, shading, None, None, 1, true, &mut stats);
                    }
                } else {
                    stats.culled_draws += 4;
                }

                let body_mesh = if !is_showroom && dist_sq > 40.0 * 40.0 {
                    gpu.body_lod1.as_ref().unwrap_or(&gpu.body)
                } else {
                    &gpu.body
                };
                draw_gpu_mesh(&mut pass, pipes, body_mesh, body_xform, shading, None, None, 1, false, &mut stats);
            }

            // Sky at z = 1.0 (LEQUAL_READ): Early-Z skips ~65% of screen pixels already covered.
            draw_sky(&mut pass, pipes, !is_showroom, is_showroom, env, &mut stats);

            // Pass B: alpha-blended course decals, shadows, car glass, brake lights, particles.
            if !is_showroom {
                if let Some(course) = course_opt {
                    pass.set_uniform(0, &world_frame);
                    stats.ubo_uploads += 1;
                    if let Some(sky) = &course.sky {
                        draw_gpu_mesh(&mut pass, pipes, sky, Mat4::IDENTITY, shading, None, None, 3, true, &mut stats);
                    }
                    if use_fast_course {
                        draw_course_fast(&mut pass, pipes, &course.world, &frustum, vls_pair, eye, 2, &mut stats);
                    } else {
                        draw_gpu_mesh(&mut pass, pipes, &course.world, Mat4::IDENTITY, shading, Some(&frustum), vls_pair, 2, true, &mut stats);
                    }
                }
            }

            pass.set_uniform(0, &car_frame);
            stats.ubo_uploads += 1;

            for &(ci, gpu, dist_sq) in &visible_cars {
                if !is_showroom && dist_sq > 80.0 * 80.0 {
                    stats.culled_draws += 1;
                    continue;
                }
                let inst = &cars[ci];
                let s = Mat4::scale([
                    gpu.body_size[0].max(1.5) * 1.22,
                    1.0,
                    gpu.body_size[2].max(3.2) * 1.10,
                ]);
                draw_gpu_mesh(&mut pass, pipes, unit_shadow, inst.shadow_matrix.mul(s), shading, None, None, 2, true, &mut stats);
            }

            for &(ci, gpu, dist_sq) in &visible_cars {
                let inst = &cars[ci];
                let body_lift = (0.14 - gpu.body_min_y).clamp(-0.08, 0.16);
                let body_xform = inst.body_matrix.mul(Mat4::translation([0.0, body_lift, 0.0]));
                let body_mesh = if !is_showroom && dist_sq > 40.0 * 40.0 {
                    gpu.body_lod1.as_ref().unwrap_or(&gpu.body)
                } else {
                    &gpu.body
                };
                draw_gpu_mesh(&mut pass, pipes, body_mesh, body_xform, shading, None, None, 2, true, &mut stats);

                if inst.braking && (is_showroom || dist_sq <= 90.0 * 90.0) {
                    let bx = gpu.half_width * 0.62;
                    let by = gpu.rear_y_mid + body_lift;
                    let bz = gpu.rear_z_edge + 0.03;
                    for &side in &[-bx, bx] {
                        let bm = inst
                            .body_matrix
                            .mul(Mat4::translation([side, by, bz]))
                            .mul(Mat4::scale([0.36, 0.14, 1.0]));
                        draw_tinted_quad(&mut pass, pipes, unit_quad, bm, [1.0, 0.12, 0.08, 0.85], [1.4, 0.15, 0.08], true);
                        stats.draw_calls += 1;
                        stats.triangles += 2;
                    }
                }
            }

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
                    draw_tinted_quad(&mut pass, pipes, unit_quad, m, p.color, [0.0; 3], false);
                    stats.draw_calls += 1;
                    stats.triangles += 2;
                }
            }

            if !used_scale_rt {
                hud.draw(&mut pass, hud_verts, width, height);
                if hud_verts > 0 {
                    stats.draw_calls += 1;
                    stats.triangles += hud_verts / 3;
                }
            }
        }

        if let Some(stex) = scale_tex {
            let mut out_pass = self
                .gpu
                .begin_pass(target, PassAction::clear([0.0, 0.0, 0.0, 1.0]));
            out_pass.set_pipeline(self.pipes.blit);
            out_pass.set_uniform(
                0,
                &BlitUniforms {
                    params: [if flip_v { 1.0 } else { 0.0 }, 0.0, 0.0, 0.0],
                },
            );
            out_pass.set_bindings(&Bindings {
                textures: &[stex],
                ..Default::default()
            });
            out_pass.draw(0, 3, 1);
            stats.draw_calls += 1;
            stats.triangles += 1;
            self.hud.draw(&mut out_pass, hud_verts, width, height);
            if hud_verts > 0 {
                stats.draw_calls += 1;
                stats.triangles += hud_verts / 3;
            }
        }

        stats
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
        let w = width.max(1) as u32;
        let h = height.max(1) as u32;
        let target = self.gpu.create_render_target(&RenderTargetDesc {
            width: w,
            height: h,
            with_depth: true,
            sampler: SamplerDesc::linear_clamp(),
            label: "race_ppm",
        })?;
        self.render_race_into(
            Some(target),
            width,
            height,
            view,
            proj,
            eye,
            cars,
            particles,
            is_showroom,
            draw_hud,
        );
        self.gpu.commit();
        let res = self.gpu.save_target_ppm(target, w, h, out_path);
        self.gpu.destroy_render_target(target);
        res
    }

    pub fn render_to_ppm(
        &mut self,
        width: i32,
        height: i32,
        view: Mat4,
        proj: Mat4,
        eye: Vec3,
        out_path: &Path,
    ) -> Result<(), String> {
        let w = width.max(1) as u32;
        let h = height.max(1) as u32;
        let target = self.gpu.create_render_target(&RenderTargetDesc {
            width: w,
            height: h,
            with_depth: true,
            sampler: SamplerDesc::linear_clamp(),
            label: "viewer_ppm",
        })?;
        self.render_viewer_into(Some(target), view, proj, eye);
        self.gpu.commit();
        let res = self.gpu.save_target_ppm(target, w, h, out_path);
        self.gpu.destroy_render_target(target);
        res
    }
}

fn make_frame_uniforms(
    vp: Mat4,
    eye: Vec3,
    is_course: bool,
    fog: (f32, f32),
    shading: ShadingMode,
    env: EnvironmentStyle,
) -> FrameUniforms {
    let sun = normalize(env.sun_dir);
    let mode_i = match shading {
        ShadingMode::Textured => 0,
        ShadingMode::Clay | ShadingMode::Wireframe => 1,
        ShadingMode::Normals => 2,
    };
    FrameUniforms {
        view_proj: vp.0,
        eye_pos: [eye[0], eye[1], eye[2], 0.0],
        sun_dir: [sun[0], sun[1], sun[2], 0.0],
        fog_range: [fog.0, fog.1, env.fog_max, 0.0],
        fog_color: [env.fog_color[0], env.fog_color[1], env.fog_color[2], 0.0],
        params: [mode_i, i32::from(is_course), 0, 0],
    }
}

fn draw_sky(
    pass: &mut Pass<'_>,
    pipes: &Pipelines,
    is_day_sky: bool,
    is_showroom: bool,
    env: EnvironmentStyle,
    stats: &mut FrameStats,
) {
    let u = if is_day_sky {
        SkyUniforms {
            top: [env.sky_top[0], env.sky_top[1], env.sky_top[2], 1.0],
            bottom_horizon: [env.sky_bottom[0], env.sky_bottom[1], env.sky_bottom[2], 0.44],
        }
    } else if is_showroom {
        SkyUniforms {
            top: [0.09, 0.14, 0.24, 1.0],
            bottom_horizon: [0.20, 0.24, 0.30, 0.0],
        }
    } else {
        SkyUniforms {
            top: [0.16, 0.20, 0.27, 1.0],
            bottom_horizon: [0.06, 0.08, 0.11, 0.0],
        }
    };
    pass.set_pipeline(pipes.sky);
    pass.set_uniform(0, &u);
    pass.draw(0, 3, 1);
    stats.ubo_uploads += 1;
    stats.draw_calls += 1;
    stats.triangles += 1;
}

/// Ultra-fast world-space course renderer: zero per-draw `DrawUniforms` (`glBufferData`) uploads,
/// vertex-lit split pipelines (Early-Z preserved for opaque), frustum + `Vls0` + small-prop cull.
#[allow(clippy::too_many_arguments)]
fn draw_course_fast(
    pass: &mut Pass<'_>,
    pipes: &Pipelines,
    mesh: &GpuMesh,
    frustum: &Frustum,
    vls_pair: Option<(usize, usize)>,
    eye: Vec3,
    pass_mask: u8, // 1 = opaque+cutout, 2 = blend
    stats: &mut FrameStats,
) {
    let mut cur_pipe = PipelineId::INVALID;
    let mut cur_tex = TextureId::INVALID;
    for d in &mesh.draws {
        let is_blend = d.alpha_mode == 2;
        if (pass_mask == 1 && is_blend) || (pass_mask == 2 && !is_blend) {
            continue;
        }
        if !frustum.intersects_aabb(d.bounds) {
            stats.culled_draws += 1;
            stats.culled_triangles += d.index_count / 3;
            continue;
        }
        if let Some((n0, n1)) = vls_pair {
            if !d.vls_mask.is_empty() {
                let v0 = d.vls_mask.get(n0 / 64).is_some_and(|w| (w & (1u64 << (n0 % 64))) != 0);
                let v1 = d.vls_mask.get(n1 / 64).is_some_and(|w| (w & (1u64 << (n1 % 64))) != 0);
                if !v0 && !v1 {
                    stats.culled_draws += 1;
                    stats.culled_triangles += d.index_count / 3;
                    continue;
                }
            }
        }
        if d.bounds_radius < 40.0 {
            let dx = d.bounds_center[0] - eye[0];
            let dy = d.bounds_center[1] - eye[1];
            let dz = d.bounds_center[2] - eye[2];
            let d2 = dx * dx + dy * dy + dz * dz;
            let skip = (d.bounds_radius < 8.0 && d2 > 220.0 * 220.0)
                || (d.bounds_radius < 22.0 && d2 > 400.0 * 400.0)
                || (d.alpha_mode == 1 && d2 > 340.0 * 340.0);
            if skip {
                stats.culled_draws += 1;
                stats.culled_triangles += d.index_count / 3;
                continue;
            }
        }
        let pipe = match d.alpha_mode {
            1 => pipes.course_cutout,
            2 => pipes.course_blend,
            _ => pipes.course_opaque,
        };
        let tex = if d.texture.is_valid() {
            d.texture
        } else {
            pipes.white_tex
        };
        if pipe != cur_pipe {
            pass.set_pipeline(pipe);
            cur_pipe = pipe;
            cur_tex = TextureId::INVALID;
        }
        if tex != cur_tex {
            pass.set_bindings(&Bindings {
                vertex_buffers: &[mesh.vbo],
                index_buffer: Some((mesh.ebo, IndexType::U32, 0)),
                textures: &[tex],
                ..Default::default()
            });
            cur_tex = tex;
        }
        pass.draw_indexed(d.index_offset as u32, d.index_count, 1);
        stats.draw_calls += 1;
        stats.triangles += d.index_count / 3;
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct DrawUniformKey {
    diffuse: [u32; 4],
    specular: [u32; 3],
    emissive: [u32; 3],
    flags: [i32; 3],
}

#[allow(clippy::too_many_arguments)]
fn draw_gpu_mesh(
    pass: &mut Pass<'_>,
    pipes: &Pipelines,
    mesh: &GpuMesh,
    model: Mat4,
    shading: ShadingMode,
    frustum: Option<&Frustum>,
    vls_pair: Option<(usize, usize)>,
    pass_mask: u8, // 1 = opaque+cutout, 2 = blend, 3 = all
    two_sided: bool,
    stats: &mut FrameStats,
) {
    let wire = shading == ShadingMode::Wireframe;
    let mut cur_pipe = PipelineId::INVALID;
    let mut cur_tex = TextureId::INVALID;
    let mut cur_ukey: Option<DrawUniformKey> = None;
    for d in &mesh.draws {
        let is_blend = d.alpha_mode == 2;
        if (pass_mask == 1 && is_blend) || (pass_mask == 2 && !is_blend) {
            continue;
        }
        if let Some(f) = frustum {
            if !f.intersects_aabb(d.bounds) {
                stats.culled_draws += 1;
                stats.culled_triangles += d.index_count / 3;
                continue;
            }
        }
        if let Some((n0, n1)) = vls_pair {
            if !d.vls_mask.is_empty() {
                let v0 = d.vls_mask.get(n0 / 64).is_some_and(|w| (w & (1u64 << (n0 % 64))) != 0);
                let v1 = d.vls_mask.get(n1 / 64).is_some_and(|w| (w & (1u64 << (n1 % 64))) != 0);
                if !v0 && !v1 {
                    stats.culled_draws += 1;
                    stats.culled_triangles += d.index_count / 3;
                    continue;
                }
            }
        }
        let pipe = if wire {
            pipes.mesh_wire
        } else if d.alpha_mode == 2 {
            pipes.mesh_blend
        } else if two_sided {
            pipes.mesh_opaque_2s
        } else {
            pipes.mesh_opaque
        };
        let tex = if d.texture.is_valid() {
            d.texture
        } else {
            pipes.white_tex
        };
        if pipe != cur_pipe {
            pass.set_pipeline(pipe);
            cur_pipe = pipe;
            cur_tex = TextureId::INVALID;
            cur_ukey = None;
        }
        if tex != cur_tex {
            pass.set_bindings(&Bindings {
                vertex_buffers: &[mesh.vbo],
                index_buffer: Some((mesh.ebo, IndexType::U32, 0)),
                textures: &[tex],
                ..Default::default()
            });
            cur_tex = tex;
        }
        let flags3 = [i32::from(d.texture.is_valid()), d.alpha_mode, i32::from(d.unlit)];
        let ukey = DrawUniformKey {
            diffuse: d.diffuse.map(f32::to_bits),
            specular: d.specular.map(f32::to_bits),
            emissive: d.emissive.map(f32::to_bits),
            flags: flags3,
        };
        if cur_ukey != Some(ukey) {
            pass.set_uniform(
                1,
                &DrawUniforms {
                    model: model.0,
                    diffuse: d.diffuse,
                    specular: [d.specular[0], d.specular[1], d.specular[2], 0.0],
                    emissive: [d.emissive[0], d.emissive[1], d.emissive[2], 0.0],
                    flags: [flags3[0], flags3[1], flags3[2], 0],
                },
            );
            stats.ubo_uploads += 1;
            cur_ukey = Some(ukey);
        }
        pass.draw_indexed(d.index_offset as u32, d.index_count, 1);
        stats.draw_calls += 1;
        stats.triangles += d.index_count / 3;
    }
}

fn draw_tinted_quad(
    pass: &mut Pass<'_>,
    pipes: &Pipelines,
    unit_quad: &GpuMesh,
    model: Mat4,
    color: Vec4,
    emissive: Vec3,
    additive: bool,
) {
    let pipe = if additive {
        pipes.mesh_additive
    } else {
        pipes.mesh_blend
    };
    pass.set_pipeline(pipe);
    pass.set_bindings(&Bindings {
        vertex_buffers: &[unit_quad.vbo],
        index_buffer: Some((unit_quad.ebo, IndexType::U32, 0)),
        textures: &[unit_quad.textures[0]],
        ..Default::default()
    });
    pass.set_uniform(
        1,
        &DrawUniforms {
            model: model.0,
            diffuse: color,
            specular: [0.0; 4],
            emissive: [emissive[0], emissive[1], emissive[2], 0.0],
            flags: [1, 2, 1, 0],
        },
    );
    pass.draw_indexed(0, 6, 1);
}

impl Drop for Renderer {
    fn drop(&mut self) {
        if let Some((rt, _, _)) = self.scale_rt.take() {
            self.gpu.destroy_render_target(rt);
        }
        if let Some((m, _, _)) = self.viewer_scene.take() {
            m.destroy(&mut self.gpu);
        }
        self.clear_course();
        self.clear_cars();
        self.hud.destroy(&mut self.gpu);
        // `GfxDevice::drop` releases remaining pipelines, shaders, buffers, and textures cleanly.
    }
}

fn nearest_vls_pair(coords: &[[f32; 2]], x: f32, z: f32, max_dist: f32) -> Option<(usize, usize)> {
    if coords.is_empty() {
        return None;
    }
    let mut best0 = (usize::MAX, f32::INFINITY);
    let mut best1 = (usize::MAX, f32::INFINITY);
    for (i, &[nx, nz]) in coords.iter().enumerate() {
        let dx = nx - x;
        let dz = nz - z;
        let d2 = dx * dx + dz * dz;
        if d2 < best0.1 {
            best1 = best0;
            best0 = (i, d2);
        } else if d2 < best1.1 {
            best1 = (i, d2);
        }
    }
    let limit = max_dist * max_dist;
    if best0.0 == usize::MAX || best0.1 > limit {
        return None;
    }
    let second = if best1.0 != usize::MAX && best1.1 <= limit {
        best1.0
    } else {
        best0.0
    };
    Some((best0.0, second))
}

fn upload_baked_rgba_mesh(
    gpu: &mut GfxDevice,
    mesh: &BakedMesh,
    textures: &[BakedTexture],
) -> GpuMesh {
    let mut handles = Vec::with_capacity(textures.len());
    let mut vram = 0usize;
    for t in textures {
        let id = upload_rgba_texture(gpu, t.width, t.height, &t.rgba, t.clamp_s, t.clamp_t, true);
        vram += t.rgba.len();
        handles.push(id);
    }
    upload_baked_mesh_with_handles(gpu, mesh, handles, vram)
}

fn upload_pack_textures(
    gpu: &mut GfxDevice,
    keys: &[TexKeyRef],
    pack: &PackV2Reader,
) -> (Vec<TextureId>, usize) {
    let mut handles = Vec::with_capacity(keys.len());
    let mut vram = 0usize;
    for kr in keys {
        match pack.read_texture(&kr.key) {
            Ok(enc) => {
                let (id, bytes) = upload_etc2_texture(gpu, &enc, kr.clamp_s, kr.clamp_t);
                handles.push(id);
                vram += bytes;
            }
            Err(_) => handles.push(TextureId::INVALID),
        }
    }
    (handles, vram)
}

fn upload_etc2_texture(
    gpu: &mut GfxDevice,
    enc: &EncodedEtc2Texture,
    clamp_s: bool,
    clamp_t: bool,
) -> (TextureId, usize) {
    if gpu.caps().supports_etc2 {
        let mut mips = Vec::with_capacity(enc.mip_count as usize);
        for lvl in 0..enc.mip_count {
            if let Some((mw, mh, data)) = enc.mip_slice(lvl) {
                mips.push(TextureMip {
                    width: mw,
                    height: mh,
                    data,
                });
            }
        }
        let format = match enc.format {
            Etc2Format::Rgb8 => TextureFormat::Etc2Rgb8,
            Etc2Format::Rgba8Eac => TextureFormat::Etc2Rgba8,
        };
        let mip_filter = if mips.len() > 1 {
            Some(if gpu.caps().is_gles { Filter::Nearest } else { Filter::Linear })
        } else {
            None
        };
        let id = gpu
            .create_texture(&TextureDesc {
                width: enc.width,
                height: enc.height,
                format,
                sampler: SamplerDesc {
                    min_filter: Filter::Linear,
                    mag_filter: Filter::Linear,
                    mip_filter,
                    wrap_u: if clamp_s { Wrap::ClampToEdge } else { Wrap::Repeat },
                    wrap_v: if clamp_t { Wrap::ClampToEdge } else { Wrap::Repeat },
                },
                mips: &mips,
                generate_mipmaps: false,
                label: "tex_etc2",
            })
            .expect("create etc2 texture");
        (id, enc.data.len())
    } else {
        let (w, h, m0) = enc.mip_slice(0).unwrap_or((1, 1, &[]));
        let rgba = if m0.is_empty() {
            vec![255u8; 4]
        } else {
            decode_etc2_rgba(m0, w, h, enc.format)
        };
        let id = upload_rgba_texture(gpu, w.max(1), h.max(1), &rgba, clamp_s, clamp_t, true);
        (id, rgba.len())
    }
}

fn upload_baked_mesh_with_handles(
    gpu: &mut GfxDevice,
    mesh: &BakedMesh,
    textures: Vec<TextureId>,
    vram_tex_bytes: usize,
) -> GpuMesh {
    let mut verts = Vec::with_capacity(mesh.vertices.len());
    for v in &mesh.vertices {
        verts.push(GpuVertex {
            pos: v.pos,
            normal: [
                pack_snorm16(v.normal[0]),
                pack_snorm16(v.normal[1]),
                pack_snorm16(v.normal[2]),
                0,
            ],
            uv: v.uv,
            color: v.color,
        });
    }
    let mut draws = Vec::with_capacity(mesh.draws.len());
    for d in &mesh.draws {
        let tex = if d.texture_index == u32::MAX {
            TextureId::INVALID
        } else {
            textures
                .get(d.texture_index as usize)
                .copied()
                .unwrap_or(TextureId::INVALID)
        };
        let (bounds_center, bounds_radius) = if d.bounds.is_valid() {
            (d.bounds.center(), d.bounds.radius())
        } else {
            ([0.0; 3], f32::INFINITY)
        };
        draws.push(GpuDraw {
            index_offset: d.index_offset as usize,
            index_count: d.index_count,
            texture: tex,
            alpha_mode: d.alpha_mode as i32,
            diffuse: [1.0; 4],
            specular: d.specular,
            emissive: [0.0; 3],
            unlit: d.unlit,
            bounds: d.bounds,
            bounds_center,
            bounds_radius,
            vls_mask: d.vls_mask.clone(),
        });
    }
    upload_raw_mesh(gpu, &verts, &mesh.indices, textures, draws, vram_tex_bytes)
}

fn upload_raw_mesh(
    gpu: &mut GfxDevice,
    verts: &[GpuVertex],
    indices: &[u32],
    textures: Vec<TextureId>,
    draws: Vec<GpuDraw>,
    vram_tex_bytes: usize,
) -> GpuMesh {
    let vbo = gpu
        .create_buffer(&BufferDesc {
            kind: BufferKind::Vertex,
            usage: BufferUsage::Immutable,
            size: 0,
            data: Some(slice_as_bytes(verts)),
            label: "mesh_vbo",
        })
        .expect("create mesh vbo");
    let ebo = gpu
        .create_buffer(&BufferDesc {
            kind: BufferKind::Index,
            usage: BufferUsage::Immutable,
            size: 0,
            data: Some(slice_as_bytes(indices)),
            label: "mesh_ibo",
        })
        .expect("create mesh ibo");
    GpuMesh {
        vbo,
        ebo,
        textures,
        draws,
        vram_tex_bytes,
    }
}

fn upload_rgba_texture(
    gpu: &mut GfxDevice,
    w: u32,
    h: u32,
    rgba: &[u8],
    clamp_s: bool,
    clamp_t: bool,
    mipmaps: bool,
) -> TextureId {
    let mip_filter = if mipmaps {
        // Bilinear-mipmap on GLES cuts Mali-G31 texture fetch bandwidth in half vs trilinear.
        Some(if gpu.caps().is_gles { Filter::Nearest } else { Filter::Linear })
    } else {
        None
    };
    gpu.create_texture(&TextureDesc {
        width: w,
        height: h,
        format: TextureFormat::Rgba8,
        sampler: SamplerDesc {
            min_filter: Filter::Linear,
            mag_filter: Filter::Linear,
            mip_filter,
            wrap_u: if clamp_s { Wrap::ClampToEdge } else { Wrap::Repeat },
            wrap_v: if clamp_t { Wrap::ClampToEdge } else { Wrap::Repeat },
        },
        mips: &[TextureMip { width: w, height: h, data: rgba }],
        generate_mipmaps: mipmaps,
        label: "tex",
    })
    .expect("create rgba texture")
}

fn push_v(verts: &mut Vec<GpuVertex>, p: Vec3, n: Vec3, uv: [f32; 2], c: Vec4) {
    verts.push(GpuVertex {
        pos: p,
        normal: [pack_snorm16(n[0]), pack_snorm16(n[1]), pack_snorm16(n[2]), 0],
        uv,
        color: BakedVertex::encode_color(c),
    });
}

/// Procedural unit wheel (axis = X, width in `[-0.5, 0.5]`, radius `1.0`, right-side outer = `+X`).
/// Dark rubber tire + metallic lip + dark barrel + 6 sculpted alloy spokes + brake disc.
fn build_procedural_wheel(gpu: &mut GfxDevice) -> GpuMesh {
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
        verts: &mut Vec<GpuVertex>,
        indices: &mut Vec<u32>,
        segs: usize,
        r: f32,
        x0: f32,
        x1: f32,
        col: Vec4,
        outward: bool,
    ) {
        let base = verts.len() as u32;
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
        verts: &mut Vec<GpuVertex>,
        indices: &mut Vec<u32>,
        segs: usize,
        x: f32,
        r0: f32,
        r1: f32,
        nx: f32,
        col: Vec4,
    ) {
        let base = verts.len() as u32;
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
        let base = verts.len() as u32;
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
            index_count: rubber_count as u32,
            texture: TextureId::INVALID,
            alpha_mode: 0,
            diffuse: [1.0; 4],
            specular: [0.02, 0.02, 0.02],
            emissive: [0.0; 3],
            unlit: false,
            bounds: Aabb::EMPTY,
            bounds_center: [0.0; 3],
            bounds_radius: f32::INFINITY,
            vls_mask: Vec::new(),
        },
        GpuDraw {
            index_offset: rubber_count,
            index_count: (indices.len() - rubber_count) as u32,
            texture: TextureId::INVALID,
            alpha_mode: 0,
            diffuse: [1.0; 4],
            specular: [0.85, 0.88, 0.92],
            emissive: [0.0; 3],
            unlit: false,
            bounds: Aabb::EMPTY,
            bounds_center: [0.0; 3],
            bounds_radius: f32::INFINITY,
            vls_mask: Vec::new(),
        },
    ];
    upload_raw_mesh(gpu, &verts, &indices, Vec::new(), draws, 0)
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

fn build_procedural_shadow(gpu: &mut GfxDevice) -> GpuMesh {
    let rgba = build_soft_disc_rgba(64, 0, 0, 0, 0.72);
    let tex = upload_rgba_texture(gpu, 64, 64, &rgba, true, true, false);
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
        bounds: Aabb::EMPTY,
        bounds_center: [0.0; 3],
        bounds_radius: f32::INFINITY,
        vls_mask: Vec::new(),
    }];
    upload_raw_mesh(gpu, &verts, &indices, vec![tex], draws, rgba.len())
}

fn build_unit_quad(gpu: &mut GfxDevice) -> GpuMesh {
    let rgba = build_soft_disc_rgba(64, 255, 255, 255, 1.0);
    let tex = upload_rgba_texture(gpu, 64, 64, &rgba, true, true, false);
    let mut verts = Vec::new();
    push_v(&mut verts, [-0.5, -0.5, 0.0], [0.0, 0.0, 1.0], [0.0, 0.0], [1.0; 4]);
    push_v(&mut verts, [0.5, -0.5, 0.0], [0.0, 0.0, 1.0], [1.0, 0.0], [1.0; 4]);
    push_v(&mut verts, [0.5, 0.5, 0.0], [0.0, 0.0, 1.0], [1.0, 1.0], [1.0; 4]);
    push_v(&mut verts, [-0.5, 0.5, 0.0], [0.0, 0.0, 1.0], [0.0, 1.0], [1.0; 4]);
    let indices = vec![0, 1, 2, 0, 2, 3];
    upload_raw_mesh(gpu, &verts, &indices, vec![tex], Vec::new(), rgba.len())
}

fn build_turntable(gpu: &mut GfxDevice) -> GpuMesh {
    let mut verts = Vec::new();
    let mut indices = Vec::new();
    let segs = 64usize;
    let mut add_disc = |y: f32, r0: f32, r1: f32, c0: Vec4, c1: Vec4| {
        let base = verts.len() as u32;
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
        index_count: indices.len() as u32,
        texture: TextureId::INVALID,
        alpha_mode: 0,
        diffuse: [1.0; 4],
        specular: [0.16, 0.19, 0.24],
        emissive: [0.0; 3],
        unlit: false,
        bounds: Aabb::EMPTY,
        bounds_center: [0.0; 3],
        bounds_radius: f32::INFINITY,
        vls_mask: Vec::new(),
    }];
    upload_raw_mesh(gpu, &verts, &indices, Vec::new(), draws, 0)
}
