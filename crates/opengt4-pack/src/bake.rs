//! Shared CPU-side mesh batching, 4px-padded shelf texture atlas packing,
//! spatial course chunking, `Vls0` visibility bitmask propagation, and QEM LOD
//! decimation. Used both by `opengt4-gfx` (direct ISO/v1 runtime upload) and
//! `opengt4-pack` v2 (offline `.og4tex` / `.og4msh` baking).

use std::collections::{BTreeMap, HashMap, HashSet};

use game_kit_pack::meshopt::{decimate_qem, weld_vertices, MeshVertex, QemConfig, WeldConfig};
use opengt4_formats::math::{Aabb, Vec3, Vec4};
use opengt4_formats::mdls::{Material, ModelSet, Vls0};
use opengt4_formats::tex1::{DecodedTexture, WrapMode};

const ATLAS_MAX_DIM: u32 = 1024;
const ATLAS_MAX_TILE: u32 = 512;
const ATLAS_PAD: u32 = 4;
const COURSE_CHUNK_SIZE: f32 = 128.0;

/// Compact 36-byte vertex layout (matches `game_kit_pack::meshopt::MeshVertex`).
///
/// RGB is encoded on PS2's native `[0..=255] / 128.0` scale (`128 == 1.0`) so
/// overbright pre-baked PS2 vertex colors survive without clipping; alpha is
/// encoded on `[0..=255] / 255.0`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BakedVertex {
    pub pos: [f32; 3],
    pub normal: [f32; 3],
    pub uv: [f32; 2],
    pub color: [u8; 4],
}

impl BakedVertex {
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
    ) -> Self {
        let content_hash = hash_rgba(width, height, has_alpha, &rgba);
        Self {
            width,
            height,
            rgba,
            has_alpha,
            clamp_s,
            clamp_t,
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
    /// Pack non-wrapping textures (`<= 512 px`) into `1024×1024` padded shelf atlases.
    pub build_atlas: bool,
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
        }
    }
}

pub struct BakeOutput {
    pub mesh: BakedMesh,
    pub textures: Vec<BakedTexture>,
    pub raw_textures_used: usize,
    pub raw_textures_atlased: usize,
}

type TexRef = (usize, usize, usize); // (ms_idx, ts_idx, tex_idx)

#[derive(Clone, Copy)]
struct TexUsage {
    min_u: f32,
    max_u: f32,
    min_v: f32,
    max_v: f32,
    /// `0` = opaque only, `1` = cutout, `2` = translucent.
    alpha_pool: u8,
    finite: bool,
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
        }
    }
}

#[derive(Clone, Copy)]
struct TexMapping {
    out_idx: u32,
    /// If `Some`, shift UV by `(-shift_u, -shift_v)`, clamp to `[0, 1]`, then remap
    /// via `(u_offset, u_scale, v_offset, v_scale)`.
    uv_rect: Option<[f32; 6]>,
    has_alpha: bool,
    has_translucent: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct BatchKey {
    alpha_mode: u8,
    unlit: bool,
    spec_bucket: u8,
    untextured: bool,
    tex_idx: u32,
    chunk_x: i16,
    chunk_z: i16,
}

struct BatchBuf {
    verts: Vec<BakedVertex>,
    indices: Vec<u32>,
    specular: Vec3,
    bounds: Aabb,
    vls_always: bool,
    vls_mask: Vec<u64>,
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

/// Bake one or more decoded `ModelSet`s into a single batched [`BakedMesh`] and
/// companion [`BakedTexture`] list (with optional shelf-atlas packing).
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

