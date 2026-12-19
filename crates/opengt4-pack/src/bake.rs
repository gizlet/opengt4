//! Shared CPU-side mesh batching, 8px-padded wrapped/clamped shelf texture atlas packing,
//! per-source-texture QEM decimation, spatial course chunking, and `Vls0` visibility bitmask
//! propagation. Used both by `opengt4-gfx` (direct ISO/v1 runtime upload) and `opengt4-pack` v2
//! (offline `.og4tex` / `.og4msh` baking).

use std::collections::{BTreeMap, HashMap, HashSet};

use game_kit_pack::meshopt::{decimate_qem, weld_vertices, MeshVertex, QemConfig, WeldConfig};
use opengt4_formats::math::{Aabb, Vec3, Vec4};
use opengt4_formats::mdls::{Material, ModelSet, Vls0};
use opengt4_formats::tex1::{DecodedTexture, WrapMode};

const ATLAS_MAX_DIM: u32 = 1024;
const ATLAS_CLAMP_COURSE_DIM: u32 = 2048;
const ATLAS_MAX_TILE: u32 = 512;
const ATLAS_PAD_CLAMP: u32 = 4;
const ATLAS_PAD_WRAP: u32 = 8;
/// Repeating textures with at least this many triangles (asphalt, grass, gravel, long walls) stay
/// standalone with hardware `Wrap::Repeat` and full mipchains so fast implicit-LOD `textureSample`
/// handles ~95% of screen pixels instead of explicit-gradient `textureSampleGrad` on TBDR GPUs.
const WRAP_ATLAS_MAX_TRIS: usize = 800;
const COURSE_CHUNK_COMPACT: f32 = 96.0;
const COURSE_CHUNK_LARGE: f32 = 160.0;
const WHITE_TILE_DIM: u32 = 16;

/// CPU-side baked vertex before compact 40-byte GPU upload or `.og4msh` serialization.
///
/// RGB is encoded on PS2's native `[0..=255] / 128.0` scale (`128 == 1.0`) so
/// overbright pre-baked PS2 vertex colors survive without clipping; alpha is
/// encoded on `[0..=255] / 255.0`.
///
/// `uv_rect` stores `(u0, v0, ±uw, ±vh)` quantized to `Short4Norm` (`/32767.0`):
/// positive `z`/`w` wraps that axis via `fract()`; negative `z`/`w` clamps to `[0, 1]`.
/// `spec` stores per-vertex specular factor `[0..=255]` (`0.0..=1.0`), allowing matte and
/// metallic/glossy surfaces to merge into a single draw call.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BakedVertex {
    pub pos: [f32; 3],
    pub normal: [f32; 3],
    pub uv: [f32; 2],
    pub color: [u8; 4],
    pub uv_rect: [i16; 4],
    pub spec: u8,
}

impl BakedVertex {
    pub const FULL_CLAMP_RECT: [i16; 4] = [0, 0, -32767, -32767];
    pub const FULL_REPEAT_RECT: [i16; 4] = [0, 0, 32767, 32767];

    #[inline]
    pub fn full_rect(clamp_s: bool, clamp_t: bool) -> [i16; 4] {
        [
            0,
            0,
            if clamp_s { -32767 } else { 32767 },
            if clamp_t { -32767 } else { 32767 },
        ]
    }

    #[inline]
    pub fn encode_color(rgba: Vec4) -> [u8; 4] {
        [
            (rgba[0].clamp(0.0, 2.0) * 128.0).round().min(255.0) as u8,
            (rgba[1].clamp(0.0, 2.0) * 128.0).round().min(255.0) as u8,
            (rgba[2].clamp(0.0, 2.0) * 128.0).round().min(255.0) as u8,
            (rgba[3].clamp(0.0, 1.0) * 255.0).round().min(255.0) as u8,
        ]
    }

    #[inline]
    pub fn decode_color(c: [u8; 4]) -> Vec4 {
        [
            c[0] as f32 / 128.0,
            c[1] as f32 / 128.0,
            c[2] as f32 / 128.0,
            c[3] as f32 / 255.0,
        ]
    }
}

/// CPU-side linear RGBA8 texture ready for GPU upload or ETC2 compression.
#[derive(Debug, Clone)]
pub struct BakedTexture {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    /// True when the draw calls sampling this texture read its alpha channel.
    pub has_alpha: bool,
    pub clamp_s: bool,
    pub clamp_t: bool,
    /// True when this texture is a wrapped-tile shelf atlas requiring `textureSampleGrad`
    /// and a per-vertex `uv_rect` (clamped atlases pre-remap UVs and set this `false`).
    pub is_atlas: bool,
    /// FNV-1a 64-bit hash over `(width, height, has_alpha, rgba)`.
    pub content_hash: u64,
}

impl BakedTexture {
    pub fn new(
        width: u32,
        height: u32,
        rgba: Vec<u8>,
        has_alpha: bool,
        clamp_s: bool,
        clamp_t: bool,
        is_atlas: bool,
    ) -> Self {
        let content_hash = hash_rgba(width, height, has_alpha, &rgba);
        Self {
            width,
            height,
            rgba,
            has_alpha,
            clamp_s,
            clamp_t,
            is_atlas,
            content_hash,
        }
    }
}

/// Single batched indexed draw call referencing an entry in a companion texture table.
#[derive(Debug, Clone)]
pub struct BakedDraw {
    pub index_offset: u32,
    pub index_count: u32,
    /// Index into the mesh's companion texture array, or `u32::MAX` for untextured white.
    pub texture_index: u32,
    /// `0` = opaque, `1` = cutout, `2` = alpha blend.
    pub alpha_mode: u8,
    pub specular: Vec3,
    pub unlit: bool,
    pub bounds: Aabb,
    /// Per-`VlsNode` visibility bitmask. Empty means always visible (frustum-culled only).
    pub vls_mask: Vec<u64>,
}

/// Indexed, atlased, batched mesh ready for immediate upload or `.og4msh` serialization.
#[derive(Debug, Clone, Default)]
pub struct BakedMesh {
    pub vertices: Vec<BakedVertex>,
    pub indices: Vec<u32>,
    pub draws: Vec<BakedDraw>,
}

pub struct BakeOptions<'a> {
    pub is_course: bool,
    pub include_aux: bool,
    pub skip_shapes: &'a HashSet<usize>,
    pub unlit_all: bool,
    /// Optional per-source-texture cap (`0` = unlimited).
    pub max_tex_dim: u32,
    /// Enable 128 m spatial chunking on courses for tighter frustum culling.
    pub chunk_course: bool,
    /// Optional `Vls0` visibility table paired with `model_sets[0]`.
    pub vls: Option<&'a Vls0>,
    /// Pack `<= 512 px` textures (both clamped and repeating) into padded shelf atlases.
    pub build_atlas: bool,
    /// Reserve a 16×16 white tile in opaque pool 0 even when no untextured packet was seen
    /// (used so procedurally fitted alloy rims merge into the tire's single atlas draw).
    pub force_white_tile: bool,
    /// Primary per-source-texture QEM triangle retention ratio (`< 0.98` enables decimation
    /// before merging into atlas buckets so `uv_rect` and `spec` are never crossed).
    pub lod_ratio: f32,
    /// Optional secondary QEM LOD ratio (e.g. `Some(0.40)` for distant car `lod1`) sharing the
    /// exact same baked texture atlases and `uv_rect`s.
    pub secondary_lod_ratio: Option<f32>,
    /// Optional course centerline points used for tiered distance-based LOD retention
    /// (keeps road/curbs/barriers near-full detail while decimating distant scenery).
    pub road_ribbon: Option<&'a [[f32; 3]]>,
}

impl<'a> BakeOptions<'a> {
    pub fn car(skip_shapes: &'a HashSet<usize>, max_tex_dim: u32) -> Self {
        Self {
            is_course: false,
            include_aux: false,
            skip_shapes,
            unlit_all: false,
            max_tex_dim,
            chunk_course: false,
            vls: None,
            build_atlas: true,
            force_white_tile: false,
            lod_ratio: 1.0,
            secondary_lod_ratio: None,
            road_ribbon: None,
        }
    }

    pub fn course(empty: &'a HashSet<usize>, max_tex_dim: u32, vls: Option<&'a Vls0>) -> Self {
        Self {
            is_course: true,
            include_aux: true,
            skip_shapes: empty,
            unlit_all: false,
            max_tex_dim,
            chunk_course: true,
            vls,
            build_atlas: true,
            force_white_tile: false,
            lod_ratio: 1.0,
            secondary_lod_ratio: None,
            road_ribbon: None,
        }
    }
}

