//! Multi-car 15 Hz race replay recorder, `OG4R` v2 binary serializer (v1 backward-compatible),
//! playback controller with timeline scrubbing / lap jump, smoothed trackside broadcast TV camera
//! synthesizer, saved replay theater browser, and acoustic Doppler calculator.

use std::path::{Path, PathBuf};

use opengt4_formats::math::{dot, length, sub, Mat4, Vec3};
use opengt4_formats::rep4::Rep4Bank;
use opengt4_formats::runway::Runway;

const REPLAY_MAGIC: &[u8; 4] = b"OG4R";
const REPLAY_VERSION_V1: u32 = 1;
const REPLAY_VERSION_V2: u32 = 2;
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
    /// Applied throttle (`0..=1`), recorded in OG4R v2.
    pub throttle: f32,
    /// `SurfaceKind` code (`0=Asphalt, 1=Curb, 2=Wet, 3=Dirt, 4=Snow, 5=OffTrack`).
    pub surface: u8,
    /// Tire slip intensity (`0..=1`) for live replay smoke/spray VFX.
    pub tire_slip: f32,
    /// Tunnel darkness factor (`0..=1`) at car location.
    pub tunnel_factor: f32,
}

impl ReplayCarFrame {
    pub fn body_matrix(&self) -> Mat4 {
        Mat4::translation(self.pos)
            .mul(Mat4::rotation_y(self.yaw))
            .mul(Mat4::rotation_x(self.pitch))
            .mul(Mat4::rotation_z(self.roll))
    }

