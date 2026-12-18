//! `MDLS` (ModelSet2) geometry + PS2 `VIF` packet unpacker, plus `CAR4` and
//! course (`crs/*`) container loaders.

use crate::math::{cross, normalize, sub, Aabb, Vec2, Vec3, Vec4};
use crate::tex1::{self, TextureSet};
use crate::{Error, Result};

const MDLS_MAGIC: &[u8; 4] = b"MDLS";
const CAR4_MAGIC: &[u8; 4] = b"CAR4";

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
    pub format: u16,
    pub pos_scale: f32,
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

/// Parse a `CAR4` container and extract its primary body (and optional extra) `MDLS`.
pub fn parse_car4(name: &str, data: &[u8], include_all_parts: bool) -> Result<SceneMesh> {
    if data.len() < 0x40 || &data[0..4] != CAR4_MAGIC {
        return Err(Error::Format("invalid CAR4 header".to_string()));
    }
    // Header pointers: 0x18 main body MDLS, 0x20 interior/LOD MDLS, 0x2C/0x30 wheel MDLS, 0x34 extra.
    let slots: &[usize] = if include_all_parts {
        &[0x18, 0x20, 0x2C, 0x30, 0x34]
    } else {
        &[0x18]
    };

    let mut model_sets = Vec::new();
    let mut bounds = Aabb::EMPTY;
    for &slot in slots {
        let off = r_u32(data, slot) as usize;
        if off == 0 || off + 0x50 > data.len() {
            continue;
        }
        if &data[off..off + 4] != MDLS_MAGIC {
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
            let mut shape = parse_shape(&data[so..bound])?;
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
    let limit = code.len().min(4096);
    while i < limit {
        let op = code[i];
        i += 1;
        match op {
            0x00 => break,
            0x01 | 0x0C | 0x0D | 0x1A | 0x1B | 0x22 | 0x23 | 0x25 | 0x26 | 0x2D | 0x2E => {}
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
            0x02 | 0x06 | 0x1C | 0x1D | 0x20 => {
                i += 2;
            }
            0x08 | 0x09 | 0x58 | 0x59 => {
                i += 1;
            }
            0x21 | 0x24 => {
                i += 4;
            }
            0x11 => {
                i += 12;
            }
            _ => break,
        }
    }
    out
}

fn parse_shape(data: &[u8]) -> Result<Shape> {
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
        format,
        pos_scale,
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
}
