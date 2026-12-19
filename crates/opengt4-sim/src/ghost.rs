//! Compact Time Trial ghost-lap recorder, interpolator, and `OG4G` binary codec.

use opengt4_formats::math::Vec3;

const GHOST_MAGIC: &[u8; 4] = b"OG4G";
const GHOST_VERSION: u32 = 1;
pub const GHOST_SAMPLE_HZ: f32 = 10.0;
pub const GHOST_SAMPLE_DT: f32 = 1.0 / GHOST_SAMPLE_HZ;

#[derive(Debug, Clone, Copy, Default)]
pub struct GhostSample {
    pub t: f32,
    pub pos: Vec3,
    pub yaw: f32,
    pub steer: f32,
}

#[derive(Debug, Clone, Default)]
pub struct GhostRecording {
    pub course_id: String,
    pub car_id: String,
    pub lap_time: f32,
    pub samples: Vec<GhostSample>,
}

impl GhostRecording {
    pub fn sample_at(&self, t: f32) -> Option<GhostSample> {
        let n = self.samples.len();
        if n == 0 {
            return None;
        }
        if n == 1 || t <= self.samples[0].t {
            return Some(self.samples[0]);
        }
        if t >= self.samples[n - 1].t {
            return Some(self.samples[n - 1]);
        }
        let hi = self.samples.partition_point(|s| s.t < t).clamp(1, n - 1);
        let a = self.samples[hi - 1];
        let b = self.samples[hi];
        let frac = ((t - a.t) / (b.t - a.t).max(1e-4)).clamp(0.0, 1.0);
        // Shortest-arc yaw interpolation.
        let mut dy = (b.yaw - a.yaw).rem_euclid(std::f32::consts::TAU);
        if dy > std::f32::consts::PI {
            dy -= std::f32::consts::TAU;
        }
        Some(GhostSample {
            t,
            pos: [
                a.pos[0] + (b.pos[0] - a.pos[0]) * frac,
                a.pos[1] + (b.pos[1] - a.pos[1]) * frac,
                a.pos[2] + (b.pos[2] - a.pos[2]) * frac,
            ],
            yaw: (a.yaw + dy * frac).rem_euclid(std::f32::consts::TAU),
            steer: a.steer + (b.steer - a.steer) * frac,
        })
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let cb = self.course_id.as_bytes();
        let kb = self.car_id.as_bytes();
        let count = self.samples.len().min(36_000);
        let mut out = Vec::with_capacity(20 + cb.len() + kb.len() + count * 24);
        out.extend_from_slice(GHOST_MAGIC);
        out.extend_from_slice(&GHOST_VERSION.to_le_bytes());
        out.extend_from_slice(&self.lap_time.to_le_bytes());
        out.extend_from_slice(&(cb.len() as u16).to_le_bytes());
        out.extend_from_slice(cb);
        out.extend_from_slice(&(kb.len() as u16).to_le_bytes());
        out.extend_from_slice(kb);
        out.extend_from_slice(&(count as u32).to_le_bytes());
        for s in self.samples.iter().take(count) {
            out.extend_from_slice(&s.t.to_le_bytes());
            out.extend_from_slice(&s.pos[0].to_le_bytes());
            out.extend_from_slice(&s.pos[1].to_le_bytes());
            out.extend_from_slice(&s.pos[2].to_le_bytes());
            out.extend_from_slice(&s.yaw.to_le_bytes());
            out.extend_from_slice(&s.steer.to_le_bytes());
        }
        out
    }

    pub fn from_bytes(data: &[u8]) -> Option<Self> {
        if data.len() < 20 || &data[0..4] != GHOST_MAGIC {
            return None;
        }
        let ver = u32::from_le_bytes(data[4..8].try_into().ok()?);
        if ver != GHOST_VERSION {
            return None;
        }
        let lap_time = f32::from_le_bytes(data[8..12].try_into().ok()?);
        let mut p = 12usize;
        let clen = u16::from_le_bytes(data.get(p..p + 2)?.try_into().ok()?) as usize;
        p += 2;
        let course_id = std::str::from_utf8(data.get(p..p + clen)?).ok()?.to_string();
        p += clen;
        let klen = u16::from_le_bytes(data.get(p..p + 2)?.try_into().ok()?) as usize;
        p += 2;
        let car_id = std::str::from_utf8(data.get(p..p + klen)?).ok()?.to_string();
        p += klen;
        let count = u32::from_le_bytes(data.get(p..p + 4)?.try_into().ok()?) as usize;
        p += 4;
        if count > 36_000 || p + count * 24 > data.len() {
            return None;
        }
        let mut samples = Vec::with_capacity(count);
        for _ in 0..count {
            let f = |off: usize| f32::from_le_bytes(data[off..off + 4].try_into().unwrap());
            samples.push(GhostSample {
                t: f(p),
                pos: [f(p + 4), f(p + 8), f(p + 12)],
                yaw: f(p + 16),
                steer: f(p + 20),
            });
            p += 24;
        }
        Some(Self { course_id, car_id, lap_time, samples })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ghost_roundtrip_and_yaw_wrap_interpolation() {
        let g = GhostRecording {
            course_id: "track_a".into(),
            car_id: "car_a".into(),
            lap_time: 61.25,
            samples: vec![
                GhostSample { t: 0.0, pos: [0.0, 0.0, 0.0], yaw: 6.2, steer: 0.0 },
                GhostSample { t: 1.0, pos: [10.0, 2.0, 20.0], yaw: 0.1, steer: 0.2 },
            ],
        };
        let bytes = g.to_bytes();
        let dec = GhostRecording::from_bytes(&bytes).expect("decode");
        assert_eq!(dec.course_id, "track_a");
        assert!((dec.lap_time - 61.25).abs() < 1e-4);
        let mid = dec.sample_at(0.5).unwrap();
        assert!((mid.pos[0] - 5.0).abs() < 1e-4);
        // Wrap across TAU: midpoint of 6.2 and 0.1 (~6.383) is ~0.008 rad (near 0, not PI).
        assert!(mid.yaw < 0.2 || mid.yaw > 6.1, "unexpected yaw {}", mid.yaw);
    }
}
