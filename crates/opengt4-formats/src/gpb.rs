//! Clean-room parser for `gpb2` UI resource archives (`projects/*/*.gpb`),
//! containing `Tex1` UI sprites/backgrounds and `MDLS` 3D map icons.

use std::borrow::Cow;

use crate::mdls::{self, ModelSet};
use crate::rofs::maybe_decompress_ps2zip;
use crate::tex1;
use crate::{Error, Result};

const GPB2_MAGIC: &[u8; 4] = b"gpb2";

#[inline]
fn r32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}

#[inline]
fn r16(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes(b[o..o + 2].try_into().unwrap())
}

/// Decoded RGBA8 UI image cropped to its true transfer dimensions (no power-of-2 padding).
#[derive(Debug, Clone)]
pub struct GpbImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct Gpb2Entry {
    pub name: String,
    pub offset: usize,
    pub size: usize,
}

/// Parsed `gpb2` archive view owning the raw buffer.
#[derive(Debug, Clone)]
pub struct Gpb2Archive {
    raw: Vec<u8>,
    entries: Vec<Gpb2Entry>,
}

impl Gpb2Archive {
    pub fn parse(data: Vec<u8>) -> Result<Self> {
        if data.len() < 16 || &data[0..4] != GPB2_MAGIC {
            return Err(Error::Format("invalid gpb2 header".to_string()));
        }
        let count = r32(&data, 12) as usize;
        if count > 4096 || 16 + count * 16 > data.len() {
            return Err(Error::Format("gpb2 entry table out of bounds".to_string()));
        }
        let mut entries = Vec::with_capacity(count);
        for i in 0..count {
            let base = 16 + i * 16;
            let name_off = r32(&data, base) as usize;
            let data_off = r32(&data, base + 4) as usize;
            let size = r32(&data, base + 8) as usize;
            if name_off >= data.len() || data_off > data.len() {
                continue;
            }
            let end = data[name_off..]
                .iter()
                .position(|&c| c == 0)
                .map_or(data.len(), |rel| name_off + rel);
            let name = String::from_utf8_lossy(&data[name_off..end]).into_owned();
            let clamped = size.min(data.len().saturating_sub(data_off));
            entries.push(Gpb2Entry {
                name,
                offset: data_off,
                size: clamped,
            });
        }
        Ok(Self { raw: data, entries })
    }

    pub fn entries(&self) -> &[Gpb2Entry] {
        &self.entries
    }

    pub fn entry_bytes(&self, name: &str) -> Option<&[u8]> {
        let e = self.entries.iter().find(|e| e.name == name)?;
        Some(&self.raw[e.offset..e.offset + e.size])
    }

    pub fn find_suffix_bytes(&self, suffix: &str) -> Option<&[u8]> {
        let e = self.entries.iter().find(|e| e.name.ends_with(suffix))?;
        Some(&self.raw[e.offset..e.offset + e.size])
    }

