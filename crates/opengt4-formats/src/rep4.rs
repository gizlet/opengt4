//! Clean-room parser and compact binary codec for PS2 course `REP4`
//! trackside broadcast replay camera banks (`crs/*` replay camera slots).

use crate::math::{length, Vec3};

const REP4_MAGIC: &[u8; 4] = b"REP4";
const COMPACT_MAGIC: &[u8; 4] = b"R4CB";
const ENTRY_STRIDE: usize = 0x7C;
const MAX_KNOTS: usize = 9;

#[inline]
fn r_u32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}

#[inline]
fn r_f32(b: &[u8], o: usize) -> f32 {
    f32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}

/// Piece-wise linear keyframe channel `(t, value)` with `t` in `[0, 1]`.
#[derive(Debug, Clone, Default)]
pub struct Rep4Channel {
    pub samples: Vec<(f32, f32)>,
}

impl Rep4Channel {
    pub fn constant(v: f32) -> Self {
        Self {
            samples: vec![(0.0, v)],
        }
    }

    /// Evaluate the channel at normalized time `t` in `[0.0, 1.0]`.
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
        let frac = ((t - t0) / (t1 - t0).max(1e-5)).clamp(0.0, 1.0);
        v0 + (v1 - v0) * frac
    }

    fn parse_from_chunk(data: &[u8], off: usize) -> Option<Self> {
        if off == 0 || off + 12 > data.len() {
            return None;
        }
        let n = r_u32(data, off) as usize;
        if n == 0 || n > 4096 || off + 4 + n * 8 > data.len() {
            return None;
        }
        let mut raw = Vec::with_capacity(n);
        for i in 0..n {
            let p = off + 4 + i * 8;
            let t = r_f32(data, p);
            let v = r_f32(data, p + 4);
            if t.is_finite() && v.is_finite() {
                raw.push((t, v));
            }
        }
        if raw.is_empty() {
            return None;
        }
        // Collapse near-constant channels to 1 sample, or uniformly decimate dense 100-pt curves.
        let v0 = raw[0].1;
        let max_dev = raw.iter().map(|&(_, v)| (v - v0).abs()).fold(0.0f32, f32::max);
        if max_dev < 1e-3 {
            return Some(Self::constant(v0));
        }
        if raw.len() <= MAX_KNOTS {
            return Some(Self { samples: raw });
        }
        let mut compact = Vec::with_capacity(MAX_KNOTS);
        for k in 0..MAX_KNOTS {
            let idx = (k * (raw.len() - 1)) / (MAX_KNOTS - 1);
            compact.push(raw[idx]);
        }
        Some(Self { samples: compact })
    }
}

/// One trackside broadcast camera covering runway progress `[s_start, s_end]` (meters).
#[derive(Debug, Clone)]
pub struct Rep4Camera {
    pub cam_type: u32,
    pub s_start: f32,
    pub s_end: f32,
    pub eye_x: Rep4Channel,
    pub eye_y: Rep4Channel,
    pub eye_z: Rep4Channel,
    pub aim_x: Option<Rep4Channel>,
    pub aim_y: Option<Rep4Channel>,
    pub aim_z: Option<Rep4Channel>,
    pub fov: Rep4Channel,
}

/// Complete bank of trackside `REP4` replay cameras for one course.
#[derive(Debug, Clone, Default)]
pub struct Rep4Bank {
    pub cameras: Vec<Rep4Camera>,
}

