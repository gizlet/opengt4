//! Clean-room header, metadata, and keyframe spline readers for PS2 `Mot1`
//! motion/animation chunks and `GTRC` camera tracks (`cameras/{start,replay,attach}.cam`).

use crate::{Error, Result};

const MOT1_MAGIC: &[u8; 4] = b"Mot1";
const GTRC_MAGIC: &[u8; 4] = b"GTRC";

#[inline]
fn r_u32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}

#[inline]
fn r_f32(b: &[u8], o: usize) -> f32 {
    f32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mot1Header {
    pub data_offset: u32,
    pub track_count: u16,
    pub channel_count: u16,
    pub keyframe_offset: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GtrcHeader {
    pub file_size: u32,
    pub version: u32,
    pub group_count: u32,
    pub camera_count: u32,
    pub table_offset: u32,
    pub data_offset: u32,
}

/// Piece-wise linear `(t, value)` keyframe curve inside a `GTRC` camera track (`t` in `[0, 1]`).
#[derive(Debug, Clone, Default)]
pub struct GtrcChannel {
    pub samples: Vec<(f32, f32)>,
}

impl GtrcChannel {
    pub fn constant(v: f32) -> Self {
        Self {
            samples: vec![(0.0, v)],
        }
    }

    pub fn eval(&self, t: f32) -> f32 {
        let n = self.samples.len();
        if n == 0 {
            return 0.0;
        }
        if n == 1 || t <= self.samples[0].0 {
            return self.samples[0].1;
        }
        if t >= self.samples[n - 1].0 {
            return self.samples[n - 1].1;
        }
        let hi = self.samples.partition_point(|s| s.0 < t).clamp(1, n - 1);
        let (t0, v0) = self.samples[hi - 1];
        let (t1, v1) = self.samples[hi];
        let span = t1 - t0;
        if span <= 1e-4 {
            // Instantaneous camera cut between acts.
            return v1;
        }
        let frac = ((t - t0) / span).clamp(0.0, 1.0);
        v0 + (v1 - v0) * frac
    }

    fn parse(data: &[u8], off: usize) -> Option<Self> {
        if off == 0 || off + 12 > data.len() {
            return None;
        }
        let n = r_u32(data, off) as usize;
        if n == 0 || n > 4096 || off + 4 + n * 8 > data.len() {
            return None;
        }
        let mut samples = Vec::with_capacity(n);
        for i in 0..n {
            let p = off + 4 + i * 8;
            let t = r_f32(data, p);
            let v = r_f32(data, p + 4);
            if t.is_finite() && v.is_finite() {
                samples.push((t, v));
            }
        }
        if samples.is_empty() {
            None
        } else {
            Some(Self { samples })
        }
    }
}

/// Decoded `GTRC` camera animation track (`cameras/start.cam`, etc.) in car-local
/// coordinates (`+X` right, `+Y` up, `+Z` forward).
#[derive(Debug, Clone)]
pub struct GtrcTrack {
    /// Camera focal cotangent `cot(fovy / 2)` (e.g. `2.4142` => `45.0°`).
    pub fov_cot: GtrcChannel,
    pub eye_x: GtrcChannel,
    pub eye_y: GtrcChannel,
    pub eye_z: GtrcChannel,
    pub tgt_x: GtrcChannel,
    pub tgt_y: GtrcChannel,
    pub tgt_z: GtrcChannel,
}

impl GtrcTrack {
    /// Sample `(local_eye, local_target, fov_deg)` at normalized time `t` in `[0.0, 1.0]`.
    pub fn sample(&self, t: f32) -> ([f32; 3], [f32; 3], f32) {
        let cot = self.fov_cot.eval(t).clamp(0.6, 8.0);
        let fov_deg = (2.0 * (1.0 / cot).atan()).to_degrees().clamp(18.0, 75.0);
        let eye = [self.eye_x.eval(t), self.eye_y.eval(t), self.eye_z.eval(t)];
        let tgt = [self.tgt_x.eval(t), self.tgt_y.eval(t), self.tgt_z.eval(t)];
        (eye, tgt, fov_deg)
    }
}

pub fn parse_mot1_header(data: &[u8]) -> Result<Mot1Header> {
    if data.len() < 0x20 || &data[0..4] != MOT1_MAGIC {
        return Err(Error::Format("invalid Mot1 header".to_string()));
    }
    Ok(Mot1Header {
        data_offset: r_u32(data, 0x10),
        track_count: u16::from_le_bytes(data[0x14..0x16].try_into().unwrap()),
        channel_count: u16::from_le_bytes(data[0x16..0x18].try_into().unwrap()),
        keyframe_offset: r_u32(data, 0x18),
    })
}

pub fn parse_gtrc_header(data: &[u8]) -> Result<GtrcHeader> {
    if data.len() < 0x38 || &data[0..4] != GTRC_MAGIC {
        return Err(Error::Format("invalid GTRC header".to_string()));
    }
    Ok(GtrcHeader {
        file_size: r_u32(data, 0x0C),
        version: r_u32(data, 0x10),
        group_count: r_u32(data, 0x20),
        camera_count: r_u32(data, 0x24),
        table_offset: r_u32(data, 0x28),
        data_offset: r_u32(data, 0x30),
    })
}

/// Parse the primary camera spline (`cam[0]`) from a `GTRC` `.cam` container.
pub fn parse_gtrc_track(data: &[u8]) -> Result<GtrcTrack> {
    let hdr = parse_gtrc_header(data)?;
    let base = hdr.table_offset as usize;
    if hdr.camera_count == 0 || base + 0x64 > data.len() {
        return Err(Error::Format("GTRC camera table out of bounds".to_string()));
    }
    let ch_fov = r_u32(data, base + 0x34) as usize;
    let ch_ex = r_u32(data, base + 0x40) as usize;
    let ch_ey = r_u32(data, base + 0x44) as usize;
    let ch_ez = r_u32(data, base + 0x48) as usize;
    let ch_tx = r_u32(data, base + 0x58) as usize;
    let ch_ty = r_u32(data, base + 0x5C) as usize;
    let ch_tz = r_u32(data, base + 0x60) as usize;

    let fov_cot = GtrcChannel::parse(data, ch_fov).unwrap_or_else(|| GtrcChannel::constant(2.4142));
    let eye_x = GtrcChannel::parse(data, ch_ex)
        .ok_or_else(|| Error::Format("GTRC missing eye_x channel".to_string()))?;
    let eye_y = GtrcChannel::parse(data, ch_ey)
        .ok_or_else(|| Error::Format("GTRC missing eye_y channel".to_string()))?;
    let eye_z = GtrcChannel::parse(data, ch_ez)
        .ok_or_else(|| Error::Format("GTRC missing eye_z channel".to_string()))?;
    let tgt_x = GtrcChannel::parse(data, ch_tx).unwrap_or_else(|| GtrcChannel::constant(0.0));
    let tgt_y = GtrcChannel::parse(data, ch_ty).unwrap_or_else(|| GtrcChannel::constant(0.55));
    let tgt_z = GtrcChannel::parse(data, ch_tz).unwrap_or_else(|| GtrcChannel::constant(0.0));

    Ok(GtrcTrack {
        fov_cot,
        eye_x,
        eye_y,
        eye_z,
        tgt_x,
        tgt_y,
        tgt_z,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push_ch(buf: &mut Vec<u8>, samples: &[(f32, f32)]) -> u32 {
        let off = buf.len() as u32;
        buf.extend_from_slice(&(samples.len() as u32).to_le_bytes());
        for &(t, v) in samples {
            buf.extend_from_slice(&t.to_le_bytes());
            buf.extend_from_slice(&v.to_le_bytes());
        }
        off
    }

    #[test]
    fn parse_synthetic_mot1_and_gtrc_track() {
        let mut m = vec![0u8; 0x20];
        m[0..4].copy_from_slice(b"Mot1");
        m[0x10..0x14].copy_from_slice(&0x8B0u32.to_le_bytes());
        m[0x14..0x16].copy_from_slice(&1u16.to_le_bytes());
        m[0x16..0x18].copy_from_slice(&4u16.to_le_bytes());
        m[0x18..0x1C].copy_from_slice(&0x900u32.to_le_bytes());
        let mh = parse_mot1_header(&m).unwrap();
        assert_eq!(mh.channel_count, 4);

        let mut g = vec![0u8; 0xC0];
        g[0..4].copy_from_slice(b"GTRC");
        g[0x10..0x14].copy_from_slice(&4u32.to_le_bytes());
        g[0x20..0x24].copy_from_slice(&1u32.to_le_bytes());
        g[0x24..0x28].copy_from_slice(&1u32.to_le_bytes());
        g[0x28..0x2C].copy_from_slice(&0x40u32.to_le_bytes());
        g[0x30..0x34].copy_from_slice(&0xC0u32.to_le_bytes());

        let o_fov = push_ch(&mut g, &[(0.0, 2.4142135), (1.0, 2.4142135)]);
        let o_ex = push_ch(&mut g, &[(0.0, 3.0), (1.0, -3.0)]);
        let o_ey = push_ch(&mut g, &[(0.0, 2.0), (1.0, 1.5)]);
        let o_ez = push_ch(&mut g, &[(0.0, 24.0), (1.0, 6.0)]);
        let o_tx = push_ch(&mut g, &[(0.0, 0.0), (1.0, 0.0)]);
        let o_ty = push_ch(&mut g, &[(0.0, 0.5), (1.0, 0.5)]);
        let o_tz = push_ch(&mut g, &[(0.0, 0.0), (1.0, 0.0)]);
        let len = g.len() as u32;
        g[0x0C..0x10].copy_from_slice(&len.to_le_bytes());
        g[0x40 + 0x34..0x40 + 0x38].copy_from_slice(&o_fov.to_le_bytes());
        g[0x40 + 0x40..0x40 + 0x44].copy_from_slice(&o_ex.to_le_bytes());
        g[0x40 + 0x44..0x40 + 0x48].copy_from_slice(&o_ey.to_le_bytes());
        g[0x40 + 0x48..0x40 + 0x4C].copy_from_slice(&o_ez.to_le_bytes());
        g[0x40 + 0x58..0x40 + 0x5C].copy_from_slice(&o_tx.to_le_bytes());
        g[0x40 + 0x5C..0x40 + 0x60].copy_from_slice(&o_ty.to_le_bytes());
        g[0x40 + 0x60..0x40 + 0x64].copy_from_slice(&o_tz.to_le_bytes());

        let tr = parse_gtrc_track(&g).unwrap();
        let (eye, tgt, fov) = tr.sample(0.5);
        assert!((fov - 45.0).abs() < 0.05);
        assert!((eye[0] - 0.0).abs() < 1e-4);
        assert!((eye[2] - 15.0).abs() < 1e-4);
        assert!((tgt[1] - 0.5).abs() < 1e-4);
    }
}
