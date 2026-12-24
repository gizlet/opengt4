//! `MDLS` (ModelSet2) geometry + PS2 `VIF` packet unpacker, plus `CAR4` and
//! course (`crs/*`) container loaders.

use std::collections::HashSet;

use crate::math::{cross, normalize, sub, Aabb, Mat4, Vec2, Vec3, Vec4};
use crate::rep4::Rep4Bank;
use crate::runway::{Runway, TrackCondition};
use crate::tex1::{self, TextureSet};
use crate::{Error, Result};

const MDLS_MAGIC: &[u8; 4] = b"MDLS";
const CAR4_MAGIC: &[u8; 4] = b"CAR4";
const PAT0_MAGIC: &[u8; 4] = b"Pat0";
const RNW4_MAGIC: &[u8; 4] = b"RNW4";
const VLS0_MAGIC: &[u8; 4] = b"Vls0";
const ENV0_MAGIC: &[u8; 4] = b"Env0";

#[derive(Debug, Clone, Copy)]
pub struct Vertex {
    pub pos: Vec3,
    pub normal: Vec3,
    pub uv: Vec2,
    pub color: Vec4,
}

#[derive(Debug, Clone, Copy)]
pub struct Material {
    pub ambient: Vec4,
    pub diffuse: Vec4,
    pub specular: Vec4,
    pub emissive: Vec4,
}

impl Default for Material {
    fn default() -> Self {
        Self {
            ambient: [1.0; 4],
            diffuse: [1.0; 4],
            specular: [0.25, 0.25, 0.25, 1.0],
            emissive: [0.0; 4],
        }
    }
}

#[derive(Debug, Clone)]
pub struct SubMesh {
    pub vertices: Vec<Vertex>,
    pub indices: Vec<u32>,
    /// 1-based texture index into the active [`TextureSet`] (`0` = untextured).
    pub tex_id: u8,
    pub material_id: u8,
    pub texset_id: usize,
    pub has_normals: bool,
    pub has_uvs: bool,
    pub has_vertex_color: bool,
    pub shape_format: u16,
}

#[derive(Debug, Clone)]
pub struct Shape {
    /// Original 0-based slot index in the parent `MDLS` shape pointer table.
    pub source_index: usize,
    pub format: u16,
    pub pos_scale: f32,
    /// Set by `parse_car_asset` when the `model[0]` VM drew this shape with alpha blending enabled
    /// (`0x1B`, e.g. cabin glass, light lenses, badges, and decal overlays).
    pub vm_blend: bool,
    pub packets: Vec<SubMesh>,
    pub bounds: Aabb,
}

#[derive(Debug, Clone, Copy)]
pub struct DrawCall {
    pub shape_index: usize,
    pub texset_index: usize,
}

#[derive(Debug, Clone)]
pub struct ModelNode {
    pub sphere: [f32; 4], // (radius, x, y, z)
    pub draws: Vec<DrawCall>,
}

#[derive(Debug, Clone)]
pub struct ModelSet {
    pub models: Vec<ModelNode>,
    pub shapes: Vec<Shape>,
    pub materials: Vec<Material>,
    pub texture_sets: Vec<TextureSet>,
    pub bounds: Aabb,
}

#[derive(Debug, Clone)]
pub struct SceneMesh {
    pub name: String,
    pub model_sets: Vec<ModelSet>,
    pub bounds: Aabb,
    pub is_course: bool,
    pub include_aux_passes: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct WheelPlacement {
    pub front_z: f32,
    pub rear_z: f32,
    pub half_track: f32,
    pub radius_front: f32,
    pub radius_rear: f32,
    pub width_front: f32,
    pub width_rear: f32,
}

impl Default for WheelPlacement {
    fn default() -> Self {
        Self {
            front_z: -1.18,
            rear_z: 1.38,
            half_track: 0.76,
            radius_front: 0.315,
            radius_rear: 0.315,
            width_front: 0.22,
            width_rear: 0.24,
        }
    }
}

impl WheelPlacement {
    /// Override heuristic wheel estimates with exact factory axle, track, and tire dimensions
    /// from `SpecDB` (`CHASSIS.dbt` + `FRONTTIRE`/`REARTIRE` → `TIRESIZE.dbt`).
    ///
    /// GT4 `CAR4` car bodies are authored with `(0, 0, 0)` at the wheelbase midpoint, so
    /// `±wheelbase_mm / 2000` aligns directly with every vehicle's front and rear wheel arches
    /// (including Kei cars, hatchbacks, wagons, and vintage vehicles whose closed wheelwells
    /// or wide side mirrors mislead vertex-gap heuristics).
    pub fn refine_from_specdb(&mut self, rec: &crate::specdb::CarSpecRecord, bounds: Aabb) {
        if (1200..=4500).contains(&rec.wheelbase_mm) {
            let half_wb = rec.wheelbase_mm as f32 * 0.0005;
            if !bounds.is_valid()
                || (-half_wb >= bounds.min[2] - 0.35 && half_wb <= bounds.max[2] + 0.35)
            {
                self.front_z = -half_wb;
                self.rear_z = half_wb;
            }
        }
        if (360..=1350).contains(&rec.front_tire_diam_mm) {
            self.radius_front = (rec.front_tire_diam_mm as f32 * 0.0005).clamp(0.18, 0.68);
        }
        if (360..=1350).contains(&rec.rear_tire_diam_mm) {
            self.radius_rear = (rec.rear_tire_diam_mm as f32 * 0.0005).clamp(0.18, 0.68);
        }
        if (40..=450).contains(&rec.front_tire_width_mm) {
            self.width_front = (rec.front_tire_width_mm as f32 * 0.001).clamp(0.045, 0.42);
        }
        if (40..=450).contains(&rec.rear_tire_width_mm) {
            self.width_rear = (rec.rear_tire_width_mm as f32 * 0.001).clamp(0.045, 0.44);
        }
        if (900..=2600).contains(&rec.front_width_mm) {
            let rw = if (900..=2600).contains(&rec.rear_width_mm) {
                rec.rear_width_mm as f32
            } else {
                rec.front_width_mm as f32
            };
            let outer_half = 0.5 * (rec.front_width_mm as f32 + rw) * 0.0005;
            let avg_w = 0.5 * (self.width_front + self.width_rear);
            self.half_track = (outer_half - avg_w * 0.50).clamp(0.45, 1.15);
        }
    }
}

/// Complete decoded vehicle asset from a `CAR4` file (body, optional wheel meshes,
/// factory paint variation count, and detected wheel hub layout).
#[derive(Debug, Clone)]
pub struct CarAsset {
    pub name: String,
    pub body: ModelSet,
    /// Optional brake rotor shape extracted from `body.shapes[0..4]`.
    pub brake_disc: Option<Shape>,
    /// Optional front/rear tire/wheel `MDLS` embedded in `CAR4`.
    pub wheel_front: Option<ModelSet>,
    pub wheel_rear: Option<ModelSet>,
    /// Indices inside `body.shapes` to exclude from the static body render
    /// (origin-centered brake discs, optional aftermarket wing stays).
    pub skip_body_shapes: Vec<usize>,
    pub wheels: WheelPlacement,
    pub bounds: Aabb,
    pub paint_count: usize,
    pub paint_index: usize,
    /// Representative RGBA tint sampled from `Pat0` or defaults.
    pub paint_preview_rgb: [f32; 3],
}

/// Parsed `Env0` lighting and fog parameters from a course container (slot 32).
#[derive(Debug, Clone, Copy)]
pub struct CourseEnv {
    pub sun_dir: Vec3,
    pub fog_color: Vec3,
    pub sky_horizon: Vec3,
    pub ambient: Vec3,
    pub sun_diffuse: Vec3,
    pub far_clip: f32,
}

/// One potentially-visible-set (PVS) sample node in a `Vls0` chunk.
#[derive(Debug, Clone)]
pub struct VlsNode {
    pub x: f32,
    pub z: f32,
    /// Indices into the primary world `ModelSet::models` array.
    pub models: Vec<u16>,
}

/// Precomputed visibility list (`Vls0`, course slot 2) paired with the primary world `MDLS`.
#[derive(Debug, Clone)]
pub struct Vls0 {
    pub nodes: Vec<VlsNode>,
}

impl Vls0 {
    /// Parse a `Vls0` chunk starting at `data[0]`.
    pub fn parse(data: &[u8]) -> Option<Self> {
        if data.len() < 0x38 || &data[0..4] != VLS0_MAGIC {
            return None;
        }
        let chunk_size = r_u32(data, 0x14) as usize;
        let bound = if chunk_size >= 0x38 {
            chunk_size.min(data.len())
        } else {
            data.len()
        };
        let node_count = r_u32(data, 0x30) as usize;
        let nodes_off = r_u32(data, 0x34) as usize;
        if node_count == 0
            || node_count > 16384
            || nodes_off < 0x38
            || nodes_off.checked_add(node_count.checked_mul(16)?)? > bound
        {
            return None;
        }
        let mut nodes = Vec::with_capacity(node_count);
        for i in 0..node_count {
            let o = nodes_off + i * 16;
            let list_off = r_u32(data, o) as usize;
            let x = r_f32(data, o + 4);
            let z = r_f32(data, o + 12);
            if !x.is_finite() || !z.is_finite() || list_off < 0x38 || list_off + 2 > bound {
                continue;
            }
            let cnt = r_u16(data, list_off) as usize;
            if list_off + 2 + cnt * 2 > bound {
                continue;
            }
            let mut models = Vec::with_capacity(cnt);
            for k in 0..cnt {
                models.push(r_u16(data, list_off + 2 + k * 2));
            }
            nodes.push(VlsNode { x, z, models });
        }
        if nodes.is_empty() {
            None
        } else {
            Some(Self { nodes })
        }
    }

    /// Return the indices of up to two nearest PVS nodes to `(x, z)` within `max_dist`,
    /// or `None` if the camera is outside the PVS coverage corridor.
    pub fn nearest_pair(&self, x: f32, z: f32, max_dist: f32) -> Option<(usize, usize)> {
        if self.nodes.is_empty() {
            return None;
        }
        let mut best0 = (usize::MAX, f32::INFINITY);
        let mut best1 = (usize::MAX, f32::INFINITY);
        for (i, n) in self.nodes.iter().enumerate() {
            let dx = n.x - x;
            let dz = n.z - z;
            let d2 = dx * dx + dz * dz;
            if d2 < best0.1 {
                best1 = best0;
                best0 = (i, d2);
            } else if d2 < best1.1 {
                best1 = (i, d2);
            }
        }
        if best0.0 == usize::MAX || best0.1 > max_dist * max_dist {
            return None;
        }
        let second = if best1.0 != usize::MAX && best1.1 <= max_dist * max_dist {
            best1.0
        } else {
            best0.0
        };
        Some((best0.0, second))
    }