impl Rep4Bank {
    /// Parse a single `REP4` chunk beginning at `data[0]`.
    pub fn parse(data: &[u8]) -> Option<Self> {
        if data.len() < 0x48 || &data[0..4] != REP4_MAGIC {
            return None;
        }
        let count = r_u32(data, 0x20) as usize;
        let tbl_off = r_u32(data, 0x24) as usize;
        if count == 0 || count > 512 || tbl_off < 0x40 || tbl_off + count * ENTRY_STRIDE > data.len() {
            return None;
        }
        let mut cameras = Vec::with_capacity(count);
        for i in 0..count {
            let e = tbl_off + i * ENTRY_STRIDE;
            let cam_type = r_u32(data, e);
            let s_start = r_f32(data, e + 4);
            let s_end = r_f32(data, e + 8);
            if !s_start.is_finite() || !s_end.is_finite() || (s_end - s_start).abs() < 1.0 {
                continue;
            }
            let ch0 = r_u32(data, e + 0x34) as usize;
            let ch1 = r_u32(data, e + 0x38) as usize;
            let ch2 = r_u32(data, e + 0x3C) as usize;
            let ch3 = r_u32(data, e + 0x40) as usize;
            let ch4 = r_u32(data, e + 0x44) as usize;
            let ch5 = r_u32(data, e + 0x48) as usize;
            let ch6 = r_u32(data, e + 0x4C) as usize;
            let Some(eye_x) = Rep4Channel::parse_from_chunk(data, ch0) else {
                continue;
            };
            let Some(eye_y) = Rep4Channel::parse_from_chunk(data, ch1) else {
                continue;
            };
            let Some(eye_z) = Rep4Channel::parse_from_chunk(data, ch2) else {
                continue;
            };
            let aim_x = Rep4Channel::parse_from_chunk(data, ch3);
            let aim_y = Rep4Channel::parse_from_chunk(data, ch4);
            let aim_z = Rep4Channel::parse_from_chunk(data, ch5);
            let fov = Rep4Channel::parse_from_chunk(data, ch6)
                .unwrap_or_else(|| Rep4Channel::constant(32.0));
            cameras.push(Rep4Camera {
                cam_type,
                s_start: s_start.min(s_end),
                s_end: s_start.max(s_end),
                eye_x,
                eye_y,
                eye_z,
                aim_x,
                aim_y,
                aim_z,
                fov,
            });
        }
        if cameras.is_empty() {
            None
        } else {
            Some(Self { cameras })
        }
    }

    /// Scan a raw `crs/*` course container header (`0..64` section offsets) and extract
    /// the primary trackside `REP4` replay camera bank (the bank with the most cameras).
    pub fn extract_from_course_raw(data: &[u8]) -> Option<Self> {
        if data.len() < 0x100 {
            return None;
        }
        let mut best: Option<Self> = None;
        for s in 0..64 {
            let off = r_u32(data, s * 4) as usize;
            if off >= 0x100 && off + 0x48 <= data.len() && &data[off..off + 4] == REP4_MAGIC {
                let sz_hdr = r_u32(data, off + 0x0C) as usize;
                let end = if sz_hdr >= 0x48 && off + sz_hdr <= data.len() {
                    off + sz_hdr
                } else {
                    data.len()
                };
                if let Some(bank) = Self::parse(&data[off..end]) {
                    if bank.cameras.len() > best.as_ref().map_or(2, |b| b.cameras.len()) {
                        best = Some(bank);
                    }
                }
            }
        }
        best
    }

    /// Evaluate the active disc TV broadcast camera for a target car at runway progress `car_s` (m).
    pub fn eval_tv_camera(
        &self,
        track_len: f32,
        car_s: f32,
        car_pos: Vec3,
    ) -> Option<(Vec3, Vec3, f32)> {
        if self.cameras.is_empty() {
            return None;
        }
        let tlen = track_len.max(100.0);
        let s_mod = car_s.rem_euclid(tlen);
        let candidates = [s_mod, s_mod - tlen, s_mod + tlen];

        let mut picked: Option<(&Rep4Camera, f32)> = None;
        for cam in &self.cameras {
            for &cs in &candidates {
                if cs >= cam.s_start && cs <= cam.s_end {
                    let u = ((cs - cam.s_start) / (cam.s_end - cam.s_start).max(1.0)).clamp(0.0, 1.0);
                    picked = Some((cam, u));
                    break;
                }
            }
            if picked.is_some() {
                break;
            }
        }
        // Nearest-zone fallback across any seam gap.
        let (cam, u) = picked.unwrap_or_else(|| {
            let mut best_c = &self.cameras[0];
            let mut best_d = f32::INFINITY;
            for cam in &self.cameras {
                let mid = 0.5 * (cam.s_start + cam.s_end);
                for &cs in &candidates {
                    let d = (cs - mid).abs();
                    if d < best_d {
                        best_d = d;
                        best_c = cam;
                    }
                }
            }
            (best_c, 0.5)
        });

        let eye = [cam.eye_x.eval(u), cam.eye_y.eval(u), cam.eye_z.eval(u)];
        let mut tgt = [car_pos[0], car_pos[1] + 0.85, car_pos[2]];
        // Blend optional disc aim-target track gently when it lies close to the target car.
        if let (Some(ax), Some(ay), Some(az)) = (&cam.aim_x, &cam.aim_y, &cam.aim_z) {
            let aim = [ax.eval(u), ay.eval(u), az.eval(u)];
            let d_car = length([aim[0] - car_pos[0], aim[1] - car_pos[1], aim[2] - car_pos[2]]);
            if d_car.is_finite() && d_car > 0.25 && d_car < 18.0 {
                tgt = [
                    tgt[0] * 0.72 + aim[0] * 0.28,
                    tgt[1] * 0.72 + aim[1] * 0.28,
                    tgt[2] * 0.72 + aim[2] * 0.28,
                ];
            }
        }
        let dist = length([tgt[0] - eye[0], tgt[1] - eye[1], tgt[2] - eye[2]]);
        // Guard against any non-world camera entry far from the car (> 600 m).
        if !dist.is_finite() || dist > 600.0 || dist < 1.0 {
            return None;
        }
        let raw_fov = cam.fov.eval(u);
        let base_fov = if raw_fov.is_finite() && raw_fov >= 5.0 && raw_fov <= 90.0 {
            raw_fov
        } else {
            32.0
        };
        // Keep close-range flybys comfortably framed while applying telephoto zoom on long straights.
        let min_frame_fov = (5.5f32 / dist.max(4.0)).atan().to_degrees() * 2.0;
        let tele_zoom = if dist > 55.0 {
            (base_fov * (55.0 / dist).sqrt()).max(14.0)
        } else {
            base_fov
        };
        let fov = tele_zoom.max(min_frame_fov).clamp(14.0, 58.0);
        Some((eye, tgt, fov))
    }