    // Pass 1: discover which textures are actually referenced and their UV bounds.
    let mut usage: HashMap<TexRef, TexUsage> = HashMap::new();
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
                    continue;
                };
                let entry = usage.entry(tref).or_default();
                if opts.is_course {
                    let pool = if dt.has_translucent {
                        2
                    } else if dt.has_alpha {
                        1
                    } else {
                        0
                    };
                    entry.alpha_pool = entry.alpha_pool.max(pool);
                }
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
        tref: TexRef,
        w: u32,
        h: u32,
        rgba: Vec<u8>,
        has_alpha: bool,
        has_translucent: bool,
        clamp_s: bool,
        clamp_t: bool,
        alpha_pool: u8,
        uv_shift: [f32; 2],
        atlasable: bool,
    }

    let axis_fits = |clamp: bool, finite: bool, lo: f32, hi: f32| -> Option<f32> {
        if clamp {
            return Some(0.0);
        }
        if !finite || !lo.is_finite() || !hi.is_finite() {
            return None;
        }
        // Standard [0, 1] with tiny 0.02 margin for PS2 fixed-point half-texel jitter.
        if lo >= -0.02 && hi <= 1.02 {
            return Some(0.0);
        }
        // Repeat-mode textures whose UVs live entirely inside one integer tile [k, k+1]
        // (common for PS2 offset/mirrored car decals) can be shifted into [0, 1] losslessly.
        let k = (lo + 0.02).floor();
        if lo >= k - 0.02 && hi <= k + 1.02 {
            return Some(k);
        }
        None
    };

    let mut prepared: Vec<PreparedTex> = Vec::with_capacity(usage.len());
    let mut sorted_refs: Vec<TexRef> = usage.keys().copied().collect();
    sorted_refs.sort_unstable();
    for tref in sorted_refs {
        let u = usage[&tref];
        let dt = &model_sets[tref.0].texture_sets[tref.1].textures[tref.2];
        let (w, h, rgba) = resize_down_if_needed(dt.width, dt.height, &dt.rgba, opts.max_tex_dim);
        let clamp_s = dt.wrap_s == WrapMode::Clamp;
        let clamp_t = dt.wrap_t == WrapMode::Clamp;
        let su = axis_fits(clamp_s, u.finite, u.min_u, u.max_u);
        let sv = axis_fits(clamp_t, u.finite, u.min_v, u.max_v);
        let (atlasable, uv_shift) = match (su, sv) {
            (Some(ku), Some(kv))
                if opts.build_atlas
                    && w <= ATLAS_MAX_TILE
                    && h <= ATLAS_MAX_TILE
                    && (w + 2 * ATLAS_PAD) <= ATLAS_MAX_DIM
                    && (h + 2 * ATLAS_PAD) <= ATLAS_MAX_DIM =>
            {
                (true, [ku, kv])
            }
            _ => (false, [0.0, 0.0]),
        };
        prepared.push(PreparedTex {
            tref,
            w,
            h,
            rgba,
            has_alpha: dt.has_alpha,
            has_translucent: dt.has_translucent,
            clamp_s,
            clamp_t,
            alpha_pool: u.alpha_pool,
            uv_shift,
            atlasable,
        });
    }

    let raw_textures_used = prepared.len();
    let mut out_textures: Vec<BakedTexture> = Vec::new();
    let mut tex_map: HashMap<TexRef, TexMapping> = HashMap::with_capacity(prepared.len());
    let mut pools: [Vec<usize>; 3] = [Vec::new(), Vec::new(), Vec::new()];
    let mut standalone: Vec<usize> = Vec::new();

    for (idx, pt) in prepared.iter().enumerate() {
        if pt.atlasable {
            pools[pt.alpha_pool as usize].push(idx);
        } else {
            standalone.push(idx);
        }
    }

    // Don't wrap a singleton pool into a padded atlas page (saves VRAM on wheels, etc.).
    for pool in &mut pools {
        if pool.len() == 1 {
            standalone.push(pool.pop().unwrap());
        }
    }

    let mut raw_textures_atlased = 0usize;
    for (pool_idx, pool) in pools.iter_mut().enumerate() {
        if pool.is_empty() {
            continue;
        }
        // Sort tallest first for tight shelf packing.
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
            placements: Vec<(usize, u32, u32)>, // (prepared_idx, inner_x, inner_y)
        }
        let mut pages: Vec<ShelfPage> = Vec::new();

        for &pidx in pool.iter() {
            let tw = prepared[pidx].w;
            let th = prepared[pidx].h;
            let slot_w = align4(tw + 2 * ATLAS_PAD);
            let slot_h = align4(th + 2 * ATLAS_PAD);
            let mut placed = false;
            for page in &mut pages {
                if page.cur_x + slot_w <= ATLAS_MAX_DIM && page.cur_y + slot_h.max(page.row_h) <= ATLAS_MAX_DIM {
                    let ix = page.cur_x + ATLAS_PAD;
                    let iy = page.cur_y + ATLAS_PAD;
                    page.placements.push((pidx, ix, iy));
                    page.cur_x += slot_w;
                    page.row_h = page.row_h.max(slot_h);
                    page.used_w = page.used_w.max(page.cur_x);
                    page.used_h = page.used_h.max(page.cur_y + page.row_h);
                    placed = true;
                    break;
                }
                let next_y = page.cur_y + page.row_h;
                if slot_w <= ATLAS_MAX_DIM && next_y + slot_h <= ATLAS_MAX_DIM {
                    page.cur_y = next_y;
                    page.cur_x = 0;
                    page.row_h = slot_h;
                    let ix = ATLAS_PAD;
                    let iy = page.cur_y + ATLAS_PAD;
                    page.placements.push((pidx, ix, iy));
                    page.cur_x = slot_w;
                    page.used_w = page.used_w.max(slot_w);
                    page.used_h = page.used_h.max(page.cur_y + slot_h);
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
                    placements: vec![(pidx, ATLAS_PAD, ATLAS_PAD)],
                });
            }
        }

        let need_alpha = pool_idx > 0;
        for page in pages {
            // Align atlas dimensions to 16 px (ETC2 4×4 & tile-cache friendly) instead of
            // rounding up to powers of two; GL 3.3 / GLES 3.0 / Vulkan 1.3 all support NPOT mips.
            let pw = align16(page.used_w).clamp(16, ATLAS_MAX_DIM);
            let ph = align16(page.used_h).clamp(16, ATLAS_MAX_DIM);
            let mut buf = vec![0u8; (pw * ph * 4) as usize];
            if !need_alpha {
                for px in buf.chunks_exact_mut(4) {
                    px[3] = 255;
                }
            }
            let out_idx = out_textures.len() as u32;
            for (pidx, ix, iy) in page.placements {
                let pt = &prepared[pidx];
                blit_padded(&mut buf, pw, ph, &pt.rgba, pt.w, pt.h, ix, iy, ATLAS_PAD, !need_alpha);
                // Half-texel inset within the tile matches CLAMP_TO_EDGE on mip 0.
                let u_off = (ix as f32 + 0.5) / pw as f32;
                let u_scl = (pt.w as f32 - 1.0).max(0.0) / pw as f32;
                let v_off = (iy as f32 + 0.5) / ph as f32;
                let v_scl = (pt.h as f32 - 1.0).max(0.0) / ph as f32;
                tex_map.insert(
                    pt.tref,
                    TexMapping {
                        out_idx,
                        uv_rect: Some([u_off, u_scl, v_off, v_scl, pt.uv_shift[0], pt.uv_shift[1]]),
                        has_alpha: pt.has_alpha,
                        has_translucent: pt.has_translucent,
                    },
                );
                raw_textures_atlased += 1;
            }
            out_textures.push(BakedTexture::new(pw, ph, buf, need_alpha, true, true));
        }
    }

    for pidx in standalone {
        let pt = &mut prepared[pidx];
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
            pt.clamp_s,
            pt.clamp_t,
        ));
        tex_map.insert(
            pt.tref,
            TexMapping {
                out_idx,
                uv_rect: None,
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

    // Pass 3: emit vertices into batched buckets.
    let mut buckets: BTreeMap<BatchKey, BatchBuf> = BTreeMap::new();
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

            for pkt in &shape.packets {
                if pkt.indices.is_empty() {
                    continue;
                }
                let mapping = if !is_car_glass {
                    resolve_tex(ms, ms_idx, fallback_ts[ms_idx], pkt.texset_id, pkt.tex_id)
                        .and_then(|(tref, _)| tex_map.get(&tref).copied())
                } else {
                    None
                };
                let has_tex = mapping.is_some();
                let tex_idx = mapping.map_or(u32::MAX, |m| m.out_idx);
                let has_alpha = mapping.is_some_and(|m| m.has_alpha);
                let has_translucent = mapping.is_some_and(|m| m.has_translucent);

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
                } else if !has_tex && !opts.is_course && pkt.tex_id > 0 {
                    diffuse = [0.68, 0.71, 0.75, 1.0];
                }

                // Quantize specular so identical-atlas packets collapse into minimal draws.
                // Course fragment shader ignores specular completely, so fold all into bucket 0.
                let (spec_bucket, specular) = if opts.is_course {
                    (0u8, [0.25, 0.25, 0.25])
                } else if is_car_glass {
                    (3u8, [0.95, 0.98, 1.0])
                } else {
                    let sl = mat.specular[0]
                        .max(mat.specular[1])
                        .max(mat.specular[2])
                        .clamp(0.18, 1.0);
                    if sl < 0.30 {
                        (0u8, [0.20, 0.21, 0.23])
                    } else if sl < 0.65 {
                        (1u8, [0.46, 0.48, 0.52])
                    } else {
                        (2u8, [0.85, 0.87, 0.92])
                    }
                };

                let alpha_mode: u8 = if is_car_glass || (!opts.is_course && diffuse[3] < 0.90) {
                    2
                } else if opts.is_course && has_translucent {
                    2
                } else if opts.is_course && has_alpha {
                    1
                } else {
                    0
                };

                let mut pkt_bounds = Aabb::EMPTY;
                for v in &pkt.vertices {
                    pkt_bounds.expand(v.pos);
                }
                let (chunk_x, chunk_z) = if opts.is_course && opts.chunk_course && pkt_bounds.is_valid() {
                    let c = pkt_bounds.center();
                    (
                        (c[0] / COURSE_CHUNK_SIZE).floor().clamp(-32000.0, 32000.0) as i16,
                        (c[2] / COURSE_CHUNK_SIZE).floor().clamp(-32000.0, 32000.0) as i16,
                    )
                } else {
                    (0, 0)
                };

                let key = BatchKey {
                    alpha_mode,
                    unlit: opts.unlit_all,
                    spec_bucket,
                    untextured: tex_idx == u32::MAX,
                    tex_idx,
                    chunk_x,
                    chunk_z,
                };
                let bucket = buckets.entry(key).or_insert_with(|| BatchBuf {
                    verts: Vec::new(),
                    indices: Vec::new(),
                    specular,
                    bounds: Aabb::EMPTY,
                    vls_always: false,
                    vls_mask: Vec::new(),
                });
                bucket.bounds.merge(pkt_bounds);
                if s_mask.is_empty() {
                    bucket.vls_always = true;
                    bucket.vls_mask.clear();
                } else if !bucket.vls_always {
                    if bucket.vls_mask.len() < s_mask.len() {
                        bucket.vls_mask.resize(s_mask.len(), 0);
                    }
                    for (dst, &src) in bucket.vls_mask.iter_mut().zip(s_mask.iter()) {
                        *dst |= src;
                    }
                }

                let uv_rect = mapping.and_then(|m| m.uv_rect);
                let base_v = bucket.verts.len() as u32;
                for v in &pkt.vertices {
                    let uv = if let Some([uo, us, vo, vs, su, sv]) = uv_rect {
                        [
                            uo + (v.uv[0] - su).clamp(0.0, 1.0) * us,
                            vo + (v.uv[1] - sv).clamp(0.0, 1.0) * vs,
                        ]
                    } else {
                        v.uv
                    };
                    let col = [
                        v.color[0] * diffuse[0],
                        v.color[1] * diffuse[1],
                        v.color[2] * diffuse[2],
                        v.color[3] * diffuse[3],
                    ];
                    bucket.verts.push(BakedVertex {
                        pos: v.pos,
                        normal: v.normal,
                        uv,
                        color: BakedVertex::encode_color(col),
                    });
                }
                for &idx in &pkt.indices {
                    bucket.indices.push(base_v + idx);
                }
            }
        }
    }

    let mut vertices = Vec::new();
    let mut indices = Vec::new();
    let mut draws = Vec::with_capacity(buckets.len());

    for (key, buf) in buckets {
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

    BakeOutput {
        mesh: BakedMesh {
            vertices,
            indices,
            draws,
        },
        textures: out_textures,
        raw_textures_used,
        raw_textures_atlased,
    }
}