    /// Build a per-`source_index` bitmask (one bit per `VlsNode`) indicating which PVS nodes
    /// can see each shape. An empty `Vec<u64>` means "always visible" (shape was not mapped by
    /// any `ModelNode` draw list, so fall back to frustum culling only).
    pub fn build_shape_masks(&self, ms: &ModelSet) -> Vec<Vec<u64>> {
        let max_si = ms
            .shapes
            .iter()
            .map(|s| s.source_index + 1)
            .max()
            .unwrap_or(0);
        let words = self.nodes.len().div_ceil(64);
        let mut mapped = vec![false; max_si];
        for m in &ms.models {
            for d in &m.draws {
                if d.shape_index < max_si {
                    mapped[d.shape_index] = true;
                }
            }
        }
        let mut masks: Vec<Vec<u64>> = mapped
            .iter()
            .map(|&is_m| if is_m { vec![0u64; words] } else { Vec::new() })
            .collect();
        for (ni, node) in self.nodes.iter().enumerate() {
            let w = ni / 64;
            let bit = 1u64 << (ni % 64);
            for &mi in &node.models {
                if let Some(m) = ms.models.get(mi as usize) {
                    for d in &m.draws {
                        if let Some(mask) = masks.get_mut(d.shape_index) {
                            if !mask.is_empty() {
                                mask[w] |= bit;
                            }
                        }
                    }
                }
            }
        }
        masks
    }
}

/// Parse an `Env0` lighting/fog chunk starting at `data[0]`, returning `None` if fields fail
/// sanity bounds.
pub fn parse_env0(data: &[u8]) -> Option<CourseEnv> {
    if data.len() < 0x100 || &data[0..4] != ENV0_MAGIC {
        return None;
    }
    let finite_rgb = |off: usize, hi: f32| -> Option<Vec3> {
        let c = [r_f32(data, off), r_f32(data, off + 4), r_f32(data, off + 8)];
        if c.iter().all(|v| v.is_finite() && *v >= -0.05 && *v <= hi) {
            Some([c[0].max(0.0), c[1].max(0.0), c[2].max(0.0)])
        } else {
            None
        }
    };
    let far_clip = r_f32(data, 0x20);
    let far_clip = if far_clip.is_finite() && (200.0..=50_000.0).contains(&far_clip) {
        far_clip
    } else {
        4000.0
    };
    let fog_color = finite_rgb(0x60, 1.5)?;
    let sky_horizon = finite_rgb(0x80, 1.5)?;
    let raw_sun = [r_f32(data, 0xD0), r_f32(data, 0xD4), r_f32(data, 0xD8)];
    let sun_len = (raw_sun[0] * raw_sun[0] + raw_sun[1] * raw_sun[1] + raw_sun[2] * raw_sun[2]).sqrt();
    if !sun_len.is_finite() || sun_len > 1.5 {
        return None;
    }
    // Night/tunnel circuits store an all-zero sun vector; keep it zero so the renderer selects
    // night lighting and sky palette instead of discarding the entire Env0 chunk.
    let sun_dir = if sun_len >= 0.1 {
        let d = [raw_sun[0] / sun_len, raw_sun[1] / sun_len, raw_sun[2] / sun_len];
        if d[1] < -0.25 {
            [0.0, 0.0, 0.0]
        } else {
            [d[0], d[1].max(0.0), d[2]]
        }
    } else {
        [0.0, 0.0, 0.0]
    };
    let ambient = finite_rgb(0xE0, 1.5).unwrap_or([0.32, 0.32, 0.32]);
    let sun_diffuse = finite_rgb(0xF0, 1.5).unwrap_or([1.0, 0.98, 0.95]);
    Some(CourseEnv {
        sun_dir,
        fog_color,
        sky_horizon,
        ambient,
        sun_diffuse,
        far_clip,
    })
}

/// Extract the raw `RNW4` slice embedded in a course container (slot 55, or fallback scan 32..64).
pub fn extract_course_rnw4_bytes(data: &[u8]) -> Option<&[u8]> {
    if data.len() < 0x100 {
        return None;
    }
    let try_slot = |slot: usize| -> Option<usize> {
        let off = r_u32(data, slot * 4) as usize;
        if off >= 0x100 && off + 0xA0 <= data.len() && &data[off..off + 4] == RNW4_MAGIC {
            Some(off)
        } else {
            None
        }
    };
    let start = try_slot(55).or_else(|| (32..64).find_map(try_slot))?;
    // Bound by the smallest subsequent header slot offset (if any) to avoid trailing padding.
    let mut end = data.len();
    for i in 0..64 {
        let off = r_u32(data, i * 4) as usize;
        if off > start && off < end {
            end = off;
        }
    }
    Some(&data[start..end])
}

/// Complete decoded course asset (primary world `MDLS`, optional extra/horizon
/// `MDLS` slots, `Env0` lighting/fog, `Vls0` PVS, and `RNW4` collision/spline/grid runway).
#[derive(Debug, Clone)]
pub struct CourseAsset {
    pub name: String,
    pub world_sets: Vec<ModelSet>,
    pub sky_sets: Vec<ModelSet>,
    pub horizon_sets: Vec<ModelSet>,
    pub env: Option<CourseEnv>,
    pub vls: Option<Vls0>,
    pub runway: Runway,
    pub rep4: Option<Rep4Bank>,
    pub bounds: Aabb,
}

impl SceneMesh {
    pub fn total_triangles(&self) -> usize {
        self.model_sets
            .iter()
            .flat_map(|ms| ms.shapes.iter())
            .flat_map(|s| s.packets.iter())
            .map(|p| p.indices.len() / 3)
            .sum()
    }

    pub fn total_vertices(&self) -> usize {
        self.model_sets
            .iter()
            .flat_map(|ms| ms.shapes.iter())
            .flat_map(|s| s.packets.iter())
            .map(|p| p.vertices.len())
            .sum()
    }

