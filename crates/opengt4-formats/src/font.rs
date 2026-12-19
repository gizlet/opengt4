//! Clean-room parsers for PS2-era `KNJI` 4-bit antialiased bitmap CJK fonts
//! (`font/*.kf`) and `FT01` multi-face `Tex1` sprite fonts (`font/*.fnt`).

use crate::tex1::{self, TextureSet};
use crate::{Error, Result};

const KNJI_MAGIC: &[u8; 4] = b"KNJI";
const FT01_MAGIC: &[u8; 4] = b"FT01";

#[inline]
fn r16(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes(b[o..o + 2].try_into().unwrap())
}

#[inline]
fn r32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}

/// Decoded `KNJI` 4-bit bitmap font (16-color RGBA palette with built-in dark outline).
#[derive(Debug, Clone)]
pub struct KnjiFont {
    pub min_cp: u16,
    pub max_cp: u16,
    pub glyph_w: u16,
    pub glyph_h: u16,
    pub bytes_per_glyph: usize,
    pub palette: [[u8; 4]; 16],
    cp_map: Vec<u16>,
    glyph_data: Vec<u8>,
    glyph_count: usize,
}

impl KnjiFont {
    pub fn parse(data: &[u8]) -> Result<Self> {
        if data.len() < 0xE0 || &data[0..4] != KNJI_MAGIC {
            return Err(Error::Format("invalid KNJI font header".to_string()));
        }
        let tbl_off = r32(data, 0x14) as usize;
        let pal_off = r32(data, 0x18) as usize;
        if pal_off + 64 > data.len() || tbl_off + 4 > data.len() {
            return Err(Error::Format("KNJI palette/table out of bounds".to_string()));
        }
        let mut palette = [[0u8; 4]; 16];
        for (i, slot) in palette.iter_mut().enumerate() {
            let p = pal_off + i * 4;
            let raw_a = data[p + 3];
            // PS2 GS alpha range is 0x00..=0x80.
            let a = (u16::from(raw_a) * 2).min(255) as u8;
            *slot = [data[p], data[p + 1], data[p + 2], a];
        }
        let face_off = r32(data, tbl_off) as usize;
        if face_off + 24 > data.len() {
            return Err(Error::Format("KNJI face header out of bounds".to_string()));
        }
        let min_cp = r16(data, face_off);
        let max_cp = r16(data, face_off + 2);
        let data_off = r32(data, face_off + 4) as usize;
        let map_off = r32(data, face_off + 8) as usize;
        let glyph_w = r16(data, face_off + 12);
        let glyph_h = r16(data, face_off + 14);
        let bpg = r16(data, face_off + 16) as usize;
        if max_cp < min_cp || glyph_w == 0 || glyph_h == 0 || bpg == 0 {
            return Err(Error::Format("invalid KNJI glyph geometry".to_string()));
        }
        let row_bytes = (glyph_w as usize).div_ceil(2);
        if row_bytes * glyph_h as usize > bpg {
            return Err(Error::Format("KNJI glyph stride exceeds bytes_per_glyph".to_string()));
        }
        let cp_span = (max_cp as usize - min_cp as usize) + 1;
        let map_end = map_off.saturating_add(cp_span * 2);
        if map_end > data.len() || data_off > data.len() {
            return Err(Error::Format("KNJI map/data out of bounds".to_string()));
        }
        let mut cp_map = Vec::with_capacity(cp_span);
        for i in 0..cp_span {
            cp_map.push(r16(data, map_off + i * 2));
        }
        let glyph_data = data[data_off..].to_vec();
        let glyph_count = glyph_data.len() / bpg;
        Ok(Self {
            min_cp,
            max_cp,
            glyph_w,
            glyph_h,
            bytes_per_glyph: bpg,
            palette,
            cp_map,
            glyph_data,
            glyph_count,
        })
    }

    pub fn glyph_count(&self) -> usize {
        self.glyph_count
    }

    pub fn glyph_index(&self, ch: char) -> Option<usize> {
        let u = ch as u32;
        if u < u32::from(self.min_cp) || u > u32::from(self.max_cp) {
            return None;
        }
        let idx = self.cp_map[u as usize - self.min_cp as usize];
        if idx == 0xFFFF || (idx as usize) >= self.glyph_count {
            None
        } else {
            Some(idx as usize)
        }
    }

    /// Rasterize a single glyph to tightly packed `glyph_w * glyph_h * 4` RGBA8 bytes.
    pub fn render_glyph_rgba(&self, ch: char) -> Option<(u32, u32, Vec<u8>)> {
        let idx = self.glyph_index(ch)?;
        let start = idx * self.bytes_per_glyph;
        let src = self.glyph_data.get(start..start + self.bytes_per_glyph)?;
        let w = self.glyph_w as usize;
        let h = self.glyph_h as usize;
        let stride = w.div_ceil(2);
        let mut out = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let b = src[y * stride + (x >> 1)];
                let nib = if (x & 1) == 0 { b & 0x0F } else { b >> 4 } as usize;
                let px = self.palette[nib];
                let dst = (y * w + x) * 4;
                out[dst..dst + 4].copy_from_slice(&px);
            }
        }
        Some((self.glyph_w as u32, self.glyph_h as u32, out))
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Ft01Glyph {
    pub bearing_x: i8,
    pub bearing_y: i8,
    pub width: u8,
    pub height: u8,
    pub advance: u8,
    pub tex_x: u16,
    pub tex_y: u16,
}

