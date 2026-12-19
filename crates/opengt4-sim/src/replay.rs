//! Multi-car 15 Hz race replay recorder, `OG4R` binary serializer, playback
//! controller, trackside broadcast TV camera synthesizer, and Doppler calculator.

use opengt4_formats::math::{dot, length, Mat4, Vec3};
use opengt4_formats::rep4::Rep4Bank;
use opengt4_formats::runway::Runway;

const REPLAY_MAGIC: &[u8; 4] = b"OG4R";
const REPLAY_VERSION: u32 = 1;
pub const REPLAY_SAMPLE_HZ: f32 = 15.0;
pub const REPLAY_SAMPLE_DT: f32 = 1.0 / REPLAY_SAMPLE_HZ;
pub const REPLAY_MAX_FRAMES: usize = 18_000; // 20 minutes @ 15 Hz

#[derive(Debug, Clone, Copy, Default)]
pub struct ReplayCarFrame {
    pub pos: Vec3,
    pub yaw: f32,
    pub pitch: f32,
    pub roll: f32,
    pub steer: f32,
    pub wheel_spin: f32,
    pub rpm: f32,
    pub speed_mps: f32,
    pub gear: i8,
    pub braking: bool,
    pub afterfire: f32,
    pub lat_g: f32,
}

impl ReplayCarFrame {
    pub fn body_matrix(&self) -> Mat4 {
        Mat4::translation(self.pos)
            .mul(Mat4::rotation_y(self.yaw))
            .mul(Mat4::rotation_x(self.pitch))
            .mul(Mat4::rotation_z(self.roll))
    }

    pub fn shadow_matrix(&self) -> Mat4 {
        Mat4::translation(self.pos).mul(Mat4::rotation_y(self.yaw))
    }
}

#[derive(Debug, Clone, Default)]
pub struct ReplayFrame {
    pub t: f32,
    pub cars: Vec<ReplayCarFrame>,
}

#[derive(Debug, Clone, Default)]
pub struct ReplayRecording {
    pub course_id: String,
    pub car_ids: Vec<String>,
    pub frames: Vec<ReplayFrame>,
}

impl ReplayRecording {
    pub fn duration(&self) -> f32 {
        self.frames.last().map_or(0.0, |f| f.t)
    }

    pub fn sample_at(&self, t: f32) -> Option<ReplayFrame> {
        let n = self.frames.len();
        if n == 0 {
            return None;
        }
        if n == 1 || t <= self.frames[0].t {
            return Some(self.frames[0].clone());
        }
        if t >= self.frames[n - 1].t {
            return Some(self.frames[n - 1].clone());
        }
        let hi = self.frames.partition_point(|f| f.t < t).clamp(1, n - 1);
        let a = &self.frames[hi - 1];
        let b = &self.frames[hi];
        let frac = ((t - a.t) / (b.t - a.t).max(1e-4)).clamp(0.0, 1.0);
        let lerp = |u: f32, v: f32| u + (v - u) * frac;
        let lerp_ang = |u: f32, v: f32| {
            let mut d = (v - u).rem_euclid(std::f32::consts::TAU);
            if d > std::f32::consts::PI {
                d -= std::f32::consts::TAU;
            }
            (u + d * frac).rem_euclid(std::f32::consts::TAU)
        };
        let nc = a.cars.len().min(b.cars.len());
        let mut cars = Vec::with_capacity(nc);
        for i in 0..nc {
            let ca = a.cars[i];
            let cb = b.cars[i];
            cars.push(ReplayCarFrame {
                pos: [lerp(ca.pos[0], cb.pos[0]), lerp(ca.pos[1], cb.pos[1]), lerp(ca.pos[2], cb.pos[2])],
                yaw: lerp_ang(ca.yaw, cb.yaw),
                pitch: lerp(ca.pitch, cb.pitch),
                roll: lerp(ca.roll, cb.roll),
                steer: lerp(ca.steer, cb.steer),
                wheel_spin: lerp_ang(ca.wheel_spin, cb.wheel_spin),
                rpm: lerp(ca.rpm, cb.rpm),
                speed_mps: lerp(ca.speed_mps, cb.speed_mps),
                gear: if frac < 0.5 { ca.gear } else { cb.gear },
                braking: if frac < 0.5 { ca.braking } else { cb.braking },
                afterfire: lerp(ca.afterfire, cb.afterfire),
                lat_g: lerp(ca.lat_g, cb.lat_g),
            });
        }
        Some(ReplayFrame { t, cars })
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let nc = self.car_ids.len().min(16);
        let nf = self.frames.len().min(REPLAY_MAX_FRAMES);
        let mut out = Vec::with_capacity(64 + nf * (4 + nc * 50));
        out.extend_from_slice(REPLAY_MAGIC);
        out.extend_from_slice(&REPLAY_VERSION.to_le_bytes());
        let cb = self.course_id.as_bytes();
        out.extend_from_slice(&(cb.len() as u16).to_le_bytes());
        out.extend_from_slice(cb);
        out.extend_from_slice(&(nc as u16).to_le_bytes());
        for cid in self.car_ids.iter().take(nc) {
            let kb = cid.as_bytes();
            out.extend_from_slice(&(kb.len() as u16).to_le_bytes());
            out.extend_from_slice(kb);
        }
        out.extend_from_slice(&(nf as u32).to_le_bytes());
        for fr in self.frames.iter().take(nf) {
            out.extend_from_slice(&fr.t.to_le_bytes());
            for c in fr.cars.iter().take(nc) {
                for &v in &[
                    c.pos[0], c.pos[1], c.pos[2], c.yaw, c.pitch, c.roll, c.steer, c.wheel_spin,
                    c.rpm, c.speed_mps, c.afterfire, c.lat_g,
                ] {
                    out.extend_from_slice(&v.to_le_bytes());
                }
                out.push(c.gear as u8);
                out.push(u8::from(c.braking));
            }
        }
        out
    }