    /// Serialize to a tiny self-contained binary blob (`R4CB` v2) for embedding in `og4-v2` courses.
    pub fn to_compact_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(16 + self.cameras.len() * 128);
        out.extend_from_slice(COMPACT_MAGIC);
        out.extend_from_slice(&2u16.to_le_bytes());
        out.extend_from_slice(&(self.cameras.len().min(u16::MAX as usize) as u16).to_le_bytes());
        let push_ch = |buf: &mut Vec<u8>, ch: &Rep4Channel| {
            let n = ch.samples.len().min(u8::MAX as usize);
            buf.push(n as u8);
            for &(t, v) in ch.samples.iter().take(n) {
                buf.extend_from_slice(&t.to_le_bytes());
                buf.extend_from_slice(&v.to_le_bytes());
            }
        };
        for cam in self.cameras.iter().take(u16::MAX as usize) {
            out.extend_from_slice(&cam.cam_type.to_le_bytes());
            out.extend_from_slice(&cam.s_start.to_le_bytes());
            out.extend_from_slice(&cam.s_end.to_le_bytes());
            push_ch(&mut out, &cam.eye_x);
            push_ch(&mut out, &cam.eye_y);
            push_ch(&mut out, &cam.eye_z);
            push_ch(&mut out, &cam.fov);
            let has_aim = cam.aim_x.is_some() && cam.aim_y.is_some() && cam.aim_z.is_some();
            out.push(u8::from(has_aim));
            if has_aim {
                push_ch(&mut out, cam.aim_x.as_ref().unwrap());
                push_ch(&mut out, cam.aim_y.as_ref().unwrap());
                push_ch(&mut out, cam.aim_z.as_ref().unwrap());
            }
        }
        out
    }

    /// Deserialize from a compact `R4CB` blob (v1 or v2) stored inside `og4-v2`.
    pub fn from_compact_bytes(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < 8 || &bytes[0..4] != COMPACT_MAGIC {
            return None;
        }
        let ver = u16::from_le_bytes(bytes[4..6].try_into().ok()?);
        if ver != 1 && ver != 2 {
            return None;
        }
        let count = u16::from_le_bytes(bytes[6..8].try_into().ok()?) as usize;
        let mut p = 8usize;
        let read_ch = |p: &mut usize| -> Option<Rep4Channel> {
            let n = *bytes.get(*p)? as usize;
            *p += 1;
            if *p + n * 8 > bytes.len() {
                return None;
            }
            let mut samples = Vec::with_capacity(n);
            for _ in 0..n {
                let t = r_f32(bytes, *p);
                let v = r_f32(bytes, *p + 4);
                *p += 8;
                samples.push((t, v));
            }
            Some(Rep4Channel { samples })
        };
        let mut cameras = Vec::with_capacity(count);
        for _ in 0..count {
            if p + 12 > bytes.len() {
                return None;
            }
            let cam_type = r_u32(bytes, p);
            let s_start = r_f32(bytes, p + 4);
            let s_end = r_f32(bytes, p + 8);
            p += 12;
            let eye_x = read_ch(&mut p)?;
            let eye_y = read_ch(&mut p)?;
            let eye_z = read_ch(&mut p)?;
            let fov = read_ch(&mut p)?;
            let (aim_x, aim_y, aim_z) = if ver >= 2 {
                let has_aim = *bytes.get(p)? != 0;
                p += 1;
                if has_aim {
                    (Some(read_ch(&mut p)?), Some(read_ch(&mut p)?), Some(read_ch(&mut p)?))
                } else {
                    (None, None, None)
                }
            } else {
                (None, None, None)
            };
            cameras.push(Rep4Camera {
                cam_type,
                s_start,
                s_end,
                eye_x,
                eye_y,
                eye_z,
                aim_x,
                aim_y,
                aim_z,
                fov,
            });
        }
        if cameras.is_empty() {
            None
        } else {
            Some(Self { cameras })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_synthetic_rep4_and_compact_roundtrip() {
        // Synthetic 1-camera REP4 chunk: header(0x48) + 1 entry(0x7C) + 4 channels.
        let tbl = 0x48usize;
        let ch0 = tbl + ENTRY_STRIDE; // eye_x (2 samples)
        let ch1 = ch0 + 4 + 16;       // eye_y (1 sample)
        let ch2 = ch1 + 4 + 8;        // eye_z (1 sample)
        let ch6 = ch2 + 4 + 8;        // fov (1 sample)
        let total = ch6 + 4 + 8;
        let mut buf = vec![0u8; total];
        buf[0..4].copy_from_slice(b"REP4");
        buf[0x0C..0x10].copy_from_slice(&(total as u32).to_le_bytes());
        buf[0x20..0x24].copy_from_slice(&1u32.to_le_bytes());
        buf[0x24..0x28].copy_from_slice(&(tbl as u32).to_le_bytes());

        buf[tbl..tbl + 4].copy_from_slice(&4u32.to_le_bytes());
        buf[tbl + 4..tbl + 8].copy_from_slice(&(-20.0f32).to_le_bytes());
        buf[tbl + 8..tbl + 12].copy_from_slice(&180.0f32.to_le_bytes());
        buf[tbl + 0x34..tbl + 0x38].copy_from_slice(&(ch0 as u32).to_le_bytes());
        buf[tbl + 0x38..tbl + 0x3C].copy_from_slice(&(ch1 as u32).to_le_bytes());
        buf[tbl + 0x3C..tbl + 0x40].copy_from_slice(&(ch2 as u32).to_le_bytes());
        buf[tbl + 0x4C..tbl + 0x50].copy_from_slice(&(ch6 as u32).to_le_bytes());

        let write_ch = |b: &mut [u8], off: usize, pts: &[(f32, f32)]| {
            b[off..off + 4].copy_from_slice(&(pts.len() as u32).to_le_bytes());
            for (i, &(t, v)) in pts.iter().enumerate() {
                b[off + 4 + i * 8..off + 8 + i * 8].copy_from_slice(&t.to_le_bytes());
                b[off + 8 + i * 8..off + 12 + i * 8].copy_from_slice(&v.to_le_bytes());
            }
        };
        write_ch(&mut buf, ch0, &[(0.0, 10.0), (1.0, 30.0)]);
        write_ch(&mut buf, ch1, &[(0.0, 6.0)]);
        write_ch(&mut buf, ch2, &[(0.0, -15.0)]);
        write_ch(&mut buf, ch6, &[(0.0, 24.0)]);

        let bank = Rep4Bank::parse(&buf).expect("parse rep4");
        assert_eq!(bank.cameras.len(), 1);
        // Wrap-around check at s = 990m on a 1000m track (maps to -10m -> u = 0.05 -> eye_x = 11.0).
        let (eye, _tgt, fov) = bank.eval_tv_camera(1000.0, 990.0, [0.0, 0.0, 0.0]).unwrap();
        assert!((eye[0] - 11.0).abs() < 1e-3);
        assert!((eye[1] - 6.0).abs() < 1e-3);
        assert!(fov >= 20.0 && fov <= 45.0);

        let blob = bank.to_compact_bytes();
        let dec = Rep4Bank::from_compact_bytes(&blob).expect("decode compact");
        assert_eq!(dec.cameras.len(), 1);
        let (eye2, _, _) = dec.eval_tv_camera(1000.0, 80.0, [0.0, 0.0, 0.0]).unwrap();
        assert!((eye2[0] - 20.0).abs() < 1e-3);
    }
}