pub struct BakeOutput {
    pub mesh: BakedMesh,
    /// Optional secondary decimated LOD mesh sharing `textures`.
    pub lod1: Option<BakedMesh>,
    pub textures: Vec<BakedTexture>,
    /// Opaque pool-0 white tile `(texture_index, white_uv, uv_rect)` when packed into an atlas.
    pub white_tile: Option<(u32, [f32; 2], [i16; 4])>,
    pub raw_textures_used: usize,
    pub raw_textures_atlased: usize,
}

type TexRef = (usize, usize, usize); // (ms_idx, ts_idx, tex_idx)

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum SrcKey {
    Tex(usize, usize, usize),
    White,
}

#[derive(Clone, Copy)]
struct TexUsage {
    min_u: f32,
    max_u: f32,
    min_v: f32,
    max_v: f32,
    /// `0` = opaque only, `1` = cutout, `2` = translucent.
    alpha_pool: u8,
    finite: bool,
    tris: usize,
}

impl Default for TexUsage {
    fn default() -> Self {
        Self {
            min_u: f32::INFINITY,
            max_u: f32::NEG_INFINITY,
            min_v: f32::INFINITY,
            max_v: f32::NEG_INFINITY,
            alpha_pool: 0,
            finite: true,
            tris: 0,
        }
    }
}

#[derive(Clone, Copy)]
enum TexMode {
    /// Standalone texture (full hardware mipchain & hardware wrap mode).
    Standalone,
    /// Clamped/single-tile shelf atlas: UVs are pre-remapped into `(u_off, u_scl, v_off, v_scl)`
    /// at bake time and sampled with fast implicit-LOD `textureSample`.
    ClampedAtlas([f32; 4]),
    /// Wrapped shelf atlas: UVs stay shifted near 0 and sampled with `textureSampleGrad` via `uv_rect`.
    WrappedAtlas,
}

