//! PS2 Graphics Synthesizer (GS) virtual VRAM & `Tex1` (TextureSet1) decoder.
//!
//! `Tex1` bundles a list of 32-bit `PSMCT32` DMA uploads (GT4 stores indexed
//! `PSMT8` / `PSMT4` textures pre-swizzled for fast 32-bit transfer) alongside
//! 40-byte `pglTexture` descriptors (`TEX0`, `TEX1`, `MIPTBP1`, `MIPTBP2`, `CLAMP`).
//!
//! Decoding follows the standard public PS2 GS page/block/column/word swizzle
//! layout into a compact local VRAM buffer, then outputs linear RGBA8 pixels
//! ready for OpenGL 3.3 Core / OpenGL ES 3.0.

use crate::{Error, Result};

const TEX1_MAGIC: &[u8; 4] = b"Tex1";
const GS_VRAM_BLOCKS_MAX: usize = 16_384; // 4 MiB / 256 bytes per block

pub const PSM_CT32: u8 = 0x00;
pub const PSM_CT24: u8 = 0x01;
pub const PSM_CT16: u8 = 0x02;
pub const PSM_CT16S: u8 = 0x0A;
pub const PSM_T8: u8 = 0x13;
pub const PSM_T4: u8 = 0x14;
pub const PSM_T8H: u8 = 0x1B;
pub const PSM_T4HL: u8 = 0x24;
pub const PSM_T4HH: u8 = 0x2C;

const BLOCK_32: [[usize; 8]; 4] = [
    [0, 1, 4, 5, 16, 17, 20, 21],
    [2, 3, 6, 7, 18, 19, 22, 23],
    [8, 9, 12, 13, 24, 25, 28, 29],
    [10, 11, 14, 15, 26, 27, 30, 31],
];

const BLOCK_16: [[usize; 4]; 8] = [
    [0, 2, 8, 10],
    [1, 3, 9, 11],
    [4, 6, 12, 14],
    [5, 7, 13, 15],
    [16, 18, 24, 26],
    [17, 19, 25, 27],
    [20, 22, 28, 30],
    [21, 23, 29, 31],
];