/// Bake a single `CAR4` embedded wheel `ModelSet` (`shapes[0]` only) normalized into the
/// renderer's unit-wheel space (centered at origin, X width `1.0`, Y/Z radius `1.0`).
/// Returns `None` if the wheel geometry is absent or degenerate.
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
    opts.build_atlas = false; // single wheel typically has 1 texture
    let mut out = bake_model_sets(std::slice::from_ref(ms), &opts);
    if out.mesh.draws.is_empty() || out.mesh.vertices.is_empty() {
        return None;
    }
    let center = shape0.bounds.center();
    let inv_w = 1.0 / sz[0];
    let inv_r = 1.0 / rad;
    // Detect which side (+X or -X) holds the sculpted spoke face: in CAR4 wheel MDLS the
    // outer face has more vertices with outward |nx| near the rim; if most X-facing normals
    // point toward -X, mirror via 180° Y rotation so the outer face matches `unit_wheel` (+X).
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
        min_r = min_r.min((y * y + z * z).sqrt());
        new_bounds.expand(v.pos);
    }
    for d in &mut out.mesh.draws {
        d.bounds = new_bounds;
        // CAR4 0x2C/0x30 stores the rubber tire tread/sidewall (matte finish).
        d.specular = [0.05, 0.05, 0.05];
    }
    // CAR4 tire meshes are hollow shells (inner bead at r ~ 0.60..0.72); alloy rims live in
    // separate `wheel/` files. Fit a metallic 6-spoke alloy center + dark barrel + rotor flush
    // into the hollow tire bead so every car shows its real OEM tire profile with crisp rims.
    if min_r > 0.25 {
        let r_rim = (min_r + 0.035).clamp(0.42, 0.82);
        append_fitted_alloy_rim(&mut out.mesh, r_rim, new_bounds);
    }
    Some(out)
}