    pub fn shadow_matrix(&self) -> Mat4 {
        Mat4::translation(self.pos)
            .mul(Mat4::rotation_y(self.yaw))
            .mul(Mat4::rotation_x(self.pitch * 0.5))
            .mul(Mat4::rotation_z(self.roll * 0.5))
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
    /// Race clock timestamps (seconds) when each completed lap boundary occurred.
    pub lap_times: Vec<f32>,
}

/// Lightweight metadata summary for browsing saved `.og4r` files in Replay Theatre.
#[derive(Debug, Clone)]
pub struct ReplaySummary {
    pub path: PathBuf,
    pub label: String,
    pub course_id: String,
    pub car_ids: Vec<String>,
    pub duration_sec: f32,
    pub lap_count: usize,
    pub file_bytes: u64,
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
            // Recovery may place the car on the other side of a barrier.
            // Cut at the next sample if the two speeds cannot account for
            // the displacement. Other cars still interpolate normally.
            let dt = b.t - a.t;
            let travel = ca.speed_mps.abs().max(cb.speed_mps.abs()) * dt;
            if dt <= 0.25 && length(sub(cb.pos, ca.pos)) > travel + 2.0 {
                cars.push(if t < b.t { ca } else { cb });
                continue;
            }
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
                throttle: lerp(ca.throttle, cb.throttle),
                surface: if frac < 0.5 { ca.surface } else { cb.surface },
                tire_slip: lerp(ca.tire_slip, cb.tire_slip),
                tunnel_factor: lerp(ca.tunnel_factor, cb.tunnel_factor),
            });
        }
        Some(ReplayFrame { t, cars })
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let nc = self.car_ids.len().min(16);
        let nf = self.frames.len().min(REPLAY_MAX_FRAMES);
        let nl = self.lap_times.len().min(255);
        let mut out = Vec::with_capacity(96 + nl * 4 + nf * (4 + nc * 63));
        out.extend_from_slice(REPLAY_MAGIC);
        out.extend_from_slice(&REPLAY_VERSION_V2.to_le_bytes());
        let cb = self.course_id.as_bytes();
        out.extend_from_slice(&(cb.len() as u16).to_le_bytes());
        out.extend_from_slice(cb);
        out.extend_from_slice(&(nc as u16).to_le_bytes());
        for cid in self.car_ids.iter().take(nc) {
            let kb = cid.as_bytes();
            out.extend_from_slice(&(kb.len() as u16).to_le_bytes());
            out.extend_from_slice(kb);
        }
        out.extend_from_slice(&(nl as u16).to_le_bytes());
        for &lt in self.lap_times.iter().take(nl) {
            out.extend_from_slice(&lt.to_le_bytes());
        }
        out.extend_from_slice(&(nf as u32).to_le_bytes());
        for fr in self.frames.iter().take(nf) {
            out.extend_from_slice(&fr.t.to_le_bytes());
            for c in fr.cars.iter().take(nc) {
                for &v in &[
                    c.pos[0],
                    c.pos[1],
                    c.pos[2],
                    c.yaw,
                    c.pitch,
                    c.roll,
                    c.steer,
                    c.wheel_spin,
                    c.rpm,
                    c.speed_mps,
                    c.afterfire,
                    c.lat_g,
                    c.throttle,
                    c.tire_slip,
                    c.tunnel_factor,
                ] {
                    out.extend_from_slice(&v.to_le_bytes());
                }
                out.push(c.gear as u8);
                out.push(u8::from(c.braking));
                out.push(c.surface);
            }
        }
        out
    }

    pub fn from_bytes(data: &[u8]) -> Option<Self> {
        if data.len() < 16 || &data[0..4] != REPLAY_MAGIC {
            return None;
        }
        let ver = u32::from_le_bytes(data[4..8].try_into().ok()?);
        if ver != REPLAY_VERSION_V1 && ver != REPLAY_VERSION_V2 {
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
        let mut lap_times = Vec::new();
        let rf = |d: &[u8], o: usize| f32::from_le_bytes(d[o..o + 4].try_into().unwrap());
        if ver >= REPLAY_VERSION_V2 {
            let nl = u16::from_le_bytes(data.get(p..p + 2)?.try_into().ok()?) as usize;
            p += 2;
            if p + nl * 4 > data.len() {
                return None;
            }
            lap_times.reserve(nl);
            for _ in 0..nl {
                lap_times.push(rf(data, p));
                p += 4;
            }
        }
        let nf = u32::from_le_bytes(data.get(p..p + 4)?.try_into().ok()?) as usize;
        p += 4;
        let car_stride = if ver >= REPLAY_VERSION_V2 { 63 } else { 50 };
        if nf > REPLAY_MAX_FRAMES || p + nf * (4 + nc * car_stride) > data.len() {
            return None;
        }
        let mut frames = Vec::with_capacity(nf);
        for _ in 0..nf {
            let t = rf(data, p);
            p += 4;
            let mut cars = Vec::with_capacity(nc);
            for _ in 0..nc {
                if ver >= REPLAY_VERSION_V2 {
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
                        throttle: rf(data, p + 48),
                        tire_slip: rf(data, p + 52),
                        tunnel_factor: rf(data, p + 56),
                        gear: data[p + 60] as i8,
                        braking: data[p + 61] != 0,
                        surface: data[p + 62],
                    });
                } else {
                    let braking = data[p + 49] != 0;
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
                        braking,
                        throttle: if braking { 0.0 } else { 0.65 },
                        surface: 0,
                        tire_slip: 0.0,
                        tunnel_factor: 0.0,
                    });
                }
                p += car_stride;
            }
            frames.push(ReplayFrame { t, cars });
        }
        Some(Self {
            course_id,
            car_ids,
            frames,
            lap_times,
        })
    }
}