#[derive(Debug, Clone)]
pub struct Ft01Face {
    pub cp_lo: u16,
    pub cp_hi: u16,
    pub cell_w: u8,
    pub cell_h: u8,
    pub glyphs: Vec<Ft01Glyph>,
    pub tex_width: u32,
    pub tex_height: u32,
    pub tex_rgba: Vec<u8>,
}

impl Ft01Face {
    pub fn glyph(&self, ch: char) -> Option<&Ft01Glyph> {
        let u = ch as u32;
        if u < u32::from(self.cp_lo) || u > u32::from(self.cp_hi) {
            return None;
        }
        let g = self.glyphs.get(u as usize - self.cp_lo as usize)?;
        if g.width == 0 && g.advance == 0 {
            None
        } else {
            Some(g)
        }
    }
}

/// Decoded `FT01` multi-face sprite font (contains embedded `Tex1` texture pages).
#[derive(Debug, Clone)]
pub struct Ft01Font {
    pub faces: Vec<Ft01Face>,
}

impl Ft01Font {
    pub fn parse(data: &[u8]) -> Result<Self> {
        if data.len() < 0x30 || &data[0..4] != FT01_MAGIC {
            return Err(Error::Format("invalid FT01 font header".to_string()));
        }
        let face_cnt = r16(data, 0x10) as usize;
        let face_tbl = r32(data, 0x14) as usize;
        let tex_tbl = r32(data, 0x18) as usize;
        if face_cnt == 0
            || face_tbl + face_cnt * 4 > data.len()
            || tex_tbl + face_cnt * 4 > data.len()
        {
            return Err(Error::Format("FT01 tables out of bounds".to_string()));
        }
        let mut faces = Vec::with_capacity(face_cnt);
        for i in 0..face_cnt {
            let fo = r32(data, face_tbl + i * 4) as usize;
            let to = r32(data, tex_tbl + i * 4) as usize;
            if fo + 16 > data.len() || to + 16 > data.len() {
                continue;
            }
            let g_off = r32(data, fo + 4) as usize;
            let cp_lo = r16(data, fo + 8);
            let cp_hi = r16(data, fo + 10);
            let cell_w = data[fo + 12];
            let cell_h = data[fo + 13];
            if cp_hi < cp_lo {
                continue;
            }
            let nc = (cp_hi as usize - cp_lo as usize) + 1;
            if g_off + nc * 20 > data.len() {
                continue;
            }
            let Ok(TextureSet { textures, .. }) = tex1::parse_tex1(&data[to..]) else {
                continue;
            };
            let Some(tex) = textures.into_iter().next() else {
                continue;
            };
            let mut glyphs = Vec::with_capacity(nc);
            for c in 0..nc {
                let p = g_off + c * 20;
                glyphs.push(Ft01Glyph {
                    bearing_x: data[p] as i8,
                    bearing_y: data[p + 1] as i8,
                    width: data[p + 2],
                    height: data[p + 3],
                    advance: data[p + 4],
                    tex_x: r16(data, p + 8),
                    tex_y: r16(data, p + 10),
                });
            }
            faces.push(Ft01Face {
                cp_lo,
                cp_hi,
                cell_w: cell_w.max(1),
                cell_h: cell_h.max(1),
                glyphs,
                tex_width: tex.width,
                tex_height: tex.height,
                tex_rgba: tex.rgba,
            });
        }
        if faces.is_empty() {
            return Err(Error::Format("FT01 contained no decodable faces".to_string()));
        }
        Ok(Self { faces })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_synthetic_knji_glyph() {
        let mut buf = vec![0u8; 0x100 + 4 + 32];
        buf[0..4].copy_from_slice(KNJI_MAGIC);
        buf[0x10..0x12].copy_from_slice(&1u16.to_le_bytes());
        buf[0x12..0x14].copy_from_slice(&1u16.to_le_bytes());
        buf[0x14..0x18].copy_from_slice(&0xB0u32.to_le_bytes());
        buf[0x18..0x1C].copy_from_slice(&0x30u32.to_le_bytes());
        // Palette entry 14 = opaque white (PS2 alpha 0x80)
        buf[0x30 + 14 * 4..0x30 + 15 * 4].copy_from_slice(&[255, 255, 255, 0x80]);
        buf[0xB0..0xB4].copy_from_slice(&0xC0u32.to_le_bytes());
        buf[0xC0..0xC2].copy_from_slice(&0x4E00u16.to_le_bytes());
        buf[0xC2..0xC4].copy_from_slice(&0x4E01u16.to_le_bytes());
        buf[0xC4..0xC8].copy_from_slice(&0x104u32.to_le_bytes());
        buf[0xC8..0xCC].copy_from_slice(&0x100u32.to_le_bytes());
        buf[0xCC..0xCE].copy_from_slice(&4u16.to_le_bytes());
        buf[0xCE..0xD0].copy_from_slice(&4u16.to_le_bytes());
        buf[0xD0..0xD2].copy_from_slice(&32u16.to_le_bytes());
        buf[0x100..0x102].copy_from_slice(&0u16.to_le_bytes());
        buf[0x102..0x104].copy_from_slice(&0xFFFFu16.to_le_bytes());
        buf[0x104] = 0xE0; // pixel (0,0)=0, pixel (1,0)=14
        let kf = KnjiFont::parse(&buf).unwrap();
        let (w, h, rgba) = kf.render_glyph_rgba('\u{4E00}').unwrap();
        assert_eq!((w, h), (4, 4));
        assert_eq!(&rgba[0..4], &[0, 0, 0, 0]);
        assert_eq!(&rgba[4..8], &[255, 255, 255, 255]);
        assert!(kf.render_glyph_rgba('\u{4E01}').is_none());
    }
}
