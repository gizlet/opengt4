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
use opengt4_formats::runway::RibbonPoint;
use opengt4_pack::bake::{
    bake_model_sets, bake_normalized_wheel, BakeOptions, BakedMesh, BakedTexture, BakedVertex,
};
use opengt4_pack::etc2::{decode_etc2_rgba, EncodedEtc2Texture, Etc2Format};
use opengt4_pack::v2::{BakedCarAsset, BakedCourseAsset, PackV2Reader, TexKeyRef};

use crate::hud2d::Hud2D;
use crate::shader::{
    BlitUniforms, DrawUniforms, FrameUniforms, SkyUniforms, BLIT, BLOOM_BLUR, BLOOM_EXTRACT, MESH,
    MESH_CAR_CUTOUT, MESH_CAR_CUTOUT_WRAP, MESH_CAR_FAST, MESH_COURSE, MESH_COURSE_BLEND,
    MESH_COURSE_BLEND_WRAP, MESH_COURSE_WRAP, MESH_CUTOUT, MESH_CUTOUT_WRAP, MESH_UNLIT,
    MESH_WRAP, SKY,
};

/// Compact 32-byte GPU vertex for all fast implicit-LOD draws (clamped atlases, standalone
/// repeating road/terrain textures, and batched quads). Wrapped-atlas draws bind a companion
/// 8-byte `[i16; 4]` `uv_rect` stream at vertex-buffer slot 1.
#[derive(Clone, Copy)]
#[repr(C)]
struct GpuVertex {
    pos: [f32; 3],
    normal: [i16; 4], // Short4Norm (xyz = normal, w = per-vertex specular factor [0..1])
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
    pub course_draws: u32,
    pub course_tris: u32,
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
pub enum QualityPreset {
    Handheld,
    Balanced,
    High,
}

impl QualityPreset {
    pub fn from_str_opt(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "handheld" | "low" => Some(Self::Handheld),
            "balanced" | "medium" | "ps2" => Some(Self::Balanced),
            "high" => Some(Self::High),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Handheld => "handheld",
            Self::Balanced => "balanced",
            Self::High => "high",
        }
    }