/// Scan `<dir>` for saved `.og4r` replay files, sorted newest modified first.
pub fn list_saved_replays(dir: &Path) -> Vec<ReplaySummary> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut items: Vec<(std::time::SystemTime, ReplaySummary)> = Vec::new();
    for entry in rd.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("og4r") {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let Ok(raw) = std::fs::read(&path) else {
            continue;
        };
        let Some(rec) = ReplayRecording::from_bytes(&raw) else {
            continue;
        };
        if rec.frames.len() < 2 {
            continue;
        }
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("replay")
            .to_string();
        let mtime = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
        items.push((
            mtime,
            ReplaySummary {
                path,
                label: stem,
                course_id: rec.course_id.clone(),
                car_ids: rec.car_ids.clone(),
                duration_sec: rec.duration(),
                lap_count: rec.lap_times.len(),
                file_bytes: meta.len(),
            },
        ));
    }
    items.sort_by(|a, b| b.0.cmp(&a.0));
    items.into_iter().map(|(_, s)| s).collect()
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
    /// Smoothed broadcast camera aim/FOV state (snaps cleanly on TV camera cuts).
    smooth_cam: Option<(Vec3, Vec3, f32)>,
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
            smooth_cam: None,
        }
    }

    pub fn with_rep4(mut self, rep4: Option<Rep4Bank>) -> Self {
        self.rep4 = rep4;
        self
    }

    pub fn speed(&self) -> f32 {
        REPLAY_SPEEDS[self.speed_idx % REPLAY_SPEEDS.len()]
    }

    /// Scrub playback cursor by `delta_s` seconds (clamped to `[0, duration]`).
    pub fn seek_by(&mut self, delta_s: f32) {
        let dur = self.recording.duration().max(0.01);
        self.cursor_t = (self.cursor_t + delta_s).clamp(0.0, dur);
        self.smooth_cam = None;
    }

    /// Jump to the previous (`dir < 0`) or next (`dir > 0`) lap boundary timestamp.
    pub fn jump_lap(&mut self, dir: i32) {
        let mut marks = Vec::with_capacity(self.recording.lap_times.len() + 1);
        marks.push(0.0f32);
        marks.extend_from_slice(&self.recording.lap_times);
        if dir > 0 {
            if let Some(&t) = marks.iter().find(|&&m| m > self.cursor_t + 0.35) {
                self.cursor_t = t;
            } else {
                self.cursor_t = 0.0;
            }
        } else if dir < 0 {
            if let Some(&t) = marks.iter().rev().find(|&&m| m < self.cursor_t - 0.5) {
                self.cursor_t = t;
            } else {
                self.cursor_t = 0.0;
            }
        }
        self.smooth_cam = None;
    }

    pub fn step(&mut self, dt: f32) {
        if self.paused {
            return;
        }
        let dur = self.recording.duration().max(0.01);
        self.cursor_t += dt * self.speed();
        if self.cursor_t > dur {
            self.cursor_t -= dur;
            self.smooth_cam = None;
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

    /// Evaluate camera with smooth broadcast pan/zoom damping (automatically snaps on TV cuts).
    pub fn smooth_camera(
        &mut self,
        dt: f32,
        runway: &Runway,
        car: &ReplayCarFrame,
    ) -> (Vec3, Vec3, f32) {
        let raw = self.camera(runway, car);
        if self.cam_mode != ReplayCamMode::Tv {
            self.smooth_cam = Some(raw);
            return raw;
        }
        let Some((pe, pt, pf)) = self.smooth_cam else {
            self.smooth_cam = Some(raw);
            return raw;
        };
        let cut_dist = length([raw.0[0] - pe[0], raw.0[1] - pe[1], raw.0[2] - pe[2]]);
        if cut_dist > 10.0 {
            self.smooth_cam = Some(raw);
            return raw;
        }
        let a_eye = (1.0 - (-dt * 12.0).exp()).clamp(0.0, 1.0);
        let a_tgt = (1.0 - (-dt * 14.0).exp()).clamp(0.0, 1.0);
        let a_fov = (1.0 - (-dt * 8.0).exp()).clamp(0.0, 1.0);
        let lerp3 = |u: Vec3, v: Vec3, a: f32| {
            [u[0] + (v[0] - u[0]) * a, u[1] + (v[1] - u[1]) * a, u[2] + (v[2] - u[2]) * a]
        };
        let sm = (
            lerp3(pe, raw.0, a_eye),
            lerp3(pt, raw.1, a_tgt),
            pf + (raw.2 - pf) * a_fov,
        );
        self.smooth_cam = Some(sm);
        sm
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
    fn a_reset_cuts_only_the_recovered_car_even_after_roundtrip() {
        let frames = [
            (0., 0., 0.),
            (REPLAY_SAMPLE_DT, 12., 6.),
            (REPLAY_SAMPLE_DT * 2., 12.2, 12.),
        ]
        .into_iter()
        .map(|(t, x, z)| ReplayFrame {
            t,
            cars: vec![
                ReplayCarFrame {
                    pos: [x, 0., 0.],
                    speed_mps: 3.,
                    ..Default::default()
                },
                ReplayCarFrame {
                    pos: [0., 0., z],
                    speed_mps: 90.,
                    ..Default::default()
                },
            ],
        })
        .collect();
        let rec = ReplayRecording {
            car_ids: vec!["one".into(), "two".into()],
            frames,
            ..Default::default()
        };
        let rec = ReplayRecording::from_bytes(&rec.to_bytes()).unwrap();
        let between = rec.sample_at(REPLAY_SAMPLE_DT * 0.5).unwrap();
        assert_eq!(between.cars[0].pos[0], 0.);
        assert!((between.cars[1].pos[2] - 3.).abs() < 0.001);
        assert_eq!(rec.sample_at(REPLAY_SAMPLE_DT).unwrap().cars[0].pos[0], 12.);
        assert!(
            (rec.sample_at(REPLAY_SAMPLE_DT * 1.5).unwrap().cars[0].pos[0] - 12.1).abs() < 0.001
        );
    }

    #[test]
    fn replay_v2_roundtrip_seek_and_lap_jump() {
        let rec = ReplayRecording {
            course_id: "track_a".into(),
            car_ids: vec!["c1".into(), "c2".into()],
            lap_times: vec![12.5, 25.0],
            frames: vec![
                ReplayFrame {
                    t: 0.0,
                    cars: vec![
                        ReplayCarFrame {
                            pos: [0.0, 0.0, 0.0],
                            yaw: 0.0,
                            gear: 1,
                            rpm: 3000.0,
                            throttle: 1.0,
                            surface: 2,
                            tire_slip: 0.4,
                            tunnel_factor: 0.8,
                            ..Default::default()
                        },
                        ReplayCarFrame {
                            pos: [3.0, 0.0, 0.0],
                            yaw: 0.0,
                            gear: 1,
                            braking: true,
                            ..Default::default()
                        },
                    ],
                },
                ReplayFrame {
                    t: 30.0,
                    cars: vec![
                        ReplayCarFrame {
                            pos: [0.0, 0.0, 20.0],
                            yaw: 0.4,
                            gear: 2,
                            rpm: 6000.0,
                            throttle: 0.5,
                            surface: 2,
                            tire_slip: 0.2,
                            tunnel_factor: 0.2,
                            ..Default::default()
                        },
                        ReplayCarFrame {
                            pos: [3.0, 0.0, 18.0],
                            yaw: 0.2,
                            gear: 2,
                            braking: false,
                            ..Default::default()
                        },
                    ],
                },
            ],
        };
        let bytes = rec.to_bytes();
        let dec = ReplayRecording::from_bytes(&bytes).expect("decode replay v2");
        assert_eq!(dec.car_ids.len(), 2);
        assert_eq!(dec.lap_times, vec![12.5, 25.0]);
        let mid = dec.sample_at(15.0).unwrap();
        assert!((mid.cars[0].pos[2] - 10.0).abs() < 1e-4);
        assert!((mid.cars[0].rpm - 4500.0).abs() < 1.0);
        assert!((mid.cars[0].throttle - 0.75).abs() < 1e-4);
        assert_eq!(mid.cars[0].surface, 2);
        assert!((mid.cars[0].tunnel_factor - 0.5).abs() < 1e-4);

        let mut pl = ReplayPlayer::new(dec, 0);
        pl.jump_lap(1);
        assert!((pl.cursor_t - 12.5).abs() < 1e-4);
        pl.jump_lap(1);
        assert!((pl.cursor_t - 25.0).abs() < 1e-4);
        pl.jump_lap(-1);
        assert!((pl.cursor_t - 12.5).abs() < 1e-4);
        pl.seek_by(3.0);
        assert!((pl.cursor_t - 15.5).abs() < 1e-4);
    }
}
