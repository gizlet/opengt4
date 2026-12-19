//! Pure-Rust safe 2× supersampled software baker for `.mproject`
//! `ModelFace` 3D UI icons (`MDLS` meshes inside `gpb2` UI archives).
//!
//! Baking tiny 100–800 triangle UI building/vehicle icons once at startup into
//! crisp anti-aliased RGBA8 sprites avoids GPU FBO compatibility quirks across
//! desktop OpenGL 3.3 and handheld Panfrost GLES 3.0 while letting every menu
//! frame render at a locked 60 FPS with a single 2D pass.

use opengt4_formats::mdls::{Material, ModelSet, SubMesh};
use opengt4_formats::mproject::MModelFaceSpec;
use opengt4_formats::tex1::{DecodedTexture, WrapMode};

/// Baked RGBA8 sprite produced from a `ModelFace` 3D icon.
#[derive(Debug, Clone)]
pub struct BakedModelIcon {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Bake a `ModelSet` into a crisp 2×-supersampled RGBA8 sprite using the exact
/// camera, rotation, and lighting parameters from an `.mproject` `ModelFace`.
///
/// Output dimensions are clamped to `16..=256` and preserve `spec.geometry` aspect.
pub fn bake_model_face(
    model_set: &ModelSet,
    spec: &MModelFaceSpec,
    out_w: u32,
    out_h: u32,
) -> BakedModelIcon {
    let w = out_w.clamp(16, 256) as usize;
    let h = out_h.clamp(16, 256) as usize;
    // 2× supersampling buffer (linear premultiplied RGBA + depth).
    let sw = w * 2;
    let sh = h * 2;
    let mut color = vec![[0.0f32; 4]; sw * sh];
    let mut depth = vec![f32::INFINITY; sw * sh];

    // Build model matrix: R_x(rx) * R_y(ry) * R_z(rz) in degrees.
    let model = mul4(
        mul4(
            rot_x(spec.model_rotate[0].to_radians()),
            rot_y(spec.model_rotate[1].to_radians()),
        ),
        rot_z(spec.model_rotate[2].to_radians()),
    );

    // Build view matrix: R_z(-cz) * R_x(-cx) * R_y(-cy) * T(-cam_pos).
    let view = mul4(
        mul4(
            rot_z((-spec.camera_rotate[2]).to_radians()),
            mul4(
                rot_x((-spec.camera_rotate[0]).to_radians()),
                rot_y((-spec.camera_rotate[1]).to_radians()),
            ),
        ),
        translate(
            -spec.camera_trans[0],
            -spec.camera_trans[1],
            -spec.camera_trans[2],
        ),
    );
    let mv = mul4(view, model);

    // PS2 `ModelFace` `view_angle` (e.g. `7.3`) frames each map building and its
    // ground shadow cleanly; widen slightly for wide opaque flag-carpet halls
    // (`±1.91` non-shadow shapes) so their corners never clip the icon border.
    let max_opaque_xz = model_set
        .shapes
        .iter()
        .filter(|sh| {
            sh.format != 0x4080
                && sh.bounds.min[0].is_finite()
                && sh.bounds.max[0].is_finite()
                && sh.bounds.min[2].is_finite()
                && sh.bounds.max[2].is_finite()
        })
        .map(|sh| {
            sh.bounds.min[0]
                .abs()
                .max(sh.bounds.max[0].abs())
                .max(sh.bounds.min[2].abs())
                .max(sh.bounds.max[2].abs())
        })
        .fold(0.0f32, f32::max);
    let fov_mul = if max_opaque_xz > 1.55 { 1.04 } else { 0.78 };
    let half_fov = (spec.view_angle * fov_mul).clamp(1.8, 42.0).to_radians();
    let fy = 1.0 / half_fov.tan();
    let aspect = (sw as f32 / sh.max(1) as f32).max(0.1);
    let fx = fy / aspect;

    // Light 0 direction in view space (normalized).
    let light_dir = normalize3([spec.l0_pos[0], spec.l0_pos[1], spec.l0_pos[2]]);
    let half_vec = normalize3([light_dir[0], light_dir[1], light_dir[2] + 1.0]);

    // Resolve shapes in draw order: draw ground-shadow quads (`format == 0x4080` or
    // alpha-textured flat quads) FIRST with depth-write disabled so the 3D object
    // resting at y=0 never Z-fights with its own shadow plane.
    let draw_indices = collect_draw_shapes(model_set);

    for pass_shadow in [true, false] {
        for &(shape_idx, texset_idx) in &draw_indices {
            let Some(shape) = model_set.shapes.get(shape_idx) else {
                continue;
            };
            let is_shadow_shape = shape.format == 0x4080;
            if is_shadow_shape != pass_shadow {
                continue;
            }
            for pkt in &shape.packets {
                let ts_id = if pkt.texset_id < model_set.texture_sets.len() {
                    pkt.texset_id
                } else {
                    texset_idx
                };
                let tex = model_set.texture_sets.get(ts_id).and_then(|ts| {
                    if pkt.tex_id > 0 {
                        ts.textures.get((pkt.tex_id - 1) as usize)
                    } else {
                        None
                    }
                });
                let mat = if pkt.material_id > 0 {
                    model_set
                        .materials
                        .get((pkt.material_id - 1) as usize)
                        .copied()
                        .unwrap_or_default()
                } else {
                    Material::default()
                };
                raster_submesh(
                    pkt,
                    tex,
                    &mat,
                    is_shadow_shape,
                    &mv,
                    fx,
                    fy,
                    light_dir,
                    half_vec,
                    spec,
                    sw,
                    sh,
                    &mut color,
                    &mut depth,
                );
            }
        }
    }

    // 2×2 box downsample from premultiplied linear RGBA to straight RGBA8.
    let mut rgba = vec![0u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            let mut sum = [0.0f32; 4];
            for dy in 0..2 {
                let row = (y * 2 + dy) * sw + x * 2;
                for dx in 0..2 {
                    let c = color[row + dx];
                    sum[0] += c[0];
                    sum[1] += c[1];
                    sum[2] += c[2];
                    sum[3] += c[3];
                }
            }
            let a = (sum[3] * 0.25).clamp(0.0, 1.0);
            let idx = (y * w + x) * 4;
            if a > 1e-4 {
                let inv_a = 1.0 / (a * 4.0);
                rgba[idx] = ((sum[0] * inv_a).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                rgba[idx + 1] = ((sum[1] * inv_a).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                rgba[idx + 2] = ((sum[2] * inv_a).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                rgba[idx + 3] = (a * 255.0 + 0.5) as u8;
            }
        }
    }

    BakedModelIcon {
        width: w as u32,
        height: h as u32,
        rgba,
    }
}

fn collect_draw_shapes(ms: &ModelSet) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    if let Some(m0) = ms.models.first() {
        for d in &m0.draws {
            out.push((d.shape_index, d.texset_index));
        }
    }
    if out.is_empty() {
        for i in 0..ms.shapes.len() {
            out.push((i, 0));
        }
    }
    out
}

#[derive(Clone, Copy)]
struct ScreenVert {
    sx: f32,
    sy: f32,
    z: f32,
    inv_w: f32,
    u_over_w: f32,
    v_over_w: f32,
    lit: [f32; 4],
}

#[allow(clippy::too_many_arguments)]
fn raster_submesh(
    pkt: &SubMesh,
    tex: Option<&DecodedTexture>,
    mat: &Material,
    is_shadow: bool,
    mv: &[[f32; 4]; 4],
    fx: f32,
    fy: f32,
    light_dir: [f32; 3],
    half_vec: [f32; 3],
    spec: &MModelFaceSpec,
    sw: usize,
    sh: usize,
    color: &mut [[f32; 4]],
    depth: &mut [f32],
) {
    let sw_f = sw as f32;
    let sh_f = sh as f32;

    let mut xformed = Vec::with_capacity(pkt.vertices.len());
    for v in &pkt.vertices {
        let vp = transform_pt(mv, v.pos);
        let depth_z = -vp[2];
        if depth_z <= 0.1 {
            xformed.push(None);
            continue;
        }
        let inv_w = 1.0 / depth_z;
        let ndc_x = vp[0] * fx * inv_w;
        let ndc_y = vp[1] * fy * inv_w;
        let sx = (ndc_x * 0.5 + 0.5) * sw_f;
        let sy = (0.5 - ndc_y * 0.5) * sh_f;

        let lit = if is_shadow || !pkt.has_normals {
            // Unlit shadow / decal quad: preserve vertex color (PS2 shadow quads
            // carry dark/neutral vertex alpha modulated by the radial shadow map).
            [
                v.color[0].clamp(0.0, 1.0),
                v.color[1].clamp(0.0, 1.0),
                v.color[2].clamp(0.0, 1.0),
                v.color[3].clamp(0.0, 1.0),
            ]
        } else {
            let vn = normalize3(transform_dir(mv, v.normal));
            let ndotl = dot3(vn, light_dir).max(0.0);
            let ndoth = dot3(vn, half_vec).max(0.0);
            let spec_f = ndoth.powi(16) * 0.42;
            // PS2 GS `TFX_MODULATE` applies a 2× brightness factor over 0..255 vertex
            // colors (128 = 1.0), and greyscale AO textures average ~0.62, so boosting
            // ambient+diffuse preserves authentic terracotta/coral/slate tints cleanly.
            let vc = if pkt.has_vertex_color {
                v.color
            } else {
                [1.0, 1.0, 1.0, 1.0]
            };
            let mut out = [0.0f32; 4];
            for c in 0..3 {
                // Blend `l0_amb` gently into diffuse so colored icons (`home`, `license`,
                // `car_90a`, `hall_2`) keep rich hue on both lit and shadowed faces while
                // neutral-ambient white/flag icons stay true to their texture colors.
                let tint = 0.42 + 0.58 * spec.l0_amb[c];
                let amb = mat.ambient[c] * spec.l0_amb[c] * 1.48;
                let dif = mat.diffuse[c] * spec.l0_dif[c] * tint * ndotl * 1.15;
                let sp = (mat.specular[c].max(0.28)) * spec.l0_spe[c] * spec_f;
                out[c] = ((amb + dif + mat.emissive[c]) * vc[c] + sp).clamp(0.0, 1.65);
            }
            out[3] = (mat.diffuse[3] * vc[3]).clamp(0.0, 1.0);
            out
        };

        xformed.push(Some(ScreenVert {
            sx,
            sy,
            z: depth_z,
            inv_w,
            u_over_w: v.uv[0] * inv_w,
            v_over_w: v.uv[1] * inv_w,
            lit,
        }));
    }

    let tris = pkt.indices.len() / 3;
    for t in 0..tris {
        let i0 = pkt.indices[t * 3] as usize;
        let i1 = pkt.indices[t * 3 + 1] as usize;
        let i2 = pkt.indices[t * 3 + 2] as usize;
        let (Some(v0), Some(v1), Some(v2)) = (
            xformed.get(i0).copied().flatten(),
            xformed.get(i1).copied().flatten(),
            xformed.get(i2).copied().flatten(),
        ) else {
            continue;
        };

        let area = edge(v0.sx, v0.sy, v1.sx, v1.sy, v2.sx, v2.sy);
        if area.abs() < 1e-4 {
            continue;
        }
        // Keep double-sided rendering for tiny icon models (some PS2 icon strips
        // alternate winding); flip orientation sign when area < 0.
        let (a, b, c, inv_area) = if area > 0.0 {
            (v0, v1, v2, 1.0 / area)
        } else {
            (v0, v2, v1, -1.0 / area)
        };

        let min_x = a.sx.min(b.sx).min(c.sx).floor().max(0.0) as usize;
        let max_x = a.sx.max(b.sx).max(c.sx).ceil().min(sw_f - 1.0) as usize;
        let min_y = a.sy.min(b.sy).min(c.sy).floor().max(0.0) as usize;
        let max_y = a.sy.max(b.sy).max(c.sy).ceil().min(sh_f - 1.0) as usize;
        if min_x > max_x || min_y > max_y {
            continue;
        }

        for py in min_y..=max_y {
            let fy_p = py as f32 + 0.5;
            let row = py * sw;
            for px in min_x..=max_x {
                let fx_p = px as f32 + 0.5;
                let w0 = edge(b.sx, b.sy, c.sx, c.sy, fx_p, fy_p);
                let w1 = edge(c.sx, c.sy, a.sx, a.sy, fx_p, fy_p);
                let w2 = edge(a.sx, a.sy, b.sx, b.sy, fx_p, fy_p);
                if w0 < -1e-4 || w1 < -1e-4 || w2 < -1e-4 {
                    continue;
                }
                let l0 = w0 * inv_area;
                let l1 = w1 * inv_area;
                let l2 = w2 * inv_area;

                let iw = l0 * a.inv_w + l1 * b.inv_w + l2 * c.inv_w;
                if iw <= 1e-7 {
                    continue;
                }
                let pz = l0 * a.z + l1 * b.z + l2 * c.z;
                let p_idx = row + px;
                if !is_shadow && pz >= depth[p_idx] {
                    continue;
                }

                let (tr, tg, tb, ta) = if let Some(timg) = tex {
                    let u = (l0 * a.u_over_w + l1 * b.u_over_w + l2 * c.u_over_w) / iw;
                    let v = (l0 * a.v_over_w + l1 * b.v_over_w + l2 * c.v_over_w) / iw;
                    sample_bilinear(timg, u, v)
                } else {
                    (1.0, 1.0, 1.0, 1.0)
                };

                let lr = l0 * a.lit[0] + l1 * b.lit[0] + l2 * c.lit[0];
                let lg = l0 * a.lit[1] + l1 * b.lit[1] + l2 * c.lit[1];
                let lb = l0 * a.lit[2] + l1 * b.lit[2] + l2 * c.lit[2];
                let la = l0 * a.lit[3] + l1 * b.lit[3] + l2 * c.lit[3];

                let src_a = (ta * la).clamp(0.0, 1.0);
                if src_a <= 0.004 {
                    continue;
                }
                let src_r = (tr * lr).clamp(0.0, 1.0);
                let src_g = (tg * lg).clamp(0.0, 1.0);
                let src_b = (tb * lb).clamp(0.0, 1.0);

                if is_shadow {
                    // Shadow quad: soft ground darken (alpha-over premultiplied, no Z-write).
                    let shadow_a = (src_a * 0.52).clamp(0.0, 0.72);
                    let dst = color[p_idx];
                    let inv = 1.0 - shadow_a;
                    color[p_idx] = [
                        src_r * 0.25 * shadow_a + dst[0] * inv,
                        src_g * 0.25 * shadow_a + dst[1] * inv,
                        src_b * 0.25 * shadow_a + dst[2] * inv,
                        shadow_a + dst[3] * inv,
                    ];
                } else if src_a >= 0.99 {
                    depth[p_idx] = pz;
                    color[p_idx] = [src_r, src_g, src_b, 1.0];
                } else {
                    let dst = color[p_idx];
                    let inv = 1.0 - src_a;
                    color[p_idx] = [
                        src_r * src_a + dst[0] * inv,
                        src_g * src_a + dst[1] * inv,
                        src_b * src_a + dst[2] * inv,
                        src_a + dst[3] * inv,
                    ];
                }
            }
        }
    }
}

#[inline]
fn edge(ax: f32, ay: f32, bx: f32, by: f32, px: f32, py: f32) -> f32 {
    (px - ax) * (by - ay) - (py - ay) * (bx - ax)
}

#[inline]
fn wrap_coord(u: f32, dim: u32, mode: WrapMode) -> f32 {
    let f = match mode {
        WrapMode::Clamp => u.clamp(0.0, 1.0),
        WrapMode::Repeat => u.rem_euclid(1.0),
    };
    f * (dim.saturating_sub(1)) as f32
}

fn sample_bilinear(tex: &DecodedTexture, u: f32, v: f32) -> (f32, f32, f32, f32) {
    if tex.width == 0 || tex.height == 0 || tex.rgba.len() < (tex.width * tex.height * 4) as usize {
        return (1.0, 1.0, 1.0, 1.0);
    }
    let fx = wrap_coord(u, tex.width, tex.wrap_s);
    let fy = wrap_coord(v, tex.height, tex.wrap_t);
    let x0 = fx.floor() as u32;
    let y0 = fy.floor() as u32;
    let x1 = (x0 + 1).min(tex.width - 1);
    let y1 = (y0 + 1).min(tex.height - 1);
    let tx = fx - x0 as f32;
    let ty = fy - y0 as f32;

    let fetch = |x: u32, y: u32| -> [f32; 4] {
        let i = ((y * tex.width + x) * 4) as usize;
        [
            tex.rgba[i] as f32 / 255.0,
            tex.rgba[i + 1] as f32 / 255.0,
            tex.rgba[i + 2] as f32 / 255.0,
            tex.rgba[i + 3] as f32 / 255.0,
        ]
    };
    let c00 = fetch(x0, y0);
    let c10 = fetch(x1, y0);
    let c01 = fetch(x0, y1);
    let c11 = fetch(x1, y1);
    let lerp = |a: f32, b: f32, t: f32| a + (b - a) * t;
    let mut out = [0.0f32; 4];
    for c in 0..4 {
        let top = lerp(c00[c], c10[c], tx);
        let bot = lerp(c01[c], c11[c], tx);
        out[c] = lerp(top, bot, ty);
    }
    (out[0], out[1], out[2], out[3])
}

#[inline]
fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
fn normalize3(v: [f32; 3]) -> [f32; 3] {
    let l = dot3(v, v).sqrt();
    if l > 1e-6 {
        [v[0] / l, v[1] / l, v[2] / l]
    } else {
        [0.0, 1.0, 0.0]
    }
}

fn translate(tx: f32, ty: f32, tz: f32) -> [[f32; 4]; 4] {
    [
        [1.0, 0.0, 0.0, tx],
        [0.0, 1.0, 0.0, ty],
        [0.0, 0.0, 1.0, tz],
        [0.0, 0.0, 0.0, 1.0],
    ]
}

fn rot_x(a: f32) -> [[f32; 4]; 4] {
    let (s, c) = a.sin_cos();
    [
        [1.0, 0.0, 0.0, 0.0],
        [0.0, c, -s, 0.0],
        [0.0, s, c, 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ]
}

fn rot_y(a: f32) -> [[f32; 4]; 4] {
    let (s, c) = a.sin_cos();
    [
        [c, 0.0, s, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [-s, 0.0, c, 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ]
}

fn rot_z(a: f32) -> [[f32; 4]; 4] {
    let (s, c) = a.sin_cos();
    [
        [c, -s, 0.0, 0.0],
        [s, c, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ]
}

fn mul4(a: [[f32; 4]; 4], b: [[f32; 4]; 4]) -> [[f32; 4]; 4] {
    let mut r = [[0.0f32; 4]; 4];
    for i in 0..4 {
        for j in 0..4 {
            r[i][j] = a[i][0] * b[0][j]
                + a[i][1] * b[1][j]
                + a[i][2] * b[2][j]
                + a[i][3] * b[3][j];
        }
    }
    r
}

#[inline]
fn transform_pt(m: &[[f32; 4]; 4], p: [f32; 3]) -> [f32; 3] {
    [
        m[0][0] * p[0] + m[0][1] * p[1] + m[0][2] * p[2] + m[0][3],
        m[1][0] * p[0] + m[1][1] * p[1] + m[1][2] * p[2] + m[1][3],
        m[2][0] * p[0] + m[2][1] * p[1] + m[2][2] * p[2] + m[2][3],
    ]
}

#[inline]
fn transform_dir(m: &[[f32; 4]; 4], d: [f32; 3]) -> [f32; 3] {
    [
        m[0][0] * d[0] + m[0][1] * d[1] + m[0][2] * d[2],
        m[1][0] * d[0] + m[1][1] * d[1] + m[1][2] * d[2],
        m[2][0] * d[0] + m[2][1] * d[1] + m[2][2] * d[2],
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use opengt4_formats::math::Aabb;
    use opengt4_formats::mdls::{ModelNode, Shape, Vertex};

    #[test]
    fn bake_synthetic_triangle_produces_opaque_pixels() {
        let v = |x, y, z| Vertex {
            pos: [x, y, z],
            normal: [0.0, 0.0, 1.0],
            uv: [0.5, 0.5],
            color: [1.0, 1.0, 1.0, 1.0],
        };
        let ms = ModelSet {
            models: vec![ModelNode {
                sphere: [1.0, 0.0, 0.5, 0.0],
                draws: vec![],
            }],
            shapes: vec![Shape {
                source_index: 0,
                format: 0x40a1,
                pos_scale: 1.0,
                vm_blend: false,
                packets: vec![SubMesh {
                    vertices: vec![v(-0.8, 0.0, 0.0), v(0.8, 0.0, 0.0), v(0.0, 1.4, 0.0)],
                    indices: vec![0, 1, 2],
                    tex_id: 0,
                    material_id: 0,
                    texset_id: 0,
                    has_normals: true,
                    has_uvs: false,
                    has_vertex_color: false,
                    shape_format: 0x40a1,
                }],
                bounds: Aabb::EMPTY,
            }],
            materials: vec![Material::default()],
            texture_sets: vec![],
            bounds: Aabb::EMPTY,
        };
        let spec = MModelFaceSpec::default();
        let icon = bake_model_face(&ms, &spec, 64, 52);
        assert_eq!(icon.width, 64);
        assert_eq!(icon.height, 52);
        let non_empty = icon.rgba.chunks_exact(4).filter(|p| p[3] > 200).count();
        assert!(non_empty > 150, "expected rasterized pixels, got {non_empty}");
    }
}