fn append_fitted_alloy_rim(mesh: &mut BakedMesh, r_rim: f32, bounds: Aabb) {
    let segs = 24usize;
    let r_inner = (r_rim - 0.075).max(0.24);
    let r_hub = (r_rim * 0.30).clamp(0.14, 0.24);
    let r_rotor = (r_inner * 0.82).max(r_hub + 0.08);
    let hw = 0.48f32;
    let barrel_c = BakedVertex::encode_color([0.09, 0.10, 0.12, 1.0]);
    let rim_c = BakedVertex::encode_color([0.82, 0.85, 0.89, 1.0]);
    let rotor_c = BakedVertex::encode_color([0.38, 0.40, 0.44, 1.0]);
    let cap_c = BakedVertex::encode_color([0.16, 0.18, 0.21, 1.0]);

    let add_annulus = |verts: &mut Vec<BakedVertex>,
                       indices: &mut Vec<u32>,
                       x: f32,
                       r0: f32,
                       r1: f32,
                       nx: f32,
                       color: [u8; 4]| {
        let base = verts.len() as u32;
        for i in 0..=segs {
            let a = (i as f32) * std::f32::consts::TAU / segs as f32;
            let (sa, ca) = a.sin_cos();
            verts.push(BakedVertex {
                pos: [x, ca * r0, sa * r0],
                normal: [nx, 0.0, 0.0],
                uv: [0.0, 0.0],
                color,
            });
            verts.push(BakedVertex {
                pos: [x, ca * r1, sa * r1],
                normal: [nx, 0.0, 0.0],
                uv: [1.0, 0.0],
                color,
            });
        }
        for i in 0..segs as u32 {
            let a = base + i * 2;
            indices.extend_from_slice(&[a, a + 1, a + 3, a, a + 3, a + 2]);
        }
    };

    // Dark matte inner barrel & backing plate (prevents seeing through the hollow tire).
    let matte_start = mesh.indices.len() as u32;
    {
        let base = mesh.vertices.len() as u32;
        for i in 0..=segs {
            let a = (i as f32) * std::f32::consts::TAU / segs as f32;
            let (sa, ca) = a.sin_cos();
            let n = [0.0, -ca, -sa];
            mesh.vertices.push(BakedVertex {
                pos: [-hw, ca * r_inner, sa * r_inner],
                normal: n,
                uv: [0.0, 0.0],
                color: barrel_c,
            });
            mesh.vertices.push(BakedVertex {
                pos: [hw, ca * r_inner, sa * r_inner],
                normal: n,
                uv: [1.0, 0.0],
                color: barrel_c,
            });
        }
        for i in 0..segs as u32 {
            let a = base + i * 2;
            mesh.indices.extend_from_slice(&[a, a + 1, a + 3, a, a + 3, a + 2]);
        }
    }
    add_annulus(&mut mesh.vertices, &mut mesh.indices, -hw, 0.0, r_rim, -1.0, barrel_c);
    mesh.draws.push(BakedDraw {
        index_offset: matte_start,
        index_count: mesh.indices.len() as u32 - matte_start,
        texture_index: u32::MAX,
        alpha_mode: 0,
        specular: [0.03, 0.03, 0.03],
        unlit: false,
        bounds,
        vls_mask: Vec::new(),
    });

    // Metallic alloy rim lip, brake rotor, center hub cap, and 6 tapered spokes.
    let metal_start = mesh.indices.len() as u32;
    add_annulus(&mut mesh.vertices, &mut mesh.indices, hw, r_inner, r_rim, 1.0, rim_c);
    add_annulus(&mut mesh.vertices, &mut mesh.indices, 0.06, r_hub * 0.65, r_rotor, 1.0, rotor_c);
    add_annulus(&mut mesh.vertices, &mut mesh.indices, hw - 0.02, 0.0, r_hub, 1.0, rim_c);
    add_annulus(&mut mesh.vertices, &mut mesh.indices, hw + 0.005, 0.0, r_hub * 0.50, 1.0, cap_c);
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
                uv: [0.0, 0.0],
                color: rim_c,
            });
        }
        mesh.indices
            .extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    }
    mesh.draws.push(BakedDraw {
        index_offset: metal_start,
        index_count: mesh.indices.len() as u32 - metal_start,
        texture_index: u32::MAX,
        alpha_mode: 0,
        specular: [0.85, 0.88, 0.92],
        unlit: false,
        bounds,
        vls_mask: Vec::new(),
    });
}