    pub fn total_textures(&self) -> usize {
        self.model_sets
            .iter()
            .flat_map(|ms| ms.texture_sets.iter())
            .map(|ts| ts.textures.len())
            .sum()
    }
}

#[inline]
fn r_u16(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes(b[o..o + 2].try_into().unwrap())
}
#[inline]
fn r_i16(b: &[u8], o: usize) -> i16 {
    i16::from_le_bytes(b[o..o + 2].try_into().unwrap())
}
#[inline]
fn r_u32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
#[inline]
fn r_f32(b: &[u8], o: usize) -> f32 {
    f32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}

/// Apply `Pat0` factory paint variation `paint_index` onto a mutable `MDLS` buffer.
/// Returns `(total_variations, applied_index)`.
pub fn apply_pat0(mdls_buf: &mut [u8], pat: &[u8], paint_index: usize) -> (usize, usize) {
    if pat.len() < 0x20 || &pat[0..4] != PAT0_MAGIC {
        return (1, 0);
    }
    let nvar = r_u16(pat, 0x10) as usize;
    let nent = r_u16(pat, 0x12) as usize;
    if nvar == 0 || nent == 0 {
        return (1, 0);
    }
    let table_bytes = match nvar.checked_mul(nent).and_then(|n| n.checked_mul(4)) {
        Some(b) => b,
        None => return (1, 0),
    };
    if 0x20 + table_bytes > pat.len() {
        return (1, 0);
    }
    let idx = paint_index % nvar;
    let row_start = 0x20 + idx * nent * 4;
    for k in 0..nent {
        let eo = r_u32(pat, row_start + k * 4) as usize;
        if eo == 0 || eo + 8 > pat.len() {
            continue;
        }
        let dst = r_u32(pat, eo) as usize;
        let len = r_u32(pat, eo + 4) as usize;
        if len == 0 || eo + 8 + len > pat.len() || dst + len > mdls_buf.len() {
            continue;
        }
        mdls_buf[dst..dst + len].copy_from_slice(&pat[eo + 8..eo + 8 + len]);
    }
    (nvar, idx)
}

/// Read the number of `Pat0` paint variations available in a `CAR4` buffer.
pub fn car4_paint_count(data: &[u8]) -> usize {
    if data.len() < 0x40 || &data[0..4] != CAR4_MAGIC {
        return 1;
    }
    let pat_off = r_u32(data, 0x1C) as usize;
    if pat_off == 0 || pat_off + 0x20 > data.len() || &data[pat_off..pat_off + 4] != PAT0_MAGIC {
        return 1;
    }
    (r_u16(data, pat_off + 0x10) as usize).max(1)
}

/// Parse a `CAR4` file into a full drivable [`CarAsset`] with factory paint applied,
/// separated origin-centered brake rotors, embedded front/rear wheels, and wheel arch layout.
pub fn parse_car_asset(
    name: &str,
    data: &[u8],
    paint_index: usize,
    use_lod_body: bool,
) -> Result<CarAsset> {
    if data.len() < 0x40 || &data[0..4] != CAR4_MAGIC {
        return Err(Error::Format("invalid CAR4 header".to_string()));
    }
    let _ = use_lod_body;
    // Primary menu and LOD car bodies both live at slot 0x18 (0x20 is empty/aux).
    let body_off = r_u32(data, 0x18) as usize;
    if body_off == 0 || body_off + 0x50 > data.len() || &data[body_off..body_off + 4] != MDLS_MAGIC {
        return Err(Error::Format("CAR4 missing primary MDLS".to_string()));
    }
    let body_size = (r_u32(data, body_off + 4) as usize).min(data.len() - body_off);
    let mut body_bytes = data[body_off..body_off + body_size].to_vec();

    let pat_off = r_u32(data, 0x1C) as usize;
    let (paint_count, applied_paint) = if pat_off > 0 && pat_off + 0x20 <= data.len() {
        apply_pat0(&mut body_bytes, &data[pat_off..], paint_index)
    } else {
        (1, 0)
    };

    let mut body = parse_mdls(&body_bytes, true)?;
    let mut skip_body_shapes = Vec::new();
    let mut brake_disc = None;

    // Identify the 4 origin-centered brake rotors (`DISK_FL/FR/RL/RR`) typically at shapes 0..4.
    for (si, shape) in body.shapes.iter().enumerate().take(4) {
        if shape.bounds.is_valid() {
            let sz = shape.bounds.size();
            let c = shape.bounds.center();
            let max_dim = sz[0].max(sz[1]).max(sz[2]);
            let max_c = c[0].abs().max(c[1].abs()).max(c[2].abs());
            if max_dim < 0.48 && max_c < 0.25 {
                if brake_disc.is_none() && si == 0 {
                    brake_disc = Some(shape.clone());
                }
                skip_body_shapes.push(si);
            }
        }
    }

    // Execute model[0]'s bytecode VM with default state (0 = stock aero, lights off, primary LOD)
    // to skip inactive alternate shapes, bind auxiliary texsets (e.g. license plates on texset 5),
    // apply matrix-stack transforms (0x10..0x16), and record VM alpha-blend state (0x1A/0x1B).
    let raw_shape_count = r_u16(&body_bytes, 0x18) as usize;
    if let Some(active_draws) =
        eval_default_model_draws(&body_bytes, raw_shape_count, body.texture_sets.len().max(1))
    {
        let mut active_src: Vec<Option<VmDraw>> = vec![None; raw_shape_count];
        for d in active_draws {
            if d.shape_index < raw_shape_count {
                let empty_aux_ts = d.texset_index > 0
                    && body
                        .texture_sets
                        .get(d.texset_index)
                        .is_none_or(|ts| ts.textures.is_empty());
                if !empty_aux_ts && active_src[d.shape_index].is_none() {
                    active_src[d.shape_index] = Some(d);
                }
            }
        }
        let tex_sets_info: Vec<Vec<bool>> = body
            .texture_sets
            .iter()
            .map(|ts| ts.textures.iter().map(|t| !t.is_all_zero && !t.rgba.is_empty()).collect())
            .collect();
        for (si, shape) in body.shapes.iter_mut().enumerate() {
            let Some(draw) = active_src.get(shape.source_index).copied().flatten() else {
                if !skip_body_shapes.contains(&si) {
                    skip_body_shapes.push(si);
                }
                continue;
            };
            shape.vm_blend = draw.blend;
            if draw.texset_index > 0 {
                for pkt in &mut shape.packets {
                    let has_valid = pkt
                        .tex_id
                        .checked_sub(1)
                        .and_then(|ti| {
                            tex_sets_info
                                .get(draw.texset_index)
                                .and_then(|v| v.get(ti as usize))
                        })
                        .copied()
                        .unwrap_or(false);
                    if has_valid {
                        pkt.texset_id = draw.texset_index;
                    }
                }
            }
            if draw.has_matrix {
                let flip = draw.cull_flip ^ (mat4_det3(draw.matrix) < 0.0);
                let mut nb = Aabb::EMPTY;
                for pkt in &mut shape.packets {
                    for v in &mut pkt.vertices {
                        v.pos = draw.matrix.transform_point(v.pos);
                        let n = draw.matrix.transform_dir(v.normal);
                        let nlen = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
                        if nlen > 1e-6 {
                            let s = if flip { -1.0 / nlen } else { 1.0 / nlen };
                            v.normal = [n[0] * s, n[1] * s, n[2] * s];
                        }
                        nb.expand(v.pos);
                    }
                    if flip {
                        for tri in pkt.indices.chunks_exact_mut(3) {
                            tri.swap(1, 2);
                        }
                    }
                }
                if nb.is_valid() {
                    shape.bounds = nb;
                }
            }
        }
    } else {
        // Fallback heuristic when a model's VM bytecode contains an unmapped opcode:
        // skip optional aftermarket rear-wing stay brackets on the rear deck.
        for (si, shape) in body.shapes.iter().enumerate().skip(4).take(12) {
            if shape.format != 0x4001 || !shape.bounds.is_valid() {
                continue;
            }
            let tris: usize = shape.packets.iter().map(|p| p.indices.len() / 3).sum();
            let b = shape.bounds;
            if (8..=24).contains(&tris)
                && b.min[2] > 1.15
                && b.min[1] > 0.72
                && (b.max[1] - b.min[1]) < 0.32
                && b.min[0] < -0.30
                && b.max[0] > 0.30
            {
                skip_body_shapes.push(si);
            }
        }
    }

    // Skip paired `0x4001` glass/lens base meshes that have a matching `0x4000` reflection-mask
    // pass within the next 3 shapes (allowing an intervening `0x4002` env-map pass), keeping the
    // sleek translucent `0x4000` shell without opaque white caps or z-fighting.
    for si in 0..body.shapes.len() {
        if skip_body_shapes.contains(&si) {
            continue;
        }
        let s0 = &body.shapes[si];
        if (s0.format & 0x0F) != 1 || s0.packets.is_empty() || !s0.bounds.is_valid() {
            continue;
        }
        let s0_tris: usize = s0.packets.iter().map(|p| p.indices.len() / 3).sum();
        let mut matched = false;
        for sj in (si + 1)..body.shapes.len().min(si + 4) {
            if skip_body_shapes.contains(&sj) {
                continue;
            }
            let low = body.shapes[sj].format & 0x0F;
            if low == 2 {
                continue; // skip intervening env-map pass
            }
            if low == 0 {
                let s1 = &body.shapes[sj];
                let s1_tris: usize = s1.packets.iter().map(|p| p.indices.len() / 3).sum();
                if (s0.packets.len() == s1.packets.len() || s0_tris == s1_tris)
                    && s1.bounds.is_valid()
                {
                    let c0 = s0.bounds.center();
                    let c1 = s1.bounds.center();
                    let d0 =
                        (c0[0] - c1[0]).abs() + (c0[1] - c1[1]).abs() + (c0[2] - c1[2]).abs();
                    let sz0 = s0.bounds.size();
                    let sz1 = s1.bounds.size();
                    let ds =
                        (sz0[0] - sz1[0]).abs() + (sz0[1] - sz1[1]).abs() + (sz0[2] - sz1[2]).abs();
                    if d0 < 0.10 && ds < 0.14 {
                        matched = true;
                    }
                }
            }
            break;
        }
        if matched {
            skip_body_shapes.push(si);
        }
    }

    let mut bounds = Aabb::EMPTY;
    for (si, shape) in body.shapes.iter().enumerate() {
        let low = shape.format & 0x0F;
        if skip_body_shapes.contains(&si) || matches!(low, 2 | 5) {
            continue;
        }
        bounds.merge(shape.bounds);
    }
    if !bounds.is_valid() {
        bounds = body.bounds;
    }

    let wheels = estimate_wheel_placement(data, &body, &skip_body_shapes, bounds);

    let load_slot = |slot: usize| -> Option<ModelSet> {
        let off = r_u32(data, slot) as usize;
        if off > 0 && off + 0x50 <= data.len() && &data[off..off + 4] == MDLS_MAGIC {
            parse_mdls(&data[off..], true).ok()
        } else {
            None
        }
    };
    let wheel_front = load_slot(0x2C);
    let wheel_rear = load_slot(0x30);

    // Sample the UI paint swatch directly from Pat0 CLUT patches when available, falling back
    // to scanning the primary car texture.
    let paint_preview_rgb = if pat_off > 0 && pat_off + 0x20 <= data.len() && paint_count > 1 {
        sample_pat0_swatch(&data[pat_off..], applied_paint)
            .unwrap_or_else(|| sample_paint_swatch(&body))
    } else {
        sample_paint_swatch(&body)
    };

    Ok(CarAsset {
        name: name.to_string(),
        body,
        brake_disc,
        wheel_front,
        wheel_rear,
        skip_body_shapes,
        wheels,
        bounds,
        paint_count,
        paint_index: applied_paint,
        paint_preview_rgb,
    })
}

fn mat4_det3(m: Mat4) -> f32 {
    let d = m.0;
    d[0] * (d[5] * d[10] - d[6] * d[9])
        - d[4] * (d[1] * d[10] - d[2] * d[9])
        + d[8] * (d[1] * d[6] - d[2] * d[5])
}

fn estimate_wheel_placement(
    car_data: &[u8],
    body: &ModelSet,
    skip: &[usize],
    bounds: Aabb,
) -> WheelPlacement {
    // Compute robust lower-body width/length excluding side mirrors (y > 0.58) and stray wing verts.
    let mut xs_body = Vec::new();
    let mut zs_body = Vec::new();
    for (si, shape) in body.shapes.iter().enumerate() {
        if skip.contains(&si) || (shape.format & 0x0F) != 1 {
            continue;
        }
        for pkt in &shape.packets {
            for v in &pkt.vertices {
                if v.pos[0].abs() < 1.35 && v.pos[1] >= 0.05 && v.pos[1] <= 1.8 && v.pos[2].abs() < 3.4 {
                    if v.pos[1] <= 0.58 && v.pos[0].abs() >= 0.25 {
                        xs_body.push(v.pos[0].abs());
                    }
                    if v.pos[1] <= 0.85 {
                        zs_body.push(v.pos[2]);
                    }
                }
            }
        }
    }
    let half_w = if xs_body.len() >= 16 {
        xs_body.sort_by(f32::total_cmp);
        xs_body[(xs_body.len() * 92) / 100].clamp(0.56, 1.08)
    } else {
        (0.5 * bounds.size()[0]).clamp(0.56, 1.08)
    };
    let (z_min, z_max) = if zs_body.len() >= 16 {
        zs_body.sort_by(f32::total_cmp);
        let lo = zs_body[zs_body.len() / 50];
        let hi = zs_body[(zs_body.len() * 49) / 50];
        if hi - lo >= 2.0 { (lo, hi) } else { (bounds.min[2], bounds.max[2]) }
    } else {
        (bounds.min[2], bounds.max[2])
    };
    let len = (z_max - z_min).clamp(2.1, 5.6);

    let mut diam_f = 0.60f32;
    let mut diam_r = 0.60f32;
    if car_data.len() >= 0xA0 {
        let df = r_f32(car_data, 0x98);
        let dr = r_f32(car_data, 0x9C);
        if (0.38..=1.05).contains(&df) {
            diam_f = df;
        }
        if (0.38..=1.05).contains(&dr) {
            diam_r = dr.clamp(diam_f * 0.94, diam_f * 1.12);
        } else {
            diam_r = diam_f;
        }
    }
    let rf = (diam_f * 0.5).clamp(0.19, 0.52);
    let rr = (diam_r * 0.5).clamp(0.19, 0.52);

    // Locate each wheel-arch opening along the lower outer fender within realistic overhang bands
    // (`0.06..0.30 * len`), avoiding the flat mid-door span (`0.32..0.50 * len`).
    let f_lo = z_min + len * 0.06;
    let f_hi = z_min + len * 0.30;
    let r_lo = z_max - len * 0.30;
    let r_hi = z_max - len * 0.06;
    let x_thresh = half_w * 0.80;

    let find_arch_z = |lo: f32, hi: f32, fallback: f32, wheel_r: f32| -> f32 {
        let bins = 32usize;
        let span = (hi - lo).max(0.2);
        let mut min_y = vec![f32::INFINITY; bins];
        for (si, shape) in body.shapes.iter().enumerate() {
            if skip.contains(&si) || (shape.format & 0x0F) != 1 {
                continue;
            }
            for pkt in &shape.packets {
                for v in &pkt.vertices {
                    if v.pos[0].abs() >= x_thresh
                        && v.pos[1] >= 0.06
                        && v.pos[1] <= 0.78
                        && v.pos[2] >= lo
                        && v.pos[2] <= hi
                    {
                        let t = ((v.pos[2] - lo) / span).clamp(0.0, 0.999);
                        let b = (t * bins as f32) as usize;
                        if v.pos[1] < min_y[b] {
                            min_y[b] = v.pos[1];
                        }
                    }
                }
            }
        }
        let open_y = (wheel_r * 1.15).clamp(0.32, 0.44);
        let mut best_len = 0usize;
        let mut best_mid = None;
        let mut cur_start: Option<usize> = None;
        for b in 0..=bins {
            let is_open = b < bins && (!min_y[b].is_finite() || min_y[b] > open_y);
            match (is_open, cur_start) {
                (true, None) => cur_start = Some(b),
                (false, Some(st)) => {
                    let has_left = st > 0 && min_y[st - 1].is_finite();
                    let has_right = b < bins && min_y[b].is_finite();
                    let run = b - st;
                    let run_m = (run as f32 / bins as f32) * span;
                    if has_left && has_right && run_m >= wheel_r * 1.2 && run > best_len {
                        best_len = run;
                        best_mid = Some(lo + ((st as f32 + b as f32) * 0.5 / bins as f32) * span);
                    }
                    cur_start = None;
                }
                _ => {}
            }
        }
        if let Some(z) = best_mid {
            return z.clamp(lo + 0.06, hi - 0.06);
        }
        // Fallback: highest-Y finite bin inside the core axle band.
        let mut best_y = 0.0f32;
        let mut best_z = fallback;
        for b in 2..(bins - 2) {
            let y = min_y[b];
            if y.is_finite() && y > best_y && y > 0.36 {
                best_y = y;
                best_z = lo + ((b as f32 + 0.5) / bins as f32) * span;
            }
        }
        best_z.clamp(lo + 0.06, hi - 0.06)
    };

    let mut front_z = find_arch_z(f_lo, f_hi, z_min + len * 0.19, rf);
    let mut rear_z = find_arch_z(r_lo, r_hi, z_max - len * 0.19, rr);
    if rear_z - front_z < len * 0.48 {
        let half_wb = (len * 0.31).clamp(0.75, 1.65);
        front_z = -half_wb;
        rear_z = half_wb;
    }
    let width_front = (rf * 0.70).clamp(0.18, 0.28);
    let width_rear = (rr * 0.76).clamp(0.19, 0.31);

    // Measure outer fender width right at the wheel arches so flared fenders stay flush with tires.
    let mut xs_arch = Vec::new();
    for (si, shape) in body.shapes.iter().enumerate() {
        if skip.contains(&si) || (shape.format & 0x0F) != 1 {
            continue;
        }
        for pkt in &shape.packets {
            for v in &pkt.vertices {
                let near_f = (v.pos[2] - front_z).abs() <= rf * 1.15;
                let near_r = (v.pos[2] - rear_z).abs() <= rr * 1.15;
                if (near_f || near_r)
                    && v.pos[1] >= 0.14
                    && v.pos[1] <= 0.78
                    && v.pos[0].abs() >= half_w * 0.85
                    && v.pos[0].abs() <= half_w * 1.18
                {
                    xs_arch.push(v.pos[0].abs());
                }
            }
        }
    }
    let fender_half_w = if xs_arch.len() >= 8 {
        xs_arch.sort_by(f32::total_cmp);
        xs_arch[(xs_arch.len() * 96) / 100].clamp(half_w, 1.12)
    } else {
        half_w
    };
    let half_track = (fender_half_w - width_rear * 0.42).clamp(0.56, 1.02);

    WheelPlacement {
        front_z,
        rear_z,
        half_track,
        radius_front: rf,
        radius_rear: rr,
        width_front,
        width_rear,
    }
}

fn sample_pat0_swatch(pat: &[u8], variant_idx: usize) -> Option<[f32; 3]> {
    if pat.len() < 0x20 || &pat[0..4] != PAT0_MAGIC {
        return None;
    }
    let nvar = r_u16(pat, 0x10) as usize;
    let nent = r_u16(pat, 0x12) as usize;
    if nvar == 0 || nent == 0 {
        return None;
    }
    let idx = variant_idx % nvar;
    let ref_idx = if nvar > 1 { if idx == 0 { 1 } else { 0 } } else { idx };
    let row_start = 0x20 + idx * nent * 4;
    let ref_start = 0x20 + ref_idx * nent * 4;
    if row_start + nent * 4 > pat.len() || ref_start + nent * 4 > pat.len() {
        return None;
    }
    // Pat0 entries >= 0x400 with len >= 16 (multiple of 4) are RGBA CLUT patches for the painted
    // body texture. Only inspect entries whose RGB actually differs from another paint variant so
    // constant taillight/badge colors do not hijack the swatch.
    let mut sum = [0.0f64; 3];
    let mut wsum = 0.0f64;
    let mut fallback_sum = [0.0f64; 3];
    let mut fallback_cnt = 0u64;
    for k in 0..nent {
        let eo = r_u32(pat, row_start + k * 4) as usize;
        let ro = r_u32(pat, ref_start + k * 4) as usize;
        if eo == 0 || eo + 8 > pat.len() {
            continue;
        }
        let dst = r_u32(pat, eo) as usize;
        let len = r_u32(pat, eo + 4) as usize;
        if dst < 0x400 || len < 16 || len % 4 != 0 || eo + 8 + len > pat.len() {
            continue;
        }
        let ref_slice = if ro > 0
            && ro + 8 + len <= pat.len()
            && r_u32(pat, ro) as usize == dst
            && r_u32(pat, ro + 4) as usize == len
        {
            Some(&pat[ro + 8..ro + 8 + len])
        } else {
            None
        };
        let cur_slice = &pat[eo + 8..eo + 8 + len];
        for (pi, px) in cur_slice.chunks_exact(4).enumerate() {
            if px[3] < 0x40 || px[3] > 0x80 {
                continue;
            }
            let r = px[0] as f64 / 255.0;
            let g = px[1] as f64 / 255.0;
            let b = px[2] as f64 / 255.0;
            let changed = if nvar == 1 {
                true
            } else if let Some(rs) = ref_slice {
                let rp = &rs[pi * 4..pi * 4 + 4];
                (px[0] as i32 - rp[0] as i32).abs()
                    + (px[1] as i32 - rp[1] as i32).abs()
                    + (px[2] as i32 - rp[2] as i32).abs()
                    >= 8
            } else {
                false
            };
            fallback_sum[0] += r;
            fallback_sum[1] += g;
            fallback_sum[2] += b;
            fallback_cnt += 1;
            if changed {
                let hi = r.max(g).max(b);
                let lo = r.min(g).min(b);
                let sat = if hi > 1e-3 { (hi - lo) / hi } else { 0.0 };
                let w = 0.25 + hi + sat * 1.5;
                sum[0] += r * w;
                sum[1] += g * w;
                sum[2] += b * w;
                wsum += w;
            }
        }
    }
    if wsum > 0.0 {
        let mut rgb = [(sum[0] / wsum) as f32, (sum[1] / wsum) as f32, (sum[2] / wsum) as f32];
        // Lift dark PS2 CLUT swatches gently while preserving genuine black paints.
        let hi = rgb[0].max(rgb[1]).max(rgb[2]);
        if hi > 0.07 {
            let boost = (0.72 / hi).clamp(1.0, 2.2);
            rgb = [(rgb[0] * boost).min(1.0), (rgb[1] * boost).min(1.0), (rgb[2] * boost).min(1.0)];
        }
        return Some(rgb);
    }
    if fallback_cnt > 0 {
        let c = fallback_cnt as f64;
        return Some([
            (fallback_sum[0] / c) as f32,
            (fallback_sum[1] / c) as f32,
            (fallback_sum[2] / c) as f32,
        ]);
    }
    None
}

fn sample_paint_swatch(body: &ModelSet) -> [f32; 3] {
    if let Some(ts) = body.texture_sets.first() {
        for dt in &ts.textures {
            if !dt.is_all_zero && dt.width >= 64 && dt.rgba.len() >= 64 * 4 {
                let mut r = 0u64;
                let mut g = 0u64;
                let mut b = 0u64;
                let mut n = 0u64;
                for px in dt.rgba.chunks_exact(4).step_by(17) {
                    if px[3] > 200 && (px[0] as u16 + px[1] as u16 + px[2] as u16) > 40 {
                        r += px[0] as u64;
                        g += px[1] as u64;
                        b += px[2] as u64;
                        n += 1;
                    }
                }
                if n > 8 {
                    return [
                        (r as f32 / n as f32) / 255.0,
                        (g as f32 / n as f32) / 255.0,
                        (b as f32 / n as f32) / 255.0,
                    ];
                }
            }
        }
    }
    [0.75, 0.78, 0.82]
}

/// Parse a `CAR4` container and extract its primary body (and optional extra) `MDLS`.
pub fn parse_car4(name: &str, data: &[u8], include_all_parts: bool) -> Result<SceneMesh> {
    if data.len() < 0x40 || &data[0..4] != CAR4_MAGIC {
        return Err(Error::Format("invalid CAR4 header".to_string()));
    }
    if !include_all_parts {
        let mut car = parse_car_asset(name, data, 0, false)?;
        let mut keep_idx = 0usize;
        car.body.shapes.retain(|_| {
            let keep = !car.skip_body_shapes.contains(&keep_idx);
            keep_idx += 1;
            keep
        });
        return Ok(SceneMesh {
            name: name.to_string(),
            model_sets: vec![car.body],
            bounds: car.bounds,
            is_course: false,
            include_aux_passes: false,
        });
    }
    let slots: &[usize] = &[0x18, 0x20, 0x2C, 0x30, 0x34];

    let mut model_sets = Vec::new();
    let mut bounds = Aabb::EMPTY;
    for &slot in slots {
        let off = r_u32(data, slot) as usize;
        if off == 0 || off + 0x50 > data.len() || &data[off..off + 4] != MDLS_MAGIC {
            continue;
        }
        let ms = parse_mdls(&data[off..], true)?;
        bounds.merge(ms.bounds);
        model_sets.push(ms);
    }

    if model_sets.is_empty() {
        return Err(Error::Format("CAR4 contains no MDLS chunks".to_string()));
    }

    Ok(SceneMesh {
        name: name.to_string(),
        model_sets,
        bounds,
        is_course: false,
        include_aux_passes: include_all_parts,
    })
}

/// Remove giant dead-flat `0x4020` planar reflection/stencil sheets (e.g. a 4 km `y = 0`
/// mask not referenced by any `ModelNode`) that otherwise z-fight/occlude low road sections.
fn strip_unreferenced_flat_stencils(ms: &mut ModelSet) {
    let mut referenced = HashSet::new();
    for m in &ms.models {
        for d in &m.draws {
            referenced.insert(d.shape_index);
        }
    }
    let before = ms.shapes.len();
    ms.shapes.retain(|s| {
        if s.format != 0x4020 || referenced.contains(&s.source_index) {
            return true;
        }
        let sz = s.bounds.size();
        !(sz[1] < 0.01 && sz[0].max(sz[2]) > 800.0)
    });
    if ms.shapes.len() != before {
        let mut b = Aabb::EMPTY;
        for s in &ms.shapes {
            if s.bounds.is_valid() {
                b.merge(s.bounds);
            }
        }
        if b.is_valid() {
            ms.bounds = b;
        }
    }
}

/// Parse a course container into primary world + props + sky/horizon `MDLS` plus `RNW4` runway.
pub fn parse_course_asset(name: &str, data: &[u8]) -> Result<CourseAsset> {
    if data.len() < 0x100 {
        return Err(Error::Format("course file too small".to_string()));
    }
    let mut world_sets = Vec::new();
    let mut sky_sets = Vec::new();
    let mut horizon_sets = Vec::new();
    let mut bounds = Aabb::EMPTY;

    // Slot 1 is the primary full-detail world MDLS. (Slots 5 & 13 are low-detail
    // mirror/env-map reflection copies of the same track that would overlap the road.)
    let off1 = r_u32(data, 4) as usize;
    if off1 >= 0x100 && off1 + 0x50 <= data.len() && &data[off1..off1 + 4] == MDLS_MAGIC {
        if let Ok(mut ms) = parse_mdls(&data[off1..], true) {
            strip_unreferenced_flat_stencils(&mut ms);
            bounds.merge(ms.bounds);
            world_sets.push(ms);
        }
    }
    if world_sets.is_empty() {
        for i in 0..32 {
            let off = r_u32(data, i * 4) as usize;
            if off >= 0x100 && off + 0x50 <= data.len() && &data[off..off + 4] == MDLS_MAGIC {
                if let Ok(ms) = parse_mdls(&data[off..], true) {
                    bounds.merge(ms.bounds);
                    world_sets.push(ms);
                    break;
                }
            }
        }
    }
    if world_sets.is_empty() {
        return Err(Error::Format("course contains no MDLS chunks".to_string()));
    }

    // Slot 21: camera-centered photographic sky dome / cloud layers.
    let off21 = r_u32(data, 21 * 4) as usize;
    if off21 >= 0x100 && off21 + 0x50 <= data.len() && &data[off21..off21 + 4] == MDLS_MAGIC {
        if let Ok(ms) = parse_mdls(&data[off21..], true) {
            let sz = ms.bounds.size();
            let has_tex = ms.texture_sets.iter().any(|ts| !ts.textures.is_empty());
            if !ms.shapes.is_empty() && sz[0].max(sz[2]) > 2.0 && (has_tex || ms.bounds.radius() > 30.0) {
                sky_sets.push(ms);
            }
        }
    }

    // Slot 22: world-space distant horizon (mountains / city skylines).
    let off22 = r_u32(data, 22 * 4) as usize;
    if off22 >= 0x100 && off22 + 0x50 <= data.len() && &data[off22..off22 + 4] == MDLS_MAGIC {
        if let Ok(ms) = parse_mdls(&data[off22..], true) {
            let sz = ms.bounds.size();
            let has_tex = ms.texture_sets.iter().any(|ts| !ts.textures.is_empty());
            if !ms.shapes.is_empty() && has_tex && sz[0].max(sz[2]) > 50.0 {
                horizon_sets.push(ms);
            }
        }
    }

    // Slot 2: Vls0 precomputed visibility list paired with slot 1 world MDLS.
    let vls = if world_sets.len() == 1 && off1 >= 0x100 {
        let voff = r_u32(data, 2 * 4) as usize;
        if voff >= 0x100 && voff + 0x38 <= data.len() {
            Vls0::parse(&data[voff..])
        } else {
            None
        }
    } else {
        None
    };

    // Slot 32 (or scan 28..44): Env0 lighting & fog parameters.
    let env = {
        let try_env = |slot: usize| -> Option<CourseEnv> {
            let off = r_u32(data, slot * 4) as usize;
            if off >= 0x100 && off + 0x100 <= data.len() {
                parse_env0(&data[off..])
            } else {
                None
            }
        };
        try_env(32).or_else(|| (28..44).find_map(try_env))
    };

    // Slot 55 (fallback 32..64): RNW4 runway (collision mesh, starting grid, ribbon, walls).
    let mut runway = extract_course_rnw4_bytes(data)
        .and_then(|slice| Runway::parse(slice).ok())
        .unwrap_or_else(|| Runway::fallback_from_bounds(bounds));
    runway.set_condition(TrackCondition::from_course_name(name));

    let rep4 = Rep4Bank::extract_from_course_raw(data);
    Ok(CourseAsset {
        name: name.to_string(),
        world_sets,
        sky_sets,
        horizon_sets,
        env,
        vls,
        runway,
        rep4,
        bounds,
    })
}

/// Parse a course container (`crs/<id>`) whose first 0x100 bytes hold section offsets.
pub fn parse_course(name: &str, data: &[u8]) -> Result<SceneMesh> {
    if data.len() < 0x100 {
        return Err(Error::Format("course file too small".to_string()));
    }
    let mut model_sets = Vec::new();
    let mut bounds = Aabb::EMPTY;
    // Slot 1 is the primary world geometry MDLS; additional slots hold sky/props/LOD/reflections.
    let main_off = r_u32(data, 4) as usize;
    if main_off > 0 && main_off + 0x50 <= data.len() && &data[main_off..main_off + 4] == MDLS_MAGIC {
        let ms = parse_mdls(&data[main_off..], false)?;
        bounds.merge(ms.bounds);
        model_sets.push(ms);
    } else {
        for i in 0..32 {
            let off = r_u32(data, i * 4) as usize;
            if off >= 0x100 && off + 0x50 <= data.len() && &data[off..off + 4] == MDLS_MAGIC {
                let ms = parse_mdls(&data[off..], false)?;
                bounds.merge(ms.bounds);
                model_sets.push(ms);
                break;
            }
        }
    }

    if model_sets.is_empty() {
        return Err(Error::Format("course contains no MDLS chunks".to_string()));
    }

    Ok(SceneMesh {
        name: name.to_string(),
        model_sets,
        bounds,
        is_course: true,
        include_aux_passes: true,
    })
}

/// Parse a single `MDLS` chunk beginning at `data[0]`.
pub fn parse_mdls(data: &[u8], decode_textures: bool) -> Result<ModelSet> {
    if data.len() < 0x50 || &data[0..4] != MDLS_MAGIC {
        return Err(Error::Format("invalid MDLS header".to_string()));
    }
    let data_size = r_u32(data, 4) as usize;
    let bound = data_size.min(data.len());
    if bound < 0x50 {
        return Err(Error::Format("truncated MDLS data_size".to_string()));
    }

    let model_count = r_u16(data, 0x16) as usize;
    let shape_count = r_u16(data, 0x18) as usize;
    let material_count = r_u16(data, 0x1A) as usize;
    let texset_count = r_u16(data, 0x1C) as usize;

    let models_off = r_u32(data, 0x38) as usize;
    let shapes_off = r_u32(data, 0x3C) as usize;
    let mats_off = r_u32(data, 0x40) as usize;
    let texsets_off = r_u32(data, 0x44) as usize;

    // Materials (0x50 bytes each).
    let mut materials = Vec::with_capacity(material_count);
    if mats_off > 0 && mats_off + material_count * 0x50 <= bound {
        for i in 0..material_count {
            let o = mats_off + i * 0x50;
            materials.push(Material {
                ambient: [r_f32(data, o), r_f32(data, o + 4), r_f32(data, o + 8), r_f32(data, o + 12)],
                diffuse: [r_f32(data, o + 16), r_f32(data, o + 20), r_f32(data, o + 24), r_f32(data, o + 28)],
                specular: [r_f32(data, o + 32), r_f32(data, o + 36), r_f32(data, o + 40), r_f32(data, o + 44)],
                emissive: [r_f32(data, o + 48), r_f32(data, o + 52), r_f32(data, o + 56), r_f32(data, o + 60)],
            });
        }
    }

    // TextureSets (indirected pointer table at `texsets_off`).
    let mut texture_sets = Vec::with_capacity(texset_count);
    let _ = decode_textures;
    if texsets_off > 0 && texsets_off + 4 <= bound && texset_count > 0 {
        let arr_off = r_u32(data, texsets_off) as usize;
        if arr_off > 0 && arr_off + texset_count * 4 <= bound {
            for ti in 0..texset_count {
                let tp = r_u32(data, arr_off + ti * 4) as usize;
                if tp > 0 && tp + 0x20 <= bound && &data[tp..tp + 4] == b"Tex1" {
                    match tex1::parse_tex1(&data[tp..bound]) {
                        Ok(ts) => texture_sets.push(ts),
                        Err(_) => texture_sets.push(TextureSet::default()),
                    }
                } else {
                    texture_sets.push(TextureSet::default());
                }
            }
        }
    }

    // Models (0x28 bytes each) + lightweight bytecode scan to collect shape -> texset bindings.
    let mut models = Vec::with_capacity(model_count);
    let mut shape_texset = vec![0usize; shape_count];
    if models_off > 0 && models_off + model_count * 0x28 <= bound {
        for mi in 0..model_count {
            let o = models_off + mi * 0x28;
            let sphere = [
                r_f32(data, o + 8),
                r_f32(data, o + 12),
                r_f32(data, o + 16),
                r_f32(data, o + 20),
            ];
            let cmd_off = r_u32(data, o + 24) as usize;
            let draws = if cmd_off > 0 && cmd_off < bound {
                scan_model_draws(&data[cmd_off..bound], shape_count, texset_count.max(1))
            } else {
                Vec::new()
            };
            for d in &draws {
                if d.shape_index < shape_count {
                    shape_texset[d.shape_index] = d.texset_index;
                }
            }
            models.push(ModelNode { sphere, draws });
        }
    }

    // Shapes (pointer table at `shapes_off`).
    let mut shapes = Vec::with_capacity(shape_count);
    let mut bounds = Aabb::EMPTY;
    if shapes_off > 0 && shapes_off + shape_count * 4 <= bound {
        for si in 0..shape_count {
            let so = r_u32(data, shapes_off + si * 4) as usize;
            if so == 0 || so + 16 > bound {
                continue;
            }
            let mut shape = parse_shape(si, &data[so..bound])?;
            let ts_idx = shape_texset[si];
            for pkt in &mut shape.packets {
                pkt.texset_id = ts_idx;
            }
            bounds.merge(shape.bounds);
            shapes.push(shape);
        }
    }

    Ok(ModelSet {
        models,
        shapes,
        materials,
        texture_sets,
        bounds,
    })
}

/// Conservative bytecode scanner extracting `BindTexSet (0x2B)` + `DrawShape (0x04 / 0x05)`.
/// Stops cleanly at `End (0x00)` or upon encountering an unmapped opcode so no garbage is emitted.
fn scan_model_draws(code: &[u8], shape_count: usize, texset_count: usize) -> Vec<DrawCall> {
    let mut out = Vec::new();
    let mut cur_ts = 0usize;
    let mut i = 0usize;
    let limit = code.len().min(65536);
    while i < limit {
        let op = code[i];
        i += 1;
        match op {
            0x00 => break,
            0x01 | 0x0C | 0x0D | 0x1A | 0x1B | 0x1D | 0x1E | 0x22 | 0x23 | 0x25 | 0x26 | 0x2D
            | 0x2E | 0x43 | 0x4E | 0x4F | 0x56 | 0x57 | 0x58 => {}
            0x04 => {
                if i >= limit {
                    break;
                }
                let s = code[i] as usize;
                i += 1;
                if s < shape_count {
                    out.push(DrawCall {
                        shape_index: s,
                        texset_index: cur_ts,
                    });
                }
            }
            0x05 => {
                if i + 2 > limit {
                    break;
                }
                let s = u16::from_le_bytes([code[i], code[i + 1]]) as usize;
                i += 2;
                if s < shape_count {
                    out.push(DrawCall {
                        shape_index: s,
                        texset_index: cur_ts,
                    });
                }
            }
            0x06 => {
                if i + 3 > limit {
                    break;
                }
                let cnt = code[i + 2] as usize;
                let skip = 3 + cnt * 2;
                if i + skip > limit {
                    break;
                }
                i += skip;
            }
            0x2B => {
                if i >= limit {
                    break;
                }
                let ts = code[i] as usize;
                i += 1;
                if ts < texset_count {
                    cur_ts = ts;
                }
            }
            0x02 | 0x09 | 0x1C | 0x20 | 0x48 => {
                i += 2;
            }
            0x08 | 0x1F | 0x2F | 0x50 | 0x59 => {
                i += 1;
            }
            0x14 | 0x15 | 0x16 | 0x21 | 0x24 => {
                i += 4;
            }
            0x54 => {
                i += 8;
            }
            0x11 | 0x12 => {
                i += 12;
            }
            0x10 => {
                i += 64;
            }
            _ => break,
        }
    }
    out
}

#[derive(Debug, Clone, Copy)]
struct VmDraw {
    shape_index: usize,
    texset_index: usize,
    matrix: Mat4,
    has_matrix: bool,
    blend: bool,
    cull_flip: bool,
}

/// Execute `model[0]`'s VM bytecode with all state variables set to `0` (stock aero, lights off,
/// primary LOD), tracking the matrix stack, texset bindings, and alpha-blend state. Returns
/// `Some(draws)` only when execution cleanly terminates at `0x00` with at least 4 draw calls.
fn eval_default_model_draws(
    mdls_data: &[u8],
    shape_count: usize,
    texset_count: usize,
) -> Option<Vec<VmDraw>> {
    if mdls_data.len() < 0x50 || &mdls_data[0..4] != MDLS_MAGIC {
        return None;
    }
    let model_count = r_u16(mdls_data, 0x16) as usize;
    let models_off = r_u32(mdls_data, 0x38) as usize;
    if model_count == 0 || models_off == 0 || models_off + 0x28 > mdls_data.len() {
        return None;
    }
    let cmd_off = r_u32(mdls_data, models_off + 24) as usize;
    if cmd_off == 0 || cmd_off >= mdls_data.len() {
        return None;
    }
    let code = &mdls_data[cmd_off..];
    let mut out = Vec::new();
    let mut cur_ts = 0usize;
    let mut cur_mat = Mat4::IDENTITY;
    let mut has_mat = false;
    let mut mat_stack: Vec<(Mat4, bool)> = Vec::new();
    let mut alpha_blend = false;
    let mut cull_flip = false;
    let mut i = 0usize;
    let mut steps = 0usize;
    while i < code.len() && steps < 4096 {
        steps += 1;
        let op = code[i];
        i += 1;
        match op {
            0x00 => return (out.len() >= 4).then_some(out),
            0x0C => {
                if mat_stack.len() < 64 {
                    mat_stack.push((cur_mat, has_mat));
                }
            }
            0x0D => {
                if let Some((m, hm)) = mat_stack.pop() {
                    cur_mat = m;
                    has_mat = hm;
                }
            }
            0x1A => alpha_blend = false,
            0x1B => alpha_blend = true,
            0x4F => cull_flip = true,
            0x4E => cull_flip = false,
            0x01 | 0x1D | 0x1E | 0x22 | 0x23 | 0x25 | 0x26 | 0x2D | 0x2E | 0x43 | 0x56 | 0x57
            | 0x58 => {}
            0x04 => {
                if i >= code.len() {
                    return None;
                }
                let s = code[i] as usize;
                i += 1;
                if s < shape_count {
                    out.push(VmDraw {
                        shape_index: s,
                        texset_index: cur_ts,
                        matrix: cur_mat,
                        has_matrix: has_mat,
                        blend: alpha_blend,
                        cull_flip,
                    });
                }
            }
            0x05 => {
                if i + 2 > code.len() {
                    return None;
                }
                let s = u16::from_le_bytes([code[i], code[i + 1]]) as usize;
                i += 2;
                if s < shape_count {
                    out.push(VmDraw {
                        shape_index: s,
                        texset_index: cur_ts,
                        matrix: cur_mat,
                        has_matrix: has_mat,
                        blend: alpha_blend,
                        cull_flip,
                    });
                }
            }
            0x06 => {
                if i + 3 > code.len() {
                    return None;
                }
                let cnt = code[i + 2] as usize;
                let tbl = i + 3;
                if tbl + cnt * 2 > code.len() {
                    return None;
                }
                if cnt > 0 {
                    let rel = i16::from_le_bytes([code[tbl], code[tbl + 1]]) as isize;
                    i = tbl.checked_add_signed(rel)?;
                } else {
                    i = tbl;
                }
            }
            0x08 => {
                if i >= code.len() {
                    return None;
                }
                let rel = (code[i] as i8) as isize;
                i = i.checked_add_signed(rel)?;
            }
            0x09 => {
                if i + 2 > code.len() {
                    return None;
                }
                let rel = i16::from_le_bytes([code[i], code[i + 1]]) as isize;
                i = i.checked_add_signed(rel)?;
            }
            0x10 => {
                if i + 64 > code.len() {
                    return None;
                }
                let mut vals = [0.0f32; 16];
                for (k, slot) in vals.iter_mut().enumerate() {
                    let v = r_f32(code, i + k * 4);
                    *slot = if v.is_finite() { v } else { 0.0 };
                }
                cur_mat = cur_mat.mul(Mat4(vals));
                has_mat = true;
                i += 64;
            }
            0x11 => {
                if i + 12 > code.len() {
                    return None;
                }
                let t = [r_f32(code, i), r_f32(code, i + 4), r_f32(code, i + 8)];
                if t.iter().all(|v| v.is_finite()) {
                    cur_mat = cur_mat.mul(Mat4::translation(t));
                    has_mat = true;
                }
                i += 12;
            }
            0x12 => {
                if i + 12 > code.len() {
                    return None;
                }
                let s = [r_f32(code, i), r_f32(code, i + 4), r_f32(code, i + 8)];
                if s.iter().all(|v| v.is_finite() && v.abs() > 1e-6) {
                    cur_mat = cur_mat.mul(Mat4::scale(s));
                    has_mat = true;
                }
                i += 12;
            }
            0x14 | 0x15 | 0x16 => {
                if i + 4 > code.len() {
                    return None;
                }
                let deg = r_f32(code, i);
                if deg.is_finite() {
                    let rad = deg.to_radians();
                    let rot = match op {
                        0x14 => Mat4::rotation_x(rad),
                        0x15 => Mat4::rotation_y(rad),
                        _ => Mat4::rotation_z(rad),
                    };
                    cur_mat = cur_mat.mul(rot);
                    has_mat = true;
                }
                i += 4;
            }
            0x2B => {
                if i >= code.len() {
                    return None;
                }
                let ts = code[i] as usize;
                i += 1;
                if ts < texset_count {
                    cur_ts = ts;
                }
            }
            0x02 | 0x1C | 0x20 | 0x48 => {
                i += 2;
            }
            0x1F | 0x2F | 0x50 | 0x59 => {
                i += 1;
            }
            0x21 | 0x24 => {
                i += 4;
            }
            0x54 => {
                i += 8;
            }
            _ => return None,
        }
    }
    None
}

fn parse_shape(source_index: usize, data: &[u8]) -> Result<Shape> {
    let raw_scale = r_f32(data, 4);
    let pos_scale = if raw_scale.is_finite() && raw_scale.abs() > 1e-12 {
        raw_scale
    } else {
        1.0
    };
    let format = r_u16(data, 8);
    let packet_count = r_u16(data, 10) as usize;
    let mut packets = Vec::with_capacity(packet_count);
    let mut bounds = Aabb::EMPTY;

    for pi in 0..packet_count {
        let eo = 16 + pi * 8;
        if eo + 8 > data.len() {
            break;
        }
        let poff = r_u32(data, eo) as usize;
        let pqwc = r_u16(data, eo + 4) as usize;
        let pflags = r_u16(data, eo + 6);
        let plen = pqwc * 16;
        if poff == 0 || plen == 0 || poff + plen > data.len() {
            continue;
        }
        if let Some(sub) = unpack_vif_packet(&data[poff..poff + plen], pos_scale, pflags, format) {
            for v in &sub.vertices {
                bounds.expand(v.pos);
            }
            if !sub.indices.is_empty() {
                packets.push(sub);
            }
        }
    }

    Ok(Shape {
        source_index,
        format,
        pos_scale,
        vm_blend: false,
        packets,
        bounds,
    })
}

fn unpack_vif_packet(buf: &[u8], pos_scale: f32, pflags: u16, shape_format: u16) -> Option<SubMesh> {
    let mut pos_mem = [[0.0f32; 3]; 64];
    let mut uv_mem = [[0.0f32; 2]; 64];
    let mut nrm_mem = [[0.0f32, 1.0, 0.0]; 64];
    let mut col_mem = [[1.0f32; 4]; 64];
    let mut strip_bytes: Vec<u8> = Vec::new();

    let mut has_pos = false;
    let mut has_uv = false;
    let mut has_nrm = false;
    let mut has_col = false;
    let mut max_vert = 0usize;
    let mut gif_nloop = 0usize;

    let mut stmod: u16 = 0; // 0 = normal, 1 = offset, 2 = difference
    let mut strow = [0i32; 4];

    let mut i = 0usize;
    while i + 4 <= buf.len() {
        let w = r_u32(buf, i);
        let cmd = ((w >> 24) & 0x7F) as u8;
        let num = ((w >> 16) & 0xFF) as usize;
        let imm = (w & 0xFFFF) as u16;
        i += 4;

        match cmd {
            0x00 | 0x01 | 0x02 | 0x03 | 0x04 | 0x06 | 0x07 | 0x10 | 0x11 | 0x13 | 0x14 | 0x15
            | 0x17 => {}
            0x05 => {
                stmod = imm & 3;
            }
            0x20 => {
                if i + 4 > buf.len() {
                    break;
                }
                i += 4;
            }
            0x30 => {
                if i + 16 > buf.len() {
                    break;
                }
                for c in 0..4 {
                    strow[c] = r_u32(buf, i + c * 4) as i32;
                }
                i += 16;
            }
            0x31 => {
                if i + 16 > buf.len() {
                    break;
                }
                i += 16;
            }
            0x60..=0x7F => {
                let vn = ((cmd >> 2) & 3) as usize;
                let vl = (cmd & 3) as usize;
                let masked = ((cmd >> 4) & 1) != 0;
                let usn = ((imm >> 14) & 1) != 0;
                let addr = (imm & 0x3FF) as usize;
                let count = if num == 0 { 256 } else { num };
                let comps = vn + 1;
                let elem_bytes = if vl == 3 && vn == 3 {
                    2
                } else {
                    comps * (4usize >> vl)
                };
                let payload_bytes = count * elem_bytes;
                let aligned_bytes = (payload_bytes + 3) & !3;
                if i + aligned_bytes > buf.len() {
                    break;
                }
                let src = &buf[i..i + payload_bytes];
                i += aligned_bytes;

                if addr == 0xC0 && vl == 0 && comps >= 2 && count >= 1 {
                    let g0 = r_u32(src, 0);
                    gif_nloop = (g0 & 0x7FFF) as usize;
                } else if masked && vn == 0 && vl == 2 && (0x40..0x80).contains(&addr) {
                    strip_bytes.extend_from_slice(src);
                } else if addr < 0x40 && comps >= 3 {
                    has_pos = true;
                    for k in 0..count {
                        let slot = addr + k;
                        let v = decode_vec3(src, k, comps, vl, usn, stmod, &mut strow, pos_scale);
                        if slot < 64 {
                            pos_mem[slot] = v;
                            max_vert = max_vert.max(slot + 1);
                        }
                    }
                } else if (0x40..0x80).contains(&addr) && comps >= 2 {
                    has_uv = true;
                    let uv_mod = if vl == 0 { 0 } else { stmod };
                    for k in 0..count {
                        let slot = (addr - 0x40) + k;
                        let uv = decode_uv(src, k, comps, vl, usn, uv_mod, &mut strow);
                        if slot < 64 {
                            uv_mem[slot] = uv;
                        }
                    }
                } else if (0x80..0xC0).contains(&addr) {
                    if comps == 4 && vl == 2 {
                        has_col = true;
                        for k in 0..count {
                            let slot = (addr - 0x80) + k;
                            let o = k * 4;
                            if slot < 64 {
                                col_mem[slot] = [
                                    (src[o] as f32 / 128.0).clamp(0.0, 2.0),
                                    (src[o + 1] as f32 / 128.0).clamp(0.0, 2.0),
                                    (src[o + 2] as f32 / 128.0).clamp(0.0, 2.0),
                                    (src[o + 3] as f32 / 128.0).clamp(0.0, 1.0),
                                ];
                            }
                        }
                    } else if comps >= 3 {
                        has_nrm = true;
                        let nscale = match vl {
                            0 => 1.0,
                            1 => 1.0 / 4096.0,
                            2 => 1.0 / 127.0,
                            _ => 1.0,
                        };
                        let mut dummy_row = [0i32; 4];
                        for k in 0..count {
                            let slot = (addr - 0x80) + k;
                            let n =
                                decode_vec3(src, k, comps, vl, usn, 0, &mut dummy_row, nscale);
                            if slot < 64 {
                                nrm_mem[slot] = normalize(n);
                            }
                        }
                    }
                }
            }
            _ => break,
        }
    }

    if !has_pos || max_vert < 3 {
        return None;
    }
    let vcount = if gif_nloop >= 3 {
        gif_nloop.min(max_vert)
    } else {
        max_vert
    };

    let mut indices = Vec::new();
    let mut parsed_strips = false;
    if strip_bytes.len() >= 2 {
        let num_strips = strip_bytes[0] as usize;
        if num_strips > 0 && 1 + num_strips <= strip_bytes.len() {
            let mut cursor = 0usize;
            let mut ok = true;
            let mut temp = Vec::new();
            for &code in &strip_bytes[1..=num_strips] {
                if code == 0 || code % 3 != 0 {
                    ok = false;
                    break;
                }
                let tri_count = (code / 3) as usize;
                let strip_verts = tri_count + 2;
                if cursor + strip_verts > vcount {
                    ok = false;
                    break;
                }
                emit_tristrip(&mut temp, cursor, strip_verts);
                cursor += strip_verts;
            }
            if ok && !temp.is_empty() {
                indices = temp;
                parsed_strips = true;
            }
        }
    }
    if !parsed_strips {
        emit_tristrip(&mut indices, 0, vcount);
    }

    let mut vertices: Vec<Vertex> = (0..vcount)
        .map(|k| Vertex {
            pos: pos_mem[k],
            normal: nrm_mem[k],
            uv: uv_mem[k],
            color: col_mem[k],
        })
        .collect();

    // Synthesize smooth-ish per-vertex normals when only vertex colors were supplied.
    if !has_nrm {
        let mut accum = vec![[0.0f32; 3]; vcount];
        for tri in indices.chunks_exact(3) {
            let (a, b, c) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
            let e1 = sub(vertices[b].pos, vertices[a].pos);
            let e2 = sub(vertices[c].pos, vertices[a].pos);
            let fnrm = cross(e1, e2);
            for &vi in &[a, b, c] {
                accum[vi][0] += fnrm[0];
                accum[vi][1] += fnrm[1];
                accum[vi][2] += fnrm[2];
            }
        }
        for k in 0..vcount {
            vertices[k].normal = normalize(accum[k]);
        }
    }

    let tex_id = (pflags & 0xFF) as u8;
    let material_id = ((pflags >> 8) / 2) as u8;

    Some(SubMesh {
        vertices,
        indices,
        tex_id,
        material_id,
        texset_id: 0,
        has_normals: has_nrm,
        has_uvs: has_uv,
        has_vertex_color: has_col,
        shape_format,
    })
}

fn emit_tristrip(out: &mut Vec<u32>, start: usize, len: usize) {
    if len < 3 {
        return;
    }
    for k in 0..(len - 2) {
        let (a, b, c) = if k % 2 == 0 {
            (start + k, start + k + 1, start + k + 2)
        } else {
            (start + k, start + k + 2, start + k + 1)
        };
        out.push(a as u32);
        out.push(b as u32);
        out.push(c as u32);
    }
}

#[allow(clippy::too_many_arguments)]
fn decode_vec3(
    src: &[u8],
    k: usize,
    comps: usize,
    vl: usize,
    usn: bool,
    stmod: u16,
    strow: &mut [i32; 4],
    scale: f32,
) -> Vec3 {
    let stride = comps * (4usize >> vl);
    let base = k * stride;
    if vl == 0 && usn && stmod == 0 {
        return [
            r_f32(src, base),
            r_f32(src, base + 4),
            r_f32(src, base + 8),
        ];
    }
    let mut out = [0.0f32; 3];
    for c in 0..3 {
        let raw = read_scalar(src, base, c, vl, usn);
        let val = apply_stmod(raw, stmod, &mut strow[c]);
        out[c] = val as f32 * scale;
    }
    out
}

fn decode_uv(
    src: &[u8],
    k: usize,
    comps: usize,
    vl: usize,
    usn: bool,
    stmod: u16,
    strow: &mut [i32; 4],
) -> Vec2 {
    let stride = comps * (4usize >> vl);
    let base = k * stride;
    if vl == 0 {
        return [r_f32(src, base), r_f32(src, base + 4)];
    }
    let u = apply_stmod(read_scalar(src, base, 0, vl, usn), stmod, &mut strow[0]);
    let v = apply_stmod(read_scalar(src, base, 1, vl, usn), stmod, &mut strow[1]);
    [u as f32 / 4096.0, v as f32 / 4096.0]
}

#[inline]
fn read_scalar(src: &[u8], base: usize, comp: usize, vl: usize, usn: bool) -> i32 {
    match vl {
        0 => r_u32(src, base + comp * 4) as i32,
        1 => {
            if usn {
                r_u16(src, base + comp * 2) as i32
            } else {
                r_i16(src, base + comp * 2) as i32
            }
        }
        2 => {
            let b = src[base + comp];
            if usn {
                b as i32
            } else {
                (b as i8) as i32
            }
        }
        _ => 0,
    }
}

#[inline]
fn apply_stmod(raw: i32, stmod: u16, row: &mut i32) -> i32 {
    match stmod {
        1 => raw.wrapping_add(*row),
        2 => {
            let next = raw.wrapping_add(*row);
            *row = next;
            next
        }
        _ => raw,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vif_unpack_synthetic_triangle_strip() {
        let mut pkt = Vec::new();
        // GIFTag at 0xC0: nloop = 4
        pkt.extend_from_slice(&((0x68u32 << 24) | (1 << 16) | 0xC0C0).to_le_bytes());
        pkt.extend_from_slice(&0x8004u32.to_le_bytes());
        pkt.extend_from_slice(&0u32.to_le_bytes());
        pkt.extend_from_slice(&0u32.to_le_bytes());
        // UNPACK V3_32 usn=1 n=4 addr=0
        pkt.extend_from_slice(&((0x68u32 << 24) | (4 << 16) | 0xC000).to_le_bytes());
        let pts = [
            [0.0f32, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [1.0, 1.0, 0.0],
        ];
        for p in pts {
            for c in p {
                pkt.extend_from_slice(&c.to_le_bytes());
            }
        }
        // Masked S_8 at 0x40: [1 strip, 6 (= 2 tris * 3)]
        pkt.extend_from_slice(&((0x72u32 << 24) | (2 << 16) | 0xC040).to_le_bytes());
        pkt.extend_from_slice(&[1, 6, 0, 0]);

        let sub = unpack_vif_packet(&pkt, 1.0, 0x0201, 0x4001).unwrap();
        assert_eq!(sub.vertices.len(), 4);
        assert_eq!(sub.indices.len(), 6);
        assert_eq!(sub.tex_id, 1);
        assert_eq!(sub.material_id, 1);
    }

    #[test]
    fn refine_wheel_placement_from_specdb_fixes_short_overhang_kei_car() {
        let mut wp = WheelPlacement {
            front_z: -0.58,
            rear_z: 0.47,
            half_track: 0.63,
            radius_front: 0.31,
            radius_rear: 0.31,
            width_front: 0.22,
            width_rear: 0.24,
        };
        let rec = crate::specdb::CarSpecRecord {
            wheelbase_mm: 2330,
            front_width_mm: 1394,
            rear_width_mm: 1399,
            front_tire_diam_mm: 521,
            rear_tire_diam_mm: 521,
            front_tire_width_mm: 135,
            rear_tire_width_mm: 135,
            ..Default::default()
        };
        let bounds = Aabb {
            min: [-0.875, -0.05, -1.613],
            max: [0.875, 1.13, 1.585],
        };
        wp.refine_from_specdb(&rec, bounds);
        assert!((wp.front_z + 1.165).abs() < 1e-4);
        assert!((wp.rear_z - 1.165).abs() < 1e-4);
        assert!((wp.radius_front - 0.2605).abs() < 1e-3);
        assert!((wp.width_front - 0.135).abs() < 1e-3);
        assert!((wp.half_track - 0.63075).abs() < 2e-3);
    }

    #[test]
    fn vls0_and_env0_parse_synthetic_chunks() {
        // Synthetic Vls0: 2 nodes, list at 0x40 and 0x50, node table at 0x60.
        let mut v = vec![0u8; 0x80];
        v[0..4].copy_from_slice(b"Vls0");
        v[0x14..0x18].copy_from_slice(&(0x80u32).to_le_bytes());
        v[0x30..0x34].copy_from_slice(&(2u32).to_le_bytes());
        v[0x34..0x38].copy_from_slice(&(0x60u32).to_le_bytes());
        v[0x40..0x42].copy_from_slice(&(2u16).to_le_bytes());
        v[0x42..0x44].copy_from_slice(&(1u16).to_le_bytes());
        v[0x44..0x46].copy_from_slice(&(3u16).to_le_bytes());
        v[0x50..0x52].copy_from_slice(&(1u16).to_le_bytes());
        v[0x52..0x54].copy_from_slice(&(2u16).to_le_bytes());
        // Node 0 at (10, 20)
        v[0x60..0x64].copy_from_slice(&(0x40u32).to_le_bytes());
        v[0x64..0x68].copy_from_slice(&(10.0f32).to_le_bytes());
        v[0x6C..0x70].copy_from_slice(&(20.0f32).to_le_bytes());
        // Node 1 at (50, 20)
        v[0x70..0x74].copy_from_slice(&(0x50u32).to_le_bytes());
        v[0x74..0x78].copy_from_slice(&(50.0f32).to_le_bytes());
        v[0x7C..0x80].copy_from_slice(&(20.0f32).to_le_bytes());

        let vls = Vls0::parse(&v).expect("parse vls0");
        assert_eq!(vls.nodes.len(), 2);
        assert_eq!(vls.nodes[0].models, vec![1, 3]);
        assert_eq!(vls.nearest_pair(12.0, 21.0, 100.0), Some((0, 1)));
        assert_eq!(vls.nearest_pair(500.0, 500.0, 100.0), None);

        // Synthetic Env0.
        let mut e = vec![0u8; 0x100];
        e[0..4].copy_from_slice(b"Env0");
        e[0x20..0x24].copy_from_slice(&(5000.0f32).to_le_bytes());
        for (i, f) in [0.7f32, 0.72, 0.68, 1.0].iter().enumerate() {
            e[0x60 + i * 4..0x64 + i * 4].copy_from_slice(&f.to_le_bytes());
        }
        for (i, f) in [0.9f32, 0.85, 0.88, 1.0].iter().enumerate() {
            e[0x80 + i * 4..0x84 + i * 4].copy_from_slice(&f.to_le_bytes());
        }
        for (i, f) in [-0.6f32, 0.8, 0.0].iter().enumerate() {
            e[0xD0 + i * 4..0xD4 + i * 4].copy_from_slice(&f.to_le_bytes());
        }
        let env = parse_env0(&e).expect("parse env0");
        assert!((env.sun_dir[1] - 0.8).abs() < 1e-4);
        assert_eq!(env.far_clip, 5000.0);

        // Night Env0 with zero sun vector and tiny negative RGB clamp.
        let mut n = vec![0u8; 0x100];
        n[0..4].copy_from_slice(b"Env0");
        n[0x20..0x24].copy_from_slice(&(3000.0f32).to_le_bytes());
        for (i, f) in [0.10f32, 0.10, 0.10, 1.0].iter().enumerate() {
            n[0x60 + i * 4..0x64 + i * 4].copy_from_slice(&f.to_le_bytes());
        }
        for (i, f) in [-0.01f32, 0.05, 0.08, 1.0].iter().enumerate() {
            n[0x80 + i * 4..0x84 + i * 4].copy_from_slice(&f.to_le_bytes());
        }
        let nenv = parse_env0(&n).expect("parse night env0");
        assert_eq!(nenv.sun_dir, [0.0, 0.0, 0.0]);
        assert_eq!(nenv.sky_horizon[0], 0.0);
    }

    #[test]
    fn eval_default_model_draws_handles_switch_and_jmp() {
        let mut buf = vec![0u8; 0xC0];
        buf[0..4].copy_from_slice(b"MDLS");
        let blen = buf.len() as u32;
        buf[4..8].copy_from_slice(&blen.to_le_bytes());
        buf[0x16..0x18].copy_from_slice(&1u16.to_le_bytes()); // model_count = 1
        buf[0x38..0x3C].copy_from_slice(&0x50u32.to_le_bytes()); // models_off
        buf[0x50 + 24..0x50 + 28].copy_from_slice(&0x80u32.to_le_bytes()); // model[0].cmd_off
        // Bytecode at 0x80:
        //   0x00: 04 01             DRAW 1
        //   0x02: 06 07 00 02       SWITCH var=7 cnt=2 (tbl = 0x06)
        //   0x06: 04 00 08 00       case0 -> 0x06+4=0x0a, case1 -> 0x08+8=0x10
        //   0x0a: 04 02             DRAW 2 (case 0)
        //   0x0c: 08 03             JMP8 +3 -> 0x0d+3=0x10
        //   0x0e: 04 03             DRAW 3 (skipped case 1)
        //   0x10: 04 04             DRAW 4
        //   0x12: 2b 05 04 05       BIND_TS 5, DRAW 5
        //   0x16: 00                END
        let code: &[u8] = &[
            0x04, 0x01, 0x06, 0x07, 0x00, 0x02, 0x04, 0x00, 0x08, 0x00, 0x04, 0x02, 0x08, 0x03,
            0x04, 0x03, 0x04, 0x04, 0x2B, 0x05, 0x04, 0x05, 0x00,
        ];
        buf[0x80..0x80 + code.len()].copy_from_slice(code);
        let draws = eval_default_model_draws(&buf, 10, 6).expect("clean END");
        let pairs: Vec<(usize, usize)> =
            draws.iter().map(|d| (d.shape_index, d.texset_index)).collect();
        assert_eq!(pairs, vec![(1, 0), (2, 0), (4, 0), (5, 5)]);
    }

    #[test]
    fn eval_default_model_draws_tracks_matrix_stack_and_blend() {
        let mut buf = vec![0u8; 0x100];
        buf[0..4].copy_from_slice(b"MDLS");
        let blen = buf.len() as u32;
        buf[4..8].copy_from_slice(&blen.to_le_bytes());
        buf[0x16..0x18].copy_from_slice(&1u16.to_le_bytes());
        buf[0x38..0x3C].copy_from_slice(&0x50u32.to_le_bytes());
        buf[0x50 + 24..0x50 + 28].copy_from_slice(&0x80u32.to_le_bytes());

        let mut code = Vec::new();
        code.extend_from_slice(&[0x04, 1]); // opaque identity
        code.push(0x0C); // push
        code.push(0x11); // translate (0, 0.5, 2.0)
        for v in [0.0f32, 0.5, 2.0] {
            code.extend_from_slice(&v.to_le_bytes());
        }
        code.push(0x12); // scale (-1, 1, -1)
        for v in [-1.0f32, 1.0, -1.0] {
            code.extend_from_slice(&v.to_le_bytes());
        }
        code.extend_from_slice(&[0x1B, 0x04, 2]); // blended + transformed
        code.push(0x0D); // pop
        code.extend_from_slice(&[0x1A, 0x43, 0x54, 0, 0, 0, 0, 0, 0, 0, 0, 0x48, 0, 0]);
        code.push(0x15);
        code.extend_from_slice(&90.0f32.to_le_bytes());
        code.extend_from_slice(&[0x4F, 0x04, 3, 0x4E, 0x04, 4, 0x00]);
        buf[0x80..0x80 + code.len()].copy_from_slice(&code);

        let draws = eval_default_model_draws(&buf, 8, 2).expect("clean END");
        assert_eq!(draws.len(), 4);
        assert!(!draws[0].blend && !draws[0].has_matrix);
        assert!(draws[1].blend && draws[1].has_matrix);
        let p = draws[1].matrix.transform_point([0.1, 0.0, 0.0]);
        assert!((p[0] + 0.1).abs() < 1e-4 && (p[1] - 0.5).abs() < 1e-4 && (p[2] - 2.0).abs() < 1e-4);
        assert!(!draws[2].blend && draws[2].cull_flip);
        assert!(!draws[3].cull_flip);
    }

    #[test]
    fn strips_only_unreferenced_giant_flat_0x4020_stencil() {
        let make_shape = |idx: usize, fmt: u16, min: Vec3, max: Vec3| Shape {
            source_index: idx,
            format: fmt,
            pos_scale: 1.0,
            vm_blend: false,
            packets: Vec::new(),
            bounds: Aabb { min, max },
        };
        let mut ms = ModelSet {
            models: vec![ModelNode {
                sphere: [0.0; 4],
                draws: vec![DrawCall { shape_index: 1, texset_index: 0 }],
            }],
            shapes: vec![
                make_shape(0, 0x4020, [-2000.0, 0.0, -1500.0], [2000.0, 0.0, 1500.0]),
                make_shape(1, 0x4020, [-2000.0, 0.0, -1500.0], [2000.0, 0.0, 1500.0]),
                make_shape(2, 0x4020, [-5.0, 0.0, -5.0], [5.0, 8.0, 5.0]),
                make_shape(3, 0x4000, [-2000.0, 0.0, -1500.0], [2000.0, 0.0, 1500.0]),
            ],
            materials: Vec::new(),
            texture_sets: Vec::new(),
            bounds: Aabb::EMPTY,
        };
        strip_unreferenced_flat_stencils(&mut ms);
        let kept: Vec<usize> = ms.shapes.iter().map(|s| s.source_index).collect();
        assert_eq!(kept, vec![1, 2, 3]);
    }
}