#[derive(Clone, Copy)]
struct TexMapping {
    out_idx: u32,
    uv_rect: [i16; 4],
    mode: TexMode,
    clamp_s: bool,
    clamp_t: bool,
    /// Integer tile shift applied when the axis is effectively clamped inside `[k, k+1]`.
    uv_shift: [f32; 2],
    has_alpha: bool,
    has_translucent: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct SubKey {
    alpha_mode: u8,
    is_wrapped: bool,
    unlit: bool,
    vls_tag: u8,
    tex_idx: u32,
    src: SrcKey,
    spec_bucket: u8,
}

struct SubBuf {
    verts: Vec<MeshVertex>,
    indices: Vec<u32>,
    uv_rect: [i16; 4],
    spec_u8: u8,
    specular: Vec3,
    bounds: Aabb,
    vls_always: bool,
    vls_mask: Vec<u64>,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct BatchKey {
    alpha_mode: u8,
    is_wrapped: bool,
    unlit: bool,
    untextured: bool,
    tex_idx: u32,
    vls_tag: u8,
    chunk_x: i16,
    chunk_z: i16,
}

fn compute_vls_tag(mask: &[u64], total_nodes: usize) -> u8 {
    if mask.is_empty() || total_nodes == 0 {
        return 255; // vls_always
    }
    let pop: u32 = mask.iter().map(|w| w.count_ones()).sum();
    if pop == 0 {
        return 253; // never visible
    }
    if (pop as usize) * 2 >= total_nodes {
        return 254; // wide skyline / landmark visible from half or more of the track
    }
    let mut first = 0u32;
    for &w in mask {
        if w != 0 {
            first += w.trailing_zeros();
            break;
        }
        first += 64;
    }
    // Group into coarse 24-node visibility sectors so local props stay VLS-cullable
    // without splitting every 128 m spatial chunk into redundant micro-draws.
    (first / 24).min(252) as u8
}

struct BatchBuf {
    verts: Vec<BakedVertex>,
    indices: Vec<u32>,
    specular: Vec3,
    bounds: Aabb,
    vls_always: bool,
    vls_mask: Vec<u64>,
}

#[inline]
fn pack_snorm16(v: f32) -> i16 {
    (v.clamp(-1.0, 1.0) * 32767.0).round() as i16
}

#[inline]
fn encode_atlas_rect(
    ix: u32,
    iy: u32,
    tw: u32,
    th: u32,
    pw: u32,
    ph: u32,
    clamp_s: bool,
    clamp_t: bool,
) -> [i16; 4] {
    let pwf = pw.max(1) as f32;
    let phf = ph.max(1) as f32;
    let (rx, rz) = if clamp_s {
        let u0 = (ix as f32 + 0.5) / pwf;
        let uw = (tw as f32 - 1.0).max(0.0) / pwf;
        (pack_snorm16(u0), (-pack_snorm16(uw)).min(-1))
    } else {
        let u0 = ix as f32 / pwf;
        let uw = tw as f32 / pwf;
        (pack_snorm16(u0), pack_snorm16(uw).max(1))
    };
    let (ry, rw) = if clamp_t {
        let v0 = (iy as f32 + 0.5) / phf;
        let vh = (th as f32 - 1.0).max(0.0) / phf;
        (pack_snorm16(v0), (-pack_snorm16(vh)).min(-1))
    } else {
        let v0 = iy as f32 / phf;
        let vh = th as f32 / phf;
        (pack_snorm16(v0), pack_snorm16(vh).max(1))
    };
    [rx, ry, rz, rw]
}

fn resolve_tex<'a>(
    ms: &'a ModelSet,
    ms_idx: usize,
    fallback_ts: usize,
    texset_id: usize,
    tex_id: u8,
) -> Option<(TexRef, &'a DecodedTexture)> {
    if tex_id == 0 {
        return None;
    }
    let ti = (tex_id - 1) as usize;
    let pick = |ts_i: usize| -> Option<(TexRef, &'a DecodedTexture)> {
        let dt = ms.texture_sets.get(ts_i)?.textures.get(ti)?;
        if dt.is_all_zero || dt.rgba.is_empty() || dt.width == 0 || dt.height == 0 {
            None
        } else {
            Some(((ms_idx, ts_i, ti), dt))
        }
    };
    pick(texset_id).or_else(|| if texset_id == 0 { pick(fallback_ts) } else { None })
}

/// Classify an axis as `(eff_clamp, integer_shift, in_unit_range)`.
/// `in_unit_range` is true only when all UVs (after `integer_shift`) sit inside `[0, 1]`
/// (with tiny half-texel slack), meaning fast pre-remapped `ClampedAtlas` needs no per-fragment clamp.
fn classify_axis(raw_clamp: bool, finite: bool, lo: f32, hi: f32) -> (bool, f32, bool) {
    let valid = finite && lo.is_finite() && hi.is_finite();
    if raw_clamp {
        let in_unit = valid && lo >= -0.02 && hi <= 1.02;
        return (true, 0.0, in_unit);
    }
    if !valid {
        return (false, 0.0, false);
    }
    // Standard [0, 1] with tiny 0.02 margin for fixed-point half-texel jitter.
    if lo >= -0.02 && hi <= 1.02 {
        return (true, 0.0, true);
    }
    // Repeat-mode textures whose UVs live entirely inside one integer tile [k, k+1]
    // can be shifted into [0, 1] and treated as clamped without losing tiling.
    let k = (lo + 0.02).floor();
    if lo >= k - 0.02 && hi <= k + 1.02 {
        return (true, k, true);
    }
    (false, 0.0, false)
}

/// Bake one or more decoded `ModelSet`s into a single batched [`BakedMesh`] and
/// companion [`BakedTexture`] list (with optional wrapped/clamped shelf-atlas packing
/// and per-source-texture QEM decimation).
pub fn bake_model_sets(model_sets: &[ModelSet], opts: &BakeOptions<'_>) -> BakeOutput {
    let fallback_ts: Vec<usize> = model_sets
        .iter()
        .map(|ms| {
            ms.texture_sets
                .iter()
                .position(|ts| ts.textures.iter().any(|t| !t.is_all_zero && !t.rgba.is_empty()))
                .unwrap_or(0)
        })
        .collect();

    // Pass 1: discover which textures are referenced, their UV bounds, and untextured pools.
    let mut usage: HashMap<TexRef, TexUsage> = HashMap::new();
    let mut has_untextured_pool = [false; 3];
    for (ms_idx, ms) in model_sets.iter().enumerate() {
        for (si, shape) in ms.shapes.iter().enumerate() {
            if opts.skip_shapes.contains(&si) {
                continue;
            }
            let low_fmt = shape.format & 0x0F;
            if !opts.is_course && !opts.include_aux && matches!(low_fmt, 2 | 5) {
                continue;
            }
            let is_car_glass = !opts.is_course && !opts.include_aux && low_fmt == 0;
            if is_car_glass {
                continue;
            }
            for pkt in &shape.packets {
                if pkt.indices.is_empty() {
                    continue;
                }
                let Some((tref, dt)) =
                    resolve_tex(ms, ms_idx, fallback_ts[ms_idx], pkt.texset_id, pkt.tex_id)
                else {
                    let mat: Material = pkt
                        .material_id
                        .checked_sub(1)
                        .and_then(|i| ms.materials.get(i as usize))
                        .copied()
                        .unwrap_or_default();
                    let a = if mat.diffuse[3] <= 0.01 { 1.0 } else { mat.diffuse[3] };
                    let pool = if !opts.is_course && a < 0.90 {
                        2
                    } else {
                        0
                    };
                    has_untextured_pool[pool] = true;
                    continue;
                };
                let entry = usage.entry(tref).or_default();
                entry.tris += pkt.indices.len() / 3;
                let pool = if opts.is_course {
                    if dt.has_translucent {
                        2
                    } else if dt.has_alpha {
                        1
                    } else {
                        0
                    }
                } else if shape.vm_blend && dt.has_alpha {
                    2
                } else if dt.has_alpha {
                    1
                } else {
                    0
                };
                entry.alpha_pool = entry.alpha_pool.max(pool);
                for v in &pkt.vertices {
                    if !v.uv[0].is_finite() || !v.uv[1].is_finite() {
                        entry.finite = false;
                    } else {
                        entry.min_u = entry.min_u.min(v.uv[0]);
                        entry.max_u = entry.max_u.max(v.uv[0]);
                        entry.min_v = entry.min_v.min(v.uv[1]);
                        entry.max_v = entry.max_v.max(v.uv[1]);
                    }
                }
            }
        }
    }

    // Pass 2: downscale used textures if needed, classify atlasable vs standalone, and pack.
    struct PreparedTex {
        tref: Option<TexRef>, // None for synthetic 16×16 white tile
        w: u32,
        h: u32,
        rgba: Vec<u8>,
        has_alpha: bool,
        has_translucent: bool,
        raw_clamp_s: bool,
        raw_clamp_t: bool,
        eff_clamp_s: bool,
        eff_clamp_t: bool,
        alpha_pool: u8,
        uv_shift: [f32; 2],
        /// `0` = standalone, `1` = clamped atlas (fast `textureSample`), `2` = wrapped atlas.
        bucket_kind: u8,
    }

    let mut prepared: Vec<PreparedTex> = Vec::with_capacity(usage.len() + 3);
    let mut sorted_refs: Vec<TexRef> = usage.keys().copied().collect();
    sorted_refs.sort_unstable();
    for tref in sorted_refs {
        let u = usage[&tref];
        let dt = &model_sets[tref.0].texture_sets[tref.1].textures[tref.2];
        let (w, h, rgba) = resize_down_if_needed(dt.width, dt.height, &dt.rgba, opts.max_tex_dim);
        let raw_clamp_s = dt.wrap_s == WrapMode::Clamp;
        let raw_clamp_t = dt.wrap_t == WrapMode::Clamp;
        let (eff_clamp_s, ku, in_unit_s) = classify_axis(raw_clamp_s, u.finite, u.min_u, u.max_u);
        let (eff_clamp_t, kv, in_unit_t) = classify_axis(raw_clamp_t, u.finite, u.min_v, u.max_v);
        let fast_clamped = eff_clamp_s && eff_clamp_t && in_unit_s && in_unit_t;
        let clamp_dim = if opts.is_course { ATLAS_CLAMP_COURSE_DIM } else { ATLAS_MAX_DIM };
        let bucket_kind = if !opts.build_atlas || w > ATLAS_MAX_TILE || h > ATLAS_MAX_TILE {
            0
        } else if fast_clamped
            && (w + 2 * ATLAS_PAD_CLAMP) <= clamp_dim
            && (h + 2 * ATLAS_PAD_CLAMP) <= clamp_dim
        {
            1
        } else if u.tris < WRAP_ATLAS_MAX_TRIS
            && (w + 2 * ATLAS_PAD_WRAP) <= ATLAS_MAX_DIM
            && (h + 2 * ATLAS_PAD_WRAP) <= ATLAS_MAX_DIM
        {
            2
        } else {
            0
        };
        prepared.push(PreparedTex {
            tref: Some(tref),
            w,
            h,
            rgba,
            has_alpha: dt.has_alpha,
            has_translucent: dt.has_translucent,
            raw_clamp_s,
            raw_clamp_t,
            eff_clamp_s,
            eff_clamp_t,
            alpha_pool: u.alpha_pool,
            uv_shift: [ku, kv],
            bucket_kind,
        });
    }

    let raw_textures_used = prepared.len();
    let mut clamp_pools: [Vec<usize>; 3] = [Vec::new(), Vec::new(), Vec::new()];
    let mut wrap_pools: [Vec<usize>; 3] = [Vec::new(), Vec::new(), Vec::new()];
    let mut standalone: Vec<usize> = Vec::new();
    for (idx, pt) in prepared.iter().enumerate() {
        let p = pt.alpha_pool as usize;
        match pt.bucket_kind {
            1 => clamp_pools[p].push(idx),
            2 => wrap_pools[p].push(idx),
            _ => standalone.push(idx),
        }
    }

    // Inject a 16×16 white tile into any non-empty pool that also has untextured geometry
    // (prefer clamped pool so untextured parts stay on the fast `textureSample` pipeline).
    if opts.build_atlas {
        for pool_idx in 0..3 {
            let want_white =
                has_untextured_pool[pool_idx] || (pool_idx == 0 && opts.force_white_tile);
            if !want_white {
                continue;
            }
            let target_is_clamp = if !clamp_pools[pool_idx].is_empty() {
                true
            } else if !wrap_pools[pool_idx].is_empty() {
                false
            } else {
                continue;
            };
            let widx = prepared.len();
            prepared.push(PreparedTex {
                tref: None,
                w: WHITE_TILE_DIM,
                h: WHITE_TILE_DIM,
                rgba: vec![255u8; (WHITE_TILE_DIM * WHITE_TILE_DIM * 4) as usize],
                has_alpha: pool_idx > 0,
                has_translucent: pool_idx == 2,
                raw_clamp_s: true,
                raw_clamp_t: true,
                eff_clamp_s: true,
                eff_clamp_t: true,
                alpha_pool: pool_idx as u8,
                uv_shift: [0.0, 0.0],
                bucket_kind: if target_is_clamp { 1 } else { 2 },
            });
            if target_is_clamp {
                clamp_pools[pool_idx].push(widx);
            } else {
                wrap_pools[pool_idx].push(widx);
            }
        }
    }

    // Don't wrap a singleton pool into a padded atlas page (saves VRAM when only 1 tile exists).
    for pool in clamp_pools.iter_mut().chain(wrap_pools.iter_mut()) {
        if pool.len() == 1 {
            standalone.push(pool.pop().unwrap());
        }
    }

    let mut out_textures: Vec<BakedTexture> = Vec::new();
    let mut tex_map: HashMap<TexRef, TexMapping> = HashMap::with_capacity(prepared.len());
    // (tex_idx, white_uv, uv_rect, is_wrapped)
    let mut white_tiles: [Option<(u32, [f32; 2], [i16; 4], bool)>; 3] = [None; 3];
    let mut raw_textures_atlased = 0usize;

    let mut pack_pool = |pool_idx: usize, pool: &mut Vec<usize>, is_wrapped: bool| {
        if pool.is_empty() {
            return;
        }
        let pad = if is_wrapped { ATLAS_PAD_WRAP } else { ATLAS_PAD_CLAMP };
        let max_dim = if is_wrapped {
            ATLAS_MAX_DIM
        } else if opts.is_course {
            ATLAS_CLAMP_COURSE_DIM
        } else {
            ATLAS_MAX_DIM
        };
        pool.sort_by(|&a, &b| {
            prepared[b]
                .h
                .cmp(&prepared[a].h)
                .then_with(|| prepared[b].w.cmp(&prepared[a].w))
                .then_with(|| prepared[a].tref.cmp(&prepared[b].tref))
        });

        struct ShelfPage {
            cur_x: u32,
            cur_y: u32,
            row_h: u32,
            used_w: u32,
            used_h: u32,
            placements: Vec<(usize, u32, u32)>,
        }
        let mut pages: Vec<ShelfPage> = Vec::new();

        for &pidx in pool.iter() {
            let tw = prepared[pidx].w;
            let th = prepared[pidx].h;
            let slot_w = if is_wrapped { align8(tw + 2 * pad) } else { align4(tw + 2 * pad) };
            let slot_h = if is_wrapped { align8(th + 2 * pad) } else { align4(th + 2 * pad) };
            let mut placed = false;
            for page in &mut pages {
                if page.cur_x + slot_w <= max_dim
                    && page.cur_y + slot_h.max(page.row_h) <= max_dim
                {
                    page.placements.push((pidx, page.cur_x + pad, page.cur_y + pad));
                    page.cur_x += slot_w;
                    page.row_h = page.row_h.max(slot_h);
                    page.used_w = page.used_w.max(page.cur_x);
                    page.used_h = page.used_h.max(page.cur_y + page.row_h);
                    placed = true;
                    break;
                }
                let next_y = page.cur_y + page.row_h;
                if slot_w <= max_dim && next_y + slot_h <= max_dim {
                    page.cur_y = next_y;
                    page.cur_x = slot_w;
                    page.row_h = slot_h;
                    page.placements.push((pidx, pad, next_y + pad));
                    page.used_w = page.used_w.max(slot_w);
                    page.used_h = page.used_h.max(next_y + slot_h);
                    placed = true;
                    break;
                }
            }
            if !placed {
                pages.push(ShelfPage {
                    cur_x: slot_w,
                    cur_y: 0,
                    row_h: slot_h,
                    used_w: slot_w,
                    used_h: slot_h,
                    placements: vec![(pidx, pad, pad)],
                });
            }
        }

        let need_alpha = pool_idx > 0;
        for page in pages {
            let pw = align16(page.used_w).clamp(16, max_dim);
            let ph = align16(page.used_h).clamp(16, max_dim);
            let mut buf = vec![0u8; (pw * ph * 4) as usize];
            if !need_alpha {
                for px in buf.chunks_exact_mut(4) {
                    px[3] = 255;
                }
            }
            let out_idx = out_textures.len() as u32;
            for (pidx, ix, iy) in page.placements {
                let pt = &prepared[pidx];
                blit_padded(
                    &mut buf,
                    pw,
                    ph,
                    &pt.rgba,
                    pt.w,
                    pt.h,
                    ix,
                    iy,
                    pad,
                    is_wrapped && !pt.eff_clamp_s,
                    is_wrapped && !pt.eff_clamp_t,
                    !need_alpha,
                );
                let rect = if is_wrapped {
                    encode_atlas_rect(ix, iy, pt.w, pt.h, pw, ph, pt.eff_clamp_s, pt.eff_clamp_t)
                } else {
                    BakedVertex::FULL_CLAMP_RECT
                };
                let remap = [
                    (ix as f32 + 0.5) / pw as f32,
                    (pt.w as f32 - 1.0).max(0.0) / pw as f32,
                    (iy as f32 + 0.5) / ph as f32,
                    (pt.h as f32 - 1.0).max(0.0) / ph as f32,
                ];
                let mode = if is_wrapped {
                    TexMode::WrappedAtlas
                } else {
                    TexMode::ClampedAtlas(remap)
                };
                if let Some(tref) = pt.tref {
                    tex_map.insert(
                        tref,
                        TexMapping {
                            out_idx,
                            uv_rect: rect,
                            mode,
                            clamp_s: pt.eff_clamp_s,
                            clamp_t: pt.eff_clamp_t,
                            uv_shift: pt.uv_shift,
                            has_alpha: pt.has_alpha,
                            has_translucent: pt.has_translucent,
                        },
                    );
                    raw_textures_atlased += 1;
                } else {
                    let wuv = if is_wrapped {
                        [0.5, 0.5]
                    } else {
                        [
                            (ix as f32 + pt.w as f32 * 0.5) / pw as f32,
                            (iy as f32 + pt.h as f32 * 0.5) / ph as f32,
                        ]
                    };
                    white_tiles[pool_idx] = Some((out_idx, wuv, rect, is_wrapped));
                }
            }
            out_textures.push(BakedTexture::new(pw, ph, buf, need_alpha, true, true, is_wrapped));
        }
    };

    for pool_idx in 0..3 {
        pack_pool(pool_idx, &mut clamp_pools[pool_idx], false);
        pack_pool(pool_idx, &mut wrap_pools[pool_idx], true);
    }

    for pidx in standalone {
        let pt = &mut prepared[pidx];
        let Some(tref) = pt.tref else {
            continue;
        };
        let need_alpha = pt.alpha_pool > 0;
        let out_idx = out_textures.len() as u32;
        let mut rgba = std::mem::take(&mut pt.rgba);
        if !need_alpha {
            for px in rgba.chunks_exact_mut(4) {
                px[3] = 255;
            }
        }
        out_textures.push(BakedTexture::new(
            pt.w,
            pt.h,
            rgba,
            need_alpha,
            pt.raw_clamp_s,
            pt.raw_clamp_t,
            false,
        ));
        tex_map.insert(
            tref,
            TexMapping {
                out_idx,
                uv_rect: BakedVertex::full_rect(pt.raw_clamp_s, pt.raw_clamp_t),
                mode: TexMode::Standalone,
                clamp_s: pt.raw_clamp_s,
                clamp_t: pt.raw_clamp_t,
                uv_shift: [0.0, 0.0],
                has_alpha: pt.has_alpha,
                has_translucent: pt.has_translucent,
            },
        );
    }

    // Optional Vls0 per-shape visibility bitmasks (for model_sets[0] on courses).
    let shape_masks: Vec<Vec<u64>> = if opts.is_course {
        match (opts.vls, model_sets.first()) {
            (Some(vls), Some(ms0)) => vls.build_shape_masks(ms0),
            _ => Vec::new(),
        }
    } else {
        Vec::new()
    };

    let total_vls_nodes = opts.vls.map_or(0, |v| v.nodes.len());
    // Pass 3: collect vertices per (source texture, specular bucket, VLS sector) BEFORE spatial
    // chunking so QEM welds & decimates across the whole continuous mesh without chunk-seam splits.
    let mut subs: BTreeMap<SubKey, SubBuf> = BTreeMap::new();
    for (ms_idx, ms) in model_sets.iter().enumerate() {
        for (si, shape) in ms.shapes.iter().enumerate() {
            if opts.skip_shapes.contains(&si) {
                continue;
            }
            let low_fmt = shape.format & 0x0F;
            if !opts.is_course && !opts.include_aux && matches!(low_fmt, 2 | 5) {
                continue;
            }
            let is_car_glass = !opts.is_course && !opts.include_aux && low_fmt == 0;
            let s_mask: &[u64] = if ms_idx == 0 {
                shape_masks.get(shape.source_index).map_or(&[], Vec::as_slice)
            } else {
                &[]
            };
            let vls_always = s_mask.is_empty();
            let vls_tag = if opts.is_course {
                compute_vls_tag(s_mask, total_vls_nodes)
            } else {
                255
            };

            for pkt in &shape.packets {
                if pkt.indices.is_empty() {
                    continue;
                }
                let resolved = if !is_car_glass {
                    resolve_tex(ms, ms_idx, fallback_ts[ms_idx], pkt.texset_id, pkt.tex_id)
                        .and_then(|(tref, _)| tex_map.get(&tref).copied().map(|m| (tref, m)))
                } else {
                    None
                };
                let has_tex = resolved.is_some();
                let has_alpha = resolved.is_some_and(|(_, m)| m.has_alpha);
                let has_translucent = resolved.is_some_and(|(_, m)| m.has_translucent);

                let mat: Material = pkt
                    .material_id
                    .checked_sub(1)
                    .and_then(|i| ms.materials.get(i as usize))
                    .copied()
                    .unwrap_or_default();
                let mut diffuse = mat.diffuse;
                // PS2 `Material.diffuse.a == 0.0` signals unset/ignored alpha (not invisible).
                if diffuse[3] <= 0.01 {
                    diffuse[3] = 1.0;
                }
                if is_car_glass {
                    if shape.bounds.max[1] < 0.72 {
                        diffuse = [0.14, 0.18, 0.24, 0.34];
                    } else {
                        diffuse = [0.06, 0.09, 0.14, 0.76];
                    }
                } else if diffuse[0].max(diffuse[1]).max(diffuse[2]) < 0.02 {
                    diffuse = [0.76, 0.79, 0.83, 1.0];
                } else if !has_tex && !opts.is_course && pkt.tex_id > 0 {
                    diffuse = [0.68, 0.71, 0.75, 1.0];
                }

                // Encode specular intensity per-vertex (`spec_u8` -> GPU `normal.w`) while
                // keeping `spec_bucket` in `SubKey` so QEM never welds across material finishes.
                let (spec_bucket, spec_u8, specular) = if opts.is_course {
                    (0u8, 64u8, [0.95, 0.97, 1.0])
                } else if is_car_glass {
                    (3u8, 255u8, [0.95, 0.98, 1.0])
                } else {
                    let sl = mat.specular[0]
                        .max(mat.specular[1])
                        .max(mat.specular[2])
                        .clamp(0.18, 1.0);
                    if sl < 0.30 {
                        (0u8, 56u8, [0.95, 0.97, 1.0])
                    } else if sl < 0.65 {
                        (1u8, 128u8, [0.95, 0.97, 1.0])
                    } else {
                        (2u8, 228u8, [0.95, 0.97, 1.0])
                    }
                };

                let alpha_mode: u8 = if is_car_glass
                    || (!opts.is_course && (diffuse[3] < 0.90 || (shape.vm_blend && has_alpha)))
                {
                    2
                } else if opts.is_course && has_translucent {
                    2
                } else if has_alpha {
                    1
                } else {
                    0
                };

                let (src_key, tex_idx, uv_rect, white_uv, is_wrapped) =
                    if let Some((tref, m)) = resolved {
                        (
                            SrcKey::Tex(tref.0, tref.1, tref.2),
                            m.out_idx,
                            m.uv_rect,
                            None,
                            matches!(m.mode, TexMode::WrappedAtlas),
                        )
                    } else if let Some((wt_idx, wuv, wt_rect, wt_wrap)) =
                        white_tiles[alpha_mode as usize]
                    {
                        (SrcKey::White, wt_idx, wt_rect, Some(wuv), wt_wrap)
                    } else {
                        (SrcKey::White, u32::MAX, BakedVertex::FULL_CLAMP_RECT, Some([0.5, 0.5]), false)
                    };

                let mut pkt_bounds = Aabb::EMPTY;
                for v in &pkt.vertices {
                    pkt_bounds.expand(v.pos);
                }

                // Keep wrapped UVs close to 0 per packet so GLES FP16 `mediump` stays sharp.
                let mut pkt_shift = [0.0f32; 2];
                if let Some((_, m)) = resolved {
                    match m.mode {
                        TexMode::ClampedAtlas(_) => pkt_shift = m.uv_shift,
                        TexMode::WrappedAtlas => {
                            if m.clamp_s {
                                pkt_shift[0] = m.uv_shift[0];
                            } else {
                                let min_u = pkt
                                    .vertices
                                    .iter()
                                    .map(|v| v.uv[0])
                                    .filter(|x| x.is_finite())
                                    .fold(f32::INFINITY, f32::min);
                                if min_u.is_finite() {
                                    pkt_shift[0] = min_u.floor();
                                }
                            }
                            if m.clamp_t {
                                pkt_shift[1] = m.uv_shift[1];
                            } else {
                                let min_v = pkt
                                    .vertices
                                    .iter()
                                    .map(|v| v.uv[1])
                                    .filter(|y| y.is_finite())
                                    .fold(f32::INFINITY, f32::min);
                                if min_v.is_finite() {
                                    pkt_shift[1] = min_v.floor();
                                }
                            }
                        }
                        TexMode::Standalone => {}
                    }
                }

                let skey = SubKey {
                    alpha_mode,
                    is_wrapped,
                    unlit: opts.unlit_all,
                    vls_tag,
                    tex_idx,
                    src: src_key,
                    spec_bucket,
                };
                let sub = subs.entry(skey).or_insert_with(|| SubBuf {
                    verts: Vec::new(),
                    indices: Vec::new(),
                    uv_rect,
                    spec_u8,
                    specular,
                    bounds: Aabb::EMPTY,
                    vls_always,
                    vls_mask: Vec::new(),
                });
                sub.bounds.merge(pkt_bounds);
                if !sub.vls_always {
                    if sub.vls_mask.len() < s_mask.len() {
                        sub.vls_mask.resize(s_mask.len(), 0);
                    }
                    for (dst, &src) in sub.vls_mask.iter_mut().zip(s_mask.iter()) {
                        *dst |= src;
                    }
                }

                let base_v = sub.verts.len() as u32;
                let mapping_opt = resolved.map(|(_, m)| m);
                for v in &pkt.vertices {
                    let uv = if let Some(wuv) = white_uv {
                        wuv
                    } else if let Some(m) = mapping_opt {
                        let raw_u = if v.uv[0].is_finite() { v.uv[0] } else { 0.0 };
                        let raw_v = if v.uv[1].is_finite() { v.uv[1] } else { 0.0 };
                        match m.mode {
                            TexMode::ClampedAtlas([uo, us, vo, vs]) => [
                                uo + (raw_u - pkt_shift[0]).clamp(0.0, 1.0) * us,
                                vo + (raw_v - pkt_shift[1]).clamp(0.0, 1.0) * vs,
                            ],
                            // Keep unclamped vertex UVs so the fragment shader applies exact
                            // perspective-correct clamping/wrapping per `uv_rect` sign bit.
                            TexMode::WrappedAtlas => [raw_u - pkt_shift[0], raw_v - pkt_shift[1]],
                            TexMode::Standalone => [raw_u, raw_v],
                        }
                    } else {
                        [0.5, 0.5]
                    };
                    let col = [
                        v.color[0] * diffuse[0],
                        v.color[1] * diffuse[1],
                        v.color[2] * diffuse[2],
                        v.color[3] * diffuse[3],
                    ];
                    sub.verts.push(MeshVertex {
                        pos: v.pos,
                        normal: v.normal,
                        uv,
                        color: BakedVertex::encode_color(col),
                    });
                }
                for &idx in &pkt.indices {
                    sub.indices.push(base_v + idx);
                }
            }
        }
    }

    // Pass 4: weld (and optionally QEM-decimate) per-source-texture sub-buckets, then split
    // triangles into tight spatial chunks and merge into final atlas draw calls.
    let do_chunk = opts.is_course && opts.chunk_course;
    let course_chunk_size = if do_chunk {
        let mut total_b = Aabb::EMPTY;
        for s in subs.values() {
            total_b.merge(s.bounds);
        }
        let span = if total_b.is_valid() {
            (total_b.max[0] - total_b.min[0]).max(total_b.max[2] - total_b.min[2])
        } else {
            1000.0
        };
        if span < 900.0 {
            COURSE_CHUNK_COMPACT
        } else {
            COURSE_CHUNK_LARGE
        }
    } else {
        COURSE_CHUNK_LARGE
    };
    let raw_tris: usize = subs.values().map(|s| s.indices.len() / 3).sum();
    let lod1 = if let Some(sec_ratio) = opts.secondary_lod_ratio {
        if raw_tris >= 300 && sec_ratio < 0.98 {
            let built = finalize_mesh(&subs, opts.is_course, do_chunk, course_chunk_size, sec_ratio);
            if !built.indices.is_empty() && built.indices.len() < (raw_tris * 3 * 88) / 100 {
                Some(built)
            } else {
                None
            }
        } else {
            None
        }
    } else {
        None
    };

    let mesh = finalize_mesh_owned(
        subs,
        opts.is_course,
        do_chunk,
        course_chunk_size,
        opts.lod_ratio,
        opts.road_ribbon,
    );

    BakeOutput {
        mesh,
        lod1,
        textures: out_textures,
        white_tile: white_tiles[0].map(|(i, uv, r, _)| (i, uv, r)),
        raw_textures_used,
        raw_textures_atlased,
    }
}

fn decimate_sub_buf(
    verts: &mut Vec<MeshVertex>,
    indices: &mut Vec<u32>,
    is_course: bool,
    alpha_mode: u8,
    ratio: f32,
    origin: Vec3,
) {
    if indices.len() < 3 {
        return;
    }
    // Always weld duplicate vertices (VIF strips duplicate shared corners) to cut GPU vertex-shader
    // invocations & vertex-fetch DRAM traffic even on un-decimated / small sub-buckets.
    let weld_cfg = if is_course {
        WeldConfig {
            pos_scale: 64.0,
            normal_scale: 8.0,
            uv_scale: 256.0,
        }
    } else {
        WeldConfig {
            pos_scale: 1000.0,
            normal_scale: 32.0,
            uv_scale: 2048.0,
        }
    };
    let _ = weld_vertices(verts, indices, weld_cfg);

    if ratio >= 0.98 {
        return;
    }
    let tris = indices.len() / 3;
    if is_course {
        let (min_src, target, err, max_edge, min_ndot, bmul, min_tris) = match alpha_mode {
            1 => (18, (ratio * 1.05).clamp(0.22, 0.90), 0.30, 22.0, 0.32, 24.0, 8),
            2 => (24, (ratio * 0.85).clamp(0.20, 0.90), 0.32, 24.0, 0.32, 20.0, 12),
            _ => (18, ratio.clamp(0.18, 0.98), 0.36, 28.0, 0.30, 24.0, 10),
        };
        if tris < min_src {
            return;
        }
        let _ = decimate_qem(
            verts,
            indices,
            QemConfig {
                target_ratio: target,
                max_err_dist: err,
                origin,
                max_edge_len: max_edge,
                pos_quant_scale: 64.0,
                edge_len_penalty: 0.0005,
                min_normal_dot: min_ndot,
                min_tri_area2: 1e-5,
                boundary_weight_mul: bmul,
                min_tris,
            },
        );
    } else {
        if tris < 18 {
            return;
        }
        let _ = decimate_qem(
            verts,
            indices,
            QemConfig {
                target_ratio: ratio.clamp(0.18, 0.90),
                max_err_dist: 0.055,
                origin,
                max_edge_len: 0.55,
                pos_quant_scale: 1000.0,
                edge_len_penalty: 0.002,
                min_normal_dot: 0.32,
                min_tri_area2: 1e-7,
                boundary_weight_mul: 16.0,
                min_tris: 8,
            },
        );
    }
}

fn append_sub_to_batch(
    buckets: &mut BTreeMap<BatchKey, BatchBuf>,
    skey: SubKey,
    sub: SubBuf,
    chunk_course: bool,
    chunk_size: f32,
) {
    if sub.indices.is_empty() || skey.vls_tag == 253 {
        // Drop empty buffers and shapes strictly invisible from every VLS node (`pop == 0`).
        return;
    }
    // Always spatially chunk large course geometry (including `vls_always` roads/terrain and
    // courses lacking `Vls0`) so monolithic draws never defeat frustum or distance culling.
    let split_tris = chunk_course
        && (!sub.vls_always
            || sub.bounds.radius() > chunk_size * 0.85
            || sub.indices.len() > 900);
    if !split_tris {
        let bkey = BatchKey {
            alpha_mode: skey.alpha_mode,
            is_wrapped: skey.is_wrapped,
            unlit: skey.unlit,
            vls_tag: skey.vls_tag,
            untextured: skey.tex_idx == u32::MAX,
            tex_idx: skey.tex_idx,
            chunk_x: 0,
            chunk_z: 0,
        };
        let bucket = buckets.entry(bkey).or_insert_with(|| BatchBuf {
            verts: Vec::new(),
            indices: Vec::new(),
            specular: sub.specular,
            bounds: Aabb::EMPTY,
            vls_always: sub.vls_always,
            vls_mask: Vec::new(),
        });
        bucket.bounds.merge(sub.bounds);
        if !bucket.vls_always && !sub.vls_mask.is_empty() {
            if bucket.vls_mask.len() < sub.vls_mask.len() {
                bucket.vls_mask.resize(sub.vls_mask.len(), 0);
            }
            for (dst, &src) in bucket.vls_mask.iter_mut().zip(sub.vls_mask.iter()) {
                *dst |= src;
            }
        }
        let base_v = bucket.verts.len() as u32;
        bucket.verts.reserve(sub.verts.len());
        for mv in sub.verts {
            bucket.verts.push(BakedVertex {
                pos: mv.pos,
                normal: mv.normal,
                uv: mv.uv,
                color: mv.color,
                uv_rect: sub.uv_rect,
                spec: sub.spec_u8,
            });
        }
        bucket.indices.reserve(sub.indices.len());
        for idx in sub.indices {
            bucket.indices.push(base_v + idx);
        }
        return;
    }

    // Distribute individual triangles by centroid into tight spatial cells
    // (avoiding 200 m-wide packet AABB bloat) while deduplicating vertices inside each cell.
    let mut cell_tris: HashMap<(i16, i16), Vec<[u32; 3]>> = HashMap::new();
    let inv_cs = 1.0 / chunk_size.max(32.0);
    for tri in sub.indices.chunks_exact(3) {
        let i0 = tri[0] as usize;
        let i1 = tri[1] as usize;
        let i2 = tri[2] as usize;
        if i0 >= sub.verts.len() || i1 >= sub.verts.len() || i2 >= sub.verts.len() {
            continue;
        }
        let p0 = sub.verts[i0].pos;
        let p1 = sub.verts[i1].pos;
        let p2 = sub.verts[i2].pos;
        let cx = (((p0[0] + p1[0] + p2[0]) * (1.0 / 3.0)) * inv_cs)
            .floor()
            .clamp(-32000.0, 32000.0) as i16;
        let cz = (((p0[2] + p1[2] + p2[2]) * (1.0 / 3.0)) * inv_cs)
            .floor()
            .clamp(-32000.0, 32000.0) as i16;
        cell_tris.entry((cx, cz)).or_default().push([tri[0], tri[1], tri[2]]);
    }

    let mut sorted_cells: Vec<((i16, i16), Vec<[u32; 3]>)> = cell_tris.into_iter().collect();
    sorted_cells.sort_unstable_by_key(|(k, _)| *k);
    for ((chunk_x, chunk_z), tris) in sorted_cells {
        let bkey = BatchKey {
            alpha_mode: skey.alpha_mode,
            is_wrapped: skey.is_wrapped,
            unlit: skey.unlit,
            vls_tag: skey.vls_tag,
            untextured: skey.tex_idx == u32::MAX,
            tex_idx: skey.tex_idx,
            chunk_x,
            chunk_z,
        };
        let bucket = buckets.entry(bkey).or_insert_with(|| BatchBuf {
            verts: Vec::new(),
            indices: Vec::new(),
            specular: sub.specular,
            bounds: Aabb::EMPTY,
            vls_always: sub.vls_always,
            vls_mask: Vec::new(),
        });
        if !bucket.vls_always && !sub.vls_mask.is_empty() {
            if bucket.vls_mask.len() < sub.vls_mask.len() {
                bucket.vls_mask.resize(sub.vls_mask.len(), 0);
            }
            for (dst, &src) in bucket.vls_mask.iter_mut().zip(sub.vls_mask.iter()) {
                *dst |= src;
            }
        }
        let mut remap: HashMap<u32, u32> = HashMap::with_capacity(tris.len());
        bucket.indices.reserve(tris.len() * 3);
        for tri in tris {
            for vi in tri {
                let dst_i = *remap.entry(vi).or_insert_with(|| {
                    let mv = sub.verts[vi as usize];
                    bucket.bounds.expand(mv.pos);
                    let id = bucket.verts.len() as u32;
                    bucket.verts.push(BakedVertex {
                        pos: mv.pos,
                        normal: mv.normal,
                        uv: mv.uv,
                        color: mv.color,
                        uv_rect: sub.uv_rect,
                        spec: sub.spec_u8,
                    });
                    id
                });
                bucket.indices.push(dst_i);
            }
        }
    }
}

fn pack_batches(buckets: BTreeMap<BatchKey, BatchBuf>) -> BakedMesh {
    let mut vertices = Vec::new();
    let mut indices = Vec::new();
    let mut draws = Vec::with_capacity(buckets.len());
    for (key, buf) in buckets {
        if buf.indices.is_empty() {
            continue;
        }
        let base_v = vertices.len() as u32;
        vertices.extend_from_slice(&buf.verts);
        let index_offset = indices.len() as u32;
        for idx in buf.indices {
            indices.push(base_v + idx);
        }
        draws.push(BakedDraw {
            index_offset,
            index_count: indices.len() as u32 - index_offset,
            texture_index: key.tex_idx,
            alpha_mode: key.alpha_mode,
            specular: buf.specular,
            unlit: key.unlit,
            bounds: buf.bounds,
            vls_mask: if buf.vls_always { Vec::new() } else { buf.vls_mask },
        });
    }
    BakedMesh {
        vertices,
        indices,
        draws,
    }
}

fn finalize_mesh(
    subs: &BTreeMap<SubKey, SubBuf>,
    is_course: bool,
    chunk_course: bool,
    chunk_size: f32,
    ratio: f32,
) -> BakedMesh {
    let mut buckets: BTreeMap<BatchKey, BatchBuf> = BTreeMap::new();
    for (&skey, sub) in subs {
        let mut verts = sub.verts.clone();
        let mut indices = sub.indices.clone();
        let origin = if sub.bounds.is_valid() {
            sub.bounds.center()
        } else {
            [0.0; 3]
        };
        decimate_sub_buf(&mut verts, &mut indices, is_course, skey.alpha_mode, ratio, origin);
        append_sub_to_batch(
            &mut buckets,
            skey,
            SubBuf {
                verts,
                indices,
                uv_rect: sub.uv_rect,
                spec_u8: sub.spec_u8,
                specular: sub.specular,
                bounds: sub.bounds,
                vls_always: sub.vls_always,
                vls_mask: sub.vls_mask.clone(),
            },
            chunk_course,
            chunk_size,
        );
    }
    pack_batches(buckets)
}

fn tiered_course_ratio(base_ratio: f32, bounds: Aabb, ribbon: Option<&[[f32; 3]]>) -> f32 {
    if base_ratio >= 0.98 {
        return base_ratio;
    }
    let Some(pts) = ribbon else {
        return base_ratio;
    };
    if pts.is_empty() || !bounds.is_valid() {
        return base_ratio;
    }
    // Shortest XZ distance from `bounds` AABB to any point on the track centerline ribbon.
    let mut min_d2 = f32::INFINITY;
    for p in pts {
        let cx = p[0].clamp(bounds.min[0], bounds.max[0]);
        let cz = p[2].clamp(bounds.min[2], bounds.max[2]);
        let dx = p[0] - cx;
        let dz = p[2] - cz;
        let d2 = dx * dx + dz * dz;
        if d2 < min_d2 {
            min_d2 = d2;
            if d2 <= 1.0 {
                break;
            }
        }
    }
    let span_xz = (bounds.max[0] - bounds.min[0]).max(bounds.max[2] - bounds.min[2]);
    if span_xz > 180.0 {
        // Course-wide meshes (road, grass, walls): QEM preserves UV/curb boundaries with zero
        // error on flat coplanar segments while removing redundant subdivisions.
        return (base_ratio * 0.88).clamp(0.42, 0.72);
    }
    if min_d2 <= 28.0 * 28.0 {
        // Tier 1: local trackside curbs, barriers, pit wall & gantries — crisp road edges while
        // preventing compact bowl circuits from blowing past handheld vertex/tiler budgets.
        (base_ratio * 1.15).clamp(0.62, 0.86)
    } else if min_d2 <= 90.0 * 90.0 {
        // Tier 2: grandstands, trackside buildings & trees.
        (base_ratio * 0.68).clamp(0.28, 0.56)
    } else {
        // Tier 3: distant background terrain & far buildings.
        (base_ratio * 0.38).clamp(0.16, 0.32)
    }
}

fn finalize_mesh_owned(
    subs: BTreeMap<SubKey, SubBuf>,
    is_course: bool,
    chunk_course: bool,
    chunk_size: f32,
    ratio: f32,
    road_ribbon: Option<&[[f32; 3]]>,
) -> BakedMesh {
    let mut buckets: BTreeMap<BatchKey, BatchBuf> = BTreeMap::new();
    for (skey, mut sub) in subs {
        let origin = if sub.bounds.is_valid() {
            sub.bounds.center()
        } else {
            [0.0; 3]
        };
        let eff_ratio = if is_course {
            tiered_course_ratio(ratio, sub.bounds, road_ribbon)
        } else {
            ratio
        };
        decimate_sub_buf(
            &mut sub.verts,
            &mut sub.indices,
            is_course,
            skey.alpha_mode,
            eff_ratio,
            origin,
        );
        append_sub_to_batch(&mut buckets, skey, sub, chunk_course, chunk_size);
    }
    pack_batches(buckets)
}

/// Bake a single `CAR4` embedded wheel `ModelSet` (`shapes[0]` only) normalized into the
/// renderer's unit-wheel space (centered at origin, X width `1.0`, Y/Z radius `1.0`).
/// Merges the fitted matte barrel & metallic alloy rim into the same single draw call as the
/// tire when a shared atlas white tile is present.
pub fn bake_normalized_wheel(ms: &ModelSet, max_tex_dim: u32) -> Option<BakeOutput> {
    let shape0 = ms.shapes.first()?;
    if !shape0.bounds.is_valid() {
        return None;
    }
    let sz = shape0.bounds.size();
    let rad = 0.5 * sz[1].max(sz[2]);
    if sz[0] < 0.05 || rad < 0.12 {
        return None;
    }
    let skip: HashSet<usize> = (1..ms.shapes.len()).collect();
    let mut opts = BakeOptions::car(&skip, max_tex_dim);
    opts.build_atlas = true;
    opts.force_white_tile = true;
    let mut out = bake_model_sets(std::slice::from_ref(ms), &opts);
    if out.mesh.draws.is_empty() || out.mesh.vertices.is_empty() {
        return None;
    }
    let center = shape0.bounds.center();
    let inv_w = 1.0 / sz[0];
    let inv_r = 1.0 / rad;
    let mut pos_x_area = 0.0f32;
    let mut neg_x_area = 0.0f32;
    for v in &out.mesh.vertices {
        if v.pos[0] > center[0] + sz[0] * 0.15 {
            pos_x_area += v.normal[0].max(0.0);
        } else if v.pos[0] < center[0] - sz[0] * 0.15 {
            neg_x_area += (-v.normal[0]).max(0.0);
        }
    }
    let flip_y = neg_x_area > pos_x_area * 1.25;
    let mut new_bounds = Aabb::EMPTY;
    let mut min_r = 1.0f32;
    for v in &mut out.mesh.vertices {
        let mut x = (v.pos[0] - center[0]) * inv_w;
        let y = (v.pos[1] - center[1]) * inv_r;
        let mut z = (v.pos[2] - center[2]) * inv_r;
        if flip_y {
            x = -x;
            z = -z;
            v.normal[0] = -v.normal[0];
            v.normal[2] = -v.normal[2];
        }
        v.pos = [x, y, z];
        // Lift dark PS2 wheel materials (e.g. diffuse=0.15) so rubber sidewalls stay readable.
        let hi = v.color[0].max(v.color[1]).max(v.color[2]);
        if hi > 0 && hi < 72 {
            let scale = 96.0 / hi as f32;
            for c in 0..3 {
                v.color[c] = ((v.color[c] as f32 * scale).round() as u32).min(128) as u8;
            }
        }
        v.color[3] = 255;
        v.spec = 22; // matte rubber tire (~0.09)
        min_r = min_r.min((y * y + z * z).sqrt());
        new_bounds.expand(v.pos);
    }
    for d in &mut out.mesh.draws {
        d.bounds = new_bounds;
        d.specular = [0.95, 0.97, 1.0];
    }
    if min_r > 0.25 {
        let r_rim = (min_r + 0.035).clamp(0.42, 0.82);
        append_fitted_alloy_rim(&mut out.mesh, r_rim, new_bounds, out.white_tile);
    }
    Some(out)
}

fn append_fitted_alloy_rim(
    mesh: &mut BakedMesh,
    r_rim: f32,
    bounds: Aabb,
    white_tile: Option<(u32, [f32; 2], [i16; 4])>,
) {
    let segs = 14usize;
    let r_inner = (r_rim - 0.075).max(0.24);
    let r_hub = (r_rim * 0.30).clamp(0.14, 0.24);
    let r_rotor = (r_inner * 0.82).max(r_hub + 0.08);
    let hw = 0.48f32;
    let barrel_c = BakedVertex::encode_color([0.09, 0.10, 0.12, 1.0]);
    let rim_c = BakedVertex::encode_color([0.56, 0.60, 0.65, 1.0]);
    let rotor_c = BakedVertex::encode_color([0.36, 0.38, 0.42, 1.0]);
    let cap_c = BakedVertex::encode_color([0.16, 0.18, 0.21, 1.0]);
    let (target_tex, wuv, uv_rect) =
        white_tile.unwrap_or((u32::MAX, [0.5, 0.5], BakedVertex::FULL_CLAMP_RECT));
    let barrel_spec = 8u8;
    let metal_spec = 150u8;

    let add_annulus = |verts: &mut Vec<BakedVertex>,
                       indices: &mut Vec<u32>,
                       x: f32,
                       r0: f32,
                       r1: f32,
                       nx: f32,
                       color: [u8; 4],
                       spec: u8| {
        let base = verts.len() as u32;
        for i in 0..=segs {
            let a = (i as f32) * std::f32::consts::TAU / segs as f32;
            let (sa, ca) = a.sin_cos();
            verts.push(BakedVertex {
                pos: [x, ca * r0, sa * r0],
                normal: [nx, 0.0, 0.0],
                uv: wuv,
                color,
                uv_rect,
                spec,
            });
            verts.push(BakedVertex {
                pos: [x, ca * r1, sa * r1],
                normal: [nx, 0.0, 0.0],
                uv: wuv,
                color,
                uv_rect,
                spec,
            });
        }
        for i in 0..segs as u32 {
            let a = base + i * 2;
            indices.extend_from_slice(&[a, a + 1, a + 3, a, a + 3, a + 2]);
        }
    };

    let start = mesh.indices.len() as u32;
    {
        let base = mesh.vertices.len() as u32;
        for i in 0..=segs {
            let a = (i as f32) * std::f32::consts::TAU / segs as f32;
            let (sa, ca) = a.sin_cos();
            let n = [0.0, -ca, -sa];
            mesh.vertices.push(BakedVertex {
                pos: [-hw, ca * r_inner, sa * r_inner],
                normal: n,
                uv: wuv,
                color: barrel_c,
                uv_rect,
                spec: barrel_spec,
            });
            mesh.vertices.push(BakedVertex {
                pos: [hw, ca * r_inner, sa * r_inner],
                normal: n,
                uv: wuv,
                color: barrel_c,
                uv_rect,
                spec: barrel_spec,
            });
        }
        for i in 0..segs as u32 {
            let a = base + i * 2;
            mesh.indices.extend_from_slice(&[a, a + 1, a + 3, a, a + 3, a + 2]);
        }
    }
    add_annulus(&mut mesh.vertices, &mut mesh.indices, -hw, 0.0, r_rim, -1.0, barrel_c, barrel_spec);
    add_annulus(&mut mesh.vertices, &mut mesh.indices, hw, r_inner, r_rim, 1.0, rim_c, metal_spec);
    add_annulus(&mut mesh.vertices, &mut mesh.indices, 0.06, r_hub * 0.65, r_rotor, 1.0, rotor_c, metal_spec);
    add_annulus(&mut mesh.vertices, &mut mesh.indices, hw - 0.02, 0.0, r_hub, 1.0, rim_c, metal_spec);
    add_annulus(&mut mesh.vertices, &mut mesh.indices, hw + 0.005, 0.0, r_hub * 0.50, 1.0, cap_c, metal_spec);
    let spokes = 6usize;
    let w0 = r_hub * 0.38;
    let w1 = r_hub * 0.26;
    for s in 0..spokes {
        let a = (s as f32) * std::f32::consts::TAU / spokes as f32;
        let (sa, ca) = a.sin_cos();
        let (ty, tz) = (-sa, ca);
        let base = mesh.vertices.len() as u32;
        let pts = [
            [hw - 0.03, ca * r_hub + ty * w0, sa * r_hub + tz * w0],
            [hw - 0.03, ca * r_hub - ty * w0, sa * r_hub - tz * w0],
            [hw - 0.07, ca * r_inner - ty * w1, sa * r_inner - tz * w1],
            [hw - 0.07, ca * r_inner + ty * w1, sa * r_inner + tz * w1],
        ];
        for p in pts {
            mesh.vertices.push(BakedVertex {
                pos: p,
                normal: [1.0, 0.0, 0.0],
                uv: wuv,
                color: rim_c,
                uv_rect,
                spec: metal_spec,
            });
        }
        mesh.indices
            .extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    }
    let added = mesh.indices.len() as u32 - start;
    if let Some(last) = mesh.draws.last_mut() {
        if last.alpha_mode == 0
            && !last.unlit
            && last.texture_index == target_tex
            && last.index_offset + last.index_count == start
        {
            last.index_count += added;
            last.bounds.merge(bounds);
            return;
        }
    }
    mesh.draws.push(BakedDraw {
        index_offset: start,
        index_count: added,
        texture_index: target_tex,
        alpha_mode: 0,
        specular: [0.95, 0.97, 1.0],
        unlit: false,
        bounds,
        vls_mask: Vec::new(),
    });
}

/// Repeatedly halve `rgba` with a 2×2 box filter until `w <= max_dim && h <= max_dim`.
pub fn resize_down_if_needed(w: u32, h: u32, rgba: &[u8], max_dim: u32) -> (u32, u32, Vec<u8>) {
    if max_dim == 0 || (w <= max_dim && h <= max_dim) {
        return (w, h, rgba.to_vec());
    }
    let mut cw = w;
    let mut ch = h;
    let mut cur = rgba.to_vec();
    while (cw > max_dim || ch > max_dim) && (cw > 1 || ch > 1) {
        let nw = (cw / 2).max(1);
        let nh = (ch / 2).max(1);
        let mut next = vec![0u8; (nw * nh * 4) as usize];
        for y in 0..nh {
            let sy0 = (y * 2).min(ch - 1);
            let sy1 = (sy0 + 1).min(ch - 1);
            for x in 0..nw {
                let sx0 = (x * 2).min(cw - 1);
                let sx1 = (sx0 + 1).min(cw - 1);
                let i00 = ((sy0 * cw + sx0) * 4) as usize;
                let i10 = ((sy0 * cw + sx1) * 4) as usize;
                let i01 = ((sy1 * cw + sx0) * 4) as usize;
                let i11 = ((sy1 * cw + sx1) * 4) as usize;
                let o = ((y * nw + x) * 4) as usize;
                for c in 0..4 {
                    let sum = cur[i00 + c] as u16
                        + cur[i10 + c] as u16
                        + cur[i01 + c] as u16
                        + cur[i11 + c] as u16;
                    next[o + c] = ((sum + 2) / 4) as u8;
                }
            }
        }
        cw = nw;
        ch = nh;
        cur = next;
    }
    (cw, ch, cur)
}

#[allow(clippy::too_many_arguments)]
fn blit_padded(
    dst: &mut [u8],
    dw: u32,
    dh: u32,
    src: &[u8],
    sw: u32,
    sh: u32,
    ix: u32,
    iy: u32,
    pad: u32,
    wrap_s: bool,
    wrap_t: bool,
    force_opaque: bool,
) {
    let x0 = ix.saturating_sub(pad) as i32;
    let y0 = iy.saturating_sub(pad) as i32;
    let x1 = (ix + sw + pad).min(dw) as i32;
    let y1 = (iy + sh + pad).min(dh) as i32;
    let swi = sw.max(1) as i32;
    let shi = sh.max(1) as i32;
    for dy in y0..y1 {
        let sy = if wrap_t {
            (dy - iy as i32).rem_euclid(shi) as u32
        } else {
            (dy - iy as i32).clamp(0, shi - 1) as u32
        };
        for dx in x0..x1 {
            let sx = if wrap_s {
                (dx - ix as i32).rem_euclid(swi) as u32
            } else {
                (dx - ix as i32).clamp(0, swi - 1) as u32
            };
            let si = ((sy * sw + sx) * 4) as usize;
            let di = ((dy as u32 * dw + dx as u32) * 4) as usize;
            dst[di] = src[si];
            dst[di + 1] = src[si + 1];
            dst[di + 2] = src[si + 2];
            dst[di + 3] = if force_opaque { 255 } else { src[si + 3] };
        }
    }
}

#[inline]
fn align4(v: u32) -> u32 {
    (v + 3) & !3
}

#[inline]
fn align8(v: u32) -> u32 {
    (v + 7) & !7
}

#[inline]
fn align16(v: u32) -> u32 {
    (v + 15) & !15
}

fn hash_rgba(w: u32, h: u32, has_alpha: bool, rgba: &[u8]) -> u64 {
    let mut hsh = 0xcbf2_9ce4_8422_2325u64;
    let mix = |hsh: &mut u64, bytes: &[u8]| {
        for &b in bytes {
            *hsh ^= b as u64;
            *hsh = hsh.wrapping_mul(0x0000_0100_0000_01b3);
        }
    };
    mix(&mut hsh, &w.to_le_bytes());
    mix(&mut hsh, &h.to_le_bytes());
    mix(&mut hsh, &[u8::from(has_alpha)]);
    mix(&mut hsh, rgba);
    hsh
}