/// Produce a UV/seam-preserving QEM-decimated LOD mesh (typically ~40% of triangles)
/// suitable for distant AI vehicles (> 45 m). Shares the source mesh's texture indices.
pub fn decimate_car_lod(src: &BakedMesh, target_ratio: f32) -> Option<BakedMesh> {
    if src.indices.len() / 3 < 400 {
        return None;
    }
    let mut vertices = Vec::new();
    let mut indices = Vec::new();
    let mut draws = Vec::with_capacity(src.draws.len());

    let weld_cfg = WeldConfig {
        pos_scale: 1000.0,
        normal_scale: 32.0,
        uv_scale: 2048.0,
    };

    for d in &src.draws {
        let start = d.index_offset as usize;
        let end = start + d.index_count as usize;
        if end > src.indices.len() || d.index_count < 3 {
            continue;
        }
        let mut local_map: HashMap<u32, u32> = HashMap::new();
        let mut lverts: Vec<MeshVertex> = Vec::new();
        let mut lidx: Vec<u32> = Vec::with_capacity(d.index_count as usize);
        for &gi in &src.indices[start..end] {
            let li = *local_map.entry(gi).or_insert_with(|| {
                let v = src.vertices[gi as usize];
                let id = lverts.len() as u32;
                lverts.push(MeshVertex {
                    pos: v.pos,
                    normal: v.normal,
                    uv: v.uv,
                    color: v.color,
                });
                id
            });
            lidx.push(li);
        }

        let _ = weld_vertices(&mut lverts, &mut lidx, weld_cfg);
        let qem_cfg = QemConfig {
            target_ratio: target_ratio.clamp(0.2, 0.9),
            max_err_dist: 0.035,
            origin: d.bounds.center(),
            max_edge_len: 0.45,
            pos_quant_scale: 1000.0,
            edge_len_penalty: 0.002,
            min_normal_dot: 0.40,
            min_tri_area2: 1e-7,
            boundary_weight_mul: 20.0,
            min_tris: 24,
        };
        let aabb = decimate_qem(&mut lverts, &mut lidx, qem_cfg);
        if lidx.is_empty() {
            continue;
        }
        let base_v = vertices.len() as u32;
        for mv in lverts {
            vertices.push(BakedVertex {
                pos: mv.pos,
                normal: mv.normal,
                uv: mv.uv,
                color: mv.color,
            });
        }
        let ioff = indices.len() as u32;
        for i in lidx {
            indices.push(base_v + i);
        }
        draws.push(BakedDraw {
            index_offset: ioff,
            index_count: indices.len() as u32 - ioff,
            texture_index: d.texture_index,
            alpha_mode: d.alpha_mode,
            specular: d.specular,
            unlit: d.unlit,
            bounds: Aabb {
                min: aabb.min,
                max: aabb.max,
            },
            vls_mask: Vec::new(),
        });
    }

    if indices.is_empty() || indices.len() >= (src.indices.len() * 85) / 100 {
        return None;
    }
    Some(BakedMesh {
        vertices,
        indices,
        draws,
    })
}