    pub fn from_bytes(data: &[u8]) -> Option<Self> {
        if data.len() < 16 || &data[0..4] != REPLAY_MAGIC {
            return None;
        }
        if u32::from_le_bytes(data[4..8].try_into().ok()?) != REPLAY_VERSION {
            return None;
        }
        let mut p = 8usize;
        let clen = u16::from_le_bytes(data.get(p..p + 2)?.try_into().ok()?) as usize;
        p += 2;
        let course_id = std::str::from_utf8(data.get(p..p + clen)?).ok()?.to_string();
        p += clen;
        let nc = u16::from_le_bytes(data.get(p..p + 2)?.try_into().ok()?) as usize;
        p += 2;
        if nc > 16 {
            return None;
        }
        let mut car_ids = Vec::with_capacity(nc);
        for _ in 0..nc {
            let kl = u16::from_le_bytes(data.get(p..p + 2)?.try_into().ok()?) as usize;
            p += 2;
            car_ids.push(std::str::from_utf8(data.get(p..p + kl)?).ok()?.to_string());
            p += kl;
        }
        let nf = u32::from_le_bytes(data.get(p..p + 4)?.try_into().ok()?) as usize;
        p += 4;
        if nf > REPLAY_MAX_FRAMES || p + nf * (4 + nc * 50) > data.len() {
            return None;
        }
        let mut frames = Vec::with_capacity(nf);
        let rf = |d: &[u8], o: usize| f32::from_le_bytes(d[o..o + 4].try_into().unwrap());
        for _ in 0..nf {
            let t = rf(data, p);
            p += 4;
            let mut cars = Vec::with_capacity(nc);
            for _ in 0..nc {
                cars.push(ReplayCarFrame {
                    pos: [rf(data, p), rf(data, p + 4), rf(data, p + 8)],
                    yaw: rf(data, p + 12),
                    pitch: rf(data, p + 16),
                    roll: rf(data, p + 20),
                    steer: rf(data, p + 24),
                    wheel_spin: rf(data, p + 28),
                    rpm: rf(data, p + 32),
                    speed_mps: rf(data, p + 36),
                    afterfire: rf(data, p + 40),
                    lat_g: rf(data, p + 44),
                    gear: data[p + 48] as i8,
                    braking: data[p + 49] != 0,
                });
                p += 50;
            }
            frames.push(ReplayFrame { t, cars });
        }
        Some(Self { course_id, car_ids, frames })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplayCamMode {
    Tv,
    Chase,
    Hood,
    Bumper,
    Orbit,
}

impl ReplayCamMode {
    pub fn next(self) -> Self {
        match self {
            Self::Tv => Self::Chase,
            Self::Chase => Self::Hood,
            Self::Hood => Self::Bumper,
            Self::Bumper => Self::Orbit,
            Self::Orbit => Self::Tv,
        }
    }

    pub fn label(self, zh: bool) -> &'static str {
        match (self, zh) {
            (Self::Tv, false) => "TV CAM",
            (Self::Tv, true) => "电视转播",
            (Self::Chase, false) => "CHASE",
            (Self::Chase, true) => "追尾",
            (Self::Hood, false) => "HOOD",
            (Self::Hood, true) => "机盖",
            (Self::Bumper, false) => "BUMPER",
            (Self::Bumper, true) => "前杠",
            (Self::Orbit, false) => "ORBIT",
            (Self::Orbit, true) => "环绕",
        }
    }
}

pub const REPLAY_SPEEDS: [f32; 4] = [0.25, 0.5, 1.0, 2.0];

pub struct ReplayPlayer {
    pub recording: ReplayRecording,
    pub cursor_t: f32,
    pub paused: bool,
    pub speed_idx: usize,
    pub target_car: usize,
    pub cam_mode: ReplayCamMode,
    pub orbit_yaw: f32,
    pub hide_hud: bool,
    pub rep4: Option<Rep4Bank>,
}

impl ReplayPlayer {
    pub fn new(recording: ReplayRecording, target_car: usize) -> Self {
        Self {
            recording,
            cursor_t: 0.0,
            paused: false,
            speed_idx: 2, // 1.0x
            target_car,
            cam_mode: ReplayCamMode::Tv,
            orbit_yaw: 0.65,
            hide_hud: false,
            rep4: None,
        }
    }