    /// Return entry bytes, inflating embedded `PS2ZIP` payloads transparently.
    pub fn entry_bytes_decompressed(&self, name: &str) -> Option<Cow<'_, [u8]>> {
        let raw = self.entry_bytes(name).or_else(|| self.find_suffix_bytes(name))?;
        Some(maybe_decompress_ps2zip(raw))
    }

    /// Decode a `Tex1` entry and crop to its Transfer-0 pixel bounds so power-of-2 padding is removed.
    pub fn decode_image(&self, name: &str) -> Option<GpbImage> {
        let slice = self.entry_bytes_decompressed(name)?;
        decode_tex1_ui_image(&slice)
    }

    /// Decode an embedded `MDLS` 3D icon from the archive.
    pub fn decode_mdls(&self, name: &str) -> Option<ModelSet> {
        let slice = self.entry_bytes_decompressed(name)?;
        mdls::parse_mdls(&slice, true).ok()
    }

    /// Stitch the 16 `map1.png..map16.png` 4×4 tiles from the career world-map archive
    /// into a single downsampled RGBA8 image of `out_w × out_h`.
    pub fn decode_world_map(&self, out_w: u32, out_h: u32) -> Option<GpbImage> {
        let tw = (out_w / 4).max(1) as usize;
        let th = (out_h / 4).max(1) as usize;
        let fw = tw * 4;
        let fh = th * 4;
        let mut rgba = vec![0u8; fw * fh * 4];
        let mut found = 0usize;
        for idx in 1..=16usize {
            let suffix = format!("/map{idx}.png");
            let Some(img) = self.decode_image(&suffix) else {
                continue;
            };
            found += 1;
            let tx = (idx - 1) % 4;
            let ty = (idx - 1) / 4;
            let sw = img.width as usize;
            let sh = img.height as usize;
            for y in 0..th {
                let sy = ((y * sh) / th).min(sh.saturating_sub(1));
                for x in 0..tw {
                    let sx = ((x * sw) / tw).min(sw.saturating_sub(1));
                    let si = (sy * sw + sx) * 4;
                    let di = ((ty * th + y) * fw + (tx * tw + x)) * 4;
                    rgba[di..di + 4].copy_from_slice(&img.rgba[si..si + 4]);
                }
            }
        }
        if found < 8 {
            return None;
        }
        Some(GpbImage {
            width: fw as u32,
            height: fh as u32,
            rgba,
        })
    }
}

/// Decode a standalone `Tex1` UI sprite and crop to its Transfer-0 actual dimensions.
pub fn decode_tex1_ui_image(slice: &[u8]) -> Option<GpbImage> {
    if slice.len() < 0x40 || &slice[0..4] != b"Tex1" {
        return None;
    }
    let ts = tex1::parse_tex1(slice).ok()?;
    let t = ts.textures.first()?;
    let mut cw = t.width;
    let mut ch = t.height;
    let tcnt = r16(slice, 22);
    let toff = r32(slice, 28) as usize;
    if tcnt >= 1 && toff + 12 <= slice.len() {
        let tw = u32::from(r16(slice, toff + 8));
        let th = u32::from(r16(slice, toff + 10));
        if tw >= 4 && th >= 4 && tw <= t.width && th <= t.height {
            cw = tw;
            ch = th;
        }
    }
    if cw == t.width && ch == t.height {
        return Some(GpbImage {
            width: cw,
            height: ch,
            rgba: t.rgba.clone(),
        });
    }
    let mut out = vec![0u8; (cw * ch * 4) as usize];
    let src_stride = t.width as usize * 4;
    let dst_stride = cw as usize * 4;
    for y in 0..ch as usize {
        let s0 = y * src_stride;
        let d0 = y * dst_stride;
        out[d0..d0 + dst_stride].copy_from_slice(&t.rgba[s0..s0 + dst_stride]);
    }
    Some(GpbImage {
        width: cw,
        height: ch,
        rgba: out,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_synthetic_gpb2_archive() {
        let mut buf = vec![0u8; 64];
        buf[0..4].copy_from_slice(GPB2_MAGIC);
        buf[12..16].copy_from_slice(&1u32.to_le_bytes());
        buf[16..20].copy_from_slice(&32u32.to_le_bytes()); // name_off
        buf[20..24].copy_from_slice(&48u32.to_le_bytes()); // data_off
        buf[24..28].copy_from_slice(&4u32.to_le_bytes()); // size
        buf[32..42].copy_from_slice(b"ui/a.png\0\0");
        buf[48..52].copy_from_slice(b"TEST");
        let arc = Gpb2Archive::parse(buf).unwrap();
        assert_eq!(arc.entries().len(), 1);
        assert_eq!(arc.entry_bytes("ui/a.png"), Some(&b"TEST"[..]));
        assert_eq!(arc.find_suffix_bytes("a.png"), Some(&b"TEST"[..]));
    }
}