/// UV- and seam-preserving QEM decimation for opaque (`alpha_mode == 0`) course draw calls.
/// Keeps cutout foliage, blended decals, and small draws untouched so tracks stay crisp while
/// trimming vertex/tiler pressure on handheld GPUs.
pub fn decimate_course_mesh(src: BakedMesh, target_ratio: f32) -> BakedMesh {
    let ratio = target_ratio.clamp(0.25, 1.0);
    if ratio >= 0.98 || src.draws.is_empty() {
        return src;
    }
    let weld_cfg = WeldConfig {
        pos_scale: 80.0,
        normal_scale: 12.0,
        uv_scale: 512.0,
    };
    let mut vertices = Vec::with_capacity(src.vertices.len());
    let mut indices = Vec::with_capacity(src.indices.len());
    let mut draws = Vec::with_capacity(src.draws.len());

    for d in src.draws {
        let start = d.index_offset as usize;
        let end = start + d.index_count as usize;
        if end > src.indices.len() || d.index_count < 3 {
            continue;
        }
        let mut local_map: HashMap<u32, u32> = HashMap::new();
        let mut lverts: Vec<MeshVertex> = Vec::new();
        let mut lidx: Vec<u32> = Vec::with_capacity(d.index_count as usize);
        for &gi in &src.indices[start..end] {
            let li = *local_map.entry(gi).or_insert_with(|| {
                let v = src.vertices[gi as usize];
                let id = lverts.len() as u32;
                lverts.push(MeshVertex {
                    pos: v.pos,
                    normal: v.normal,
                    uv: v.uv,
                    color: v.color,
                });
                id
            });
            lidx.push(li);
        }

        if d.alpha_mode == 0 && (d.index_count / 3) >= 48 {
            let _ = weld_vertices(&mut lverts, &mut lidx, weld_cfg);
            let qem_cfg = QemConfig {
                target_ratio: ratio,
                max_err_dist: 0.28,
                origin: d.bounds.center(),
                max_edge_len: 18.0,
                pos_quant_scale: 80.0,
                edge_len_penalty: 0.0008,
                min_normal_dot: 0.42,
                min_tri_area2: 1e-5,
                boundary_weight_mul: 18.0,
                min_tris: 24,
            };
            let _ = decimate_qem(&mut lverts, &mut lidx, qem_cfg);
        }

        if lidx.is_empty() {
            continue;
        }
        let base_v = vertices.len() as u32;
        for mv in lverts {
            vertices.push(BakedVertex {
                pos: mv.pos,
                normal: mv.normal,
                uv: mv.uv,
                color: mv.color,
            });
        }
        let ioff = indices.len() as u32;
        for i in lidx {
            indices.push(base_v + i);
        }
        draws.push(BakedDraw {
            index_offset: ioff,
            index_count: indices.len() as u32 - ioff,
            ..d
        });
    }

    BakedMesh {
        vertices,
        indices,
        draws,
    }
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
    force_opaque: bool,
) {
    let x0 = ix.saturating_sub(pad) as i32;
    let y0 = iy.saturating_sub(pad) as i32;
    let x1 = (ix + sw + pad).min(dw) as i32;
    let y1 = (iy + sh + pad).min(dh) as i32;
    for dy in y0..y1 {
        let sy = (dy - iy as i32).clamp(0, sh as i32 - 1) as u32;
        for dx in x0..x1 {
            let sx = (dx - ix as i32).clamp(0, sw as i32 - 1) as u32;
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