    pub fn label(self, zh: bool) -> &'static str {
        match (self, zh) {
            (Self::Handheld, false) => "HANDHELD",
            (Self::Handheld, true) => "掌机流畅",
            (Self::Balanced, false) => "BALANCED",
            (Self::Balanced, true) => "均衡",
            (Self::High, false) => "HIGH",
            (Self::High, true) => "高画质",
        }
    }

    pub fn step(self, delta: isize) -> Self {
        let idx = match self {
            Self::Handheld => 0isize,
            Self::Balanced => 1,
            Self::High => 2,
        };
        match (idx + delta).rem_euclid(3) {
            0 => Self::Handheld,
            1 => Self::Balanced,
            _ => Self::High,
        }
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
    pub reversing: bool,
    /// Exhaust afterfire flame intensity (`0.0..=1.0`).
    pub afterfire: f32,
    /// Thermal brake rotor glow (`0.0..=1.0`) persisting through turn-in and cooling with airflow.
    pub brake_heat: f32,
    /// True for the player's hero vehicle (keeps crisp LOD0 + clear-coat EnvMap on handhelds).
    pub is_hero: bool,
    /// Non-zero phase (`> 0.0`) activates a flashing rooftop amber/blue Pace Car strobe bar.
    pub pace_strobe: f32,
    /// When `true`, renders the vehicle as a translucent Time Trial ghost car.
    pub ghost: bool,
    /// When `true`, draws the uploaded `character/driver.mdl` seated in the cockpit.
    pub show_driver: bool,
    /// Lateral-G body lean angle (radians) applied to the seated driver.
    pub driver_lean: f32,
    pub hidden: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct ParticleRender {
    pub pos: Vec3,
    pub size: f32,
    pub color: Vec4,
    /// When `Some`, emitted as a flat world-space quad (e.g. asphalt skidmark) instead of a
    /// camera-facing soft-disc billboard.
    pub flat_quad: Option<[Vec3; 4]>,
    /// When `true`, renders in the additive glow batch (incandescent wall/car sparks).
    pub additive: bool,
}

struct GpuDraw {
    index_offset: usize,
    index_count: u32,
    texture: TextureId,
    tex_sort_key: u32,
    is_wrapped: bool,
    max_grad: [f32; 2],
    alpha_mode: i32, // 0 = opaque, 1 = cutout, 2 = blend
    diffuse: Vec4,
    specular: Vec3,
    emissive: Vec3,
    unlit: bool,
    bounds: Aabb,
    bounds_radius: f32,
    vls_mask: Vec<u64>,
}

struct GpuMesh {
    vbo: BufferId,
    rect_vbo: Option<BufferId>,
    ebo: BufferId,
    index_type: IndexType,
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
        if let Some(rv) = self.rect_vbo {
            gpu.destroy_buffer(rv);
        }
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
    rear_x_half: f32,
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

/// Only the visibility node pair and pass type determine static course membership.
/// Frustum intersection, distance, sorting and blending still run for each view.
#[derive(Default)]
struct CourseDrawList {
    key: Option<(Option<(usize, usize)>, u8)>,
    indices: Vec<usize>,
    culled: u32,
    culled_tris: u32,
}

impl CourseDrawList {
    fn select(&mut self, draws: &[GpuDraw], pair: Option<(usize, usize)>, mask: u8) {
        let pair = pair.map(|(a, b)| (a.min(b), a.max(b)));
        if self.key == Some((pair, mask)) {
            return;
        }
        self.key = Some((pair, mask));
        self.indices.clear();
        self.culled = 0;
        self.culled_tris = 0;
        for (i, d) in draws.iter().enumerate() {
            if (mask == 1 && d.alpha_mode == 2)
                || (mask == 2 && d.alpha_mode != 2)
                || (mask == 3 && d.alpha_mode != 0)
            {
                continue;
            }
            if let Some((a, b)) = pair {
                let visible = |n: usize| {
                    d.vls_mask
                        .get(n / 64)
                        .is_some_and(|bits| bits & (1u64 << (n % 64)) != 0)
                };
                if !d.vls_mask.is_empty() && !visible(a) && !visible(b) {
                    self.culled += 1;
                    self.culled_tris += d.index_count / 3;
                    continue;
                }
            }
            self.indices.push(i);
        }
    }
}

struct CourseGpu {
    // Independent working sets for opaque, translucent and mirror draws.
    draw_lists: [CourseDrawList; 3],
    world: GpuMesh,
    sky: Option<GpuMesh>,
    sky_radius: f32,
    horizon: Option<GpuMesh>,
    vls_coords: Vec<[f32; 2]>,
    roof_tris: Vec<([f32; 2], [f32; 2], [f32; 2], f32)>,
    radius: f32,
}

struct Pipelines {
    sky: PipelineId,
    blit: PipelineId,
    bloom_extract: PipelineId,
    bloom_blur: PipelineId,
    course_opaque: PipelineId,
    course_opaque_wrap: PipelineId,
    course_cutout: PipelineId,
    course_cutout_wrap: PipelineId,
    course_blend: PipelineId,
    course_blend_wrap: PipelineId,
    mesh_opaque: PipelineId,
    mesh_opaque_wrap: PipelineId,
    mesh_opaque_2s: PipelineId,
    mesh_opaque_2s_wrap: PipelineId,
    mesh_cutout: PipelineId,
    mesh_cutout_wrap: PipelineId,
    mesh_cutout_2s: PipelineId,
    mesh_cutout_2s_wrap: PipelineId,
    mesh_blend: PipelineId,
    mesh_blend_wrap: PipelineId,
    mesh_unlit_blend: PipelineId,
    mesh_unlit_add: PipelineId,
    car_fast_opaque: PipelineId,
    car_fast_opaque_2s: PipelineId,
    mesh_wire: PipelineId,
    white_tex: TextureId,
    env_maps: [TextureId; 7],
}

#[derive(Clone, Copy)]
pub struct EnvironmentStyle {
    pub sun_dir: Vec3,
    pub sky_top: Vec3,
    pub sky_bottom: Vec3,
    pub fog_color: Vec3,
    pub fog_max: f32,
    pub sky_mode: i32, // 0 = day, 1 = dusk, 2 = night, 3 = overcast
    pub course_gain: f32,
    pub shadow_floor: f32,
    pub cloud_amount: f32,
    pub sun_intensity: f32,
    /// True on snow/ice alpine circuits (activates snowpack automotive clear-coat EnvMap).
    pub is_snow: bool,
}

impl Default for EnvironmentStyle {
    fn default() -> Self {
        Self {
            sun_dir: normalize([-0.48, 0.78, -0.40]),
            sky_top: [0.15, 0.42, 0.84],
            sky_bottom: [0.80, 0.89, 0.97],
            fog_color: [0.68, 0.78, 0.90],
            fog_max: 0.50,
            sky_mode: 0,
            course_gain: 1.72,
            shadow_floor: 0.032,
            cloud_amount: 0.50,
            sun_intensity: 0.95,
            is_snow: false,
        }
    }
}

impl EnvironmentStyle {
    /// Classify parsed `Env0` track lighting into night, dusk, overcast, or crisp daylight
    /// so each circuit reflects its native atmosphere without turning muddy.
    pub fn from_course_env(env: CourseEnv, course_name: &str) -> Self {
        let lerp3 = |a: Vec3, b: Vec3, t: f32| -> Vec3 {
            [
                a[0] + (b[0] - a[0]) * t,
                a[1] + (b[1] - a[1]) * t,
                a[2] + (b[2] - a[2]) * t,
            ]
        };
        let sun_len = (env.sun_dir[0] * env.sun_dir[0]
            + env.sun_dir[1] * env.sun_dir[1]
            + env.sun_dir[2] * env.sun_dir[2])
        .sqrt();
        let fog_lum =
            env.fog_color[0] * 0.299 + env.fog_color[1] * 0.587 + env.fog_color[2] * 0.114;
        let dif_lum =
            env.sun_diffuse[0] * 0.299 + env.sun_diffuse[1] * 0.587 + env.sun_diffuse[2] * 0.114;

        let low_cn = course_name.to_ascii_lowercase();
        let is_snow = low_cn.contains("snow") || low_cn.contains("ice") || low_cn.contains("chamonix");
        // Night / tunnel circuits (zero sun vector or very dark diffuse + fog).
        if sun_len < 0.2 || (dif_lum < 0.45 && fog_lum < 0.25) {
            let fc = [
                env.fog_color[0].clamp(0.03, 0.16),
                env.fog_color[1].clamp(0.04, 0.18),
                env.fog_color[2].clamp(0.06, 0.22),
            ];
            return Self {
                sun_dir: normalize([0.35, 0.65, 0.67]),
                sky_top: [0.02, 0.03, 0.07],
                sky_bottom: [0.10, 0.12, 0.18],
                fog_color: lerp3([0.06, 0.08, 0.13], fc, 0.45),
                fog_max: 0.72,
                sky_mode: 2,
                course_gain: 1.46,
                shadow_floor: 0.008,
                cloud_amount: 0.0,
                sun_intensity: 0.0,
                is_snow,
            };
        }

        // Dusk / golden-hour evening circuits (low sun or strongly warm diffuse).
        if env.sun_dir[1] < 0.26 || (env.sun_diffuse[0] - env.sun_diffuse[2]) > 0.30 {
            let sun = normalize([env.sun_dir[0], env.sun_dir[1].max(0.14), env.sun_dir[2]]);
            let fc = [
                env.fog_color[0].clamp(0.18, 0.62),
                env.fog_color[1].clamp(0.16, 0.52),
                env.fog_color[2].clamp(0.16, 0.50),
            ];
            return Self {
                sun_dir: sun,
                sky_top: [0.09, 0.12, 0.26],
                sky_bottom: [0.58, 0.32, 0.20],
                fog_color: lerp3([0.42, 0.28, 0.24], fc, 0.50),
                fog_max: 0.62,
                sky_mode: 1,
                course_gain: 1.58,
                shadow_floor: 0.018,
                cloud_amount: 0.45,
                sun_intensity: 1.0,
                is_snow,
            };
        }

        // Overcast / wet-weather circuits.
        if low_cn.contains("wet") {
            let sun = normalize([env.sun_dir[0], env.sun_dir[1].max(0.32), env.sun_dir[2]]);
            return Self {
                sun_dir: sun,
                sky_top: [0.36, 0.41, 0.47],
                sky_bottom: [0.68, 0.72, 0.76],
                fog_color: [0.56, 0.60, 0.65],
                fog_max: 0.68,
                sky_mode: 3,
                course_gain: 1.54,
                shadow_floor: 0.025,
                cloud_amount: 0.90,
                sun_intensity: 0.0,
                is_snow,
            };
        }

        // Clear / crisp daylight (softened slightly for cool morning haze).
        let sun = normalize([env.sun_dir[0], env.sun_dir[1].max(0.28), env.sun_dir[2]]);
        let misty = fog_lum < 0.35 || env.sun_dir[1] < 0.40;
        let sky_top = if misty { [0.28, 0.48, 0.74] } else { [0.15, 0.42, 0.84] };
        let fog_clamped = [
            env.fog_color[0].clamp(0.32, 0.94),
            env.fog_color[1].clamp(0.34, 0.94),
            env.fog_color[2].clamp(0.36, 0.96),
        ];
        let sky_clamped = [
            env.sky_horizon[0].clamp(0.42, 1.0),
            env.sky_horizon[1].clamp(0.44, 1.0),
            env.sky_horizon[2].clamp(0.46, 1.0),
        ];
        Self {
            sun_dir: sun,
            sky_top,
            sky_bottom: lerp3([0.80, 0.89, 0.97], sky_clamped, 0.35),
            fog_color: lerp3([0.68, 0.78, 0.90], fog_clamped, 0.50),
            fog_max: if misty { 0.58 } else { 0.50 },
            sky_mode: 0,
            course_gain: 1.72,
            shadow_floor: 0.032,
            cloud_amount: if misty { 0.62 } else { 0.50 },
            sun_intensity: if misty { 0.80 } else { 0.95 },
            is_snow,
        }
    }
}

const MAX_BATCH_QUADS: usize = 1024;

pub struct Renderer {
    gpu: GfxDevice,
    pipes: Pipelines,
    /// Shared procedural assets.
    unit_wheel: GpuMesh,
    turntable: GpuMesh,
    driver_mesh: Option<GpuMesh>,
    /// Shared soft radial-disc texture & batched stream buffer for shadows, brake lights, particles.
    disc_tex: TextureId,
    quad_vbo: BufferId,
    quad_ebo: BufferId,
    quad_verts: Vec<GpuVertex>,
    /// Optional 16px-aligned offscreen render target used for render scaling & PS2 Bloom.
    scale_rt: Option<(RenderTargetId, u32, u32)>,
    bloom_rt_a: Option<(RenderTargetId, u32, u32)>,
    bloom_rt_b: Option<(RenderTargetId, u32, u32)>,
    mirror_rt: Option<(RenderTargetId, u32, u32)>,
    mirror_frame_idx: u32,
    mirror_valid: bool,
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
    pub quality: QualityPreset,
    pub mirror_enabled: bool,
    /// Optional rear-facing mirror camera `(eye, back_dir)` set per frame while racing.
    pub mirror_pose: Option<(Vec3, Vec3)>,
    /// Live smoothed overhead tunnel coverage (`0.0..=1.0`) around the player car.
    pub tunnel_factor: f32,
    /// Live eye-adaptation exposure boost (`0.0..=0.45`) when bursting out of a tunnel.
    pub exposure_boost: f32,
}

impl Renderer {
    pub fn new(gpu: GfxDevice) -> Result<Self, String> {
        Self::new_with_font(gpu, &FontConfig::default())
    }

    pub fn new_with_font(mut gpu: GfxDevice, font_cfg: &FontConfig) -> Result<Self, String> {
        let mesh_shader = gpu.create_shader(&MESH)?;
        let mesh_wrap_shader = gpu.create_shader(&MESH_WRAP)?;
        let mesh_cutout_shader = gpu.create_shader(&MESH_CAR_CUTOUT)?;
        let mesh_cutout_wrap_shader = gpu.create_shader(&MESH_CAR_CUTOUT_WRAP)?;
        let car_fast_shader = gpu.create_shader(&MESH_CAR_FAST)?;
        let unlit_shader = gpu.create_shader(&MESH_UNLIT)?;
        let course_shader = gpu.create_shader(&MESH_COURSE)?;
        let course_wrap_shader = gpu.create_shader(&MESH_COURSE_WRAP)?;
        let cutout_shader = gpu.create_shader(&MESH_CUTOUT)?;
        let cutout_wrap_shader = gpu.create_shader(&MESH_CUTOUT_WRAP)?;
        let course_blend_shader = gpu.create_shader(&MESH_COURSE_BLEND)?;
        let course_blend_wrap_shader = gpu.create_shader(&MESH_COURSE_BLEND_WRAP)?;
        let sky_shader = gpu.create_shader(&SKY)?;
        let blit_shader = gpu.create_shader(&BLIT)?;
        let bloom_extract_shader = gpu.create_shader(&BLOOM_EXTRACT)?;
        let bloom_blur_shader = gpu.create_shader(&BLOOM_BLUR)?;
        let base_stream = VertexBufferLayout {
            stride: std::mem::size_of::<GpuVertex>() as u32,
            step: VertexStep::PerVertex,
            attrs: &[
                VertexAttr { location: 0, offset: 0, format: VertexFormat::Float3 },
                VertexAttr { location: 1, offset: 12, format: VertexFormat::Short4Norm },
                VertexAttr { location: 2, offset: 20, format: VertexFormat::Float2 },
                VertexAttr { location: 3, offset: 28, format: VertexFormat::UByte4Norm },
            ],
        };
        let mesh_layout = [base_stream];
        let mesh_wrap_layout = [
            base_stream,
            VertexBufferLayout {
                stride: 8,
                step: VertexStep::PerVertex,
                attrs: &[VertexAttr {
                    location: 4,
                    offset: 0,
                    format: VertexFormat::Short4Norm,
                }],
            },
        ];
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
        let bloom_extract = gpu.create_pipeline(&PipelineDesc {
            shader: bloom_extract_shader,
            vertex_buffers: &[],
            cull: CullMode::None,
            depth: DepthState::DISABLED,
            has_depth_attachment: false,
            label: "bloom_extract",
            ..Default::default()
        })?;
        let bloom_blur = gpu.create_pipeline(&PipelineDesc {
            shader: bloom_blur_shader,
            vertex_buffers: &[],
            cull: CullMode::None,
            depth: DepthState::DISABLED,
            has_depth_attachment: false,
            label: "bloom_blur",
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
        let course_opaque_wrap = gpu.create_pipeline(&PipelineDesc {
            shader: course_wrap_shader,
            vertex_buffers: &mesh_wrap_layout,
            label: "course_opaque_wrap",
            ..base_mesh
        })?;
        let course_cutout = gpu.create_pipeline(&PipelineDesc {
            shader: cutout_shader,
            cull: CullMode::None,
            label: "course_cutout",
            ..base_mesh
        })?;
        let course_cutout_wrap = gpu.create_pipeline(&PipelineDesc {
            shader: cutout_wrap_shader,
            vertex_buffers: &mesh_wrap_layout,
            cull: CullMode::None,
            label: "course_cutout_wrap",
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
        let course_blend_wrap = gpu.create_pipeline(&PipelineDesc {
            shader: course_blend_wrap_shader,
            vertex_buffers: &mesh_wrap_layout,
            cull: CullMode::None,
            depth: DepthState::LEQUAL_READ,
            blend: Some(BlendState::ALPHA),
            label: "course_blend_wrap",
            ..base_mesh
        })?;
        let mesh_opaque = gpu.create_pipeline(&PipelineDesc {
            label: "mesh_opaque",
            ..base_mesh
        })?;
        let mesh_opaque_wrap = gpu.create_pipeline(&PipelineDesc {
            shader: mesh_wrap_shader,
            vertex_buffers: &mesh_wrap_layout,
            label: "mesh_opaque_wrap",
            ..base_mesh
        })?;
        let mesh_opaque_2s = gpu.create_pipeline(&PipelineDesc {
            cull: CullMode::None,
            label: "mesh_opaque_2s",
            ..base_mesh
        })?;
        let mesh_opaque_2s_wrap = gpu.create_pipeline(&PipelineDesc {
            shader: mesh_wrap_shader,
            vertex_buffers: &mesh_wrap_layout,
            cull: CullMode::None,
            label: "mesh_opaque_2s_wrap",
            ..base_mesh
        })?;
        let mesh_cutout = gpu.create_pipeline(&PipelineDesc {
            shader: mesh_cutout_shader,
            label: "mesh_cutout",
            ..base_mesh
        })?;
        let mesh_cutout_wrap = gpu.create_pipeline(&PipelineDesc {
            shader: mesh_cutout_wrap_shader,
            vertex_buffers: &mesh_wrap_layout,
            label: "mesh_cutout_wrap",
            ..base_mesh
        })?;
        let mesh_cutout_2s = gpu.create_pipeline(&PipelineDesc {
            shader: mesh_cutout_shader,
            cull: CullMode::None,
            label: "mesh_cutout_2s",
            ..base_mesh
        })?;
        let mesh_cutout_2s_wrap = gpu.create_pipeline(&PipelineDesc {
            shader: mesh_cutout_wrap_shader,
            vertex_buffers: &mesh_wrap_layout,
            cull: CullMode::None,
            label: "mesh_cutout_2s_wrap",
            ..base_mesh
        })?;
        let mesh_blend = gpu.create_pipeline(&PipelineDesc {
            cull: CullMode::None,
            depth: DepthState::LEQUAL_READ,
            blend: Some(BlendState::ALPHA),
            label: "mesh_blend",
            ..base_mesh
        })?;
        let mesh_blend_wrap = gpu.create_pipeline(&PipelineDesc {
            shader: mesh_wrap_shader,
            vertex_buffers: &mesh_wrap_layout,
            cull: CullMode::None,
            depth: DepthState::LEQUAL_READ,
            blend: Some(BlendState::ALPHA),
            label: "mesh_blend_wrap",
            ..base_mesh
        })?;
        let mesh_unlit_blend = gpu.create_pipeline(&PipelineDesc {
            shader: unlit_shader,
            cull: CullMode::None,
            depth: DepthState::LEQUAL_READ,
            blend: Some(BlendState::ALPHA),
            label: "mesh_unlit_blend",
            ..base_mesh
        })?;
        let mesh_unlit_add = gpu.create_pipeline(&PipelineDesc {
            shader: unlit_shader,
            cull: CullMode::None,
            depth: DepthState::LEQUAL_READ,
            blend: Some(BlendState::ADDITIVE),
            label: "mesh_unlit_add",
            ..base_mesh
        })?;
        let car_fast_opaque = gpu.create_pipeline(&PipelineDesc {
            shader: car_fast_shader,
            label: "car_fast_opaque",
            ..base_mesh
        })?;
        let car_fast_opaque_2s = gpu.create_pipeline(&PipelineDesc {
            shader: car_fast_shader,
            cull: CullMode::None,
            label: "car_fast_opaque_2s",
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
        let env_maps = [
            upload_env_map_texture(&mut gpu, 0),
            upload_env_map_texture(&mut gpu, 1),
            upload_env_map_texture(&mut gpu, 2),
            upload_env_map_texture(&mut gpu, 3),
            upload_env_map_texture(&mut gpu, 4),
            upload_env_map_texture(&mut gpu, 5),
            upload_env_map_texture(&mut gpu, 6),
        ];

        let hud = Hud2D::new(&mut gpu, font_cfg)?;
        let unit_wheel = build_procedural_wheel(&mut gpu);
        let turntable = build_turntable(&mut gpu);
        let disc_rgba = build_soft_disc_rgba(64, 255, 255, 255, 1.0);
        let disc_tex = upload_rgba_texture(&mut gpu, 64, 64, &disc_rgba, true, true, false);
        let quad_vbo = gpu.create_buffer(&BufferDesc {
            kind: BufferKind::Vertex,
            usage: BufferUsage::Stream,
            size: MAX_BATCH_QUADS * 4 * std::mem::size_of::<GpuVertex>(),
            data: None,
            label: "quad_stream_vbo",
        })?;
        let mut quad_idx = Vec::with_capacity(MAX_BATCH_QUADS * 6);
        for q in 0..MAX_BATCH_QUADS as u16 {
            let b = q * 4;
            quad_idx.extend_from_slice(&[b, b + 1, b + 2, b, b + 2, b + 3]);
        }
        let quad_ebo = gpu.create_buffer(&BufferDesc {
            kind: BufferKind::Index,
            usage: BufferUsage::Immutable,
            size: 0,
            data: Some(slice_as_bytes(&quad_idx)),
            label: "quad_stream_ibo",
        })?;
        let is_gles = gpu.caps().is_gles;
        let default_draw_dist = if is_gles { 520.0 } else { 1100.0 };
        let default_quality = if is_gles { QualityPreset::Handheld } else { QualityPreset::High };

        Ok(Self {
            gpu,
            pipes: Pipelines {
                sky,
                blit,
                bloom_extract,
                bloom_blur,
                course_opaque,
                course_opaque_wrap,
                course_cutout,
                course_cutout_wrap,
                course_blend,
                course_blend_wrap,
                mesh_opaque,
                mesh_opaque_wrap,
                mesh_opaque_2s,
                mesh_opaque_2s_wrap,
                mesh_cutout,
                mesh_cutout_wrap,
                mesh_cutout_2s,
                mesh_cutout_2s_wrap,
                mesh_blend,
                mesh_blend_wrap,
                mesh_unlit_blend,
                mesh_unlit_add,
                car_fast_opaque,
                car_fast_opaque_2s,
                mesh_wire,
                white_tex,
                env_maps,
            },
            unit_wheel,
            turntable,
            driver_mesh: None,
            disc_tex,
            quad_vbo,
            quad_ebo,
            quad_verts: Vec::with_capacity(MAX_BATCH_QUADS * 4),
            scale_rt: None,
            bloom_rt_a: None,
            bloom_rt_b: None,
            mirror_rt: None,
            mirror_frame_idx: 0,
            mirror_valid: false,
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
            quality: default_quality,
            mirror_enabled: true,
            mirror_pose: None,
            tunnel_factor: 0.0,
            exposure_boost: 0.0,
        })
    }

    /// Apply a visual quality preset, updating draw distance while keeping alternating-frame
    /// bumper/hood mirror available on Handheld.
    pub fn set_quality(&mut self, q: QualityPreset) {
        self.quality = q;
        self.draw_dist = match q {
            QualityPreset::Handheld => 520.0,
            QualityPreset::Balanced => 860.0,
            QualityPreset::High => 1100.0,
        };
    }

    fn ensure_mirror_rt(&mut self, mw: u32, mh: u32) -> Option<RenderTargetId> {
        if let Some((id, cw, ch)) = self.mirror_rt {
            if cw == mw && ch == mh {
                return Some(id);
            }
            self.gpu.destroy_render_target(id);
            self.mirror_rt = None;
            self.mirror_valid = false;
        }
        let id = self
            .gpu
            .create_render_target(&RenderTargetDesc {
                width: mw,
                height: mh,
                with_depth: true,
                sampler: SamplerDesc::linear_clamp(),
                label: "mirror_rt",
            })
            .ok()?;
        self.mirror_rt = Some((id, mw, mh));
        self.mirror_valid = false;
        Some(id)
    }

    fn ensure_bloom_rts(&mut self, bw: u32, bh: u32) -> Option<(RenderTargetId, RenderTargetId)> {
        let mut ensure_one = |slot: &mut Option<(RenderTargetId, u32, u32)>, label: &'static str| {
            if let Some((id, cw, ch)) = *slot {
                if cw == bw && ch == bh {
                    return Some(id);
                }
                self.gpu.destroy_render_target(id);
                *slot = None;
            }
            let id = self
                .gpu
                .create_render_target(&RenderTargetDesc {
                    width: bw,
                    height: bh,
                    with_depth: false,
                    sampler: SamplerDesc::linear_clamp(),
                    label,
                })
                .ok()?;
            *slot = Some((id, bw, bh));
            Some(id)
        };
        let a = ensure_one(&mut self.bloom_rt_a, "bloom_rt_a")?;
        let b = ensure_one(&mut self.bloom_rt_b, "bloom_rt_b")?;
        Some((a, b))
    }

    pub fn backend_label(&self) -> &'static str {
        let caps = self.gpu.caps();
        match caps.backend {
            BackendKind::Vulkan => "VK1.3",
            BackendKind::Gl if caps.is_gles => "GLES3",
            BackendKind::Gl => "GL3.3",
        }
    }

    pub fn uses_panfrost(&self) -> bool {
        let caps = self.gpu.caps();
        caps.is_gles && caps.renderer_name.contains("Panfrost")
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
            if let Some(h) = &c.horizon {
                total += h.vram_tex_bytes;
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
            if let Some(h) = c.horizon {
                h.destroy(&mut self.gpu);
            }
        }
        self.env = EnvironmentStyle::default();
        self.mirror_valid = false;
        self.tunnel_factor = 0.0;
        self.exposure_boost = 0.0;
    }

    /// Compute per-ribbon-point overhead roof/tunnel coverage (`0.0..=1.0`) purely from the
    /// active course's opaque ceiling triangles, smoothed over adjacent ribbon points.
    pub fn compute_tunnel_factors(&self, ribbon: &[RibbonPoint]) -> Vec<f32> {
        let n = ribbon.len();
        if n == 0 {
            return Vec::new();
        }
        let Some(course) = &self.course else {
            return vec![0.0; n];
        };
        if course.roof_tris.is_empty() {
            return vec![0.0; n];
        }
        let mut raw = vec![0u8; n];
        for (i, rp) in ribbon.iter().enumerate() {
            let px = rp.center[0];
            let py = rp.center[1];
            let pz = rp.center[2];
            let y_lo = py + 2.8;
            let y_hi = py + 18.0;
            for &(a, b, c, ty) in &course.roof_tris {
                if ty < y_lo || ty > y_hi {
                    continue;
                }
                let min_x = a[0].min(b[0]).min(c[0]) - 1.2;
                let max_x = a[0].max(b[0]).max(c[0]) + 1.2;
                if px < min_x || px > max_x {
                    continue;
                }
                let min_z = a[1].min(b[1]).min(c[1]) - 1.2;
                let max_z = a[1].max(b[1]).max(c[1]) + 1.2;
                if pz < min_z || pz > max_z {
                    continue;
                }
                if point_in_tri_xz([px, pz], a, b, c) {
                    raw[i] = 1;
                    break;
                }
            }
        }
        // Distinguish real tunnels (>= 2 adjacent covered ribbon samples) from brief overhead gantries.
        let mut base = vec![0.0f32; n];
        for i in 0..n {
            if raw[i] == 0 {
                continue;
            }
            let prev = raw[(i + n - 1) % n];
            let next = raw[(i + 1) % n];
            base[i] = if prev != 0 || next != 0 { 1.0 } else { 0.30 };
        }
        // Two 3-point cyclic smoothing passes for gradual entry/exit transitions.
        let mut cur = base;
        for _ in 0..2 {
            let mut nxt = vec![0.0f32; n];
            for i in 0..n {
                nxt[i] = (cur[(i + n - 1) % n] * 0.25 + cur[i] * 0.50 + cur[(i + 1) % n] * 0.25)
                    .clamp(0.0, 1.0);
            }
            cur = nxt;
        }
        cur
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
            force_white_tile: false,
            lod_ratio: 1.0,
            secondary_lod_ratio: None,
            road_ribbon: None,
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
        let (sky, sky_radius) = if !course.sky_sets.is_empty() {
            let mut s_opts = BakeOptions::course(&empty, self.max_tex_dim, None);
            s_opts.unlit_all = true;
            s_opts.chunk_course = false;
            let sb = bake_model_sets(&course.sky_sets, &s_opts);
            let rad = course
                .sky_sets
                .iter()
                .map(|m| m.bounds.radius())
                .fold(10.0f32, f32::max);
            (Some(upload_baked_rgba_mesh(&mut self.gpu, &sb.mesh, &sb.textures)), rad)
        } else {
            (None, 100.0)
        };
        let horizon = if !course.horizon_sets.is_empty() {
            let mut h_opts = BakeOptions::course(&empty, self.max_tex_dim, None);
            h_opts.unlit_all = true;
            h_opts.chunk_course = false;
            let hb = bake_model_sets(&course.horizon_sets, &h_opts);
            Some(upload_baked_rgba_mesh(&mut self.gpu, &hb.mesh, &hb.textures))
        } else {
            None
        };
        self.env = course
            .env
            .map(|e| EnvironmentStyle::from_course_env(e, &course.name))
            .unwrap_or_default();
        let vls_coords = course
            .vls
            .as_ref()
            .map(|v| v.nodes.iter().map(|n| [n.x, n.z]).collect())
            .unwrap_or_default();
        let draws = world.draws.len()
            + sky.as_ref().map_or(0, |s| s.draws.len())
            + horizon.as_ref().map_or(0, |h| h.draws.len());
        let vram = world.vram_tex_bytes
            + sky.as_ref().map_or(0, |s| s.vram_tex_bytes)
            + horizon.as_ref().map_or(0, |h| h.vram_tex_bytes);
        let roof_tris = extract_roof_tris(&baked.mesh);
        self.course = Some(CourseGpu {
            draw_lists: Default::default(),
            world,
            sky,
            sky_radius,
            horizon,
            vls_coords,
            roof_tris,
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
        let (world_tex, world_grads, world_vram) =
            upload_pack_textures(&mut self.gpu, &course.world_tex_keys, pack);
        let world = upload_baked_mesh_with_handles(
            &mut self.gpu,
            &course.world,
            world_tex,
            &world_grads,
            world_vram,
        );
        let (sky, sky_radius) = if let Some((sm, sk)) = &course.sky {
            let (stex, sgrads, svram) = upload_pack_textures(&mut self.gpu, sk, pack);
            let mut sb = Aabb::EMPTY;
            for d in &sm.draws {
                sb.merge(d.bounds);
            }
            let rad = if sb.is_valid() { sb.radius().max(5.0) } else { 100.0 };
            (Some(upload_baked_mesh_with_handles(&mut self.gpu, sm, stex, &sgrads, svram)), rad)
        } else {
            (None, 100.0)
        };
        let horizon = if let Some((hm, hk)) = &course.horizon {
            let (htex, hgrads, hvram) = upload_pack_textures(&mut self.gpu, hk, pack);
            Some(upload_baked_mesh_with_handles(&mut self.gpu, hm, htex, &hgrads, hvram))
        } else {
            None
        };
        self.env = course
            .env
            .map(|e| EnvironmentStyle::from_course_env(e, &course.name))
            .unwrap_or_default();
        let draws = world.draws.len()
            + sky.as_ref().map_or(0, |s| s.draws.len())
            + horizon.as_ref().map_or(0, |h| h.draws.len());
        let vram = world.vram_tex_bytes
            + sky.as_ref().map_or(0, |s| s.vram_tex_bytes)
            + horizon.as_ref().map_or(0, |h| h.vram_tex_bytes);
        let roof_tris = extract_roof_tris(&course.world);
        self.course = Some(CourseGpu {
            draw_lists: Default::default(),
            world,
            sky,
            sky_radius,
            horizon,
            vls_coords: course.vls_coords.clone(),
            roof_tris,
            radius: course.bounds.radius().max(100.0),
        });
        (draws, vram)
    }

    pub fn upload_driver(&mut self, ms: &opengt4_formats::mdls::ModelSet) {
        if let Some(old) = self.driver_mesh.take() {
            old.destroy(&mut self.gpu);
        }
        let empty = HashSet::new();
        let mut opts = BakeOptions::car(&empty, self.max_tex_dim.max(256));
        opts.include_aux = true;
        let baked = bake_model_sets(std::slice::from_ref(ms), &opts);
        self.driver_mesh = Some(upload_baked_rgba_mesh(&mut self.gpu, &baked.mesh, &baked.textures));
    }

    pub fn has_driver(&self) -> bool {
        self.driver_mesh.is_some()
    }

    pub fn load_disc_fonts(
        &mut self,
        race_fnt: Option<opengt4_formats::font::Ft01Font>,
        menu_fnt: Option<opengt4_formats::font::Ft01Font>,
        knji: Option<opengt4_formats::font::KnjiFont>,
    ) {
        self.hud.load_disc_fonts(&mut self.gpu, race_fnt, menu_fnt, knji);
    }

    pub fn create_ui_texture(
        &mut self,
        width: u32,
        height: u32,
        rgba: &[u8],
        label: &str,
    ) -> Result<TextureId, String> {
        Hud2D::create_rgba_texture(&mut self.gpu, width, height, rgba, label)
    }

    pub fn update_ui_texture(&mut self, tex: TextureId, width: u32, height: u32, rgba: &[u8]) {
        self.gpu.update_texture_region(tex, 0, 0, width, height, rgba);
    }

    pub fn destroy_ui_texture(&mut self, tex: TextureId) {
        if tex.is_valid() {
            self.gpu.destroy_texture(tex);
        }
    }

    pub fn upload_car(&mut self, car: &CarAsset) -> CarGpuHandle {
        let skip: HashSet<usize> = car.skip_body_shapes.iter().copied().collect();
        let opts = BakeOptions::car(&skip, self.max_tex_dim);
        let baked = bake_model_sets(std::slice::from_ref(&car.body), &opts);
        let body = upload_baked_rgba_mesh(&mut self.gpu, &baked.mesh, &baked.textures);
        let (lamp_y, lamp_x) = detect_rear_taillamp(&baked.mesh, car.bounds);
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
        self.insert_car_gpu(body, None, wheel_front, wheel_rear, car.bounds, car.wheels, lamp_y, lamp_x)
    }

    pub fn upload_baked_car(
        &mut self,
        car: &BakedCarAsset,
        paint_idx: usize,
        pack: &PackV2Reader,
    ) -> CarGpuHandle {
        let paint = &car.paints[paint_idx % car.paints.len().max(1)];
        let (tex_handles, tex_grads, vram) =
            upload_pack_textures(&mut self.gpu, &paint.tex_keys, pack);
        let body = upload_baked_mesh_with_handles(
            &mut self.gpu,
            &paint.body,
            tex_handles.clone(),
            &tex_grads,
            vram,
        );
        let body_lod1 = paint.body_lod1.as_ref().map(|lod| {
            // `body_lod1` borrows `body`'s texture handles (not owned / double-destroyed).
            upload_baked_mesh_with_handles(&mut self.gpu, lod, tex_handles.clone(), &tex_grads, 0)
        });
        let upload_wh = |gpu: &mut GfxDevice, opt: &Option<(BakedMesh, Vec<TexKeyRef>)>| {
            opt.as_ref().map(|(m, keys)| {
                let (th, tg, wv) = upload_pack_textures(gpu, keys, pack);
                upload_baked_mesh_with_handles(gpu, m, th, &tg, wv)
            })
        };
        let wheel_front = upload_wh(&mut self.gpu, &car.wheel_front);
        let wheel_rear = upload_wh(&mut self.gpu, &car.wheel_rear);
        let (lamp_y, lamp_x) = detect_rear_taillamp(&paint.body, car.bounds);
        self.insert_car_gpu(body, body_lod1, wheel_front, wheel_rear, car.bounds, car.wheels, lamp_y, lamp_x)
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_car_gpu(
        &mut self,
        body: GpuMesh,
        body_lod1: Option<GpuMesh>,
        wheel_front: Option<GpuMesh>,
        wheel_rear: Option<GpuMesh>,
        bounds: Aabb,
        wheels: WheelPlacement,
        rear_y_mid: f32,
        rear_x_half: f32,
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
            rear_y_mid,
            rear_x_half,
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
        let is_gles = self.gpu.caps().is_gles;
        let viewer_scene = &self.viewer_scene;
        let mut stats = FrameStats::default();
        let mut pass = self
            .gpu
            .begin_pass(target, PassAction::clear([0.06, 0.08, 0.12, 1.0]));
        if let Some((mesh, is_c, rad)) = viewer_scene {
            let vp = proj.mul(view);
            let frustum = if *is_c { Some(Frustum::from_view_proj(vp)) } else { None };
            let frame = make_frame_uniforms(vp, eye, *is_c, *is_c, (*rad * 1.1, *rad * 4.5), shading, env);
            let env_tex = pipes.env_maps[4];
            pass.set_uniform(0, &frame);
            stats.ubo_uploads += 1;
            draw_gpu_mesh(&mut pass, pipes, mesh, Mat4::IDENTITY, shading, frustum.as_ref(), None, 1, !*is_c, false, env_tex, &mut stats);
            draw_sky(&mut pass, pipes, view, proj, is_course, false, env, is_gles, &mut stats);
            pass.set_uniform(0, &frame);
            stats.ubo_uploads += 1;
            draw_gpu_mesh(&mut pass, pipes, mesh, Mat4::IDENTITY, shading, frustum.as_ref(), None, 2, true, false, env_tex, &mut stats);
        } else {
            draw_sky(&mut pass, pipes, Mat4::IDENTITY, Mat4::IDENTITY, is_course, false, env, is_gles, &mut stats);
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

    /// Render a pure 2D UI frame (`Hud2D` only, skipping 3D geometry & shadows) so
    /// full-screen opaque menus like the GT World Map run at a locked 60 FPS on handhelds.
    pub fn render_ui_frame<F>(&mut self, width: i32, height: i32, draw_hud: F) -> FrameStats
    where
        F: FnOnce(&mut Hud2D),
    {
        self.gpu.resize(width.max(1) as u32, height.max(1) as u32);
        self.hud.clear();
        draw_hud(&mut self.hud);
        let hud_verts = self.hud.upload(&mut self.gpu);
        let mut stats = FrameStats::default();
        {
            let mut pass = self
                .gpu
                .begin_pass(None, PassAction::clear([0.0, 0.0, 0.0, 1.0]));
            self.hud.draw(&mut pass, hud_verts, width, height);
            if hud_verts > 0 {
                stats.draw_calls += 1;
                stats.triangles += hud_verts / 3;
            }
        }
        self.gpu.commit();
        self.last_stats = stats;
        stats
    }

    /// Render a pure 2D UI frame offscreen and save as binary PPM.
    pub fn render_ui_to_ppm<F>(
        &mut self,
        width: i32,
        height: i32,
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
            label: "ui_ppm",
        })?;
        self.hud.clear();
        draw_hud(&mut self.hud);
        let hud_verts = self.hud.upload(&mut self.gpu);
        {
            let mut pass = self
                .gpu
                .begin_pass(Some(target), PassAction::clear([0.0, 0.0, 0.0, 1.0]));
            self.hud.draw(&mut pass, hud_verts, width, height);
        }
        self.gpu.commit();
        let res = self.gpu.save_target_ppm(target, w, h, out_path);
        self.gpu.destroy_render_target(target);
        res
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
        // Leave the non-Panfrost paths on their existing upload schedule.
        let early_submit = !is_showroom && self.uses_panfrost();
        self.hud.clear();
        let (hud_builder, mut hud_verts) = if early_submit {
            (Some(draw_hud), 0)
        } else {
            draw_hud(&mut self.hud);
            (None, self.hud.upload(&mut self.gpu))
        };

        let scale = self.render_scale.clamp(0.5, 1.0);
        let out_w = width.max(1) as u32;
        let out_h = height.max(1) as u32;
        let want_bloom = self.shading == ShadingMode::Textured;
        let (scene_target, rw, rh) = if want_bloom || (scale < 0.995 && !is_showroom) {
            let (sw, sh) = if is_showroom || scale >= 0.995 {
                (out_w, out_h)
            } else {
                (
                    align16(((out_w as f32) * scale).round() as u32).min(out_w),
                    align16(((out_h as f32) * scale).round() as u32).min(out_h),
                )
            };
            if let Some(rt) = self.ensure_scale_rt(sw, sh) {
                (Some(rt), sw, sh)
            } else {
                (target, out_w, out_h)
            }
        } else {
            (target, out_w, out_h)
        };
        let used_scale_rt = scene_target.is_some() && scene_target != target;
        let is_gles = self.gpu.caps().is_gles;
        let low_q = is_gles || self.quality == QualityPreset::Handheld;
        let flip_v = !self.gpu.caps().origin_top_left;
        let (mirror_w, mirror_h) = if low_q { (160u32, 48u32) } else { (224u32, 64u32) };
        let mirror_tex = if !is_showroom
            && self.mirror_enabled
            && self.mirror_pose.is_some()
        {
            self.ensure_mirror_rt(mirror_w, mirror_h)
                .map(|rt| (rt, self.gpu.render_target_texture(rt)))
        } else {
            None
        };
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

        let vp = proj.mul(view);
        let frustum = Frustum::from_view_proj(vp);
        // Handheld distances measured on Mali-G31 (Panfrost): switching AI cars to the QEM
        // `lod1` + lean wheels any closer than 18 m is *slower* (V30 Hong Kong 6-car bench:
        // 8.5 m -> 30.0 FPS vs 18 m -> 48.3 FPS), so keep these tiers.
        let max_wheel_dist_sq = if low_q { 38.0 * 38.0 } else { 95.0 * 95.0 };
        let simple_wheel_dist_sq = if low_q { 12.0 * 12.0 } else { 48.0 * 48.0 };
        let lod_dist_sq = if low_q { 18.0 * 18.0 } else { 72.0 * 72.0 };
        let driver_dist_sq = if low_q { 26.0 * 26.0 } else { 55.0 * 55.0 };
        let glass_dist_sq = if low_q { 26.0 * 26.0 } else { 140.0 * 140.0 };
        let max_shadow_dist_sq = if low_q { 52.0 * 52.0 } else { 95.0 * 95.0 };
        let max_part_dist_sq = if low_q { 72.0 * 72.0 } else { 240.0 * 240.0 };

        // Pre-filter visible cars against the world-space frustum and sort front-to-back so
        // the nearest (hero) car populates depth first for Mali-G31 Early-Z / HSR rejection.
        let mut visible_idx: Vec<(usize, f32)> = Vec::with_capacity(cars.len());
        for (ci, inst) in cars.iter().enumerate() {
            if inst.hidden {
                continue;
            }
            let Some(Some(gpu)) = self.cars.get(inst.handle.0) else {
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
            visible_idx.push((ci, dx * dx + dy * dy + dz * dz));
        }
        visible_idx.sort_unstable_by(|a, b| a.1.total_cmp(&b.1));

        let tf = if is_showroom { 0.0 } else { self.tunnel_factor.clamp(0.0, 1.0) };
        let mut env = self.env;
        if tf > 0.01 {
            // Smooth overhead tunnel shading: dim outdoor skylight/sun and shift ambient fog
            // toward warm sodium-vapor tunnel tones while car headlights illuminate the tarmac.
            env.course_gain *= 1.0 - 0.42 * tf;
            env.sun_intensity *= 1.0 - 0.88 * tf;
            env.shadow_floor *= 1.0 - 0.65 * tf;
            let mix_t = 0.55 * tf;
            env.fog_color = [
                env.fog_color[0] + (0.18 - env.fog_color[0]) * mix_t,
                env.fog_color[1] + (0.14 - env.fog_color[1]) * mix_t,
                env.fog_color[2] + (0.10 - env.fog_color[2]) * mix_t,
            ];
        }
        // Batch all shadows, lamp glows, headlight pools, and particles into ONE stream VBO
        // upload before starting the render pass (turns ~100+ draw/UBO pairs into at most 3).
        self.quad_verts.clear();
        let mut push_quad = |p0: Vec3, p1: Vec3, p2: Vec3, p3: Vec3, color: Vec4| -> bool {
            if self.quad_verts.len() + 4 > MAX_BATCH_QUADS * 4 {
                return false;
            }
            let n = [0i16, 32767, 0, 0];
            let c = BakedVertex::encode_color(color);
            self.quad_verts.push(GpuVertex { pos: p0, normal: n, uv: [0.0, 0.0], color: c });
            self.quad_verts.push(GpuVertex { pos: p1, normal: n, uv: [1.0, 0.0], color: c });
            self.quad_verts.push(GpuVertex { pos: p2, normal: n, uv: [1.0, 1.0], color: c });
            self.quad_verts.push(GpuVertex { pos: p3, normal: n, uv: [0.0, 1.0], color: c });
            true
        };
        let mut skid_quads = 0u32;
        if !particles.is_empty() && !is_showroom {
            let max_skid_dist_sq = if is_gles { 90.0 * 90.0 } else { 190.0 * 190.0 };
            for p in particles {
                let Some(q) = p.flat_quad else {
                    continue;
                };
                if p.color[3] <= 0.005 {
                    continue;
                }
                let dx = p.pos[0] - eye[0];
                let dy = p.pos[1] - eye[1];
                let dz = p.pos[2] - eye[2];
                if dx * dx + dy * dy + dz * dz > max_skid_dist_sq {
                    continue;
                }
                if !push_quad(q[0], q[1], q[2], q[3], p.color) {
                    break;
                }
                skid_quads += 1;
            }
        }
        let mut shadow_quads = 0u32;
        for &(ci, dist_sq) in &visible_idx {
            if !is_showroom && dist_sq > max_shadow_dist_sq {
                continue;
            }
            let inst = &cars[ci];
            if inst.ghost {
                continue;
            }
            let gpu = self.cars[inst.handle.0].as_ref().unwrap();
            let hx = gpu.body_size[0].max(1.5) * 0.61;
            let hz = gpu.body_size[2].max(3.2) * 0.55;
            let m = inst.shadow_matrix;
            // Tight under-chassis contact AO core directly beneath the car (no sun offset) so the
            // rear bumper & tires stay firmly grounded on asphalt just like PS2 GT4.
            let core_hx = gpu.body_size[0].max(1.5) * 0.54;
            let core_hz = gpu.body_size[2].max(3.2) * 0.49;
            let core_a = if is_showroom { 0.82 } else if env.sky_mode == 2 { 0.66 } else { 0.78 };
            if push_quad(
                m.transform_point([-core_hx, 0.026, -core_hz]),
                m.transform_point([core_hx, 0.026, -core_hz]),
                m.transform_point([core_hx, 0.026, core_hz]),
                m.transform_point([-core_hx, 0.026, core_hz]),
                [0.0, 0.0, 0.0, core_a],
            ) {
                shadow_quads += 1;
            }
            // Directional sun-projected cast shadow in world XZ on sunlit outdoor courses.
            if !is_showroom && env.sky_mode <= 1 && env.sun_intensity > 0.1 {
                let k = if env.sky_mode == 1 { 0.58 } else { 0.40 };
                let sox = (-env.sun_dir[0] * k).clamp(-0.52, 0.52);
                let soz = (-env.sun_dir[2] * k).clamp(-0.52, 0.52);
                let sh_alpha = if env.sky_mode == 1 { 0.48 } else { 0.56 };
                let pt = |x: f32, y: f32, z: f32| {
                    let p = m.transform_point([x, y, z]);
                    [p[0] + sox, p[1], p[2] + soz]
                };
                if push_quad(
                    pt(-hx, 0.030, -hz),
                    pt(hx, 0.030, -hz),
                    pt(hx, 0.030, hz),
                    pt(-hx, 0.030, hz),
                    [0.0, 0.0, 0.0, sh_alpha],
                ) {
                    shadow_quads += 1;
                }
            }
            // Tight 4-wheel tire contact AO darkening for grounded road contact on hero & nearby cars.
            let ao_dist_sq = if low_q { 22.0 * 22.0 } else { 48.0 * 48.0 };
            if is_showroom || inst.is_hero || dist_sq <= ao_dist_sq {
                let wp = gpu.wheels;
                let w_ao = (core_a * 0.88).min(0.72);
                for &(wx, wz, wr) in &[
                    (-wp.half_track, wp.front_z, wp.radius_front * 0.95),
                    (wp.half_track, wp.front_z, wp.radius_front * 0.95),
                    (-wp.half_track, wp.rear_z, wp.radius_rear * 0.98),
                    (wp.half_track, wp.rear_z, wp.radius_rear * 0.98),
                ] {
                    let rx = (wr * 0.68).clamp(0.18, 0.34);
                    let rz = (wr * 1.05).clamp(0.26, 0.48);
                    if push_quad(
                        m.transform_point([wx - rx, 0.024, wz - rz]),
                        m.transform_point([wx + rx, 0.024, wz - rz]),
                        m.transform_point([wx + rx, 0.024, wz + rz]),
                        m.transform_point([wx - rx, 0.024, wz + rz]),
                        [0.0, 0.0, 0.0, w_ao],
                    ) {
                        shadow_quads += 1;
                    }
                }
            }
        }
        let mut brake_quads = 0u32;
        let low_light = !is_showroom && (env.sky_mode != 0 || tf > 0.12);
        for &(ci, dist_sq) in &visible_idx {
            let inst = &cars[ci];
            if inst.ghost {
                continue;
            }
            let near_lamps = is_showroom || dist_sq <= 90.0 * 90.0;
            let rotor_heat = inst.brake_heat.max(if inst.braking { 0.38 } else { 0.0 });
            if (!inst.braking && !inst.reversing && inst.afterfire <= 0.01 && rotor_heat <= 0.18 && inst.pace_strobe <= 0.0 && !low_light) || !near_lamps {
                continue;
            }
            let gpu = self.cars[inst.handle.0].as_ref().unwrap();
            let body_lift = (0.14 - gpu.body_min_y).clamp(-0.08, 0.16);
            let bx = gpu.rear_x_half;
            let by = gpu.rear_y_mid + body_lift;
            let bz = gpu.rear_z_edge + 0.03;
            let m = inst.body_matrix;
            if inst.braking {
                let halo_a = if env.sky_mode == 2 { 0.64 } else { 0.50 };
                for &side in &[-bx, bx] {
                    // Wide soft crimson-orange halo + vivid bright inner core matching PS2 GT4.
                    if push_quad(
                        m.transform_point([side - 0.36, by - 0.16, bz]),
                        m.transform_point([side + 0.36, by - 0.16, bz]),
                        m.transform_point([side + 0.36, by + 0.16, bz]),
                        m.transform_point([side - 0.36, by + 0.16, bz]),
                        [1.45, 0.12, 0.05, halo_a],
                    ) {
                        brake_quads += 1;
                    }
                    if push_quad(
                        m.transform_point([side - 0.18, by - 0.07, bz + 0.005]),
                        m.transform_point([side + 0.18, by - 0.07, bz + 0.005]),
                        m.transform_point([side + 0.18, by + 0.07, bz + 0.005]),
                        m.transform_point([side - 0.18, by + 0.07, bz + 0.005]),
                        [1.95, 0.32, 0.12, 0.94],
                    ) {
                        brake_quads += 1;
                    }
                    // Wet / night / tunnel elongated asphalt taillight reflection streak underneath bumper.
                    if env.sky_mode == 2 || env.sky_mode == 3 || tf > 0.20 {
                        let sm = inst.shadow_matrix;
                        let ra = if env.sky_mode == 3 {
                            0.50
                        } else if env.sky_mode == 2 {
                            0.38
                        } else {
                            (0.28 + tf * 0.22).min(0.46)
                        };
                        if push_quad(
                            sm.transform_point([side - 0.30, 0.042, bz - 0.1]),
                            sm.transform_point([side + 0.30, 0.042, bz - 0.1]),
                            sm.transform_point([side + 0.42, 0.042, bz + 4.4]),
                            sm.transform_point([side - 0.42, 0.042, bz + 4.4]),
                            [1.45, 0.12, 0.06, ra],
                        ) {
                            brake_quads += 1;
                        }
                    }
                }
                // High-mount 3rd center brake light (CHMSL) for realistic rear silhouette.
                let chmsl_y = (by + 0.34).min(gpu.body_min_y + body_lift + gpu.body_size[1] * 0.88);
                let chmsl_z = bz - 0.16;
                if push_quad(
                    m.transform_point([-0.14, chmsl_y - 0.032, chmsl_z]),
                    m.transform_point([0.14, chmsl_y - 0.032, chmsl_z]),
                    m.transform_point([0.14, chmsl_y + 0.032, chmsl_z]),
                    m.transform_point([-0.14, chmsl_y + 0.032, chmsl_z]),
                    [1.85, 0.16, 0.08, 0.84],
                ) {
                    brake_quads += 1;
                }
            } else if low_light {
                let run_a = match env.sky_mode {
                    2 => 0.48,
                    1 => 0.26,
                    _ => 0.20,
                };
                for &side in &[-bx, bx] {
                    if push_quad(
                        m.transform_point([side - 0.22, by - 0.09, bz]),
                        m.transform_point([side + 0.22, by - 0.09, bz]),
                        m.transform_point([side + 0.22, by + 0.09, bz]),
                        m.transform_point([side - 0.22, by + 0.09, bz]),
                        [1.35, 0.11, 0.06, run_a],
                    ) {
                        brake_quads += 1;
                    }
                    if env.sky_mode == 2 || env.sky_mode == 3 {
                        let sm = inst.shadow_matrix;
                        let ra = if env.sky_mode == 3 { 0.30 } else { 0.24 };
                        if push_quad(
                            sm.transform_point([side - 0.24, 0.042, bz - 0.1]),
                            sm.transform_point([side + 0.24, 0.042, bz - 0.1]),
                            sm.transform_point([side + 0.36, 0.042, bz + 3.4]),
                            sm.transform_point([side - 0.36, 0.042, bz + 3.4]),
                            [1.20, 0.10, 0.05, ra],
                        ) {
                            brake_quads += 1;
                        }
                    }
                }
            }

            // Persistent thermal brake rotor glow (front cherry-orange discs + rear glow when super-hot).
            if !is_showroom && rotor_heat > 0.18 && dist_sq <= 40.0 * 40.0 {
                let wp = gpu.wheels;
                let h = ((rotor_heat - 0.18) / 0.82).clamp(0.0, 1.0);
                let col_f = [1.45 + 0.65 * h, 0.18 + 0.56 * h * h, 0.04 + 0.10 * h * h, 0.35 + 0.52 * h];
                let r_rot = (wp.radius_front * 0.48).clamp(0.12, 0.23);
                for &s_dir in &[-1.0f32, 1.0f32] {
                    let rx = s_dir * (wp.half_track - 0.015);
                    let ry = wp.radius_front;
                    let rz = wp.front_z;
                    if push_quad(
                        m.transform_point([rx, ry - r_rot, rz - r_rot]),
                        m.transform_point([rx, ry - r_rot, rz + r_rot]),
                        m.transform_point([rx, ry + r_rot, rz + r_rot]),
                        m.transform_point([rx, ry + r_rot, rz - r_rot]),
                        col_f,
                    ) {
                        brake_quads += 1;
                    }
                }
                if h > 0.45 {
                    let hr = ((h - 0.45) / 0.55).clamp(0.0, 1.0);
                    let col_r = [1.35 + 0.45 * hr, 0.14 + 0.34 * hr, 0.04, 0.28 + 0.36 * hr];
                    let r_rr = (wp.radius_rear * 0.42).clamp(0.11, 0.20);
                    for &s_dir in &[-1.0f32, 1.0f32] {
                        let rx = s_dir * (wp.half_track - 0.015);
                        let ry = wp.radius_rear;
                        let rz = wp.rear_z;
                        if push_quad(
                            m.transform_point([rx, ry - r_rr, rz - r_rr]),
                            m.transform_point([rx, ry - r_rr, rz + r_rr]),
                            m.transform_point([rx, ry + r_rr, rz + r_rr]),
                            m.transform_point([rx, ry + r_rr, rz - r_rr]),
                            col_r,
                        ) {
                            brake_quads += 1;
                        }
                    }
                }
            }

            // Pace Car rooftop flashing amber/blue strobe lightbar (License Pace-Car tests).
            if inst.pace_strobe > 0.0 && dist_sq <= 110.0 * 110.0 {
                let roof_y = gpu.body_min_y + body_lift + gpu.body_size[1] + 0.08;
                let roof_z = gpu.rear_z_edge - gpu.body_size[2] * 0.48;
                let alt = (inst.pace_strobe * 9.0).sin() >= 0.0;
                let (c_l, c_r) = if alt {
                    ([2.0, 1.25, 0.12, 0.96], [0.22, 0.68, 2.0, 0.36])
                } else {
                    ([2.0, 1.25, 0.12, 0.36], [0.22, 0.68, 2.0, 0.96])
                };
                for &(sx, col) in &[(-0.34f32, c_l), (0.34f32, c_r)] {
                    if push_quad(
                        m.transform_point([sx - 0.22, roof_y - 0.09, roof_z]),
                        m.transform_point([sx + 0.22, roof_y - 0.09, roof_z]),
                        m.transform_point([sx + 0.22, roof_y + 0.12, roof_z]),
                        m.transform_point([sx - 0.22, roof_y + 0.12, roof_z]),
                        col,
                    ) {
                        brake_quads += 1;
                    }
                }
            }

            // Crisp warm-white reverse backup lamps inboard of taillights.
            if inst.reversing {
                let rx = bx * 0.66;
                for &side in &[-rx, rx] {
                    if push_quad(
                        m.transform_point([side - 0.12, by - 0.055, bz + 0.008]),
                        m.transform_point([side + 0.12, by - 0.055, bz + 0.008]),
                        m.transform_point([side + 0.12, by + 0.055, bz + 0.008]),
                        m.transform_point([side - 0.12, by + 0.055, bz + 0.008]),
                        [1.85, 1.80, 1.65, 0.90],
                    ) {
                        brake_quads += 1;
                    }
                }
            }

            // Exhaust afterfire flame burst on high-RPM downshift / throttle lift
            // (dual symmetric tailpipes on wide sports/GT cars, single left pipe on compact cars).
            if inst.afterfire > 0.01 {
                let af = inst.afterfire.clamp(0.0, 1.0);
                let ex_y = (gpu.body_min_y + body_lift + 0.18).clamp(0.16, 0.42);
                let ex_x = gpu.half_width * 0.48;
                let ex_z = bz + 0.05;
                let r_out = 0.24 * (0.65 + 0.55 * af);
                let r_in = r_out * 0.48;
                let pipes_x: &[f32] = if gpu.half_width >= 0.88 {
                    &[-ex_x, ex_x]
                } else {
                    &[-ex_x]
                };
                for &px in pipes_x {
                    if push_quad(
                        m.transform_point([px - r_out, ex_y - r_out * 0.8, ex_z]),
                        m.transform_point([px + r_out, ex_y - r_out * 0.8, ex_z]),
                        m.transform_point([px + r_out, ex_y + r_out * 0.8, ex_z]),
                        m.transform_point([px - r_out, ex_y + r_out * 0.8, ex_z]),
                        [1.90, 0.78, 0.16, 0.85 * af],
                    ) {
                        brake_quads += 1;
                    }
                    if push_quad(
                        m.transform_point([px - r_in, ex_y - r_in, ex_z + 0.02]),
                        m.transform_point([px + r_in, ex_y - r_in, ex_z + 0.02]),
                        m.transform_point([px + r_in, ex_y + r_in, ex_z + 0.02]),
                        m.transform_point([px - r_in, ex_y + r_in, ex_z + 0.02]),
                        [1.45, 1.75, 2.00, 0.92 * af],
                    ) {
                        brake_quads += 1;
                    }
                }
            }

            // Soft additive forward headlight ground pools + xenon lens flares in night / dusk / wet / tunnel.
            if low_light && dist_sq <= 75.0 * 75.0 {
                let front_z = gpu.rear_z_edge - gpu.body_size[2].max(3.2);
                let hl_x = bx * 0.94;
                let hl_y = (by - 0.05).max(0.42);
                let hl_a = if env.sky_mode == 2 || tf > 0.30 {
                    0.82
                } else if env.sky_mode == 1 {
                    0.52
                } else {
                    0.46
                };
                for &side in &[-hl_x, hl_x] {
                    if push_quad(
                        m.transform_point([side - 0.24, hl_y - 0.14, front_z - 0.03]),
                        m.transform_point([side + 0.24, hl_y - 0.14, front_z - 0.03]),
                        m.transform_point([side + 0.24, hl_y + 0.14, front_z - 0.03]),
                        m.transform_point([side - 0.24, hl_y + 0.14, front_z - 0.03]),
                        [1.75, 1.82, 1.98, hl_a],
                    ) {
                        brake_quads += 1;
                    }
                }
                let sm = inst.shadow_matrix;
                let (near_col, far_col) = if env.sky_mode == 2 || tf > 0.35 {
                    let boost = if env.sky_mode == 2 { 1.0 } else { (0.58 + tf * 0.55).min(1.08) };
                    (
                        [1.24 * boost, 1.18 * boost, 0.96 * boost, 0.46 * boost],
                        Some([0.92 * boost, 0.88 * boost, 0.74 * boost, 0.24 * boost]),
                    )
                } else if env.sky_mode == 1 {
                    ([1.02, 0.94, 0.80, 0.20], Some([0.82, 0.76, 0.64, 0.10]))
                } else {
                    let k = (0.14 + tf * 0.46).min(0.44);
                    ([1.08, 1.02, 0.90, k], None)
                };
                // Dual asymmetric xenon beam cones that gently pivot into turns with `steer_rad`.
                let bend_near = (-inst.steer_rad * 2.4).clamp(-1.4, 1.4);
                let bend_far = (-inst.steer_rad * 6.8).clamp(-3.8, 3.8);
                for &side in &[-hl_x, hl_x] {
                    if push_quad(
                        sm.transform_point([side - 0.32, 0.046, front_z + 0.1]),
                        sm.transform_point([side + 0.32, 0.046, front_z + 0.1]),
                        sm.transform_point([side + 1.55 + bend_near, 0.046, front_z - 12.5]),
                        sm.transform_point([side - 1.55 + bend_near, 0.046, front_z - 12.5]),
                        near_col,
                    ) {
                        brake_quads += 1;
                    }
                }
                if let Some(fc) = far_col {
                    if push_quad(
                        sm.transform_point([-1.95 + bend_near * 0.4, 0.041, front_z - 4.0]),
                        sm.transform_point([1.95 + bend_near * 0.4, 0.041, front_z - 4.0]),
                        sm.transform_point([5.80 + bend_far, 0.041, front_z - 28.0]),
                        sm.transform_point([-5.80 + bend_far, 0.041, front_z - 28.0]),
                        fc,
                    ) {
                        brake_quads += 1;
                    }
                }
            }
        }
        // Emit incandescent additive particles (wall/car metal scrape sparks) right into the
        // additive `brake_quads` batch so they glow with Bloom at zero extra draw calls.
        if !particles.is_empty() {
            let right = [view.0[0], view.0[4], view.0[8]];
            let up = [view.0[1], view.0[5], view.0[9]];
            for p in particles {
                if !p.additive || p.flat_quad.is_some() || p.color[3] <= 0.005 {
                    continue;
                }
                let dx = p.pos[0] - eye[0];
                let dy = p.pos[1] - eye[1];
                let dz = p.pos[2] - eye[2];
                if dx * dx + dy * dy + dz * dz > max_part_dist_sq {
                    continue;
                }
                let hs = p.size * 0.5;
                let rx = right[0] * hs;
                let ry = right[1] * hs;
                let rz = right[2] * hs;
                let ux = up[0] * hs;
                let uy = up[1] * hs;
                let uz = up[2] * hs;
                let c = p.pos;
                if !push_quad(
                    [c[0] - rx - ux, c[1] - ry - uy, c[2] - rz - uz],
                    [c[0] + rx - ux, c[1] + ry - uy, c[2] + rz - uz],
                    [c[0] + rx + ux, c[1] + ry + uy, c[2] + rz + uz],
                    [c[0] - rx + ux, c[1] - ry + uy, c[2] - rz + uz],
                    p.color,
                ) {
                    break;
                }
                brake_quads += 1;
            }
        }
        let mut part_quads = 0u32;
        if !particles.is_empty() {
            let right = [view.0[0], view.0[4], view.0[8]];
            let up = [view.0[1], view.0[5], view.0[9]];
            for p in particles {
                if p.additive || p.flat_quad.is_some() || p.color[3] <= 0.005 {
                    continue;
                }
                let dx = p.pos[0] - eye[0];
                let dy = p.pos[1] - eye[1];
                let dz = p.pos[2] - eye[2];
                if dx * dx + dy * dy + dz * dz > max_part_dist_sq {
                    continue;
                }
                let hs = p.size * 0.5;
                let rx = right[0] * hs;
                let ry = right[1] * hs;
                let rz = right[2] * hs;
                let ux = up[0] * hs;
                let uy = up[1] * hs;
                let uz = up[2] * hs;
                let c = p.pos;
                if !push_quad(
                    [c[0] - rx - ux, c[1] - ry - uy, c[2] - rz - uz],
                    [c[0] + rx - ux, c[1] + ry - uy, c[2] + rz - uz],
                    [c[0] + rx + ux, c[1] + ry + uy, c[2] + rz + uz],
                    [c[0] - rx + ux, c[1] - ry + uy, c[2] - rz + uz],
                    p.color,
                ) {
                    break;
                }
                part_quads += 1;
            }
        }
        if !self.quad_verts.is_empty() {
            self.gpu.update_buffer(self.quad_vbo, slice_as_bytes(&self.quad_verts));
        }

        let shading = self.shading;
        let draw_dist = self.draw_dist.max(150.0);
        let pipes = &self.pipes;
        let turntable = &self.turntable;
        let driver_mesh = self.driver_mesh.as_ref();
        let unit_wheel = &self.unit_wheel;
        let disc_tex = self.disc_tex;
        let quad_vbo = self.quad_vbo;
        let quad_ebo = self.quad_ebo;
        let course_opt = &mut self.course;
        let car_list = &self.cars;

        let visible_cars: Vec<(usize, &CarGpu, f32)> = visible_idx
            .into_iter()
            .map(|(ci, d2)| (ci, car_list[cars[ci].handle.0].as_ref().unwrap(), d2))
            .collect();

        {
            let mut pass = self
                .gpu
                .begin_pass(scene_target, PassAction::clear([0.06, 0.08, 0.12, 1.0]));

            let rad = course_opt.as_ref().map_or(800.0, |c| c.radius);
            let fog_near = (draw_dist * 0.48).min(rad * 1.05);
            let fog_far = draw_dist * 0.96;
            let mut world_env = env;
            if draw_dist < 1400.0 {
                world_env.fog_max = world_env.fog_max.max(0.78);
            }
            let mut world_frame =
                make_frame_uniforms(vp, eye, true, true, (fog_near, fog_far), shading, world_env);
            let mut car_env = env;
            if is_showroom {
                // Studio front-3/4 elevated key light beside the showroom camera so the car's
                // face, hood, and side panel are cleanly lit instead of backlit.
                car_env.sun_dir = normalize([0.46, 0.72, 0.58]);
                car_env.sky_mode = 0;
            }
            let car_frame = make_frame_uniforms(
                vp,
                eye,
                false,
                !is_showroom,
                if is_showroom { (22.0, 90.0) } else { (fog_near, fog_far) },
                shading,
                car_env,
            );
            let vls_pair = course_opt
                .as_ref()
                .and_then(|c| nearest_vls_pair(&c.vls_coords, eye[0], eye[2], 220.0, is_gles));
            let use_fast_course = shading == ShadingMode::Textured;

            let active_env_tex = if is_showroom {
                pipes.env_maps[4]
            } else if tf > 0.35 {
                pipes.env_maps[6]
            } else if env.is_snow && env.sky_mode != 2 {
                pipes.env_maps[5]
            } else {
                pipes.env_maps[(env.sky_mode as usize).min(3)]
            };

            // Pass A: opaque + cutout geometry first (fills depth buffer with Early-Z / HSR).
            if is_showroom {
                pass.set_uniform(0, &car_frame);
                stats.ubo_uploads += 1;
                // 1. Opaque outer turntable bezel, studio infinity floor, and glowing LED ring.
                draw_gpu_mesh(&mut pass, pipes, turntable, Mat4::IDENTITY, shading, None, None, 1, true, false, active_env_tex, &mut stats);
                // 2. Studio cyclorama sky backdrop (fills background and mirror deck recess).
                draw_sky(&mut pass, pipes, view, proj, false, true, env, low_q, &mut stats);
                // 3. Inverted mirror reflection of the hero car beneath the smoked-glass turntable deck.
                pass.set_uniform(0, &car_frame);
                stats.ubo_uploads += 1;
                let mirror_mat = Mat4::scale([1.0, -1.0, 1.0]);
                for &(ci, gpu, _) in &visible_cars {
                    let inst = &cars[ci];
                    if inst.ghost {
                        continue;
                    }
                    let wp = gpu.wheels;
                    let body_lift = (0.14 - gpu.body_min_y).clamp(-0.08, 0.16);
                    let body_xform = mirror_mat
                        .mul(inst.body_matrix)
                        .mul(Mat4::translation([0.0, body_lift, 0.0]));
                    let wf_mesh = gpu.wheel_front.as_ref().unwrap_or(unit_wheel);
                    let wr_mesh = gpu.wheel_rear.as_ref().or(gpu.wheel_front.as_ref()).unwrap_or(unit_wheel);
                    let wheel_specs = [
                        (-wp.half_track, wp.radius_front, wp.front_z, wp.width_front, wp.radius_front, inst.steer_rad, true, wf_mesh),
                        (wp.half_track, wp.radius_front, wp.front_z, wp.width_front, wp.radius_front, inst.steer_rad, false, wf_mesh),
                        (-wp.half_track, wp.radius_rear, wp.rear_z, wp.width_rear, wp.radius_rear, 0.0, true, wr_mesh),
                        (wp.half_track, wp.radius_rear, wp.rear_z, wp.width_rear, wp.radius_rear, 0.0, false, wr_mesh),
                    ];
                    for (wx, wy, wz, ww, wr, steer, is_left, wmesh) in wheel_specs {
                        let mut m = mirror_mat
                            .mul(inst.body_matrix)
                            .mul(Mat4::translation([wx, wy, wz]))
                            .mul(Mat4::rotation_y(steer));
                        if is_left {
                            m = m.mul(Mat4::rotation_y(std::f32::consts::PI));
                        }
                        let spin = if is_left { -inst.wheel_spin_rad } else { inst.wheel_spin_rad };
                        m = m.mul(Mat4::rotation_x(spin)).mul(Mat4::scale([ww, wr, wr]));
                        draw_gpu_mesh(&mut pass, pipes, wmesh, m, shading, None, None, 1, true, true, active_env_tex, &mut stats);
                    }
                    draw_gpu_mesh(&mut pass, pipes, &gpu.body, body_xform, shading, None, None, 1, true, true, active_env_tex, &mut stats);
                }
                // 4. Translucent smoked-glass mirror deck blended over the inverted reflection.
                draw_gpu_mesh(&mut pass, pipes, turntable, Mat4::IDENTITY, shading, None, None, 2, true, false, active_env_tex, &mut stats);
            } else if let Some(course) = course_opt {
                if use_fast_course {
                    draw_course_fast(
                        &mut pass,
                        pipes,
                        &course.world,
                        &mut course.draw_lists[0],
                        &mut world_frame,
                        &frustum,
                        vls_pair,
                        eye,
                        is_gles,
                        draw_dist,
                        1,
                        &mut stats,
                    );
                } else {
                    pass.set_uniform(0, &world_frame);
                    stats.ubo_uploads += 1;
                    draw_gpu_mesh(&mut pass, pipes, &course.world, Mat4::IDENTITY, shading, Some(&frustum), vls_pair, 1, false, false, active_env_tex, &mut stats);
                }
                pass.set_uniform(0, &car_frame);
                stats.ubo_uploads += 1;
            } else {
                pass.set_uniform(0, &car_frame);
                stats.ubo_uploads += 1;
            }

            // Loop 1: opaque car bodies (hero car always keeps crisp LOD0 + full clearcoat EnvMap;
            // AI rivals beyond `lod_dist_sq` switch to QEM LOD1 + lean vertex-lit `car_fast`).
            for &(ci, gpu, dist_sq) in &visible_cars {
                let inst = &cars[ci];
                if inst.ghost {
                    continue;
                }
                let body_lift = (0.14 - gpu.body_min_y).clamp(-0.08, 0.16);
                let body_xform = inst.body_matrix.mul(Mat4::translation([0.0, body_lift, 0.0]));
                let use_lod = !is_showroom && !inst.is_hero && dist_sq > lod_dist_sq;
                let body_mesh = if use_lod {
                    gpu.body_lod1.as_ref().unwrap_or(&gpu.body)
                } else {
                    &gpu.body
                };
                if use_lod && shading == ShadingMode::Textured {
                    draw_gpu_mesh_fast(&mut pass, pipes, body_mesh, body_xform, false, active_env_tex, &mut stats);
                } else {
                    draw_gpu_mesh(&mut pass, pipes, body_mesh, body_xform, shading, None, None, 1, false, false, active_env_tex, &mut stats);
                }
            }
            // Loop 2: group all wheels and open-top drivers together to minimize pipeline switches
            // (all racing wheels use lean vertex-lit `car_fast_opaque_2s`; showroom keeps full shader).
            for &(ci, gpu, dist_sq) in &visible_cars {
                let inst = &cars[ci];
                if inst.ghost {
                    continue;
                }
                let wp = gpu.wheels;
                let body_lift = (0.14 - gpu.body_min_y).clamp(-0.08, 0.16);
                let body_xform = inst.body_matrix.mul(Mat4::translation([0.0, body_lift, 0.0]));
                if is_showroom || inst.is_hero || dist_sq <= max_wheel_dist_sq {
                    let use_simple = !is_showroom && !inst.is_hero && dist_sq > simple_wheel_dist_sq;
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
                        if !is_showroom && shading == ShadingMode::Textured {
                            draw_gpu_mesh_fast(&mut pass, pipes, wmesh, m, true, active_env_tex, &mut stats);
                        } else {
                            draw_gpu_mesh(&mut pass, pipes, wmesh, m, shading, None, None, 1, true, false, active_env_tex, &mut stats);
                        }
                    }
                } else {
                    stats.culled_draws += 4;
                }
                if inst.show_driver && (is_showroom || dist_sq <= driver_dist_sq) {
                    if let Some(dm) = driver_mesh {
                        let seat_x = (gpu.half_width * 0.36).clamp(0.24, 0.38);
                        let seat_y = (gpu.body_min_y + body_lift + gpu.body_size[1] * 0.56).clamp(0.56, 0.88);
                        let seat_z = gpu.body_size[2] * 0.04;
                        let dm_mat = body_xform
                            .mul(Mat4::translation([seat_x, seat_y, seat_z]))
                            .mul(Mat4::rotation_y((-inst.steer_rad * 0.45).clamp(-0.35, 0.35)))
                            .mul(Mat4::rotation_z(inst.driver_lean.clamp(-0.18, 0.18)));
                        if !is_showroom && shading == ShadingMode::Textured {
                            draw_gpu_mesh_fast(&mut pass, pipes, dm, dm_mat, true, active_env_tex, &mut stats);
                        } else {
                            draw_gpu_mesh(&mut pass, pipes, dm, dm_mat, shading, None, None, 1, true, false, active_env_tex, &mut stats);
                        }
                    }
                }
            }

            // Sky at z = 1.0 (LEQUAL_READ): Early-Z skips ~65% of screen pixels already covered.
            // Showroom already drew the studio sky before the mirror floor reflection.
            if !is_showroom {
                let mut sky_bg_env = env;
                if course_opt.as_ref().is_some_and(|c| c.sky.is_some()) {
                    sky_bg_env.cloud_amount = 0.0;
                }
                draw_sky(&mut pass, pipes, view, proj, true, false, sky_bg_env, low_q, &mut stats);
            }

            // Pass B: authentic course sky dome (slot 21) & distant horizon (slot 22) behind world,
            // followed by alpha-blended course decals, shadows, car glass, brake lights, particles.
            if !is_showroom {
                if let Some(course) = course_opt {
                    if let Some(sky) = &course.sky {
                        let vp_sky = infinity_proj(proj, 0.99999).mul(view);
                        let mut sky_env = env;
                        sky_env.fog_max = 0.0;
                        let sky_frame = make_frame_uniforms(vp_sky, eye, true, false, (5000.0, 9000.0), shading, sky_env);
                        pass.set_uniform(0, &sky_frame);
                        stats.ubo_uploads += 1;
                        let dome_scale = (260.0 / course.sky_radius.max(4.0)).clamp(1.0, 40.0);
                        // Keep the sky dome centered around camera elevation so high-altitude circuits
                        // (e.g. mountain 150-600 m tracks) never sink the dome below the horizon.
                        let sky_model = Mat4::translation([eye[0], eye[1] - 4.0, eye[2]])
                            .mul(Mat4::scale([dome_scale, dome_scale, dome_scale]));
                        let sky_gain = if env.sky_mode == 0 { 1.18 } else { 1.0 };
                        draw_sky_layer(&mut pass, pipes, sky, sky_model, shading, sky_gain, None, &mut stats);
                    }
                    if let Some(horizon) = &course.horizon {
                        let vp_hor = infinity_proj(proj, 0.99998).mul(view);
                        let mut hor_env = env;
                        hor_env.fog_max = hor_env.fog_max.min(0.28);
                        let hor_frame = make_frame_uniforms(vp_hor, eye, true, true, (1200.0, 4800.0), shading, hor_env);
                        pass.set_uniform(0, &hor_frame);
                        stats.ubo_uploads += 1;
                        let hor_gain = if env.sky_mode == 0 { 1.12 } else { 1.0 };
                        // Omit frustum cull on `infinity_proj` horizon meshes: flattened Z planes in
                        // `infinity_proj` would otherwise clip horizon panels at screen edges!
                        draw_sky_layer(
                            &mut pass,
                            pipes,
                            horizon,
                            Mat4::IDENTITY,
                            shading,
                            hor_gain,
                            None,
                            &mut stats,
                        );
                    }
                    if use_fast_course {
                        draw_course_fast(
                            &mut pass,
                            pipes,
                            &course.world,
                            &mut course.draw_lists[1],
                            &mut world_frame,
                            &frustum,
                            vls_pair,
                            eye,
                            is_gles,
                            draw_dist,
                            2,
                            &mut stats,
                        );
                    } else {
                        pass.set_uniform(0, &world_frame);
                        stats.ubo_uploads += 1;
                        draw_gpu_mesh(&mut pass, pipes, &course.world, Mat4::IDENTITY, shading, Some(&frustum), vls_pair, 2, true, false, active_env_tex, &mut stats);
                    }
                }
            }

            pass.set_uniform(0, &car_frame);
            stats.ubo_uploads += 1;

            let quad_draw_u = DrawUniforms {
                model: Mat4::IDENTITY.0,
                diffuse: [1.0; 4],
                specular: [0.0, 0.0, 0.0, 1.0],
                emissive: [0.0, 0.0, 0.0, 1.0],
                flags: [1, 2, 1, 0],
            };
            let draw_quad_batch = |pass: &mut Pass<'_>,
                                   pipe: PipelineId,
                                   tex: TextureId,
                                   first_quad: u32,
                                   count: u32,
                                   stats: &mut FrameStats| {
                if count == 0 {
                    return;
                }
                pass.set_pipeline(pipe);
                pass.set_bindings(&Bindings {
                    vertex_buffers: &[quad_vbo],
                    index_buffer: Some((quad_ebo, IndexType::U16, 0)),
                    textures: &[tex],
                    ..Default::default()
                });
                pass.set_uniform(1, &quad_draw_u);
                pass.draw_indexed(first_quad * 6, count * 6, 1);
                stats.ubo_uploads += 1;
                stats.draw_calls += 1;
                stats.triangles += count * 2;
            };

            draw_quad_batch(&mut pass, pipes.mesh_unlit_blend, pipes.white_tex, 0, skid_quads, &mut stats);
            draw_quad_batch(&mut pass, pipes.mesh_unlit_blend, disc_tex, skid_quads, shadow_quads, &mut stats);

            for &(ci, gpu, dist_sq) in &visible_cars {
                let inst = &cars[ci];
                if !is_showroom && !inst.ghost && !inst.is_hero && dist_sq > glass_dist_sq {
                    continue;
                }
                let body_lift = (0.14 - gpu.body_min_y).clamp(-0.08, 0.16);
                let body_xform = inst.body_matrix.mul(Mat4::translation([0.0, body_lift, 0.0]));
                let body_mesh = if !is_showroom && !inst.is_hero && dist_sq > lod_dist_sq {
                    gpu.body_lod1.as_ref().unwrap_or(&gpu.body)
                } else {
                    &gpu.body
                };
                if inst.ghost {
                    let gmesh = gpu.body_lod1.as_ref().unwrap_or(&gpu.body);
                    draw_gpu_mesh_ghost(&mut pass, pipes, gmesh, body_xform, [0.58, 0.88, 1.0, 0.36], &mut stats);
                } else {
                    draw_gpu_mesh(&mut pass, pipes, body_mesh, body_xform, shading, None, None, 2, true, false, active_env_tex, &mut stats);
                }
            }

            let brake_first = skid_quads + shadow_quads;
            draw_quad_batch(&mut pass, pipes.mesh_unlit_add, disc_tex, brake_first, brake_quads, &mut stats);
            draw_quad_batch(
                &mut pass,
                pipes.mesh_unlit_blend,
                disc_tex,
                brake_first + brake_quads,
                part_quads,
                &mut stats,
            );
        }

        // Submit once at the offscreen scene boundary. This lets the driver run
        // the scene while we build the HUD, without splitting the scene pass.
        if let Some(build) = hud_builder {
            if used_scale_rt {
                self.gpu.flush_hint();
            }
            build(&mut self.hud);
            hud_verts = self.hud.upload(&mut self.gpu);
        }

        // Render compact live rearview mirror pass (every 2nd frame at 160x48 on Handheld/GLES
        // for ~0.4 ms amortized cost; every frame at 224x64 on Balanced/High).
        if let (Some((mrt, _)), Some((m_eye, m_fwd))) = (mirror_tex, self.mirror_pose) {
            let refresh_mirror = !low_q || !self.mirror_valid || (self.mirror_frame_idx & 1) == 0;
            self.mirror_frame_idx = self.mirror_frame_idx.wrapping_add(1);
            if refresh_mirror {
                self.mirror_valid = true;
                let m_tgt = [m_eye[0] + m_fwd[0] * 25.0, m_eye[1] + m_fwd[1] * 25.0, m_eye[2] + m_fwd[2] * 25.0];
                let m_view = Mat4::look_at(m_eye, m_tgt, [0.0, 1.0, 0.0]);
                let m_far = if low_q { 155.0 } else { (self.draw_dist * 0.42).clamp(160.0, 380.0) };
                let m_proj = Mat4::perspective(46.0f32.to_radians(), mirror_w as f32 / mirror_h as f32, 0.6, m_far);
                let m_vp = m_proj.mul(m_view);
                let m_frustum = Frustum::from_view_proj(m_vp);
                let mut m_wframe = make_frame_uniforms(m_vp, m_eye, true, true, (m_far * 0.30, m_far * 0.95), ShadingMode::Textured, env);
                let m_cframe = make_frame_uniforms(m_vp, m_eye, false, true, (m_far * 0.30, m_far * 0.95), ShadingMode::Textured, env);
                let clear_rgb = if low_q {
                    [
                        env.sky_bottom[0] * 0.55 + env.fog_color[0] * 0.45,
                        env.sky_bottom[1] * 0.55 + env.fog_color[1] * 0.45,
                        env.sky_bottom[2] * 0.55 + env.fog_color[2] * 0.45,
                    ]
                } else {
                    env.fog_color
                };
                let pipes = &self.pipes;
                let mut mpass = self.gpu.begin_pass(Some(mrt), PassAction::clear([clear_rgb[0], clear_rgb[1], clear_rgb[2], 1.0]));
                if let Some(course) = &mut self.course {
                    let vls_pair = nearest_vls_pair(&course.vls_coords, m_eye[0], m_eye[2], 220.0, true);
                    mpass.set_uniform(0, &m_wframe);
                    // On handheld 160x48 mirror, render opaque-only (`pass_mask = 3`) to skip foliage `discard`.
                    let mirror_mask = if low_q { 3 } else { 1 };
                    draw_course_fast(
                        &mut mpass,
                        pipes,
                        &course.world,
                        &mut course.draw_lists[2],
                        &mut m_wframe,
                        &m_frustum,
                        vls_pair,
                        m_eye,
                        true,
                        m_far,
                        mirror_mask,
                        &mut stats,
                    );
                }
                mpass.set_uniform(0, &m_cframe);
                for inst in cars {
                    if inst.hidden || inst.ghost {
                        continue;
                    }
                    let Some(Some(gpu)) = self.cars.get(inst.handle.0) else { continue };
                    let c = inst.body_matrix.transform_point([0.0, 0.7, 0.0]);
                    let d2 = (c[0] - m_eye[0]).powi(2) + (c[1] - m_eye[1]).powi(2) + (c[2] - m_eye[2]).powi(2);
                    if d2 < 2.5 || d2 > m_far * m_far || !m_frustum.intersects_sphere(c, 3.4) {
                        continue;
                    }
                    let body_lift = (0.14 - gpu.body_min_y).clamp(-0.08, 0.16);
                    let bx = inst.body_matrix.mul(Mat4::translation([0.0, body_lift, 0.0]));
                    let bm = gpu.body_lod1.as_ref().unwrap_or(&gpu.body);
                    let m_env = pipes.env_maps[(env.sky_mode as usize).min(3)];
                    draw_gpu_mesh_fast(&mut mpass, pipes, bm, bx, false, m_env, &mut stats);
                }
                if !low_q {
                    draw_sky(&mut mpass, pipes, m_view, m_proj, true, false, env, true, &mut stats);
                }
            }
        }

        let mirror_rect = mirror_rect_px(width, height);
        if !used_scale_rt {
            if let Some((_, mtex)) = mirror_tex {
                let mut mblit = self.gpu.begin_pass(target, PassAction::load());
                blit_mirror_pip(&mut mblit, &self.pipes, mtex, mirror_rect, width, height, flip_v, &mut stats);
            }
            let mut hpass = self.gpu.begin_pass(target, PassAction::load());
            self.hud.draw(&mut hpass, hud_verts, width, height);
            if hud_verts > 0 {
                stats.draw_calls += 1;
                stats.triangles += hud_verts / 3;
            }
        } else if let Some(stex) = scale_tex {
            // True PS2 1/8-res separable Bloom (80x60 = 4,800 px at 640x480). Always run when
            // enabled: skipping it on daylight courses measured *slower* on Mali-G31 (V30 Tsukuba
            // 31.2 -> 32.8 FPS with bloom restored).
            let flip_f = if flip_v { 1.0 } else { 0.0 };
            let bw = (out_w / 8).clamp(64, 160);
            let bh = (out_h / 8).clamp(48, 120);
            let run_bloom_passes = want_bloom;
            let bloom_tex = if run_bloom_passes {
                if let Some((rt_a, rt_b)) = self.ensure_bloom_rts(bw, bh) {
                    let tex_a = self.gpu.render_target_texture(rt_a);
                    let tex_b = self.gpu.render_target_texture(rt_b);
                    let thresh = if is_showroom {
                        0.58
                    } else if env.sky_mode == 2 {
                        0.52
                    } else if env.sky_mode == 1 {
                        0.60
                    } else {
                        0.68
                    };
                    // Pass 1: 4-tap bilinear downsample + soft-knee highlight extraction -> 80x60.
                    {
                        let mut bp = self
                            .gpu
                            .begin_pass(Some(rt_a), PassAction::clear([0.0, 0.0, 0.0, 1.0]));
                        bp.set_pipeline(self.pipes.bloom_extract);
                        bp.set_uniform(
                            0,
                            &BlitUniforms {
                                params: [flip_f, thresh, 1.0 / rw.max(1) as f32, 1.0 / rh.max(1) as f32],
                            },
                        );
                        bp.set_bindings(&Bindings {
                            textures: &[stex],
                            ..Default::default()
                        });
                        bp.draw(0, 3, 1);
                    }
                    // Pass 2: 5-tap horizontal Gaussian blur (9-tap equivalent) -> rt_b.
                    {
                        let mut bp = self
                            .gpu
                            .begin_pass(Some(rt_b), PassAction::clear([0.0, 0.0, 0.0, 1.0]));
                        bp.set_pipeline(self.pipes.bloom_blur);
                        bp.set_uniform(
                            0,
                            &BlitUniforms {
                                params: [flip_f, 0.0, 1.0 / bw as f32, 0.0],
                            },
                        );
                        bp.set_bindings(&Bindings {
                            textures: &[tex_a],
                            ..Default::default()
                        });
                        bp.draw(0, 3, 1);
                    }
                    // Pass 3: 5-tap vertical Gaussian blur -> rt_a.
                    {
                        let mut bp = self
                            .gpu
                            .begin_pass(Some(rt_a), PassAction::clear([0.0, 0.0, 0.0, 1.0]));
                        bp.set_pipeline(self.pipes.bloom_blur);
                        bp.set_uniform(
                            0,
                            &BlitUniforms {
                                params: [flip_f, 0.0, 0.0, 1.0 / bh as f32],
                            },
                        );
                        bp.set_bindings(&Bindings {
                            textures: &[tex_b],
                            ..Default::default()
                        });
                        bp.draw(0, 3, 1);
                    }
                    stats.draw_calls += 3;
                    stats.triangles += 3;
                    Some(tex_a)
                } else {
                    None
                }
            } else {
                None
            };

            if early_submit && bloom_tex.is_some() {
                self.gpu.flush_hint();
            }
            let mut out_pass = self
                .gpu
                .begin_pass(target, PassAction::clear([0.0, 0.0, 0.0, 1.0]));
            out_pass.set_pipeline(self.pipes.blit);
            let exp_boost = if is_showroom { 0.0 } else { self.exposure_boost.clamp(0.0, 0.45) };
            let bloom_strength = if bloom_tex.is_none() {
                0.0
            } else if is_showroom {
                0.56
            } else if env.sky_mode == 2 {
                0.66 + exp_boost * 0.35
            } else if env.sky_mode == 1 {
                0.52 + exp_boost * 0.45
            } else {
                0.38 + exp_boost * 0.52
            };
            out_pass.set_uniform(
                0,
                &BlitUniforms {
                    params: [
                        flip_f,
                        0.0,
                        bloom_strength,
                        if want_bloom { 1.0 + exp_boost } else { 0.0 },
                    ],
                },
            );
            out_pass.set_bindings(&Bindings {
                textures: &[stex, bloom_tex.unwrap_or(self.pipes.white_tex)],
                ..Default::default()
            });
            out_pass.draw(0, 3, 1);
            stats.draw_calls += 1;
            stats.triangles += 1;
            if let Some((_, mtex)) = mirror_tex {
                blit_mirror_pip(&mut out_pass, &self.pipes, mtex, mirror_rect, width, height, flip_v, &mut stats);
            }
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
    is_outdoor: bool,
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
        eye_pos: [eye[0], eye[1], eye[2], env.shadow_floor],
        sun_dir: [sun[0], sun[1], sun[2], env.course_gain],
        fog_range: [fog.0, fog.1, env.fog_max, 1.0],
        fog_color: [env.fog_color[0], env.fog_color[1], env.fog_color[2], 1.0],
        params: [mode_i, i32::from(is_course), env.sky_mode, i32::from(is_outdoor)],
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_sky(
    pass: &mut Pass<'_>,
    pipes: &Pipelines,
    view: Mat4,
    proj: Mat4,
    is_outdoor_sky: bool,
    is_showroom: bool,
    env: EnvironmentStyle,
    is_gles: bool,
    stats: &mut FrameStats,
) {
    let tan_x = 1.0 / proj.0[0].abs().max(0.05);
    let tan_y = 1.0 / proj.0[5].abs().max(0.05);
    let cam_right = [view.0[0] * tan_x, view.0[4] * tan_x, view.0[8] * tan_x, 0.0];
    let cam_up = [view.0[1] * tan_y, view.0[5] * tan_y, view.0[9] * tan_y, 0.0];
    let cam_fwd = [-view.0[2], -view.0[6], -view.0[10], if is_gles { 1.0 } else { 0.0 }];
    let u = if is_outdoor_sky {
        let sun = normalize(env.sun_dir);
        SkyUniforms {
            top: [env.sky_top[0], env.sky_top[1], env.sky_top[2], env.sky_mode as f32],
            bottom: [env.sky_bottom[0], env.sky_bottom[1], env.sky_bottom[2], env.cloud_amount],
            sun: [sun[0], sun[1], sun[2], env.sun_intensity],
            cam_right,
            cam_up,
            cam_fwd,
        }
    } else if is_showroom {
        // Authentic PS2 GT4 neutral charcoal-silver photography cyclorama (zero blue wash).
        SkyUniforms {
            top: [0.058, 0.060, 0.066, 4.0],
            bottom: [0.140, 0.144, 0.152, 0.0],
            sun: [0.0; 4],
            cam_right,
            cam_up,
            cam_fwd,
        }
    } else {
        SkyUniforms {
            top: [0.16, 0.20, 0.27, 5.0],
            bottom: [0.06, 0.08, 0.11, 0.0],
            sun: [0.0; 4],
            cam_right,
            cam_up,
            cam_fwd,
        }
    };
    pass.set_pipeline(pipes.sky);
    pass.set_uniform(0, &u);
    pass.draw(0, 3, 1);
    stats.ubo_uploads += 1;
    stats.draw_calls += 1;
    stats.triangles += 1;
}

#[inline]
fn aabb_dist_sq(b: Aabb, p: Vec3) -> f32 {
    if !b.is_valid() {
        return 0.0;
    }
    let dx = (b.min[0] - p[0]).max(0.0).max(p[0] - b.max[0]);
    let dy = (b.min[1] - p[1]).max(0.0).max(p[1] - b.max[1]);
    let dz = (b.min[2] - p[2]).max(0.0).max(p[2] - b.max[2]);
    dx * dx + dy * dy + dz * dz
}

/// Ultra-fast world-space course renderer: updates slot-0 `FrameUniforms` only when the bound
/// atlas page's `max_grad` changes (typically 1-3×/frame), vertex-lit split pipelines (Early-Z
/// preserved for opaque), frustum + `Vls0` + AABB distance culling, coarse front-to-back opaque /
/// back-to-front blend ordering, and on-the-fly contiguous EBO index-run coalescing.
#[allow(clippy::too_many_arguments)]
fn draw_course_fast(
    pass: &mut Pass<'_>,
    pipes: &Pipelines,
    mesh: &GpuMesh,
    candidates: &mut CourseDrawList,
    frame: &mut FrameUniforms,
    frustum: &Frustum,
    vls_pair: Option<(usize, usize)>,
    eye: Vec3,
    is_gles: bool,
    draw_dist: f32,
    pass_mask: u8, // 1 = opaque+cutout, 2 = blend, 3 = opaque only (handheld mirror)
    stats: &mut FrameStats,
) {
    let far_sq = draw_dist * draw_dist;
    let blend_sq = if is_gles {
        (draw_dist * 0.24).min(130.0).powi(2)
    } else {
        (draw_dist * 0.78).powi(2)
    };
    let cutout_sq = if is_gles {
        (draw_dist * 0.38).min(200.0).powi(2)
    } else {
        (draw_dist * 0.88).powi(2)
    };

    struct VisibleDraw {
        draw_idx: u32,
        pipe_key: u8,
        tex_key: u32,
        dist_band: u16,
        d2: f32,
        index_offset: u32,
    }

    candidates.select(&mesh.draws, vls_pair, pass_mask);
    stats.culled_draws += candidates.culled;
    stats.culled_triangles += candidates.culled_tris;
    let mut visible: Vec<VisibleDraw> = Vec::with_capacity(candidates.indices.len().min(256));
    for &i in &candidates.indices {
        let d = &mesh.draws[i];
        if !frustum.intersects_aabb(d.bounds) {
            stats.culled_draws += 1;
            stats.culled_triangles += d.index_count / 3;
            continue;
        }
        let d2 = aabb_dist_sq(d.bounds, eye);
        let skip = d2 > far_sq
            || (d.alpha_mode == 2 && d2 > blend_sq)
            || (d.alpha_mode == 1 && d2 > cutout_sq)
            || (is_gles && (d.index_count / 3) <= 60 && d.bounds_radius < 14.0 && d2 > 115.0 * 115.0)
            || (is_gles && d.alpha_mode == 0 && d.bounds_radius < 22.0 && d2 > 210.0 * 210.0)
            || (d.bounds_radius < 8.0 && d2 > 220.0 * 220.0);
        if skip {
            stats.culled_draws += 1;
            stats.culled_triangles += d.index_count / 3;
            continue;
        }
        let use_wrap = d.is_wrapped && mesh.rect_vbo.is_some();
        let pipe_key = ((d.alpha_mode.clamp(0, 2) as u8) << 1) | u8::from(use_wrap);
        let dist_band = ((d2.sqrt() * (1.0 / 48.0)) as u32).min(u16::MAX as u32) as u16;
        visible.push(VisibleDraw {
            draw_idx: i as u32,
            pipe_key,
            tex_key: d.tex_sort_key,
            dist_band,
            d2,
            index_offset: d.index_offset as u32,
        });
    }

    if visible.is_empty() {
        return;
    }

    if pass_mask != 2 {
        // Group strictly by (pipeline, texture) for zero redundant state binds, with 48 m
        // front-to-back bands for Mali-G31 Early-Z while preserving adjacent EBO order for
        // contiguous index-run coalescing.
        visible.sort_unstable_by_key(|v| (v.pipe_key, v.tex_key, v.dist_band, v.index_offset));
    } else {
        // Transparent course geometry sorted strictly back-to-front.
        visible.sort_unstable_by(|a, b| {
            b.d2.total_cmp(&a.d2)
                .then_with(|| a.pipe_key.cmp(&b.pipe_key))
                .then_with(|| a.tex_key.cmp(&b.tex_key))
                .then_with(|| a.index_offset.cmp(&b.index_offset))
        });
    }

    let mut cur_pipe = PipelineId::INVALID;
    let mut cur_tex = TextureId::INVALID;
    let mut cur_grad: Option<[u32; 2]> = None;
    let mut run_start = 0u32;
    let mut run_count = 0u32;

    let flush_run = |pass: &mut Pass<'_>, start: u32, count: u32, stats: &mut FrameStats| {
        if count > 0 {
            pass.draw_indexed(start, count, 1);
            let tris = count / 3;
            stats.draw_calls += 1;
            stats.triangles += tris;
            stats.course_draws += 1;
            stats.course_tris += tris;
        }
    };

    for vd in visible {
        let d = &mesh.draws[vd.draw_idx as usize];
        let use_wrap = d.is_wrapped && mesh.rect_vbo.is_some();
        let pipe = match (d.alpha_mode, use_wrap) {
            (1, false) => pipes.course_cutout,
            (1, true) => pipes.course_cutout_wrap,
            (2, false) => pipes.course_blend,
            (2, true) => pipes.course_blend_wrap,
            (_, false) => pipes.course_opaque,
            (_, true) => pipes.course_opaque_wrap,
        };
        let tex = if d.texture.is_valid() {
            d.texture
        } else {
            pipes.white_tex
        };
        let need_grad = if use_wrap {
            d.max_grad
        } else {
            [1.0, 1.0]
        };
        let gbits = [need_grad[0].to_bits(), need_grad[1].to_bits()];
        let need_grad_upload = cur_grad != Some(gbits) && (use_wrap || cur_grad.is_none());
        let state_changed = pipe != cur_pipe || tex != cur_tex || need_grad_upload;

        if !state_changed && run_count > 0 && d.index_offset as u32 == run_start + run_count {
            run_count += d.index_count;
            continue;
        }

        flush_run(pass, run_start, run_count, stats);

        if pipe != cur_pipe {
            pass.set_pipeline(pipe);
            cur_pipe = pipe;
            cur_tex = TextureId::INVALID;
        }
        if need_grad_upload {
            frame.fog_range[3] = need_grad[0];
            frame.fog_color[3] = need_grad[1];
            pass.set_uniform(0, frame);
            stats.ubo_uploads += 1;
            cur_grad = Some(gbits);
        }
        if tex != cur_tex {
            let vbs_one = [mesh.vbo];
            let vbs_two = [mesh.vbo, mesh.rect_vbo.unwrap_or(BufferId::INVALID)];
            pass.set_bindings(&Bindings {
                vertex_buffers: if use_wrap { &vbs_two } else { &vbs_one },
                index_buffer: Some((mesh.ebo, mesh.index_type, 0)),
                textures: &[tex],
                ..Default::default()
            });
            cur_tex = tex;
        }
        run_start = d.index_offset as u32;
        run_count = d.index_count;
    }
    flush_run(pass, run_start, run_count, stats);
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct DrawUniformKey {
    diffuse: [u32; 4],
    specular: [u32; 4],
    emissive: [u32; 4],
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
    mirror_y: bool,
    env_tex: TextureId,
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
        let use_wrap = !wire && d.is_wrapped && mesh.rect_vbo.is_some();
        let pipe = if wire {
            pipes.mesh_wire
        } else if d.alpha_mode == 2 {
            if use_wrap { pipes.mesh_blend_wrap } else { pipes.mesh_blend }
        } else if d.alpha_mode == 1 {
            match (two_sided, use_wrap) {
                (true, true) => pipes.mesh_cutout_2s_wrap,
                (true, false) => pipes.mesh_cutout_2s,
                (false, true) => pipes.mesh_cutout_wrap,
                (false, false) => pipes.mesh_cutout,
            }
        } else if two_sided {
            if use_wrap { pipes.mesh_opaque_2s_wrap } else { pipes.mesh_opaque_2s }
        } else if use_wrap {
            pipes.mesh_opaque_wrap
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
            let vbs_one = [mesh.vbo];
            let vbs_two = [mesh.vbo, mesh.rect_vbo.unwrap_or(BufferId::INVALID)];
            pass.set_bindings(&Bindings {
                vertex_buffers: if use_wrap { &vbs_two } else { &vbs_one },
                index_buffer: Some((mesh.ebo, mesh.index_type, 0)),
                textures: &[tex, env_tex],
                ..Default::default()
            });
            cur_tex = tex;
        }
        let spec4 = [d.specular[0], d.specular[1], d.specular[2], d.max_grad[1]];
        let emis4 = [d.emissive[0], d.emissive[1], d.emissive[2], d.max_grad[0]];
        let flags3 = [i32::from(d.texture.is_valid()), d.alpha_mode, i32::from(d.unlit)];
        let ukey = DrawUniformKey {
            diffuse: d.diffuse.map(f32::to_bits),
            specular: spec4.map(f32::to_bits),
            emissive: emis4.map(f32::to_bits),
            flags: flags3,
        };
        if cur_ukey != Some(ukey) {
            pass.set_uniform(
                1,
                &DrawUniforms {
                    model: model.0,
                    diffuse: d.diffuse,
                    specular: spec4,
                    emissive: emis4,
                    flags: [flags3[0], flags3[1], flags3[2], i32::from(mirror_y)],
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

/// Lean vertex-lit opaque pass for racing wheels, open-top drivers, distant AI car LODs,
/// and rear-view mirror cars. Uses `car_fast_opaque`/`car_fast_opaque_2s` (single texture,
/// zero fragment clearcoat/EnvMap math) for non-wrapped opaque draws and falls back cleanly
/// to the wrapped/cutout pipelines when a sub-draw needs them.
fn draw_gpu_mesh_fast(
    pass: &mut Pass<'_>,
    pipes: &Pipelines,
    mesh: &GpuMesh,
    model: Mat4,
    two_sided: bool,
    env_tex: TextureId,
    stats: &mut FrameStats,
) {
    let mut cur_pipe = PipelineId::INVALID;
    let mut cur_tex = TextureId::INVALID;
    let mut cur_ukey: Option<DrawUniformKey> = None;
    let mut run_start = 0u32;
    let mut run_count = 0u32;

    let flush_run = |pass: &mut Pass<'_>, start: u32, count: u32, stats: &mut FrameStats| {
        if count > 0 {
            pass.draw_indexed(start, count, 1);
            stats.draw_calls += 1;
            stats.triangles += count / 3;
        }
    };

    for d in &mesh.draws {
        if d.alpha_mode == 2 {
            continue;
        }
        let use_wrap = d.is_wrapped && mesh.rect_vbo.is_some();
        let is_fast = d.alpha_mode == 0 && !use_wrap;
        let pipe = if is_fast {
            if two_sided { pipes.car_fast_opaque_2s } else { pipes.car_fast_opaque }
        } else if d.alpha_mode == 1 {
            match (two_sided, use_wrap) {
                (true, true) => pipes.mesh_cutout_2s_wrap,
                (true, false) => pipes.mesh_cutout_2s,
                (false, true) => pipes.mesh_cutout_wrap,
                (false, false) => pipes.mesh_cutout,
            }
        } else if two_sided {
            pipes.mesh_opaque_2s_wrap
        } else {
            pipes.mesh_opaque_wrap
        };
        let tex = if d.texture.is_valid() {
            d.texture
        } else {
            pipes.white_tex
        };
        let spec4 = if is_fast {
            [0.0, 0.0, 0.0, 1.0]
        } else {
            [d.specular[0], d.specular[1], d.specular[2], d.max_grad[1]]
        };
        let emis4 = if is_fast {
            [d.emissive[0], d.emissive[1], d.emissive[2], 1.0]
        } else {
            [d.emissive[0], d.emissive[1], d.emissive[2], d.max_grad[0]]
        };
        let flags3 = [i32::from(d.texture.is_valid()), d.alpha_mode, i32::from(d.unlit)];
        let ukey = DrawUniformKey {
            diffuse: d.diffuse.map(f32::to_bits),
            specular: spec4.map(f32::to_bits),
            emissive: emis4.map(f32::to_bits),
            flags: flags3,
        };
        let state_changed = pipe != cur_pipe || tex != cur_tex || cur_ukey != Some(ukey);
        if !state_changed && run_count > 0 && d.index_offset as u32 == run_start + run_count {
            run_count += d.index_count;
            continue;
        }

        flush_run(pass, run_start, run_count, stats);

        if pipe != cur_pipe {
            pass.set_pipeline(pipe);
            cur_pipe = pipe;
            cur_tex = TextureId::INVALID;
            cur_ukey = None;
        }
        if tex != cur_tex {
            let vbs_one = [mesh.vbo];
            let vbs_two = [mesh.vbo, mesh.rect_vbo.unwrap_or(BufferId::INVALID)];
            let tex_one = [tex];
            let tex_two = [tex, env_tex];
            pass.set_bindings(&Bindings {
                vertex_buffers: if use_wrap { &vbs_two } else { &vbs_one },
                index_buffer: Some((mesh.ebo, mesh.index_type, 0)),
                textures: if is_fast { &tex_one } else { &tex_two },
                ..Default::default()
            });
            cur_tex = tex;
        }
        if cur_ukey != Some(ukey) {
            pass.set_uniform(
                1,
                &DrawUniforms {
                    model: model.0,
                    diffuse: d.diffuse,
                    specular: spec4,
                    emissive: emis4,
                    flags: [flags3[0], flags3[1], flags3[2], 0],
                },
            );
            stats.ubo_uploads += 1;
            cur_ukey = Some(ukey);
        }
        run_start = d.index_offset as u32;
        run_count = d.index_count;
    }
    flush_run(pass, run_start, run_count, stats);
}

/// Construct a perspective projection that pins clip-space depth to `z_ndc_target`
/// (`< 1.0`) after `mesh.wgsl`'s `clip.z = clip.z * 0.5 + clip.w * 0.5`, so sky domes and
/// distant mountain skylines pass `LEQUAL` behind all foreground track/car pixels without
/// far-plane clipping or extra render passes.
fn infinity_proj(proj: Mat4, z_ndc_target: f32) -> Mat4 {
    let mut m = proj;
    let raw_z_k = 2.0 * z_ndc_target - 1.0;
    m.0[10] = -raw_z_k;
    m.0[14] = 0.0;
    m
}

/// Draw a sky dome or distant horizon mesh with `LEQUAL_READ` (`depth_write = false`),
/// `CullMode::None`, unlit, alpha-blending textured silhouettes cleanly against the sky.
#[allow(clippy::too_many_arguments)]
fn draw_sky_layer(
    pass: &mut Pass<'_>,
    pipes: &Pipelines,
    mesh: &GpuMesh,
    model: Mat4,
    shading: ShadingMode,
    gain: f32,
    frustum: Option<&Frustum>,
    stats: &mut FrameStats,
) {
    let wire = shading == ShadingMode::Wireframe;
    let mut cur_pipe = PipelineId::INVALID;
    let mut cur_tex = TextureId::INVALID;
    for d in &mesh.draws {
        if let Some(f) = frustum {
            if !f.intersects_aabb(d.bounds) {
                stats.culled_draws += 1;
                stats.culled_triangles += d.index_count / 3;
                continue;
            }
        }
        let use_wrap = !wire && d.is_wrapped && mesh.rect_vbo.is_some();
        let use_fast_unlit = !wire && !use_wrap;
        let pipe = if wire {
            pipes.mesh_wire
        } else if use_wrap {
            pipes.mesh_blend_wrap
        } else {
            pipes.mesh_unlit_blend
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
            let vbs_one = [mesh.vbo];
            let vbs_two = [mesh.vbo, mesh.rect_vbo.unwrap_or(BufferId::INVALID)];
            let tex_one = [tex];
            let tex_two = [tex, pipes.env_maps[0]];
            pass.set_bindings(&Bindings {
                vertex_buffers: if use_wrap { &vbs_two } else { &vbs_one },
                index_buffer: Some((mesh.ebo, mesh.index_type, 0)),
                textures: if use_fast_unlit { &tex_one } else { &tex_two },
                ..Default::default()
            });
            cur_tex = tex;
        }
        let eff_alpha = if d.alpha_mode != 0 { 2 } else { 0 };
        let diff = [
            d.diffuse[0] * gain,
            d.diffuse[1] * gain,
            d.diffuse[2] * gain,
            d.diffuse[3],
        ];
        pass.set_uniform(
            1,
            &DrawUniforms {
                model: model.0,
                diffuse: diff,
                specular: [0.0, 0.0, 0.0, d.max_grad[1]],
                emissive: [0.0, 0.0, 0.0, d.max_grad[0]],
                flags: [i32::from(d.texture.is_valid()), eff_alpha, 1, 0],
            },
        );
        stats.ubo_uploads += 1;
        pass.draw_indexed(d.index_offset as u32, d.index_count, 1);
        stats.draw_calls += 1;
        stats.triangles += d.index_count / 3;
    }
}

fn draw_gpu_mesh_ghost(
    pass: &mut Pass<'_>,
    pipes: &Pipelines,
    mesh: &GpuMesh,
    model: Mat4,
    tint: [f32; 4],
    stats: &mut FrameStats,
) {
    let mut cur_pipe = PipelineId::INVALID;
    let mut cur_tex = TextureId::INVALID;
    for d in &mesh.draws {
        if d.alpha_mode == 2 {
            continue;
        }
        let use_wrap = d.is_wrapped && mesh.rect_vbo.is_some();
        let pipe = if use_wrap { pipes.mesh_blend_wrap } else { pipes.mesh_blend };
        let tex = if d.texture.is_valid() { d.texture } else { pipes.white_tex };
        if pipe != cur_pipe {
            pass.set_pipeline(pipe);
            cur_pipe = pipe;
            cur_tex = TextureId::INVALID;
        }
        if tex != cur_tex {
            let vbs_one = [mesh.vbo];
            let vbs_two = [mesh.vbo, mesh.rect_vbo.unwrap_or(BufferId::INVALID)];
            pass.set_bindings(&Bindings {
                vertex_buffers: if use_wrap { &vbs_two } else { &vbs_one },
                index_buffer: Some((mesh.ebo, mesh.index_type, 0)),
                textures: &[tex, pipes.env_maps[0]],
                ..Default::default()
            });
            cur_tex = tex;
        }
        pass.set_uniform(
            1,
            &DrawUniforms {
                model: model.0,
                diffuse: [
                    d.diffuse[0] * tint[0],
                    d.diffuse[1] * tint[1],
                    d.diffuse[2] * tint[2],
                    tint[3],
                ],
                specular: [0.2, 0.5, 0.7, d.max_grad[1]],
                emissive: [0.12, 0.24, 0.34, d.max_grad[0]],
                flags: [i32::from(d.texture.is_valid()), 2, 0, 0],
            },
        );
        stats.ubo_uploads += 1;
        pass.draw_indexed(d.index_offset as u32, d.index_count, 1);
        stats.draw_calls += 1;
        stats.triangles += d.index_count / 3;
    }
}

/// Extract compact XZ ceiling/roof triangles from an opaque baked course mesh for automatic
/// geometry-driven tunnel detection (`compute_tunnel_factors`).
fn extract_roof_tris(mesh: &BakedMesh) -> Vec<([f32; 2], [f32; 2], [f32; 2], f32)> {
    let mut out = Vec::new();
    for d in &mesh.draws {
        if d.alpha_mode != 0 {
            continue;
        }
        let start = d.index_offset as usize;
        let end = (start + d.index_count as usize).min(mesh.indices.len());
        for tri in mesh.indices[start..end].chunks_exact(3) {
            let (i0, i1, i2) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
            if i0 >= mesh.vertices.len() || i1 >= mesh.vertices.len() || i2 >= mesh.vertices.len() {
                continue;
            }
            let p0 = mesh.vertices[i0].pos;
            let p1 = mesh.vertices[i1].pos;
            let p2 = mesh.vertices[i2].pos;
            let min_x = p0[0].min(p1[0]).min(p2[0]);
            let max_x = p0[0].max(p1[0]).max(p2[0]);
            let min_z = p0[2].min(p1[2]).min(p2[2]);
            let max_z = p0[2].max(p1[2]).max(p2[2]);
            if (max_x - min_x) > 48.0 || (max_z - min_z) > 48.0 {
                continue;
            }
            let e1 = [p1[0] - p0[0], p1[1] - p0[1], p1[2] - p0[2]];
            let e2 = [p2[0] - p0[0], p2[1] - p0[1], p2[2] - p0[2]];
            let nx = e1[1] * e2[2] - e1[2] * e2[1];
            let ny = e1[2] * e2[0] - e1[0] * e2[2];
            let nz = e1[0] * e2[1] - e1[1] * e2[0];
            let len2 = nx * nx + ny * ny + nz * nz;
            if len2 < 0.04 {
                continue;
            }
            // Keep mostly horizontal or downward-facing overhead roof surfaces.
            if (ny * ny) / len2 < 0.25 {
                continue;
            }
            let avg_y = (p0[1] + p1[1] + p2[1]) * (1.0 / 3.0);
            out.push(([p0[0], p0[2]], [p1[0], p1[2]], [p2[0], p2[2]], avg_y));
        }
    }
    out
}

#[inline]
fn point_in_tri_xz(p: [f32; 2], a: [f32; 2], b: [f32; 2], c: [f32; 2]) -> bool {
    let c1 = (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0]);
    let c2 = (c[0] - b[0]) * (p[1] - b[1]) - (c[1] - b[1]) * (p[0] - b[0]);
    let c3 = (a[0] - c[0]) * (p[1] - c[1]) - (a[1] - c[1]) * (p[0] - c[0]);
    let has_neg = (c1 < 0.0) || (c2 < 0.0) || (c3 < 0.0);
    let has_pos = (c1 > 0.0) || (c2 > 0.0) || (c3 > 0.0);
    !(has_neg && has_pos)
}

/// Top-center rearview mirror rectangle `(x, y, w, h)` in pixels.
pub fn mirror_rect_px(width: i32, height: i32) -> (i32, i32, i32, i32) {
    let mw = ((width as f32) * 0.25).round().clamp(160.0, 360.0) as i32;
    let mh = ((mw as f32) * (64.0 / 224.0)).round().clamp(44.0, 102.0) as i32;
    let mx = (width - mw) / 2;
    let my = ((height as f32) * 0.025).round().max(10.0) as i32;
    (mx, my, mw, mh)
}

#[allow(clippy::too_many_arguments)]
fn blit_mirror_pip(
    pass: &mut Pass<'_>,
    pipes: &Pipelines,
    mtex: TextureId,
    rect: (i32, i32, i32, i32),
    out_w: i32,
    out_h: i32,
    flip_v: bool,
    stats: &mut FrameStats,
) {
    let (mx, my, mw, mh) = rect;
    pass.set_viewport(mx, my, mw, mh);
    pass.set_pipeline(pipes.blit);
    pass.set_uniform(
        0,
        &BlitUniforms {
            params: [if flip_v { 1.0 } else { 0.0 }, 1.0, 0.0, 0.0],
        },
    );
    pass.set_bindings(&Bindings {
        textures: &[mtex, pipes.white_tex],
        ..Default::default()
    });
    pass.draw(0, 3, 1);
    pass.set_viewport(0, 0, out_w, out_h);
    stats.draw_calls += 1;
    stats.triangles += 1;
}

/// Estimate `(rear_y_mid, rear_x_half)` of a car's taillamps by inspecting vertices in the
/// rear 10% of the body for red-dominant tint or translucent lamp glass, with height-aware
/// fallback for roadsters & low-slung classics.
fn detect_rear_taillamp(mesh: &BakedMesh, bounds: Aabb) -> (f32, f32) {
    let sz = bounds.size();
    let hw = (sz[0] * 0.5).clamp(0.65, 1.15);
    let h = sz[1].max(0.75);
    let z_cut = bounds.max[2] - (sz[2].max(2.5) * 0.10);
    let y_lo = bounds.min[1] + h * 0.24;
    let y_hi = bounds.min[1] + h * 0.80;
    let mut sum_y = 0.0f64;
    let mut sum_x = 0.0f64;
    let mut sum_w = 0.0f64;
    for d in &mesh.draws {
        let start = d.index_offset as usize;
        let end = (start + d.index_count as usize).min(mesh.indices.len());
        let w_base = if d.alpha_mode == 2 { 2.0 } else { 1.0 };
        for &idx in &mesh.indices[start..end] {
            let Some(v) = mesh.vertices.get(idx as usize) else { continue };
            let r = v.color[0] as u16;
            let g = v.color[1] as u16;
            let b = v.color[2] as u16;
            if r < 72 || r * 2 <= g * 3 || r * 2 <= b * 3 {
                continue;
            }
            let ax = v.pos[0].abs();
            if v.pos[2] >= z_cut && v.pos[1] >= y_lo && v.pos[1] <= y_hi && ax > hw * 0.28 {
                sum_y += v.pos[1] as f64 * w_base;
                sum_x += ax as f64 * w_base;
                sum_w += w_base;
            }
        }
    }
    if sum_w >= 12.0 {
        let y = ((sum_y / sum_w) as f32).clamp(bounds.min[1] + h * 0.28, bounds.min[1] + h * 0.78);
        let x = ((sum_x / sum_w) as f32).clamp(hw * 0.42, hw * 0.82);
        return (y, x);
    }
    // Low-slung open-top/classic cars (height < 1.15 m) place lamps closer to 44% height.
    let frac = if h < 1.16 { 0.46 } else { 0.56 };
    let y = (bounds.min[1] + h * frac).clamp(0.42, 0.90);
    (y, hw * 0.62)
}

impl Drop for Renderer {
    fn drop(&mut self) {
        if let Some((rt, _, _)) = self.scale_rt.take() {
            self.gpu.destroy_render_target(rt);
        }
        if let Some((m, _, _)) = self.viewer_scene.take() {
            m.destroy(&mut self.gpu);
        }
        self.gpu.destroy_buffer(self.quad_vbo);
        self.gpu.destroy_buffer(self.quad_ebo);
        self.gpu.destroy_texture(self.disc_tex);
        self.clear_course();
        self.clear_cars();
        self.hud.destroy(&mut self.gpu);
        // `GfxDevice::drop` releases remaining pipelines, shaders, buffers, and textures cleanly.
    }
}

fn nearest_vls_pair(
    coords: &[[f32; 2]],
    x: f32,
    z: f32,
    max_dist: f32,
    tight_single: bool,
) -> Option<(usize, usize)> {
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
    let second = if tight_single && best0.1 < 15.0 * 15.0 {
        best0.0
    } else if best1.0 != usize::MAX && best1.1 <= limit {
        best1.0
    } else {
        best0.0
    };
    Some((best0.0, second))
}

#[inline]
fn atlas_max_grad(w: u32, h: u32, is_atlas: bool) -> [f32; 2] {
    if is_atlas {
        // With 8 px wrapped/clamped padding, clamping gradient to 6 texels caps sampling at mip ~2.5
        // (within the 1-2 mip-texel safety border) for smooth distant roads with zero bleed.
        [6.0 / w.max(1) as f32, 6.0 / h.max(1) as f32]
    } else {
        [1.0, 1.0]
    }
}

fn upload_baked_rgba_mesh(
    gpu: &mut GfxDevice,
    mesh: &BakedMesh,
    textures: &[BakedTexture],
) -> GpuMesh {
    let mut handles = Vec::with_capacity(textures.len());
    let mut grads = Vec::with_capacity(textures.len());
    let mut vram = 0usize;
    for t in textures {
        let id = upload_rgba_texture(gpu, t.width, t.height, &t.rgba, t.clamp_s, t.clamp_t, true);
        vram += t.rgba.len();
        handles.push(id);
        grads.push(atlas_max_grad(t.width, t.height, t.is_atlas));
    }
    upload_baked_mesh_with_handles(gpu, mesh, handles, &grads, vram)
}

fn upload_pack_textures(
    gpu: &mut GfxDevice,
    keys: &[TexKeyRef],
    pack: &PackV2Reader,
) -> (Vec<TextureId>, Vec<[f32; 2]>, usize) {
    let mut handles = Vec::with_capacity(keys.len());
    let mut grads = Vec::with_capacity(keys.len());
    let mut vram = 0usize;
    for kr in keys {
        match pack.read_texture(&kr.key) {
            Ok(enc) => {
                let g = atlas_max_grad(enc.width, enc.height, kr.is_atlas);
                let (id, bytes) =
                    upload_etc2_texture(gpu, &enc, kr.clamp_s, kr.clamp_t, kr.is_atlas);
                handles.push(id);
                grads.push(g);
                vram += bytes;
            }
            Err(_) => {
                handles.push(TextureId::INVALID);
                grads.push([1.0, 1.0]);
            }
        }
    }
    (handles, grads, vram)
}

fn upload_etc2_texture(
    gpu: &mut GfxDevice,
    enc: &EncodedEtc2Texture,
    clamp_s: bool,
    clamp_t: bool,
    is_atlas: bool,
) -> (TextureId, usize) {
    if gpu.caps().supports_etc2 {
        let max_mips = if is_atlas {
            enc.mip_count.min(4)
        } else {
            enc.mip_count
        };
        let mut mips = Vec::with_capacity(max_mips as usize);
        let mut uploaded_bytes = 0usize;
        for lvl in 0..max_mips {
            if let Some((mw, mh, data)) = enc.mip_slice(lvl) {
                uploaded_bytes += data.len();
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
        (id, uploaded_bytes)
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
    max_grads: &[[f32; 2]],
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
                pack_snorm16(v.spec as f32 / 255.0),
            ],
            uv: v.uv,
            color: v.color,
        });
    }
    let mut draws = Vec::with_capacity(mesh.draws.len());
    let mut any_wrapped = false;
    for d in &mesh.draws {
        let (tex, max_grad) = if d.texture_index == u32::MAX {
            (TextureId::INVALID, [1.0, 1.0])
        } else {
            let ti = d.texture_index as usize;
            (
                textures.get(ti).copied().unwrap_or(TextureId::INVALID),
                max_grads.get(ti).copied().unwrap_or([1.0, 1.0]),
            )
        };
        let is_wrapped = max_grad[0] < 0.99 || max_grad[1] < 0.99;
        any_wrapped |= is_wrapped;
        let bounds_radius = if d.bounds.is_valid() {
            d.bounds.radius()
        } else {
            f32::INFINITY
        };
        draws.push(GpuDraw {
            index_offset: d.index_offset as usize,
            index_count: d.index_count,
            texture: tex,
            tex_sort_key: d.texture_index,
            is_wrapped,
            max_grad,
            alpha_mode: d.alpha_mode as i32,
            diffuse: [1.0; 4],
            specular: d.specular,
            emissive: [0.0; 3],
            unlit: d.unlit,
            bounds: d.bounds,
            bounds_radius,
            vls_mask: d.vls_mask.clone(),
        });
    }
    let rects: Option<Vec<[i16; 4]>> = if any_wrapped {
        Some(mesh.vertices.iter().map(|v| v.uv_rect).collect())
    } else {
        None
    };
    upload_raw_mesh_with_rects(gpu, &verts, rects.as_deref(), &mesh.indices, textures, draws, vram_tex_bytes)
}

fn upload_raw_mesh(
    gpu: &mut GfxDevice,
    verts: &[GpuVertex],
    indices: &[u32],
    textures: Vec<TextureId>,
    draws: Vec<GpuDraw>,
    vram_tex_bytes: usize,
) -> GpuMesh {
    upload_raw_mesh_with_rects(gpu, verts, None, indices, textures, draws, vram_tex_bytes)
}

/// Keep the fixed restart sentinel out of the compact representation. Meshes
/// with wide indices retain their original storage, including in mixed scenes.
fn compact_indices(indices: &[u32]) -> Option<Vec<u16>> {
    if indices.iter().any(|&i| i >= u32::from(u16::MAX)) {
        return None;
    }
    Some(indices.iter().map(|&i| i as u16).collect())
}

fn upload_raw_mesh_with_rects(
    gpu: &mut GfxDevice,
    verts: &[GpuVertex],
    rects: Option<&[[i16; 4]]>,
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
    let rect_vbo = rects.map(|r| {
        gpu.create_buffer(&BufferDesc {
            kind: BufferKind::Vertex,
            usage: BufferUsage::Immutable,
            size: 0,
            data: Some(slice_as_bytes(r)),
            label: "mesh_rect_vbo",
        })
        .expect("create mesh rect vbo")
    });
    let compact = compact_indices(indices);
    let (index_type, index_data) = match compact.as_deref() {
        Some(short) => (IndexType::U16, slice_as_bytes(short)),
        None => (IndexType::U32, slice_as_bytes(indices)),
    };
    let ebo = gpu
        .create_buffer(&BufferDesc {
            kind: BufferKind::Index,
            usage: BufferUsage::Immutable,
            size: 0,
            data: Some(index_data),
            label: "mesh_ibo",
        })
        .expect("create mesh ibo");
    GpuMesh {
        vbo,
        rect_vbo,
        ebo,
        index_type,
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

fn push_v_spec(verts: &mut Vec<GpuVertex>, p: Vec3, n: Vec3, uv: [f32; 2], c: Vec4, spec: f32) {
    verts.push(GpuVertex {
        pos: p,
        normal: [pack_snorm16(n[0]), pack_snorm16(n[1]), pack_snorm16(n[2]), pack_snorm16(spec)],
        uv,
        color: BakedVertex::encode_color(c),
    });
}

/// Procedural unit wheel (axis = X, width in `[-0.5, 0.5]`, radius `1.0`, right-side outer = `+X`).
/// Dark rubber tire + metallic lip + dark barrel + 6 sculpted alloy spokes + brake disc,
/// merged into a single draw call via per-vertex specular in `normal.w`.
fn build_procedural_wheel(gpu: &mut GfxDevice) -> GpuMesh {
    let mut verts = Vec::new();
    let mut indices = Vec::new();
    let segs = 10usize;
    let r_out = 1.0f32;
    let r_rim = 0.68f32;
    let r_inner = 0.60f32;
    let r_hub = 0.22f32;
    let hw = 0.5f32;

    let tire_c = [0.11, 0.11, 0.12, 1.0];
    let sidewall_c = [0.15, 0.15, 0.16, 1.0];
    let rim_c = [0.80, 0.83, 0.87, 1.0];
    let rotor_c = [0.36, 0.38, 0.42, 1.0];

    #[allow(clippy::too_many_arguments)]
    fn add_ring_cyl(
        verts: &mut Vec<GpuVertex>,
        indices: &mut Vec<u32>,
        segs: usize,
        r: f32,
        x0: f32,
        x1: f32,
        col: Vec4,
        spec: f32,
        outward: bool,
    ) {
        let base = verts.len() as u32;
        let sgn = if outward { 1.0 } else { -1.0 };
        for i in 0..=segs {
            let a = (i as f32) * std::f32::consts::TAU / segs as f32;
            let (sa, ca) = a.sin_cos();
            let n = [0.0, ca * sgn, sa * sgn];
            push_v_spec(verts, [x0, ca * r, sa * r], n, [0.5, 0.5], col, spec);
            push_v_spec(verts, [x1, ca * r, sa * r], n, [0.5, 0.5], col, spec);
        }
        for i in 0..segs as u32 {
            let a = base + i * 2;
            indices.extend_from_slice(&[a, a + 1, a + 3, a, a + 3, a + 2]);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn add_annulus(
        verts: &mut Vec<GpuVertex>,
        indices: &mut Vec<u32>,
        segs: usize,
        x: f32,
        r0: f32,
        r1: f32,
        nx: f32,
        col: Vec4,
        spec: f32,
    ) {
        let base = verts.len() as u32;
        for i in 0..=segs {
            let a = (i as f32) * std::f32::consts::TAU / segs as f32;
            let (sa, ca) = a.sin_cos();
            push_v_spec(verts, [x, ca * r0, sa * r0], [nx, 0.0, 0.0], [0.5, 0.5], col, spec);
            push_v_spec(verts, [x, ca * r1, sa * r1], [nx, 0.0, 0.0], [0.5, 0.5], col, spec);
        }
        for i in 0..segs as u32 {
            let a = base + i * 2;
            indices.extend_from_slice(&[a, a + 1, a + 3, a, a + 3, a + 2]);
        }
    }

    // Matte rubber: tire tread and outer sidewall (inner barrel/back omitted on lean LOD wheel).
    add_ring_cyl(&mut verts, &mut indices, segs, r_out, -hw, hw, tire_c, 0.02, true);
    add_annulus(&mut verts, &mut indices, segs, hw, r_rim, r_out, 1.0, sidewall_c, 0.02);

    // Metallic alloy rim lip, brake rotor, center hub cap, and 6 spokes.
    add_annulus(&mut verts, &mut indices, segs, hw + 0.01, r_inner, r_rim, 1.0, rim_c, 0.88);
    add_annulus(&mut verts, &mut indices, segs, 0.05, 0.16, 0.50, 1.0, rotor_c, 0.72);
    add_annulus(&mut verts, &mut indices, segs, hw - 0.02, 0.0, r_hub, 1.0, rim_c, 0.88);
    add_annulus(&mut verts, &mut indices, segs, hw + 0.005, 0.0, 0.11, 1.0, [0.18, 0.19, 0.22, 1.0], 0.40);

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
        push_v_spec(&mut verts, p0, [1.0, 0.0, 0.0], [0.5, 0.5], rim_c, 0.88);
        push_v_spec(&mut verts, p1, [1.0, 0.0, 0.0], [0.5, 0.5], rim_c, 0.88);
        push_v_spec(&mut verts, p2, [1.0, 0.0, 0.0], [0.5, 0.5], rim_c, 0.88);
        push_v_spec(&mut verts, p3, [1.0, 0.0, 0.0], [0.5, 0.5], rim_c, 0.88);
        indices.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    }

    let draws = vec![GpuDraw {
        index_offset: 0,
        index_count: indices.len() as u32,
        texture: TextureId::INVALID,
        tex_sort_key: u32::MAX,
        is_wrapped: false,
        max_grad: [1.0, 1.0],
        alpha_mode: 0,
        diffuse: [1.0; 4],
        specular: [0.95, 0.97, 1.0],
        emissive: [0.0; 3],
        unlit: false,
        bounds: Aabb::EMPTY,
        bounds_radius: f32::INFINITY,
        vls_mask: Vec::new(),
    }];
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

fn build_turntable(gpu: &mut GfxDevice) -> GpuMesh {
    let mut verts = Vec::new();
    let mut indices = Vec::new();
    let segs = 72usize;
    #[allow(clippy::too_many_arguments)]
    fn add_ring(
        verts: &mut Vec<GpuVertex>,
        indices: &mut Vec<u32>,
        segs: usize,
        y0: f32,
        y1: f32,
        r0: f32,
        r1: f32,
        c0: Vec4,
        c1: Vec4,
        spec: f32,
    ) {
        let base = verts.len() as u32;
        let dr = r1 - r0;
        let dy = y1 - y0;
        let len = (dr * dr + dy * dy).sqrt().max(1e-5);
        // Outward-and-upward normal for a ring going from (r0, y0) to (r1, y1).
        let nr = -dy / len;
        let ny = dr / len;
        for i in 0..=segs {
            let a = (i as f32) * std::f32::consts::TAU / segs as f32;
            let (sa, ca) = a.sin_cos();
            let n = [ca * nr, ny, sa * nr];
            push_v_spec(verts, [ca * r0, y0, sa * r0], n, [0.0, 0.0], c0, spec);
            push_v_spec(verts, [ca * r1, y1, sa * r1], n, [1.0, 0.0], c1, spec);
        }
        for i in 0..segs as u32 {
            let a = base + i * 2;
            indices.extend_from_slice(&[a, a + 1, a + 3, a, a + 3, a + 2]);
        }
    }

    // Neutral charcoal photography studio floor with subtle brushed-titanium floor seam
    // (matches PS2 GT4 showroom cyclorama without harsh sci-fi neon rings).
    add_ring(&mut verts, &mut indices, segs, 0.002, 0.002, 2.86, 2.91, [0.46, 0.47, 0.49, 1.0], [0.34, 0.35, 0.37, 1.0], 0.72);
    add_ring(&mut verts, &mut indices, segs, 0.002, -0.004, 2.91, 2.99, [0.08, 0.082, 0.088, 1.0], [0.065, 0.068, 0.074, 1.0], 0.18);
    add_ring(&mut verts, &mut indices, segs, 0.002, -0.016, 3.12, 3.24, [0.18, 0.185, 0.195, 1.0], [0.13, 0.135, 0.142, 1.0], 0.45);
    add_ring(&mut verts, &mut indices, segs, -0.016, -0.060, 3.24, 3.38, [0.12, 0.124, 0.132, 1.0], [0.09, 0.093, 0.099, 1.0], 0.25);
    add_ring(&mut verts, &mut indices, segs, -0.060, -0.060, 3.38, 6.40, [0.095, 0.098, 0.105, 1.0], [0.070, 0.072, 0.078, 1.0], 0.06);
    add_ring(&mut verts, &mut indices, segs, -0.060, -0.060, 6.40, 36.0, [0.070, 0.072, 0.078, 1.0], [0.048, 0.050, 0.055, 1.0], 0.0);
    let lit_count = indices.len() as u32;

    // Subtle satin-silver inlay band (neutral studio tone, zero cyan glow).
    let led_offset = indices.len();
    add_ring(&mut verts, &mut indices, segs, 0.002, 0.003, 2.99, 3.04, [0.18, 0.185, 0.195, 1.0], [0.34, 0.35, 0.37, 1.0], 0.0);
    add_ring(&mut verts, &mut indices, segs, 0.003, 0.003, 3.04, 3.12, [0.38, 0.39, 0.41, 1.0], [0.22, 0.225, 0.24, 1.0], 0.0);
    let led_count = (indices.len() - led_offset) as u32;

    // Translucent smoked-charcoal satin studio deck (soft subtle reflection, never glassy-blue).
    let glass_offset = indices.len();
    add_ring(&mut verts, &mut indices, segs, 0.0, 0.0, 0.0, 1.55, [0.12, 0.124, 0.132, 0.68], [0.105, 0.108, 0.115, 0.78], 0.45);
    add_ring(&mut verts, &mut indices, segs, 0.0, 0.0, 1.55, 2.86, [0.105, 0.108, 0.115, 0.78], [0.088, 0.091, 0.098, 0.94], 0.38);
    let glass_count = (indices.len() - glass_offset) as u32;

    let draws = vec![
        GpuDraw {
            index_offset: 0,
            index_count: lit_count,
            texture: TextureId::INVALID,
            tex_sort_key: u32::MAX,
            is_wrapped: false,
            max_grad: [1.0, 1.0],
            alpha_mode: 0,
            diffuse: [1.0; 4],
            specular: [0.46, 0.47, 0.50],
            emissive: [0.0; 3],
            unlit: false,
            bounds: Aabb::EMPTY,
            bounds_radius: f32::INFINITY,
            vls_mask: Vec::new(),
        },
        GpuDraw {
            index_offset: led_offset,
            index_count: led_count,
            texture: TextureId::INVALID,
            tex_sort_key: u32::MAX,
            is_wrapped: false,
            max_grad: [1.0, 1.0],
            alpha_mode: 0,
            diffuse: [1.0; 4],
            specular: [0.0; 3],
            emissive: [0.04, 0.042, 0.048],
            unlit: true,
            bounds: Aabb::EMPTY,
            bounds_radius: f32::INFINITY,
            vls_mask: Vec::new(),
        },
        GpuDraw {
            index_offset: glass_offset,
            index_count: glass_count,
            texture: TextureId::INVALID,
            tex_sort_key: u32::MAX,
            is_wrapped: false,
            max_grad: [1.0, 1.0],
            alpha_mode: 2,
            diffuse: [1.0; 4],
            specular: [0.48, 0.50, 0.54],
            emissive: [0.0; 3],
            unlit: false,
            bounds: Aabb::EMPTY,
            bounds_radius: f32::INFINITY,
            vls_mask: Vec::new(),
        },
    ];
    upload_raw_mesh(gpu, &verts, &indices, Vec::new(), draws, 0)
}

/// Synthesize a pre-baked `128×64` high-contrast automotive clearcoat reflection texture
/// parameterized by the shader's zero-trig diamond-angle equirectangular coordinates.
/// Modes: `0 = Clear Day`, `1 = Golden Dusk`, `2 = Night City Neon`, `3 = Wet Overcast`,
/// `4 = Studio`, `5 = Alpine Snow`, `6 = Tunnel Sodium-Vapor`.
fn upload_env_map_texture(gpu: &mut GfxDevice, mode: usize) -> TextureId {
    const W: usize = 128;
    const H: usize = 64;
    let mut rgba = vec![0u8; W * H * 4];
    let smooth = |e0: f32, e1: f32, x: f32| -> f32 {
        let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    };
    let lerp3 = |a: [f32; 3], b: [f32; 3], t: f32| -> [f32; 3] {
        [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
    };

    for y in 0..H {
        let v = (y as f32 + 0.5) / H as f32;
        let ry = ((0.5 - v) / 0.48).clamp(-1.0, 1.0);
        let horiz_r = (1.0 - ry * ry).max(0.0).sqrt();
        for x in 0..W {
            let u = (x as f32 + 0.5) / W as f32;
            let ang = (u - 0.25) * std::f32::consts::TAU;
            let rx = ang.sin() * horiz_r;
            let rz = ang.cos() * horiz_r;

            let col: [f32; 3] = match mode {
                0 => {
                    // Crisp daylight: deep azure sky, sunlit cloud bands, blazing sun & dark tarmac split.
                    let sky_t = smooth(0.0, 0.78, ry);
                    let sky = lerp3([0.92, 0.96, 1.00], [0.14, 0.44, 0.92], sky_t);
                    let c_wave = (ang * 3.0 + 0.4).sin() * 0.5 + (ang * 7.0 - 1.1).cos() * 0.35;
                    let cloud = smooth(0.08, 0.36, ry) * (1.0 - smooth(0.42, 0.76, ry)) * smooth(-0.1, 0.65, c_wave);
                    let sky_c = lerp3(sky, [1.0, 0.99, 0.97], cloud * 0.62);
                    let tree_h = 0.035 + 0.035 * ((ang * 5.0).sin() * 0.6 + (ang * 13.0).cos() * 0.4);
                    let gnd = lerp3([0.10, 0.11, 0.14], [0.19, 0.20, 0.23], smooth(-0.7, 0.0, ry));
                    let split = smooth(tree_h - 0.04, tree_h + 0.04, ry);
                    let mut c = lerp3(gnd, sky_c, split);
                    // Crisp horizon sheen line right above the dark road/treeline split.
                    let hband = 1.0 - smooth(0.0, 0.11, (ry - 0.05).abs());
                    c[0] += 0.32 * hband * hband;
                    c[1] += 0.34 * hband * hband;
                    c[2] += 0.36 * hband * hband;
                    // Sun reflection glint.
                    let sd = (rx * -0.48 + ry * 0.68 + rz * -0.55).max(0.0);
                    let sun = sd.powi(18) * 1.35 + sd.powi(4) * 0.18;
                    [c[0] + sun * 1.0, c[1] + sun * 0.95, c[2] + sun * 0.82]
                }
                1 => {
                    // Golden sunset: indigo zenith, molten amber-gold horizon, deep silhouetted tarmac.
                    let sky_t = smooth(0.0, 0.72, ry);
                    let mid = lerp3([1.00, 0.62, 0.26], [0.58, 0.26, 0.36], smooth(0.02, 0.30, ry));
                    let sky = lerp3(mid, [0.10, 0.14, 0.36], sky_t);
                    let gnd = lerp3([0.08, 0.06, 0.08], [0.18, 0.12, 0.11], smooth(-0.7, 0.0, ry));
                    let c = lerp3(gnd, sky, smooth(-0.02, 0.05, ry));
                    let glow = 1.0 - smooth(0.0, 0.16, (ry - 0.06).abs());
                    let sd = (rx * 0.55 + ry * 0.28 + rz * 0.78).max(0.0);
                    let sun = sd.powi(12) * 1.4 + glow * glow * 0.45;
                    [c[0] + sun * 1.0, c[1] + sun * 0.66, c[2] + sun * 0.28]
                }
                2 => {
                    // Night city: velvet indigo sky + vibrant passing neon & sodium streetlamp streaks.
                    let sky = lerp3([0.16, 0.18, 0.30], [0.03, 0.05, 0.12], smooth(0.0, 0.70, ry));
                    let gnd = lerp3([0.04, 0.045, 0.07], [0.10, 0.09, 0.12], smooth(-0.6, 0.0, ry));
                    let mut c = lerp3(gnd, sky, smooth(-0.04, 0.04, ry));
                    let horiz = 1.0 - smooth(0.0, 0.14, (ry - 0.04).abs());
                    c[0] += 0.34 * horiz * horiz;
                    c[1] += 0.22 * horiz * horiz;
                    c[2] += 0.14 * horiz * horiz;
                    // Distinct vivid city neon panels & overhead streetlamp bars.
                    let lamps: [(f32, f32, f32, f32, [f32; 3]); 8] = [
                        (0.06, 0.26, 0.045, 0.09, [1.00, 0.76, 0.30]),
                        (0.18, 0.18, 0.055, 0.11, [0.22, 0.90, 1.00]),
                        (0.31, 0.34, 0.040, 0.08, [1.00, 0.94, 0.84]),
                        (0.44, 0.20, 0.050, 0.10, [1.00, 0.28, 0.48]),
                        (0.57, 0.28, 0.045, 0.09, [1.00, 0.78, 0.32]),
                        (0.70, 0.17, 0.055, 0.11, [0.30, 0.88, 1.00]),
                        (0.83, 0.36, 0.042, 0.08, [1.00, 0.96, 0.88]),
                        (0.94, 0.21, 0.045, 0.09, [1.00, 0.56, 0.20]),
                    ];
                    for (lu, ly, rw, rh, lcol) in lamps {
                        let mut du = (u - lu).abs();
                        if du > 0.5 {
                            du = 1.0 - du;
                        }
                        let mask = (1.0 - smooth(rw * 0.4, rw, du)) * (1.0 - smooth(rh * 0.4, rh, (ry - ly).abs()));
                        c[0] += lcol[0] * mask * 1.15;
                        c[1] += lcol[1] * mask * 1.15;
                        c[2] += lcol[2] * mask * 1.15;
                    }
                    // Overhead highway lamp row.
                    let top_bar = (1.0 - smooth(0.0, 0.12, (ry - 0.68).abs()))
                        * ((ang * 4.0).sin().max(0.0)).powi(6);
                    [c[0] + top_bar * 0.95, c[1] + top_bar * 0.88, c[2] + top_bar * 0.76]
                }
                3 => {
                    // Wet overcast: luminous silver-white cloud deck & dark reflective wet asphalt.
                    let wave = (ang * 3.0).cos() * 0.5 + (ang * 5.0 + 0.8).sin() * 0.5;
                    let sky = lerp3([0.92, 0.95, 0.98], [0.58, 0.64, 0.72], smooth(0.0, 0.82, ry));
                    let bright = smooth(0.12, 0.55, ry) * smooth(0.0, 0.8, wave) * 0.22;
                    let gnd = lerp3([0.10, 0.11, 0.13], [0.22, 0.24, 0.27], smooth(-0.7, 0.0, ry));
                    let c = lerp3(gnd, [sky[0] + bright, sky[1] + bright, sky[2] + bright], smooth(-0.02, 0.05, ry));
                    let h = 1.0 - smooth(0.0, 0.14, (ry - 0.04).abs());
                    [c[0] + h * 0.24, c[1] + h * 0.26, c[2] + h * 0.29]
                }
                4 => {
                    // Authentic GT4 neutral photography studio: matte charcoal cyclorama + soft
                    // neutral-white overhead softboxes and clean silver horizon strip (no cyan LED).
                    let dome = lerp3([0.14, 0.145, 0.155], [0.24, 0.245, 0.26], smooth(-0.15, 0.55, ry));
                    let floor = [0.075, 0.078, 0.084];
                    let mut c = lerp3(floor, dome, smooth(-0.10, 0.08, ry));
                    let sb1 = (1.0 - smooth(0.06, 0.14, (ry - 0.62).abs()))
                        * (1.0 - smooth(0.12, 0.22, (u - 0.26).abs()));
                    let sb2 = (1.0 - smooth(0.05, 0.12, (ry - 0.44).abs()))
                        * (1.0 - smooth(0.10, 0.18, (u - 0.74).abs()));
                    let sb3 = (1.0 - smooth(0.04, 0.11, (ry - 0.26).abs()))
                        * (1.0 - smooth(0.07, 0.13, (u - 0.48).abs()));
                    let soft = (sb1 * 0.92 + sb2 * 0.78 + sb3 * 0.62).min(1.05);
                    let rim_w = (1.0 - smooth(0.0, 0.09, (ry - 0.08).abs())) * 0.34;
                    c[0] += soft * 0.96 + rim_w * 0.88;
                    c[1] += soft * 0.97 + rim_w * 0.90;
                    c[2] += soft * 0.99 + rim_w * 0.92;
                    c
                }
                5 => {
                    // Alpine Snow: glacier-cobalt zenith, jagged alpine peaks, gleaming snowpack bounce.
                    let sky = lerp3([0.84, 0.92, 1.00], [0.16, 0.42, 0.86], smooth(0.02, 0.76, ry));
                    let peaks = 0.05 + 0.06 * ((ang * 4.0).sin().abs() * 0.6 + (ang * 11.0).cos().abs() * 0.4);
                    let snow_gnd = lerp3([0.52, 0.60, 0.72], [0.88, 0.93, 0.99], smooth(-0.65, 0.02, ry));
                    let mut c = lerp3(snow_gnd, sky, smooth(peaks - 0.03, peaks + 0.03, ry));
                    let h = 1.0 - smooth(0.0, 0.10, (ry - peaks).abs());
                    c[0] += 0.28 * h * h;
                    c[1] += 0.32 * h * h;
                    c[2] += 0.36 * h * h;
                    let sd = (rx * -0.45 + ry * 0.62 + rz * -0.60).max(0.0);
                    let sun = sd.powi(16) * 1.30;
                    [c[0] + sun * 0.98, c[1] + sun * 0.98, c[2] + sun * 1.00]
                }
                _ => {
                    // Tunnel Sodium-Vapor: vaulted dark concrete ceiling with periodic glowing
                    // overhead amber/white strip lamps streaking across hood & glass.
                    let vault = lerp3([0.08, 0.07, 0.06], [0.03, 0.03, 0.04], smooth(0.0, 0.85, ry));
                    let tarmac = lerp3([0.04, 0.035, 0.03], [0.11, 0.09, 0.07], smooth(-0.7, 0.0, ry));
                    let mut c = lerp3(tarmac, vault, smooth(-0.04, 0.06, ry));
                    let wall_strip = (1.0 - smooth(0.0, 0.09, (ry - 0.12).abs())) * 0.45;
                    let overhead = (1.0 - smooth(0.0, 0.14, (ry - 0.68).abs()))
                        * ((ang * 6.0).sin().max(0.0)).powi(4);
                    let side_lamps = (1.0 - smooth(0.0, 0.12, (ry - 0.36).abs()))
                        * ((ang * 8.0 + 1.2).cos().max(0.0)).powi(6);
                    c[0] += wall_strip * 0.95 + overhead * 1.35 + side_lamps * 1.10;
                    c[1] += wall_strip * 0.68 + overhead * 0.96 + side_lamps * 0.78;
                    c[2] += wall_strip * 0.36 + overhead * 0.56 + side_lamps * 0.42;
                    c
                }
            };
            let idx = (y * W + x) * 4;
            rgba[idx] = (col[0].clamp(0.0, 1.0) * 255.0).round() as u8;
            rgba[idx + 1] = (col[1].clamp(0.0, 1.0) * 255.0).round() as u8;
            rgba[idx + 2] = (col[2].clamp(0.0, 1.0) * 255.0).round() as u8;
            rgba[idx + 3] = 255;
        }
    }
    upload_rgba_texture(gpu, W as u32, H as u32, &rgba, false, true, false)
}

#[cfg(test)]
mod visibility_tests {
    use super::*;

    fn draw(alpha_mode: i32, vls_mask: Vec<u64>) -> GpuDraw {
        GpuDraw {
            index_offset: 0,
            index_count: 6,
            texture: TextureId::INVALID,
            tex_sort_key: 0,
            is_wrapped: false,
            max_grad: [0.0; 2],
            alpha_mode,
            diffuse: [1.0; 4],
            specular: [0.0; 3],
            emissive: [0.0; 3],
            unlit: false,
            bounds: Aabb::EMPTY,
            bounds_radius: 0.0,
            vls_mask,
        }
    }

    #[test]
    fn compact_indices_preserve_order_and_reject_restart_or_overflow() {
        assert_eq!(compact_indices(&[65_534, 7, 42, 7]), Some(vec![65_534, 7, 42, 7]));
        assert!(compact_indices(&[0, 65_535]).is_none());
        assert!(compact_indices(&[65_536, 2, 1]).is_none());
    }

    #[test]
    fn cache_tracks_pass_and_both_visibility_words() {
        let draws = [
            draw(0, vec![]),
            draw(0, vec![2]),
            draw(1, vec![0, 4]),
            draw(2, vec![1]),
        ];
        let mut list = CourseDrawList::default();
        list.select(&draws, Some((66, 1)), 1);
        assert_eq!(list.indices, [0, 1, 2]);
        list.select(&draws, Some((1, 66)), 1);
        assert_eq!(list.indices, [0, 1, 2]);
        list.select(&draws, Some((1, 66)), 3);
        assert_eq!(list.indices, [0, 1]);
        list.select(&draws, Some((1, 66)), 2);
        assert!(list.indices.is_empty());
        assert_eq!((list.culled, list.culled_tris), (1, 2));
        list.select(&draws, Some((0, 0)), 2);
        assert_eq!(list.indices, [3]);
        list.select(&draws, Some((0, 0)), 1);
        assert_eq!(list.indices, [0]);
        assert_eq!((list.culled, list.culled_tris), (2, 4));
        list.select(&draws, None, 1);
        assert_eq!(list.indices, [0, 1, 2]);
        assert_eq!((list.culled, list.culled_tris), (0, 0));
    }
}