    pub fn with_rep4(mut self, rep4: Option<Rep4Bank>) -> Self {
        self.rep4 = rep4;
        self
    }

    pub fn speed(&self) -> f32 {
        REPLAY_SPEEDS[self.speed_idx % REPLAY_SPEEDS.len()]
    }

    pub fn step(&mut self, dt: f32) {
        if self.paused {
            return;
        }
        let dur = self.recording.duration().max(0.01);
        self.cursor_t += dt * self.speed();
        if self.cursor_t > dur {
            self.cursor_t -= dur;
        }
        if self.cam_mode == ReplayCamMode::Orbit {
            self.orbit_yaw = (self.orbit_yaw + dt * 0.45).rem_euclid(std::f32::consts::TAU);
        }
    }

    pub fn camera(&self, runway: &Runway, car: &ReplayCarFrame) -> (Vec3, Vec3, f32) {
        let fwd = [car.yaw.sin(), 0.0, car.yaw.cos()];
        match self.cam_mode {
            ReplayCamMode::Tv => {
                let v = runway
                    .project_onto_ribbon(car.pos[0], car.pos[2])
                    .map_or(0.0, |p| p.1);
                if let Some(cam) = self
                    .rep4
                    .as_ref()
                    .and_then(|bank| bank.eval_tv_camera(runway.track_length, v, car.pos))
                {
                    cam
                } else {
                    compute_tv_camera(runway, car.pos, v)
                }
            }
            ReplayCamMode::Chase => (
                [car.pos[0] - fwd[0] * 5.8, car.pos[1] + 2.15, car.pos[2] - fwd[2] * 5.8],
                [car.pos[0] + fwd[0] * 6.5, car.pos[1] + 1.05, car.pos[2] + fwd[2] * 6.5],
                54.0,
            ),
            ReplayCamMode::Hood => {
                let e = [car.pos[0] + fwd[0] * 0.55, car.pos[1] + 1.28, car.pos[2] + fwd[2] * 0.55];
                (e, [e[0] + fwd[0] * 25.0, e[1], e[2] + fwd[2] * 25.0], 58.0)
            }
            ReplayCamMode::Bumper => {
                let e = [car.pos[0] + fwd[0] * 2.15, car.pos[1] + 0.68, car.pos[2] + fwd[2] * 2.15];
                (e, [e[0] + fwd[0] * 30.0, e[1], e[2] + fwd[2] * 30.0], 60.0)
            }
            ReplayCamMode::Orbit => {
                let r = 6.0;
                let e = [
                    car.pos[0] + self.orbit_yaw.sin() * r,
                    car.pos[1] + 1.85,
                    car.pos[2] + self.orbit_yaw.cos() * r,
                ];
                (e, [car.pos[0], car.pos[1] + 0.85, car.pos[2]], 48.0)
            }
        }
    }
}

/// Synthesize a trackside broadcast TV boom camera spaced every ~115 m around the circuit,
/// dynamically zooming FOV as the target sweeps past.
pub fn compute_tv_camera(runway: &Runway, car_pos: Vec3, car_v: f32) -> (Vec3, Vec3, f32) {
    let zone_len = 115.0f32;
    let zone_idx = (car_v / zone_len).floor() as i32;
    let anchor_v = (zone_idx as f32) * zone_len + 68.0;
    let rp = runway.sample_ribbon_at(anchor_v).unwrap_or_else(|| {
        opengt4_formats::runway::RibbonPoint {
            left: car_pos,
            center: car_pos,
            right: car_pos,
            v_coord: car_v,
            half_width: 8.0,
            road_half_width: 7.0,
            tangent: [0.0, 0.0, 1.0],
            curvature: 0.0,
            signed_curvature: 0.0,
            racing_offset: 0.0,
        }
    });
    let side = if rp.signed_curvature.abs() > 0.004 {
        -rp.signed_curvature.signum()
    } else if zone_idx.rem_euclid(2) == 0 {
        1.0
    } else {
        -1.0
    };
    let rx = -rp.tangent[2];
    let rz = rp.tangent[0];
    let lat = (rp.road_half_width + 5.8).clamp(9.0, 16.0);
    let height = if zone_idx.rem_euclid(3) == 0 { 5.2 } else { 3.1 };
    let eye = [rp.center[0] + rx * side * lat, rp.center[1] + height, rp.center[2] + rz * side * lat];
    let tgt = [car_pos[0], car_pos[1] + 0.85, car_pos[2]];
    let dist = length([tgt[0] - eye[0], tgt[1] - eye[1], tgt[2] - eye[2]]).max(4.0);
    let fov = (56.0 - ((dist - 14.0) * 0.42).clamp(0.0, 32.0)).clamp(24.0, 56.0);
    (eye, tgt, fov)
}

/// Classical acoustic Doppler pitch ratio (`~0.75..1.30`) for a stationary camera.
pub fn compute_doppler(cam_pos: Vec3, car_pos: Vec3, car_vel: Vec3) -> f32 {
    let to_cam = [cam_pos[0] - car_pos[0], cam_pos[1] - car_pos[1], cam_pos[2] - car_pos[2]];
    let d = length(to_cam).max(0.5);
    let v_toward = dot(car_vel, [to_cam[0] / d, to_cam[1] / d, to_cam[2] / d]);
    const C_SOUND: f32 = 343.0;
    (C_SOUND / (C_SOUND - v_toward.clamp(-110.0, 110.0))).clamp(0.70, 1.38)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replay_roundtrip_and_interpolation() {
        let rec = ReplayRecording {
            course_id: "track_a".into(),
            car_ids: vec!["c1".into(), "c2".into()],
            frames: vec![
                ReplayFrame {
                    t: 0.0,
                    cars: vec![
                        ReplayCarFrame { pos: [0.0, 0.0, 0.0], yaw: 0.0, gear: 1, rpm: 3000.0, ..Default::default() },
                        ReplayCarFrame { pos: [3.0, 0.0, 0.0], yaw: 0.0, gear: 1, braking: true, ..Default::default() },
                    ],
                },
                ReplayFrame {
                    t: 1.0,
                    cars: vec![
                        ReplayCarFrame { pos: [0.0, 0.0, 20.0], yaw: 0.4, gear: 2, rpm: 6000.0, ..Default::default() },
                        ReplayCarFrame { pos: [3.0, 0.0, 18.0], yaw: 0.2, gear: 2, braking: false, ..Default::default() },
                    ],
                },
            ],
        };
        let bytes = rec.to_bytes();
        let dec = ReplayRecording::from_bytes(&bytes).expect("decode replay");
        assert_eq!(dec.car_ids.len(), 2);
        let mid = dec.sample_at(0.5).unwrap();
        assert!((mid.cars[0].pos[2] - 10.0).abs() < 1e-4);
        assert!((mid.cars[0].rpm - 4500.0).abs() < 1.0);
    }
}