const COL_WORD_32: [[usize; 8]; 2] = [
    [0, 1, 4, 5, 8, 9, 12, 13],
    [2, 3, 6, 7, 10, 11, 14, 15],
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WrapMode {
    Repeat,
    Clamp,
}

#[derive(Debug, Clone)]
pub struct DecodedTexture {
    pub width: u32,
    pub height: u32,
    pub psm: u8,
    pub wrap_s: WrapMode,
    pub wrap_t: WrapMode,
    pub has_alpha: bool,
    pub has_translucent: bool,
    pub is_all_zero: bool,
    pub rgba: Vec<u8>,
}

#[derive(Debug, Clone, Default)]
pub struct TextureSet {
    pub textures: Vec<DecodedTexture>,
    pub vram_blocks: u16,
    pub transfer_count: u16,
}

#[derive(Debug, Clone, Copy)]
struct Tex0 {
    tbp0: usize,
    tbw: usize,
    psm: u8,
    width: usize,
    height: usize,
    tcc: bool,
    cbp: usize,
    cpsm: u8,
    csa: usize,
}

impl Tex0 {
    fn from_u64(v: u64) -> Self {
        let tw = ((v >> 26) & 0xF).min(10) as u32;
        let th = ((v >> 30) & 0xF).min(10) as u32;
        Self {
            tbp0: (v & 0x3FFF) as usize,
            tbw: ((v >> 14) & 0x3F) as usize,
            psm: ((v >> 20) & 0x3F) as u8,
            width: 1usize << tw,
            height: 1usize << th,
            tcc: ((v >> 34) & 1) != 0,
            cbp: ((v >> 37) & 0x3FFF) as usize,
            cpsm: ((v >> 51) & 0xF) as u8,
            csa: ((v >> 56) & 0x1F) as usize,
        }
    }
}

/// Optional byte-level VRAM patch (e.g. from `Pat0` palette variations).
#[derive(Debug, Clone)]
pub struct VramPatch {
    pub bp: usize,
    pub bw: usize,
    pub width: usize,
    pub height: usize,
    pub data: Vec<u8>,
}

/// Parse a `Tex1` chunk starting at `data[0]`.
pub fn parse_tex1(data: &[u8]) -> Result<TextureSet> {
    parse_tex1_with_patches(data, &[])
}

/// Parse a `Tex1` chunk and apply optional `PSMCT32` VRAM patches before decoding.
pub fn parse_tex1_with_patches(data: &[u8], patches: &[VramPatch]) -> Result<TextureSet> {
    if data.len() < 0x20 || &data[0..4] != TEX1_MAGIC {
        return Err(Error::Format("invalid Tex1 header".to_string()));
    }
    let total_size = u32::from_le_bytes(data[12..16].try_into().unwrap()) as usize;
    let vram_blocks = u16::from_le_bytes(data[18..20].try_into().unwrap());
    let tex_count = u16::from_le_bytes(data[20..22].try_into().unwrap()) as usize;
    let transfer_count = u16::from_le_bytes(data[22..24].try_into().unwrap());
    let tex_offset = u32::from_le_bytes(data[24..28].try_into().unwrap()) as usize;
    let transfer_offset = u32::from_le_bytes(data[28..32].try_into().unwrap()) as usize;

    if tex_count == 0 || total_size == 0 || tex_offset == 0 {
        return Ok(TextureSet {
            textures: Vec::new(),
            vram_blocks,
            transfer_count,
        });
    }

    let bound = total_size.min(data.len());
    let mut vram = GsVram::new(GS_VRAM_BLOCKS_MAX);

    for ti in 0..(transfer_count as usize) {
        let to = transfer_offset.saturating_add(ti * 12);
        if to + 12 > bound {
            break;
        }
        let doff = u32::from_le_bytes(data[to..to + 4].try_into().unwrap()) as usize;
        let bp = u16::from_le_bytes(data[to + 4..to + 6].try_into().unwrap()) as usize;
        let bw = (data[to + 6] & 0x3F).max(1) as usize;
        let psm = data[to + 7] & 0x3F;
        let w = u16::from_le_bytes(data[to + 8..to + 10].try_into().unwrap()) as usize;
        let h = u16::from_le_bytes(data[to + 10..to + 12].try_into().unwrap()) as usize;
        if doff >= bound || w == 0 || h == 0 {
            continue;
        }
        match psm {
            PSM_CT32 | PSM_CT24 => {
                let need = w.saturating_mul(h).saturating_mul(4);
                if doff + need <= bound {
                    vram.write_psmct32(bp, bw, w, h, &data[doff..doff + need]);
                }
            }
            PSM_CT16 | PSM_CT16S => {
                let need = w.saturating_mul(h).saturating_mul(2);
                if doff + need <= bound {
                    vram.write_psmct16(bp, bw, w, h, &data[doff..doff + need]);
                }
            }
            PSM_T8 | PSM_T8H => {
                let need = w.saturating_mul(h);
                if doff + need <= bound {
                    vram.write_psmt8(bp, bw, w, h, &data[doff..doff + need]);
                }
            }
            PSM_T4 | PSM_T4HL | PSM_T4HH => {
                let need = w.saturating_mul(h).div_ceil(2);
                if doff + need <= bound {
                    vram.write_psmt4(bp, bw, w, h, &data[doff..doff + need]);
                }
            }
            _ => {
                // Fallback: assume PSMCT32 upload if size fits.
                let need = w.saturating_mul(h).saturating_mul(4);
                if doff + need <= bound {
                    vram.write_psmct32(bp, bw, w, h, &data[doff..doff + need]);
                }
            }
        }
    }

    for patch in patches {
        if patch.data.len() >= patch.width * patch.height * 4 {
            vram.write_psmct32(patch.bp, patch.bw.max(1), patch.width, patch.height, &patch.data);
        }
    }

    let mut textures = Vec::with_capacity(tex_count);
    for pi in 0..tex_count {
        let eo = tex_offset.saturating_add(pi * 0x28);
        if eo + 0x28 > bound {
            break;
        }
        let tex0 = Tex0::from_u64(u64::from_le_bytes(data[eo..eo + 8].try_into().unwrap()));
        // GS `CLAMP` lives at offset 0x20 (after TEX0, TEX1, MIPTBP1, MIPTBP2).
        let clamp = u64::from_le_bytes(data[eo + 32..eo + 40].try_into().unwrap());
        let wms = (clamp & 3) as u8;
        let wmt = ((clamp >> 2) & 3) as u8;
        let wrap_s = if wms == 1 || wms == 2 {
            WrapMode::Clamp
        } else {
            WrapMode::Repeat
        };
        let wrap_t = if wmt == 1 || wmt == 2 {
            WrapMode::Clamp
        } else {
            WrapMode::Repeat
        };
        textures.push(vram.decode_texture(tex0, wrap_s, wrap_t));
    }

    Ok(TextureSet {
        textures,
        vram_blocks,
        transfer_count,
    })
}

struct GsVram {
    mem: Vec<u8>,
    blocks: usize,
}

impl GsVram {
    fn new(blocks: usize) -> Self {
        Self {
            mem: vec![0u8; blocks * 256],
            blocks,
        }
    }

    #[inline]
    fn addr_ct32(&self, bp: usize, bw: usize, x: usize, y: usize) -> usize {
        let page = (y >> 5) * bw + (x >> 6);
        let blk = (bp + page * 32 + BLOCK_32[(y & 31) >> 3][(x & 63) >> 3]) % self.blocks;
        let col = (y & 7) >> 1;
        let word = COL_WORD_32[y & 1][x & 7];
        blk * 256 + col * 64 + word * 4
    }

    #[inline]
    fn addr_ct16(&self, bp: usize, bw: usize, x: usize, y: usize) -> usize {
        let page = (y >> 6) * bw + (x >> 6);
        let blk = (bp + page * 32 + BLOCK_16[(y & 63) >> 3][(x & 63) >> 4]) % self.blocks;
        let col = (y & 7) >> 1;
        let word = COL_WORD_32[y & 1][x & 7];
        let hw = (x >> 3) & 1;
        blk * 256 + col * 64 + word * 4 + hw * 2
    }

    fn write_psmct32(&mut self, bp: usize, bw: usize, w: usize, h: usize, src: &[u8]) {
        let mut idx = 0usize;
        for y in 0..h {
            for x in 0..w {
                let a = self.addr_ct32(bp, bw, x, y);
                self.mem[a..a + 4].copy_from_slice(&src[idx..idx + 4]);
                idx += 4;
            }
        }
    }

    fn write_psmct16(&mut self, bp: usize, bw: usize, w: usize, h: usize, src: &[u8]) {
        let mut idx = 0usize;
        for y in 0..h {
            for x in 0..w {
                let a = self.addr_ct16(bp, bw, x, y);
                self.mem[a..a + 2].copy_from_slice(&src[idx..idx + 2]);
                idx += 2;
            }
        }
    }

    #[inline]
    fn addr_t8(&self, bp: usize, ppr_idx: usize, x: usize, y: usize) -> usize {
        let page = (y >> 6) * ppr_idx + (x >> 7);
        let blk = (bp + page * 32 + BLOCK_32[(y & 63) >> 4][(x & 127) >> 4]) % self.blocks;
        let col = (y & 15) >> 2;
        let cy = y & 3;
        let flip = (col & 1) ^ ((cy >> 1) & 1);
        let xx = (x & 15) ^ (flip << 2);
        let word = COL_WORD_32[cy & 1][xx & 7];
        let byte = ((xx >> 3) << 1) | ((cy >> 1) & 1);
        blk * 256 + col * 64 + word * 4 + byte
    }

    #[inline]
    fn addr_t4(&self, bp: usize, ppr_idx: usize, x: usize, y: usize) -> (usize, usize) {
        let page = (y >> 7) * ppr_idx + (x >> 7);
        let blk = (bp + page * 32 + BLOCK_16[(y & 127) >> 4][(x & 127) >> 5]) % self.blocks;
        let col = (y & 15) >> 2;
        let cy = y & 3;
        let flip = (col & 1) ^ ((cy >> 1) & 1);
        let xx = (x & 31) ^ (flip << 2);
        let word = COL_WORD_32[cy & 1][xx & 7];
        let nib = ((xx >> 3) << 1) | ((cy >> 1) & 1);
        (blk * 256 + col * 64 + word * 4 + (nib >> 1), nib & 1)
    }

    fn write_psmt8(&mut self, bp: usize, bw: usize, w: usize, h: usize, src: &[u8]) {
        let ppr_idx = ((bw + 1) >> 1).max(1);
        let mut idx = 0usize;
        for y in 0..h {
            for x in 0..w {
                let a = self.addr_t8(bp, ppr_idx, x, y);
                self.mem[a] = src[idx];
                idx += 1;
            }
        }
    }

    fn write_psmt4(&mut self, bp: usize, bw: usize, w: usize, h: usize, src: &[u8]) {
        let ppr_idx = ((bw + 1) >> 1).max(1);
        let mut px = 0usize;
        for y in 0..h {
            for x in 0..w {
                let v = (src[px >> 1] >> ((px & 1) * 4)) & 0xF;
                let (a, shift_bit) = self.addr_t4(bp, ppr_idx, x, y);
                if shift_bit == 0 {
                    self.mem[a] = (self.mem[a] & 0xF0) | v;
                } else {
                    self.mem[a] = (self.mem[a] & 0x0F) | (v << 4);
                }
                px += 1;
            }
        }
    }

    #[inline]
    fn read_ct32(&self, bp: usize, bw: usize, x: usize, y: usize) -> [u8; 4] {
        let a = self.addr_ct32(bp, bw, x, y);
        [
            self.mem[a],
            self.mem[a + 1],
            self.mem[a + 2],
            self.mem[a + 3],
        ]
    }

    #[inline]
    fn read_ct16(&self, bp: usize, bw: usize, x: usize, y: usize) -> [u8; 4] {
        let a = self.addr_ct16(bp, bw, x, y);
        let v = u16::from_le_bytes([self.mem[a], self.mem[a + 1]]);
        let r = (((v) & 0x1F) * 255 / 31) as u8;
        let g = (((v >> 5) & 0x1F) * 255 / 31) as u8;
        let b = (((v >> 10) & 0x1F) * 255 / 31) as u8;
        let alpha = if (v & 0x8000) != 0 { 0x80 } else { 0x00 };
        [r, g, b, alpha]
    }

    fn read_clut(&self, cbp: usize, cpsm: u8, csa: usize, count: usize) -> Vec<[u8; 4]> {
        let mut pal = vec![[0u8; 4]; count];
        let is_16 = cpsm == PSM_CT16 || cpsm == PSM_CT16S;
        for (i, slot) in pal.iter_mut().enumerate() {
            let raw = if count == 256 {
                // CSM1 256-entry CLUT swaps groups of 8 entries within each 32-entry tile.
                let si = (i & 0xE7) | ((i & 8) << 1) | ((i & 16) >> 1);
                let x = si & 15;
                let y = (si >> 4) + if is_16 { csa } else { 0 };
                if is_16 {
                    self.read_ct16(cbp, 1, x, y)
                } else {
                    self.read_ct32(cbp, 1, x, y)
                }
            } else {
                // CSM1 16-entry CLUT lives in one 8x2 column; for PSMCT32, `csa` advances
                // by 2 per 16-entry column (0, 2, 4, 6 inside a single 8x8 block).
                let x = i & 7;
                let y = (i >> 3) + csa;
                if is_16 {
                    let cx = (i & 7) + ((csa & 1) * 8);
                    let cy = (i >> 3) + ((csa >> 1) * 2);
                    self.read_ct16(cbp, 1, cx, cy)
                } else {
                    self.read_ct32(cbp, 1, x, y)
                }
            };
            *slot = raw;
        }
        pal
    }

    fn decode_texture(&self, t: Tex0, wrap_s: WrapMode, wrap_t: WrapMode) -> DecodedTexture {
        let w = t.width.clamp(1, 1024);
        let h = t.height.clamp(1, 1024);
        let mut rgba = vec![0u8; w * h * 4];
        let mut has_alpha = false;
        let mut mid_alpha = 0usize;
        let mut opaque_alpha = 0usize;
        let mut any_nonzero = false;

        let pal = match t.psm {
            PSM_T8 | PSM_T8H => Some(self.read_clut(t.cbp, t.cpsm, t.csa, 256)),
            PSM_T4 | PSM_T4HL | PSM_T4HH => Some(self.read_clut(t.cbp, t.cpsm, t.csa, 16)),
            _ => None,
        };

        let bw32 = t.tbw.max(1);
        let ppr_idx = ((t.tbw + 1) >> 1).max(1);

        let mut dst = 0usize;
        for y in 0..h {
            for x in 0..w {
                let px = match t.psm {
                    PSM_CT32 => self.read_ct32(t.tbp0, bw32, x, y),
                    PSM_CT24 => {
                        let mut c = self.read_ct32(t.tbp0, bw32, x, y);
                        c[3] = 0x80;
                        c
                    }
                    PSM_CT16 | PSM_CT16S => self.read_ct16(t.tbp0, bw32, x, y),
                    PSM_T8 => {
                        let page = (y >> 6) * ppr_idx + (x >> 7);
                        let blk = (t.tbp0 + page * 32 + BLOCK_32[(y & 63) >> 4][(x & 127) >> 4])
                            % self.blocks;
                        let col = (y & 15) >> 2;
                        let cy = y & 3;
                        let flip = (col & 1) ^ ((cy >> 1) & 1);
                        let xx = (x & 15) ^ (flip << 2);
                        let word = COL_WORD_32[cy & 1][xx & 7];
                        let byte = ((xx >> 3) << 1) | ((cy >> 1) & 1);
                        let idx = self.mem[blk * 256 + col * 64 + word * 4 + byte] as usize;
                        pal.as_ref().unwrap()[idx]
                    }
                    PSM_T4 => {
                        let page = (y >> 7) * ppr_idx + (x >> 7);
                        let blk = (t.tbp0 + page * 32 + BLOCK_16[(y & 127) >> 4][(x & 127) >> 5])
                            % self.blocks;
                        let col = (y & 15) >> 2;
                        let cy = y & 3;
                        let flip = (col & 1) ^ ((cy >> 1) & 1);
                        let xx = (x & 31) ^ (flip << 2);
                        let word = COL_WORD_32[cy & 1][xx & 7];
                        let nib = ((xx >> 3) << 1) | ((cy >> 1) & 1);
                        let byte = self.mem[blk * 256 + col * 64 + word * 4 + (nib >> 1)];
                        let idx = ((byte >> ((nib & 1) * 4)) & 0xF) as usize;
                        pal.as_ref().unwrap()[idx]
                    }
                    PSM_T8H => {
                        let idx = self.read_ct32(t.tbp0, bw32, x, y)[3] as usize;
                        pal.as_ref().unwrap()[idx]
                    }
                    PSM_T4HL => {
                        let idx = (self.read_ct32(t.tbp0, bw32, x, y)[3] & 0xF) as usize;
                        pal.as_ref().unwrap()[idx]
                    }
                    PSM_T4HH => {
                        let idx = ((self.read_ct32(t.tbp0, bw32, x, y)[3] >> 4) & 0xF) as usize;
                        pal.as_ref().unwrap()[idx]
                    }
                    _ => [200, 200, 200, 0x80],
                };

                let a = if t.tcc || matches!(t.psm, PSM_T8 | PSM_T4 | PSM_CT32) {
                    ((px[3].min(0x80) as u32 * 255 + 64) / 128) as u8
                } else {
                    255
                };
                if a < 250 {
                    has_alpha = true;
                    if a >= 20 {
                        mid_alpha += 1;
                    }
                } else {
                    opaque_alpha += 1;
                }
                if (px[0] | px[1] | px[2] | px[3]) != 0 {
                    any_nonzero = true;
                }
                rgba[dst] = px[0];
                rgba[dst + 1] = px[1];
                rgba[dst + 2] = px[2];
                rgba[dst + 3] = a;
                dst += 4;
            }
        }

        let total_px = w * h;
        let has_translucent = has_alpha
            && mid_alpha > 16
            && (mid_alpha * 100 >= total_px * 6 || opaque_alpha * 100 < total_px * 12);

        DecodedTexture {
            width: w as u32,
            height: h as u32,
            psm: t.psm,
            wrap_s,
            wrap_t,
            has_alpha,
            has_translucent,
            is_all_zero: !any_nonzero,
            rgba,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn psmct32_write_and_read_roundtrip() {
        let mut vram = GsVram::new(64);
        let mut src = Vec::with_capacity(64 * 32 * 4);
        for y in 0..32u8 {
            for x in 0..64u8 {
                src.extend_from_slice(&[x * 4, y * 8, x ^ y, 0x80]);
            }
        }
        vram.write_psmct32(0, 1, 64, 32, &src);
        for y in 0..32 {
            for x in 0..64 {
                let got = vram.read_ct32(0, 1, x, y);
                assert_eq!(got, [(x as u8) * 4, (y as u8) * 8, (x ^ y) as u8, 0x80]);
            }
        }
    }

    #[test]
    fn tex1_reads_gs_clamp_at_offset_0x20() {
        let mut buf = vec![0u8; 0x60];
        buf[0..4].copy_from_slice(b"Tex1");
        let blen = buf.len() as u32;
        buf[12..16].copy_from_slice(&blen.to_le_bytes());
        buf[20..22].copy_from_slice(&1u16.to_le_bytes()); // tex_count = 1
        buf[24..28].copy_from_slice(&0x20u32.to_le_bytes()); // tex_offset = 0x20
        // TEX0: 4x4 PSMCT32 (tw=2, th=2, tbw=1)
        let tex0: u64 = (1 << 14) | (2 << 26) | (2 << 30);
        buf[0x20..0x28].copy_from_slice(&tex0.to_le_bytes());
        // MIPTBP1 at +0x10 is 0; CLAMP at +0x20 has WMS=0 (Repeat), WMT=2 (RegionClamp).
        let clamp: u64 = 0 | (2 << 2);
        buf[0x40..0x48].copy_from_slice(&clamp.to_le_bytes());
        let ts = parse_tex1(&buf).unwrap();
        assert_eq!(ts.textures.len(), 1);
        assert_eq!(ts.textures[0].wrap_s, WrapMode::Repeat);
        assert_eq!(ts.textures[0].wrap_t, WrapMode::Clamp);
    }
}
