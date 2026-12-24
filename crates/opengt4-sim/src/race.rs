//! Race session state machine, AI drivers, lap/position tracking, smooth chase
//! cameras, car-to-car collision, slipstream drafting, and tire smoke/dust particles.

use std::collections::VecDeque;

use opengt4_formats::math::{add, dot, length, normalize, scale_v3, sub, Mat4, Vec3, Vec4};
use opengt4_formats::mot1::GtrcTrack;
use opengt4_formats::rep4::Rep4Bank;
use opengt4_formats::runway::{GridSlot, Runway, SurfaceKind, TrackCondition};
use opengt4_formats::specdb::LicenseTestRecord;

use crate::career::{license_archetype_for, license_test_parameters_for, LicenseArchetype};

use crate::ghost::{GhostRecording, GhostSample, GHOST_SAMPLE_DT};
use crate::guide::GuideLap;
use crate::physics::{CarSpecs, CarState, DriveInput, TireCompound};
use crate::replay::{ReplayCarFrame, ReplayFrame, ReplayRecording, REPLAY_MAX_FRAMES, REPLAY_SAMPLE_DT};

pub const COUNTDOWN_TOTAL_SECS: f32 = 3.6;
pub const PIT_FUEL_FRACS: [f32; 4] = [0.0, 0.25, 0.50, 1.0];

/// Interactive GT4-style pit-lane tire & fuel strategy popup state.
#[derive(Debug, Clone, Copy, Default)]
pub struct PitMenuState {
    pub open: bool,
    /// `0 = Tire Compound`, `1 = Fuel Top-Up`, `2 = Confirm Service`.
    pub row: usize,
    /// Index into `TireCompound::from_index(0..=8)`.
    pub tire_idx: u8,
    /// Index into `PIT_FUEL_FRACS` (`0=NO FUEL, 1=+25%, 2=+50%, 3=FULL`).
    pub fuel_idx: u8,
    /// Active pit-crew service countdown in seconds (`> 0` holds car in pit lane).
    pub service_timer: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RaceMode {
    ArcadeRace,
    TimeTrial,
    FreeRun,
    LicenseTest,
}

impl RaceMode {
    pub fn next(self) -> Self {
        match self {
            Self::ArcadeRace => Self::TimeTrial,
            Self::TimeTrial => Self::FreeRun,
            Self::FreeRun => Self::ArcadeRace,
            Self::LicenseTest => Self::LicenseTest,
        }
    }
    pub fn prev(self) -> Self {
        match self {
            Self::ArcadeRace => Self::FreeRun,
            Self::TimeTrial => Self::ArcadeRace,
            Self::FreeRun => Self::TimeTrial,
            Self::LicenseTest => Self::LicenseTest,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::ArcadeRace => "ARCADE RACE (6 CARS)",
            Self::TimeTrial => "TIME TRIAL",
            Self::FreeRun => "FREE RUN",
            Self::LicenseTest => "LICENSE TEST",
        }
    }
}

/// Specific ruleset for a GT4 License Test.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LicenseRule {
    /// Standard standing/rolling sector or full-lap sprint against Gold-pace ghost.
    SectorTimeAttack,
    /// Starting & Braking drill: come to a complete stop inside `[stop_start_m, stop_end_m]`.
    BrakingZone { stop_start_m: f32, stop_end_m: f32 },
    /// An open cone field uses object counts or a physical bay, independent of lap distance.
    KnockDown {
        required: u8,
    },
    ConeStop {
        center: Vec3,
        half: [f32; 2],
    },
    /// Technical Cone Slalom: weave cleanly around all traffic cones without hitting any.
    ConeSlalom,
    /// Guide-Lap Pace Car: follow the strobe-lit Pace Car closely without passing or hitting it.
    PaceCar,
}

#[derive(Debug, Clone, Copy)]
pub struct SlalomCone {
    pub pos: Vec3,
    pub knocked: bool,
}

/// Configuration for a real GT4 License Test (standing/rolling sector, braking stop box,
/// cone slalom, or Pace Car guide lap; instant DQ and synthesized Gold-pace reference ghost).
#[derive(Debug, Clone)]
pub struct LicenseConfig {
    pub test_code: String,
    pub target_times: [f32; 3],
    pub target_dist_m: f32,
    pub start_speed_kmh: u8,
    pub rule: LicenseRule,
    /// World-space test start. A missing pose retains the default course grid.
    pub start_pose: Option<([f32; 3], f32)>,
    /// Ribbon coordinate used to disambiguate crossings at the start.
    pub start_v: Option<f32>,
    pub use_course_cones: bool,
}

/// Locate the bay from the finish markers. On an unmarked straight drill,
/// place the bay just beyond the cone field along the starting heading.
fn cone_stop_bay(runway: &Runway) -> Option<LicenseRule> {
    let slot = runway.grid.first()?;
    let mut min = [f32::INFINITY; 2];
    let mut max = [f32::NEG_INFINITY; 2];
    let mut far = 0.0f32;
    let forward = [slot.yaw.sin(), 0.0, slot.yaw.cos()];
    for marker in &runway.markers {
        if marker.kind == 2 {
            for (i, v) in [marker.pos[0], marker.pos[2]].into_iter().enumerate() {
                min[i] = min[i].min(v);
                max[i] = max[i].max(v);
            }
        }
        far = far.max(dot(sub(marker.pos, slot.pos), forward));
    }
    let (mut center, half) = if min[0] < max[0] && min[1] < max[1] {
        (
            [
                (min[0] + max[0]) * 0.5,
                slot.pos[1],
                (min[1] + max[1]) * 0.5,
            ],
            [(max[0] - min[0]) * 0.5, (max[1] - min[1]) * 0.5],
        )
    } else if far > 0.0 {
        (add(slot.pos, scale_v3(forward, far + 15.0)), [7.0, 5.0])
    } else {
        return None;
    };
    center[1] = runway
        .sample_ground(center[0], center[2], center[1] + 2.0)?
        .y;
    Some(LicenseRule::ConeStop { center, half })
}

impl LicenseConfig {
    /// The timed gate is the launch point for a rolling start. On a standing start
    /// the car uses the recorded grid slot, which can be behind the first gate.
    pub fn from_test(
        test: &LicenseTestRecord,
        course_id: &str,
        runway: &Runway,
        line: Option<(([f32; 3], f32), f32)>,
    ) -> Self {
        let length = runway.track_length;
        let (mut distance, rolling, times) = license_test_parameters_for(test, length);
        let speed = test
            .settings
            .map_or(if rolling { 79 } else { 0 }, |s| s.start_speed_kmh);
        let mut start_pose = None;
        let mut start_v = None;
        let archetype = license_archetype_for(test);
        let use_course_cones =
            test.course_code == course_id && runway.markers.iter().any(|m| m.kind == 0);
        if test.course_code == course_id {
            let section = test.settings.and_then(|s| s.section).and_then(|id| {
                runway
                    .license_sections
                    .get(usize::from(id))
                    .copied()
                    .flatten()
            });
            if let Some(section) = section {
                distance = section.distance(length);
                let gate = section.start_m.rem_euclid(length);
                if let Some(rp) = runway.sample_ribbon_at(gate) {
                    let mut pose = GridSlot {
                        pos: rp.center,
                        yaw: rp.tangent[0].atan2(rp.tangent[2]),
                    };
                    let mut origin = gate;
                    // A coarse street ribbon can cut across a gap behind a
                    // barrier. Use the recorded section slot for a rolling
                    // start only when the timing gate has no usable pavement.
                    let unsupported = !runway.road_tris.is_empty()
                        && runway
                            .sample_ground(rp.center[0], rp.center[2], rp.center[1])
                            .is_none_or(|h| {
                                !h.surface.is_drivable() || (h.y - rp.center[1]).abs() > 2.0
                            });
                    if let Some(slot) = section.grid.filter(|s| {
                        speed == 0
                            || (unsupported
                                && runway
                                    .sample_ground(s.pos[0], s.pos[2], s.pos[1])
                                    .is_some_and(|h| {
                                        h.surface.is_drivable() && (h.y - s.pos[1]).abs() < 2.
                                    })
                                && runway
                                    .resolve_walls(s.pos[0], s.pos[2], s.pos[1], 1.1)
                                    .is_none())
                    }) {
                        let [x, y, z] = slot.pos;
                        let alignment =
                            slot.yaw.sin() * rp.tangent[0] + slot.yaw.cos() * rp.tangent[2];
                        if let Some((_, v, lat, _)) = runway.project_onto_ribbon_hint(x, y, z, gate)
                        {
                            let lead = (gate - v + length * 0.5).rem_euclid(length) - length * 0.5;
                            if archetype == LicenseArchetype::ConeSlalom && use_course_cones {
                                // On a straight slalom a folded return ribbon may be closer than
                                // the outbound lane. The grid defines the direction of the gates.
                                pose = slot;
                            } else if alignment > 0.5
                                && lead.abs() < 60.0
                                && lat.abs() <= rp.half_width
                                && distance + lead > 0.0
                            {
                                pose = slot;
                                origin = v;
                                distance += lead;
                            }
                        }
                    }
                    if let Some(hit) =
                        runway.sample_ground(pose.pos[0], pose.pos[2], pose.pos[1])
                    {
                        pose.pos[1] = hit.y;
                    }
                    start_v = Some(origin);
                    start_pose = Some((pose.pos, pose.yaw));
                }
            } else if let Some((pose, span)) = line {
                start_pose = Some(pose);
                distance = span;
            } else if speed > 0 && distance == length {
                if let Some(rp) = runway.sample_ribbon_at(0.0) {
                    start_pose = Some((rp.center, rp.tangent[0].atan2(rp.tangent[2])));
                    start_v = Some(0.0);
                }
            }
        }
        let rule = match archetype {
            LicenseArchetype::BrakingZone => LicenseRule::BrakingZone {
                stop_start_m: distance,
                stop_end_m: distance + 18.0,
            },
            LicenseArchetype::KnockDown(required)
                if test.course_code == course_id
                    && runway.markers.iter().filter(|m| m.kind == 0).count()
                        >= usize::from(required) =>
            {
                LicenseRule::KnockDown { required }
            }
            LicenseArchetype::ConeStop if test.course_code == course_id => {
                cone_stop_bay(runway).unwrap_or(LicenseRule::ConeSlalom)
            }
            LicenseArchetype::ConeSlalom
            | LicenseArchetype::ConeStop
            | LicenseArchetype::KnockDown(_) => LicenseRule::ConeSlalom,
            LicenseArchetype::PaceCar => LicenseRule::PaceCar,
            LicenseArchetype::SectorTimeAttack => LicenseRule::SectorTimeAttack,
        };
        Self {
            test_code: test.code.clone(),
            target_times: times,
            target_dist_m: distance,
            start_speed_kmh: speed,
            rule,
            start_pose,
            start_v,
            use_course_cones,
        }
    }

    /// Compare at the same millisecond precision used in the result display.
    pub fn medal(&self, seconds: f32) -> u8 {
        if !seconds.is_finite() || seconds <= 0.0 {
            return 0;
        }
        let elapsed = (seconds * 1000.0).round();
        self.target_times
            .iter()
            .enumerate()
            .find(|(i, t)| (*i == 2 && **t == 0.0) || elapsed <= (**t * 1000.0).round())
            .map_or(0, |(i, _)| (i + 1) as u8)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AiDifficulty {
    Easy,
    #[default]
    Normal,
    Hard,
}

impl AiDifficulty {
    pub fn next(self) -> Self {
        match self {
            Self::Easy => Self::Normal,
            Self::Normal => Self::Hard,
            Self::Hard => Self::Easy,
        }
    }
    pub fn prev(self) -> Self {
        match self {
            Self::Easy => Self::Hard,
            Self::Normal => Self::Easy,
            Self::Hard => Self::Normal,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Easy => "EASY",
            Self::Normal => "NORMAL",
            Self::Hard => "HARD",
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Easy => "easy",
            Self::Normal => "normal",
            Self::Hard => "hard",
        }
    }
    pub fn parse_str(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "easy" => Some(Self::Easy),
            "normal" => Some(Self::Normal),
            "hard" => Some(Self::Hard),
            _ => None,
        }
    }
    pub fn skill_range(self) -> (f32, f32) {
        match self {
            Self::Easy => (0.74, 0.85),
            Self::Normal => (0.84, 0.94),
            Self::Hard => (0.93, 1.02),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RacePhase {
    Countdown,
    Racing,
    Paused,
    Finished,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RaceCameraMode {
    Chase,
    ChaseFar,
    Hood,
    Bumper,
}

impl RaceCameraMode {
    pub fn next(self) -> Self {
        match self {
            Self::Chase => Self::ChaseFar,
            Self::ChaseFar => Self::Hood,
            Self::Hood => Self::Bumper,
            Self::Bumper => Self::Chase,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Chase => "CHASE",
            Self::ChaseFar => "CHASE FAR",
            Self::Hood => "HOOD",
            Self::Bumper => "BUMPER",
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Chase => "chase",
            Self::ChaseFar => "chase_far",
            Self::Hood => "hood",
            Self::Bumper => "bumper",
        }
    }
    pub fn parse_str(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "chase" => Some(Self::Chase),
            "chase_far" | "chasefar" => Some(Self::ChaseFar),
            "hood" => Some(Self::Hood),
            "bumper" => Some(Self::Bumper),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct RaceEntry {
    pub car_id: String,
    pub display_name: String,
    pub paint_index: usize,
    pub gpu_slot: usize,
    pub specs: CarSpecs,
    pub is_player: bool,
}

pub const MAX_SKID_MARKS: usize = 320;

#[derive(Debug, Clone, Copy)]
pub struct SkidMark {
    pub p: [Vec3; 4],
    pub color: [f32; 3],
    pub age: f32,
    pub life: f32,
    pub peak_alpha: f32,
}

impl SkidMark {
    pub fn alpha(&self) -> f32 {
        let t = (self.age / self.life.max(0.01)).clamp(0.0, 1.0);
        // Hold dark for most of the lifetime, then fade gently in the last 35%.
        let fade = if t < 0.65 {
            1.0
        } else {
            (1.0 - (t - 0.65) / 0.35).clamp(0.0, 1.0)
        };
        self.peak_alpha * fade
    }
}

#[derive(Debug, Clone)]
pub struct SimParticle {
    pub pos: Vec3,
    pub vel: Vec3,
    pub size: f32,
    pub grow: f32,
    pub age: f32,
    pub life: f32,
    pub peak_alpha: f32,
    pub color: Vec4,
    /// Downward gravitational acceleration (m/s^2); non-zero for metallic sparks.
    pub gravity: f32,
    /// Approximate road elevation beneath spawn point for crisp spark asphalt bounces.
    pub floor_y: f32,
    /// Render with additive glow (hot metal sparks) instead of alpha-blended smoke/spray.
    pub additive: bool,
}

#[derive(Debug, Clone, Default)]
pub struct RaceEvents {
    pub countdown_tick: Option<u8>, // 3, 2, 1, 0 (GO)
    pub player_lap_completed: bool,
    pub last_completed_lap: Option<f32>,
    pub new_course_record: bool,
    pub player_finished: bool,
    pub player_shifted: bool,
    pub player_impact: f32,
    pub player_penalty: bool,
    pub player_pit_stop: bool,
    pub new_best_ghost: bool,
}

#[derive(Debug, Clone)]
pub struct Racer {
    pub car_id: String,
    pub display_name: String,
    pub is_player: bool,
    pub paint_index: usize,
    pub gpu_slot: usize,
    pub specs: CarSpecs,
    pub state: CarState,
    pub lap: u32,
    pub v_coord: f32,
    pub total_progress: f32,
    pub lap_time: f32,
    pub best_lap: Option<f32>,
    pub total_time: f32,
    pub finished: bool,
    pub finish_time: f32,
    pub wrong_way: bool,
    pub rank: usize,
    pub ai_lane: f32,
    pub ai_lane_offset: f32,
    pub ai_skill: f32,
    pub ai_stuck_timer: f32,
    /// Progress checkpoint for the no-progress watchdog (catches cars bouncing off the same
    /// obstacle, whose speed never stays low long enough for `ai_stuck_timer`).
    pub ai_progress_ref: f32,
    pub ai_progress_timer: f32,
    prev_skid_rear: Option<[Vec3; 2]>,
}

pub struct RaceCamera {
    pub mode: RaceCameraMode,
    pub look_back: bool,
    pub eye: Vec3,
    pub target: Vec3,
    pub fov_deg: f32,
    cam_fwd: Vec3,
    shake: f32,
    shake_time: f32,
    g_long_smooth: f32,
    g_lat_smooth: f32,
    shift_kick: f32,
    curb_vib: f32,
    pitch_smooth: f32,
    was_look_back: bool,
    initialized: bool,
}

impl Default for RaceCamera {
    fn default() -> Self {
        Self {
            mode: RaceCameraMode::Chase,
            look_back: false,
            eye: [0.0, 2.0, -5.0],
            target: [0.0, 0.8, 4.0],
            fov_deg: 52.0,
            cam_fwd: [0.0, 0.0, 1.0],
            shake: 0.0,
            shake_time: 0.0,
            g_long_smooth: 0.0,
            g_lat_smooth: 0.0,
            shift_kick: 0.0,
            curb_vib: 0.0,
            pitch_smooth: 0.0,
            was_look_back: false,
            initialized: false,
        }
    }
}

impl RaceCamera {
    pub fn add_shake(&mut self, amount: f32) {
        self.shake = (self.shake + amount.max(0.0)).min(1.0);
    }

    /// Sweeping pre-race starting grid broadcast flyover during `RacePhase::Countdown`.
    /// Drives the authentic disc `cameras/start.cam` (`GTRC`) crane track when available
    /// (falling back to a smooth S-curve), then smoothly eases into the active driving
    /// camera over the final `0.55 s` before lights out.
    pub fn apply_grid_flyover(
        &mut self,
        car: &CarState,
        countdown: f32,
        total: f32,
        gtrc: Option<&GtrcTrack>,
    ) {
        self.cam_fwd = car.forward();
        self.initialized = true;
        let fwd = car.forward();
        let right = car.right();
        let blend_window = 0.55f32;
        let sweep_dur = (total - blend_window).max(0.5);
        let u = ((total - countdown) / sweep_dur).clamp(0.0, 1.0);

        let (fly_eye, fly_tgt, fly_fov) = if let Some(track) = gtrc {
            // Act 1 of `cameras/start.cam` (`t = 0.0..0.78`) is the continuous starting-grid crane.
            let (e_loc, t_loc, fov) = track.sample(u * 0.78);
            let to_world = |loc: [f32; 3]| -> Vec3 {
                [
                    car.pos[0] + right[0] * loc[0] + fwd[0] * loc[2],
                    car.pos[1] + loc[1],
                    car.pos[2] + right[2] * loc[0] + fwd[2] * loc[2],
                ]
            };
            (to_world(e_loc), to_world(t_loc), fov.clamp(28.0, 68.0))
        } else {
            // Smooth S-curve along the starting grid: start ahead & right, arc around player nose.
            let s = u * u * (3.0 - 2.0 * u);
            let fwd_off = 19.0 * (1.0 - s) + 5.2 * s;
            let lat_off = 5.4 * (1.0 - s) - 3.6 * s;
            let height = 2.35 * (1.0 - s) + 1.48 * s;
            let fly_eye = [
                car.pos[0] + fwd[0] * fwd_off + right[0] * lat_off,
                car.pos[1] + height,
                car.pos[2] + fwd[2] * fwd_off + right[2] * lat_off,
            ];
            let tgt_fwd = 6.5 * (1.0 - s) + 0.6 * s;
            let fly_tgt = [
                car.pos[0] + fwd[0] * tgt_fwd,
                car.pos[1] + 0.85,
                car.pos[2] + fwd[2] * tgt_fwd,
            ];
            (fly_eye, fly_tgt, 38.0 + s * 6.0)
        };

        if countdown <= blend_window {
            let b = (1.0 - countdown / blend_window).clamp(0.0, 1.0);
            let k = b * b * (3.0 - 2.0 * b);
            let (d_eye, d_tgt, d_fov) = self.desired(car);
            for i in 0..3 {
                self.eye[i] = fly_eye[i] + (d_eye[i] - fly_eye[i]) * k;
                self.target[i] = fly_tgt[i] + (d_tgt[i] - fly_tgt[i]) * k;
            }
            self.fov_deg = fly_fov + (d_fov - fly_fov) * k;
        } else {
            self.eye = fly_eye;
            self.target = fly_tgt;
            self.fov_deg = fly_fov;
        }
    }

    pub fn snap_to(&mut self, car: &CarState) {
        self.cam_fwd = car.forward();
        self.shake = 0.0;
        self.g_long_smooth = 0.0;
        self.g_lat_smooth = 0.0;
        self.shift_kick = 0.0;
        self.curb_vib = 0.0;
        self.pitch_smooth = 0.0;
        let (eye, target, fov) = self.desired(car);
        self.eye = eye;
        self.target = target;
        self.fov_deg = fov;
        self.was_look_back = self.look_back;
        self.initialized = true;
    }

    pub fn update(&mut self, dt: f32, car: &CarState) {
        if !self.initialized || self.look_back != self.was_look_back {
            self.snap_to(car);
            return;
        }
        self.shake_time += dt;
        self.shake *= (-dt * 11.0).exp();
        if self.shake < 0.002 {
            self.shake = 0.0;
        }
        // Smooth longitudinal/lateral G forces, gear-shift kick, brake pitch, and curb rumble.
        let k_g = 1.0 - (-dt * 7.5).exp();
        self.g_long_smooth += (car.g_long.clamp(-1.4, 1.3) - self.g_long_smooth) * k_g;
        self.g_lat_smooth += (car.g_lat.clamp(-1.4, 1.4) - self.g_lat_smooth) * (1.0 - (-dt * 6.5).exp());
        self.pitch_smooth += (car.pitch_visual.clamp(-0.08, 0.08) - self.pitch_smooth) * (1.0 - (-dt * 9.0).exp());
        if car.shifted_this_step && car.speed_mps > 12.0 {
            self.shift_kick = 1.0;
        } else {
            self.shift_kick *= (-dt * 7.5).exp();
            if self.shift_kick < 0.005 {
                self.shift_kick = 0.0;
            }
        }
        let curb_tgt = if car.on_ground && car.surface == SurfaceKind::Curb && car.speed_mps > 6.0 {
            (car.speed_mps / 42.0).clamp(0.25, 1.0)
        } else {
            0.0
        };
        self.curb_vib += (curb_tgt - self.curb_vib) * (1.0 - (-dt * 14.0).exp());
        let raw_fwd = car.forward();
        if matches!(self.mode, RaceCameraMode::Chase | RaceCameraMode::ChaseFar) && !self.look_back
        {
            // Planted GT4 chase follow with subtle slip-angle feel so cornering & braking read naturally.
            let goal = if car.speed_mps > 8.0 && car.forward_speed > 3.0 {
                let vdir = normalize([car.vel[0], 0.0, car.vel[2]]);
                normalize([
                    raw_fwd[0] * 0.89 + vdir[0] * 0.11,
                    0.0,
                    raw_fwd[2] * 0.89 + vdir[2] * 0.11,
                ])
            } else {
                raw_fwd
            };
            let k_yaw = 1.0 - (-dt * 13.5).exp();
            self.cam_fwd = normalize([
                self.cam_fwd[0] + (goal[0] - self.cam_fwd[0]) * k_yaw,
                0.0,
                self.cam_fwd[2] + (goal[2] - self.cam_fwd[2]) * k_yaw,
            ]);
        } else {
            self.cam_fwd = raw_fwd;
        }
        let (d_eye, d_target, d_fov) = self.desired(car);
        let k_eye = match self.mode {
            RaceCameraMode::Hood | RaceCameraMode::Bumper => 1.0,
            RaceCameraMode::Chase | RaceCameraMode::ChaseFar => 1.0 - (-dt * 36.0).exp(),
        };
        let k_tgt = match self.mode {
            RaceCameraMode::Hood | RaceCameraMode::Bumper => 1.0,
            _ => 1.0 - (-dt * 40.0).exp(),
        };
        for i in 0..3 {
            self.eye[i] += (d_eye[i] - self.eye[i]) * k_eye;
            self.target[i] += (d_target[i] - self.target[i]) * k_tgt;
        }
        self.fov_deg += (d_fov - self.fov_deg) * (1.0 - (-dt * 6.5).exp());
    }

    fn desired(&self, car: &CarState) -> (Vec3, Vec3, f32) {
        let raw_fwd = car.forward();
        let fwd = if self.look_back {
            [-raw_fwd[0], -raw_fwd[1], -raw_fwd[2]]
        } else if matches!(self.mode, RaceCameraMode::Chase | RaceCameraMode::ChaseFar) {
            self.cam_fwd
        } else {
            raw_fwd
        };
        let speed_k = (car.speed_mps / 75.0).clamp(0.0, 1.0);
        let speed_sense = speed_k * speed_k * 0.45 + speed_k * 0.55;
        let right = [-fwd[2], 0.0, fwd[0]];
        let g_pull = if self.look_back { 0.0 } else { self.g_long_smooth.clamp(-1.3, 1.2) };
        let lat_lead = if self.look_back { 0.0 } else { self.g_lat_smooth.clamp(-1.2, 1.2) * 0.30 };
        let kick = if self.look_back { 0.0 } else { self.shift_kick };
        let dive = if self.look_back { 0.0 } else { (-g_pull).max(0.0) };
        match self.mode {
            RaceCameraMode::Chase => {
                // Authentic PS2 GT4 low, level-horizon chase framing: reveals the full road and
                // skyline ahead while keeping the rear bumper & brake lights cleanly visible above
                // the slim bottom-center G-meter.
                let dist = (5.72 + speed_sense * 0.28 + g_pull * 0.36 + kick * 0.16).clamp(5.12, 6.42);
                let eye = [
                    car.pos[0] - fwd[0] * dist,
                    car.pos[1] + 1.46 + speed_k * 0.04 - g_pull * 0.045,
                    car.pos[2] - fwd[2] * dist,
                ];
                let tgt = [
                    car.pos[0] + fwd[0] * 9.0 + right[0] * lat_lead,
                    car.pos[1] + 1.26 - dive * 0.11,
                    car.pos[2] + fwd[2] * 9.0 + right[2] * lat_lead,
                ];
                (eye, tgt, (45.5 + speed_sense * 10.5 + kick * 1.35 - dive * 2.2).clamp(42.5, 59.0))
            }
            RaceCameraMode::ChaseFar => {
                let dist = (6.48 + speed_sense * 0.42 + g_pull * 0.42 + kick * 0.18).clamp(5.88, 7.38);
                let eye = [
                    car.pos[0] - fwd[0] * dist,
                    car.pos[1] + 1.72 + speed_k * 0.08 - g_pull * 0.05,
                    car.pos[2] - fwd[2] * dist,
                ];
                let tgt = [
                    car.pos[0] + fwd[0] * 9.5 + right[0] * (lat_lead * 1.15),
                    car.pos[1] + 1.40 - dive * 0.12,
                    car.pos[2] + fwd[2] * 9.5 + right[2] * (lat_lead * 1.15),
                ];
                (eye, tgt, (48.0 + speed_sense * 11.0 + kick * 1.45 - dive * 2.2).clamp(45.0, 61.5))
            }
            RaceCameraMode::Hood => {
                let eye = [
                    car.pos[0] + fwd[0] * 0.48,
                    car.pos[1] + 1.18 - dive * 0.032,
                    car.pos[2] + fwd[2] * 0.48,
                ];
                let mut tgt = add(eye, scale_v3(fwd, 26.0));
                tgt[1] += self.pitch_smooth * 12.0 - dive * 0.38;
                (eye, tgt, 48.0 + speed_sense * 10.5 + kick * 1.1)
            }
            RaceCameraMode::Bumper => {
                let eye = [
                    car.pos[0] + fwd[0] * 2.05,
                    car.pos[1] + 0.72 - dive * 0.028,
                    car.pos[2] + fwd[2] * 2.05,
                ];
                let mut tgt = add(eye, scale_v3(fwd, 32.0));
                tgt[1] += self.pitch_smooth * 14.0 - dive * 0.42;
                (eye, tgt, 50.0 + speed_sense * 11.5 + kick * 1.15)
            }
        }
    }

    pub fn view_matrix(&self) -> Mat4 {
        let mut eye = self.eye;
        let mut tgt = self.target;
        if self.shake > 0.002 {
            let amp = if matches!(self.mode, RaceCameraMode::Hood | RaceCameraMode::Bumper) {
                self.shake * 0.032
            } else {
                self.shake * 0.075
            };
            let ox = (self.shake_time * 53.0).sin() * amp;
            let oy = (self.shake_time * 71.0).cos() * amp * 0.72;
            let oz = (self.shake_time * 37.0).sin() * amp * 0.5;
            eye = [eye[0] + ox, eye[1] + oy, eye[2] + oz];
            tgt = [tgt[0] + ox * 0.35, tgt[1] + oy * 0.35, tgt[2] + oz * 0.35];
        }
        // Tactile high-frequency vertical rumble when riding apex curbs.
        if self.curb_vib > 0.02 {
            let vib_amp = if matches!(self.mode, RaceCameraMode::Hood | RaceCameraMode::Bumper) {
                0.016
            } else {
                0.022
            };
            let dy = (self.shake_time * 62.0).sin() * self.curb_vib * vib_amp;
            eye[1] += dy;
            tgt[1] += dy * 0.45;
        }
        // Subtle cornering bank roll (<= 2.2 deg) for visceral lateral G feedback.
        let roll_scale = if self.look_back {
            0.0
        } else if matches!(self.mode, RaceCameraMode::Hood | RaceCameraMode::Bumper) {
            0.024
        } else {
            0.014
        };
        let roll = (-self.g_lat_smooth * roll_scale).clamp(-0.038, 0.038);
        let up = if roll.abs() > 0.0005 {
            let f = normalize(sub(tgt, eye));
            let r = normalize([f[2], 0.0, -f[0]]);
            let sr = roll.sin();
            let cr = roll.cos();
            [r[0] * sr, cr, r[2] * sr]
        } else {
            [0.0, 1.0, 0.0]
        };
        Mat4::look_at(eye, tgt, up)
    }

    pub fn proj_matrix(&self, aspect: f32) -> Mat4 {
        self.proj_matrix_with_far(aspect, 950.0)
    }

    pub fn proj_matrix_with_far(&self, aspect: f32, far: f32) -> Mat4 {
        Mat4::perspective(self.fov_deg.to_radians(), aspect, 0.2, far.max(150.0))
    }
}

/// Severity class for co-driver rally & long-circuit corner pace notes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaceNoteSeverity {
    Hairpin,
    Sharp,
    Medium,
    Fast,
    Crest,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PaceNote {
    pub severity: PaceNoteSeverity,
    pub is_right: bool,
    pub dist_m: f32,
}

pub struct RaceSession {
    pub course_id: String,
    pub course_name: String,
    pub mode: RaceMode,
    pub difficulty: AiDifficulty,
    pub total_laps: u32,
    stage_finish: Option<f32>,
    pub phase: RacePhase,
    pub countdown: f32,
    last_countdown_int: i32,
    pub banner_timer: f32,
    pub banner_text: String,
    pub course_record: Option<f32>,
    pub new_record_this_race: bool,
    pub last_lap_delta: Option<f32>,
    pub last_lap_was_record: bool,
    pub lap_delta_timer: f32,
    pub racers: Vec<Racer>,
    pub player_idx: usize,
    pub camera: RaceCamera,
    pub particles: Vec<SimParticle>,
    pub skidmarks: VecDeque<SkidMark>,
    pub rng: u32,
    pub race_clock: f32,
    pub runway: Runway,
    /// Optional wall-hit / corner-cut penalty enforcement.
    pub penalties_enabled: bool,
    /// Optional tire wear & fuel consumption toggle (mirrors onto cars).
    pub wear_fuel_enabled: bool,
    /// Pending player pit-stop request (fulfilled when slowing near start/finish).
    pub pit_requested: bool,
    /// Interactive pit-lane tire & fuel strategy popup and active pit service state.
    pub pit_menu: PitMenuState,
    pit_cooldown: f32,
    penalty_cooldown: f32,
    /// Maximum live VFX particles (lower on Handheld GPUs to keep frame times crisp).
    pub max_particles: usize,
    /// Authentic disc `REP4` trackside replay cameras for this circuit (if present).
    pub rep4: Option<Rep4Bank>,
    /// Authentic disc `cameras/start.cam` (`GTRC`) pre-race starting-grid crane track.
    pub start_cam: Option<GtrcTrack>,
    /// Optional B-Spec director control `(pace 1..=5, overtake)` for the player's car.
    pub bspec_order: Option<(u8, bool)>,
    /// 3-sector boundary distances along the lap (meters).
    pub sector_splits: [f32; 2],
    pub current_sector: usize,
    sector_start_t: f32,
    pub sector_times: [Option<f32>; 3],
    pub best_sector_times: [Option<f32>; 3],
    pub last_sector_delta: Option<f32>,
    pub sector_delta_timer: f32,
    /// Time Trial ghost recorder & loaded reference ghost.
    pub active_ghost: Vec<GhostSample>,
    pub best_ghost: Option<GhostRecording>,
    ghost_accum: f32,
    /// Multi-car 15 Hz replay buffer recorded automatically during every race.
    pub replay: ReplayRecording,
    replay_accum: f32,
    /// Per-ribbon-point overhead roof coverage (`0.0` = open sky, `1.0` = inside tunnel),
    /// derived purely from course world geometry.
    pub tunnel_factors: Vec<f32>,
    /// Smoothed tunnel coverage around the player's car (`0.0..=1.0`).
    pub player_tunnel: f32,
    /// Eye-adaptation exposure flash (`0.0..=0.40`) when bursting out of a tunnel into daylight.
    pub tunnel_exposure: f32,
    /// Active co-driver corner/crest pace note on rally Dirt/Snow and 8 km+ endurance circuits.
    pub active_pace_note: Option<PaceNote>,
    /// Active license test rules (when `mode == RaceMode::LicenseTest`).
    pub license_cfg: Option<LicenseConfig>,
    /// Non-`None` when a license test ended in immediate disqualification (wall / off-track).
    pub license_failed: Option<&'static str>,
    /// Continuous off-track disqualification accumulator for license tests (seconds).
    pub off_track_dq_timer: f32,
    /// World-space red/white asphalt quads marking the `BrakingZone` stop box.
    pub braking_box_quads: Vec<([Vec3; 4], [f32; 4])>,
    /// Alternating traffic cones along the track ribbon for `ConeSlalom` tests.
    pub slalom_cones: Vec<SlalomCone>,
    /// Index of the guide-lap Pace Car in `racers` (when `LicenseRule::PaceCar`).
    pub pace_car_idx: Option<usize>,
    guide_lap: Option<GuideLap>,
}

/// Some short and loose-surface courses provide only one or two grid slots.
/// Preserve the native row and search backwards first for separated, paved slots.
/// A point-to-point course can run out of room behind the grid, so also look ahead.
fn extend_starting_grid(runway: &mut Runway, count: usize) {
    if count <= runway.grid.len() || runway.ribbon.len() < 2 {
        return;
    }
    if !runway.is_circuit {
        // The two lanes of a drag strip may have a divider. Extend each
        // native lane along its own heading, stopping at a closed start box.
        let native = runway.grid.clone();
        for sign in [-1.0f32, 1.0] {
            let mut active = native.clone();
            for _ in 1..count {
                active.retain_mut(|slot| {
                    let [x, y, z] = slot.pos;
                    let nx = x + sign * 8.0 * slot.yaw.sin();
                    let nz = z + sign * 8.0 * slot.yaw.cos();
                    if runway.grid.len() == count
                        || runway.resolve_walls_swept(x, z, nx, nz, y, 1.2).is_some()
                        || runway.resolve_walls(nx, nz, y, 2.1).is_some()
                    {
                        return false;
                    }
                    let height = match runway.sample_ground(nx, nz, y) {
                        Some(h) if h.surface.is_drivable() && (h.y - y).abs() < 2.0 => h.y,
                        None if runway.road_tris.is_empty() => y,
                        _ => return false,
                    };
                    slot.pos = [nx, height, nz];
                    if runway
                        .grid
                        .iter()
                        .all(|g| (g.pos[0] - nx).hypot(g.pos[2] - nz) >= 6.5)
                    {
                        if sign > 0.0 {
                            runway.grid.insert(0, *slot);
                        } else {
                            runway.grid.push(*slot);
                        }
                    }
                    true
                });
                if runway.grid.len() == count {
                    return;
                }
                if active.is_empty() {
                    break;
                }
            }
        }
        return;
    }
    let Some(first) = runway.grid.first() else {
        return;
    };
    let Some((_, start, _, _)) = runway.project_onto_ribbon(first.pos[0], first.pos[2]) else {
        return;
    };
    for sign in [-1.0, 1.0] {
        for i in 1..=40 {
            let d = sign * i as f32 * 4.0;
            let Some(p) = runway.sample_ribbon_at(start + d) else {
                continue;
            };
            let [x, y, z] = p.center;
            if runway
                .grid
                .iter()
                .any(|slot| (slot.pos[0] - x).powi(2) + (slot.pos[2] - z).powi(2) < 6.5f32.powi(2))
                || runway.resolve_walls(x, z, y, 2.6).is_some()
            {
                continue;
            }
            let height = match runway.sample_ground(x, z, y + 1.0) {
                Some(hit) if hit.surface.is_drivable() && (hit.y - y).abs() < 2.0 => hit.y,
                None if runway.road_tris.is_empty() => y,
                _ => continue,
            };
            runway.grid.push(GridSlot {
                pos: [x, height, z],
                yaw: p.tangent[0].atan2(p.tangent[2]),
            });
            if runway.grid.len() == count {
                return;
            }
        }
    }
}

impl RaceSession {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        course_id: String,
        course_name: String,
        runway: Runway,
        mode: RaceMode,
        difficulty: AiDifficulty,
        total_laps: u32,
        entries: Vec<RaceEntry>,
        auto_tx: bool,
        abs_enabled: bool,
        tcs_enabled: bool,
        skip_countdown: bool,
    ) -> Self {
        let mut runway = runway;
        runway.prepare_practice_pad(mode == RaceMode::LicenseTest);
        let cond = TrackCondition::from_course_name(&course_id);
        if cond != TrackCondition::Dry {
            runway.set_condition(cond);
        }
        let total_n = entries.len().max(1);
        if mode == RaceMode::ArcadeRace {
            extend_starting_grid(&mut runway, total_n);
        }
        let mut racers = Vec::with_capacity(entries.len());
        let mut player_idx = 0usize;
        let grid_len = runway.grid.len().max(1);
        let track_len = runway.track_length.max(100.0);
        // Open stages have one finish gate. Prefer the recorded timed section
        // starting at the grid. Otherwise reserve space before the end barrier.
        let stage_finish = (mode == RaceMode::ArcadeRace && !runway.is_circuit).then(|| {
            runway
                .license_sections
                .iter()
                .flatten()
                .find(|s| s.start_m.abs() < 1.0 && s.finish_m > 50.0)
                .map_or(track_len - 40.0, |s| s.finish_m)
        });
        let (sk_min, sk_max) = difficulty.skill_range();

        for (i, mut entry) in entries.into_iter().enumerate() {
            // Arcade, free-run and loaner sessions begin with the default road
            // compound. Fit the existing rally compound before calculating grip.
            // A configured garage setup or a subsequent tire change still wins.
            if entry.specs.tire_compound == TireCompound::SportsMedium {
                entry.specs.tire_compound = match runway.condition {
                    TrackCondition::Snow => TireCompound::Snow,
                    TrackCondition::Dirt => TireCompound::Dirt,
                    _ => entry.specs.tire_compound,
                };
            }
            let slot = runway.grid[i % grid_len];
            let mut state = CarState::spawn(slot.pos, slot.yaw, auto_tx || !entry.is_player);
            if let Some(hit) = runway.sample_ground(slot.pos[0], slot.pos[2], slot.pos[1]) {
                state.surface = hit.surface;
                state.ground_normal = hit.normal;
            }
            if entry.is_player {
                state.abs_enabled = abs_enabled;
                state.tcs_enabled = tcs_enabled;
                player_idx = i;
            }
            let v_coord = runway
                .project_onto_ribbon(slot.pos[0], slot.pos[2])
                .map_or(0.0, |p| p.1);
            let initial_progress = -((i as f32) * 7.5 + 4.0);
            let lane_pattern = [-2.6f32, 2.4, -1.2, 1.5, -0.3, 0.8];
            let frac = if total_n > 1 {
                i as f32 / (total_n - 1) as f32
            } else {
                0.5
            };
            // Pole-sitters slightly faster than backmarkers.
            let skill = sk_max - (sk_max - sk_min) * frac * 0.85;
            racers.push(Racer {
                car_id: entry.car_id,
                display_name: entry.display_name,
                is_player: entry.is_player,
                paint_index: entry.paint_index,
                gpu_slot: entry.gpu_slot,
                specs: entry.specs,
                state,
                lap: 1,
                v_coord,
                total_progress: if stage_finish.is_some() {
                    v_coord
                } else {
                    initial_progress.clamp(-track_len * 0.2, 0.0)
                },
                lap_time: 0.0,
                best_lap: None,
                total_time: 0.0,
                finished: false,
                finish_time: 0.0,
                wrong_way: false,
                rank: i + 1,
                ai_lane: lane_pattern[i % lane_pattern.len()],
                ai_lane_offset: 0.0,
                ai_skill: skill,
                ai_stuck_timer: 0.0,
                ai_progress_ref: f32::NEG_INFINITY,
                ai_progress_timer: 0.0,
                prev_skid_rear: None,
            });
        }

        let mut camera = RaceCamera::default();
        if let Some(p) = racers.get(player_idx) {
            camera.snap_to(&p.state);
        }

        let (phase, countdown, last_ci) = if skip_countdown || mode == RaceMode::FreeRun {
            (RacePhase::Racing, 0.0, 0)
        } else {
            (RacePhase::Countdown, COUNTDOWN_TOTAL_SECS, 4)
        };
        if phase == RacePhase::Countdown {
            if let Some(p) = racers.get(player_idx) {
                camera.apply_grid_flyover(&p.state, countdown, COUNTDOWN_TOTAL_SECS, None);
            }
        }

        let track_len = stage_finish.unwrap_or(track_len);
        let sector_splits = if runway.checkpoints.len() >= 2 {
            let mut cps: Vec<f32> = runway
                .checkpoints
                .iter()
                .copied()
                .filter(|&v| v > track_len * 0.1 && v < track_len * 0.9)
                .collect();
            cps.sort_by(f32::total_cmp);
            if cps.len() >= 2 {
                [cps[0], cps[cps.len() - 1]]
            } else {
                [track_len / 3.0, track_len * 2.0 / 3.0]
            }
        } else {
            [track_len / 3.0, track_len * 2.0 / 3.0]
        };

        let replay_car_ids: Vec<String> = racers.iter().map(|r| r.car_id.clone()).collect();
        let replay_course_id = course_id.clone();
        Self {
            course_id,
            course_name,
            mode,
            difficulty,
            total_laps: if stage_finish.is_some() {
                1
            } else {
                total_laps.clamp(1, 20)
            },
            stage_finish,
            phase,
            countdown,
            last_countdown_int: last_ci,
            banner_timer: 0.0,
            banner_text: String::new(),
            course_record: None,
            new_record_this_race: false,
            last_lap_delta: None,
            last_lap_was_record: false,
            lap_delta_timer: 0.0,
            racers,
            player_idx,
            camera,
            particles: Vec::with_capacity(256),
            skidmarks: VecDeque::with_capacity(MAX_SKID_MARKS),
            rng: 0x9E37_79B9,
            race_clock: 0.0,
            runway,
            penalties_enabled: false,
            wear_fuel_enabled: false,
            pit_requested: false,
            pit_menu: PitMenuState::default(),
            pit_cooldown: 0.0,
            penalty_cooldown: 0.0,
            max_particles: 160,
            rep4: None,
            start_cam: None,
            bspec_order: None,
            sector_splits,
            current_sector: 0,
            sector_start_t: 0.0,
            sector_times: [None; 3],
            best_sector_times: [None; 3],
            last_sector_delta: None,
            sector_delta_timer: 0.0,
            active_ghost: Vec::with_capacity(1024),
            best_ghost: None,
            ghost_accum: 0.0,
            replay: ReplayRecording {
                course_id: replay_course_id,
                car_ids: replay_car_ids,
                frames: Vec::with_capacity(1024),
                lap_times: Vec::new(),
            },
            replay_accum: 0.0,
            tunnel_factors: Vec::new(),
            player_tunnel: 0.0,
            tunnel_exposure: 0.0,
            active_pace_note: None,
            license_cfg: None,
            license_failed: None,
            off_track_dq_timer: 0.0,
            braking_box_quads: Vec::new(),
            slalom_cones: Vec::new(),
            pace_car_idx: None,
            guide_lap: None,
        }
    }

    /// Configure a `RaceMode::LicenseTest` session (SectorTimeAttack, BrakingZone stop box,
    /// ConeSlalom traffic cones, or PaceCar guide lap) and synthesize a Gold-pace ghost when applicable.
    pub fn set_license_config(&mut self, cfg: LicenseConfig) {
        let gold_t = cfg.target_times[0].max(0.1);
        let target_dist = cfg.target_dist_m.max(1.0);
        let rolling = cfg.start_speed_kmh != 0;
        let ghost = matches!(cfg.rule, LicenseRule::SectorTimeAttack)
            || (cfg.rule == LicenseRule::ConeSlalom && !cfg.use_course_cones);
        self.license_failed = None;
        self.off_track_dq_timer = 0.0;
        self.license_cfg = Some(cfg);
        self.guide_lap = None;
        self.setup_license_props();
        // Generate from the selected start, after moving off the default grid.
        self.best_ghost = ghost
            .then(|| self.synthesize_gold_ghost(target_dist, gold_t, rolling))
            .filter(|recording| !recording.samples.is_empty());
        if self.phase == RacePhase::Racing {
            self.launch_license_car();
        }
    }

    /// Scheduled crossing of the player's finish gate by the physical guide.
    pub fn guide_finish_time(&self) -> Option<f32> {
        self.guide_lap.as_ref().map(|g| g.crossing_time)
    }

    fn launch_license_car(&mut self) {
        let Some(speed) = self
            .license_cfg
            .as_ref()
            .map(|c| c.start_speed_kmh)
            .filter(|&s| s > 0)
        else {
            return;
        };
        let p = &mut self.racers[self.player_idx];
        let v = f32::from(speed) / 3.6;
        p.state.vel = scale_v3(p.state.forward(), v);
        p.state.speed_mps = v;
        p.state.forward_speed = v;
        let rpm = v * 60.0 * p.specs.final_drive / (std::f32::consts::TAU * p.specs.wheel_radius);
        let max_gear = p.specs.max_gear();
        let gear = (1..=max_gear)
            .find(|&g| rpm * p.specs.gear_ratios[(g - 1) as usize] < p.specs.redline_rpm * 0.92)
            .unwrap_or(max_gear);
        p.state.gear = gear;
        p.state.rpm = (rpm * p.specs.gear_ratios[(gear - 1) as usize]).clamp(
            p.specs.idle_rpm,
            p.specs.rev_limit_rpm.max(p.specs.redline_rpm),
        );
    }

    /// Populate braking-box asphalt strips, slalom traffic cones, and Pace Car grid positioning
    /// from the active `license_cfg` (called on initial setup and on every `restart()`).
    fn setup_license_props(&mut self) {
        self.braking_box_quads.clear();
        self.slalom_cones.clear();
        self.pace_car_idx = None;
        let Some(cfg) = self.license_cfg.clone() else {
            return;
        };
        if let Some((pos, yaw)) = cfg.start_pose {
            let v = cfg
                .start_v
                .or_else(|| self.runway.project_onto_ribbon(pos[0], pos[2]).map(|p| p.1));
            if let (Some(v), Some(p)) = (v, self.racers.get_mut(self.player_idx)) {
                let (abs, tcs) = (p.state.abs_enabled, p.state.tcs_enabled);
                p.state = CarState::spawn(pos, yaw, p.state.auto_transmission);
                p.state.abs_enabled = abs;
                p.state.tcs_enabled = tcs;
                p.v_coord = v;
                p.state.ribbon_v = v;
                self.camera.snap_to(&p.state);
            }
        }
        if let Some(p) = self.racers.get_mut(self.player_idx) {
            p.total_progress = 0.0;
        }
        let start_v = self.racers.get(self.player_idx).map_or(0.0, |r| r.v_coord);
        match cfg.rule {
            LicenseRule::BrakingZone { stop_start_m, stop_end_m } => {
                // Emit entry white check line, glowing red stop-zone carpet, and red stop-end line.
                let mut push_strip = |d0: f32, d1: f32, col: [f32; 4]| {
                    if let (Some(r0), Some(r1)) = (
                        self.runway.sample_ribbon_at(start_v + d0),
                        self.runway.sample_ribbon_at(start_v + d1),
                    ) {
                        let hw0 = (r0.road_half_width - 0.4).clamp(2.5, 6.5);
                        let hw1 = (r1.road_half_width - 0.4).clamp(2.5, 6.5);
                        let rt0 = [-r0.tangent[2], 0.0, r0.tangent[0]];
                        let rt1 = [-r1.tangent[2], 0.0, r1.tangent[0]];
                        let p0 = [r0.center[0] - rt0[0] * hw0, r0.center[1] + 0.055, r0.center[2] - rt0[2] * hw0];
                        let p1 = [r0.center[0] + rt0[0] * hw0, r0.center[1] + 0.055, r0.center[2] + rt0[2] * hw0];
                        let p2 = [r1.center[0] + rt1[0] * hw1, r1.center[1] + 0.055, r1.center[2] + rt1[2] * hw1];
                        let p3 = [r1.center[0] - rt1[0] * hw1, r1.center[1] + 0.055, r1.center[2] - rt1[2] * hw1];
                        self.braking_box_quads.push(([p0, p1, p2, p3], col));
                    }
                };
                push_strip(stop_start_m - 2.0, stop_start_m, [0.98, 0.98, 0.98, 0.90]);
                let segs = 4;
                let step = (stop_end_m - stop_start_m).max(8.0) / segs as f32;
                for s in 0..segs {
                    let a = stop_start_m + s as f32 * step;
                    let b = a + step;
                    push_strip(a, b, [0.92, 0.14, 0.12, 0.42]);
                }
                push_strip(stop_end_m, stop_end_m + 2.5, [1.0, 0.22, 0.14, 0.95]);
            }
            LicenseRule::KnockDown { .. }
            | LicenseRule::ConeStop { .. }
            | LicenseRule::ConeSlalom
                if cfg.use_course_cones =>
            {
                for marker in &self.runway.markers {
                    if marker.kind <= 2
                        && (!matches!(cfg.rule, LicenseRule::KnockDown { .. }) || marker.kind == 0)
                    {
                        self.slalom_cones.push(SlalomCone {
                            pos: marker.pos,
                            knocked: false,
                        });
                    }
                }
                if let LicenseRule::ConeStop {
                    center: [x, y, z],
                    half: [w, h],
                } = cfg.rule
                {
                    let y = y + 0.05;
                    self.braking_box_quads.push((
                        [
                            [x - w, y, z - h],
                            [x + w, y, z - h],
                            [x + w, y, z + h],
                            [x - w, y, z + h],
                        ],
                        [0.95, 0.12, 0.08, 0.60],
                    ));
                }
            }
            LicenseRule::KnockDown { .. }
            | LicenseRule::ConeStop { .. }
            | LicenseRule::ConeSlalom => {
                let spacing = 42.0f32;
                let mut d = 58.0f32;
                let mut side = 1.0f32;
                while d < cfg.target_dist_m - 28.0 {
                    if let Some(rp) = self.runway.sample_ribbon_at(start_v + d) {
                        let rt = [-rp.tangent[2], 0.0, rp.tangent[0]];
                        let lat = side * (rp.road_half_width * 0.36).clamp(1.6, 2.5);
                        let cx = rp.center[0] + rt[0] * lat;
                        let cz = rp.center[2] + rt[2] * lat;
                        let cy = self
                            .runway
                            .sample_ground(cx, cz, rp.center[1] + 1.0)
                            .map_or(rp.center[1], |h| h.y);
                        self.slalom_cones.push(SlalomCone {
                            pos: [cx, cy, cz],
                            knocked: false,
                        });
                    }
                    d += spacing;
                    side = -side;
                }
            }
            LicenseRule::PaceCar => {
                if let Some(pc_idx) = self.racers.iter().position(|r| !r.is_player) {
                    self.pace_car_idx = Some(pc_idx);
                    if let Some(rp) = self.runway.sample_ribbon_at(start_v + 18.0) {
                        let yaw = rp.tangent[0].atan2(rp.tangent[2]);
                        let pc = &mut self.racers[pc_idx];
                        let cy = self
                            .runway
                            .sample_ground(rp.center[0], rp.center[2], rp.center[1] + 1.0)
                            .map_or(rp.center[1], |h| h.y);
                        pc.state = CarState::spawn([rp.center[0], cy, rp.center[2]], yaw, true);
                        pc.v_coord = rp.v_coord;
                        pc.total_progress = 18.0;
                        pc.ai_skill = 0.93;
                        pc.ai_lane = 0.0;
                        // A retry uses the same course and timing gates.
                        if self.guide_lap.is_none() {
                            self.guide_lap = GuideLap::new(
                                &self.runway,
                                start_v,
                                cfg.target_dist_m,
                                cfg.target_times[0],
                            );
                        }
                        if let Some(guide) = &self.guide_lap {
                            guide.advance(&self.runway, pc, 0., 0.);
                        }
                    }
                }
            }
            LicenseRule::SectorTimeAttack => {}
        }
    }

    /// Synthesize a smooth Gold-pace reference `GhostRecording` along `runway.ribbon` +
    /// `racing_offset` whose speed profile accelerates off the line and eases through corners so
    /// it crosses `target_dist_m` right at `gold_time_sec`.
    fn synthesize_gold_ghost(
        &self,
        target_dist_m: f32,
        gold_time_sec: f32,
        rolling_start: bool,
    ) -> GhostRecording {
        let start_v = self
            .racers
            .get(self.player_idx)
            .map_or(0.0, |r| r.v_coord);
        let car_id = self
            .racers
            .get(self.player_idx)
            .map_or_else(String::new, |r| r.car_id.clone());
        let steps = ((gold_time_sec / GHOST_SAMPLE_DT).ceil() as usize).clamp(20, 4000);
        // Compute curvature-weighted relative speed weights across the target distance so the
        // ghost visibly brakes for hairpins and accelerates down straights while hitting `gold_time_sec` exactly!
        let mut weights = Vec::with_capacity(steps + 1);
        let mut w_sum = 0.0f32;
        for k in 0..=steps {
            let u = k as f32 / steps as f32;
            let est_d = u * target_dist_m;
            let curv = self
                .runway
                .sample_ribbon_at(start_v + est_d)
                .map_or(0.0, |rp| rp.curvature.abs());
            let corner_spd = 1.0 / (1.0 + curv * 48.0).sqrt();
            let launch = if rolling_start {
                0.72 + 0.28 * (u * 8.0).min(1.0)
            } else {
                0.24 + 0.76 * (u * 5.5).min(1.0)
            };
            let w = (corner_spd * launch).max(0.18);
            weights.push(w);
            if k < steps {
                w_sum += w;
            }
        }
        let mut samples = Vec::with_capacity(steps + 1);
        let mut dist = 0.0f32;
        for k in 0..=steps {
            let t = gold_time_sec * (k as f32 / steps as f32);
            if let Some(rp) = self.runway.sample_ribbon_at(start_v + dist) {
                let rp_right = [-rp.tangent[2], 0.0, rp.tangent[0]];
                let lat = rp.racing_offset.clamp(-(rp.road_half_width - 1.5).max(0.5), (rp.road_half_width - 1.5).max(0.5));
                let pos = [
                    rp.center[0] + rp_right[0] * lat,
                    rp.center[1],
                    rp.center[2] + rp_right[2] * lat,
                ];
                let yaw = rp.tangent[0].atan2(rp.tangent[2]);
                let steer = (rp.signed_curvature * 14.0).clamp(-0.42, 0.42);
                samples.push(GhostSample { t, pos, yaw, steer });
            }
            if k < steps && w_sum > 1e-4 {
                dist += target_dist_m * (weights[k] / w_sum);
            }
        }
        // The player can be on a recorded lane beside the coarse guide.
        // Omit the synthetic reference if a connected start cannot be found.
        if let Some(car) = self.racers.get(self.player_idx) {
            if rolling_start
                && !crate::guide::align_reference(
                    &self.runway,
                    car.state.pos,
                    start_v,
                    target_dist_m,
                    &mut samples,
                )
            {
                samples.clear();
            }
        }
        GhostRecording {
            course_id: self.course_id.clone(),
            car_id,
            lap_time: gold_time_sec,
            samples,
        }
    }

    /// Attach geometry-detected per-ribbon tunnel factors (`0..=1`) and snap initial state.
    pub fn set_tunnel_factors(&mut self, factors: Vec<f32>) {
        self.tunnel_factors = factors;
        if let Some(p) = self.racers.get(self.player_idx) {
            if let Some((ri, _, _, _)) =
                self.runway.project_onto_ribbon(p.state.pos[0], p.state.pos[2])
            {
                self.player_tunnel = self.tunnel_factors.get(ri).copied().unwrap_or(0.0);
            }
        }
        self.tunnel_exposure = 0.0;
    }

    pub fn set_wear_fuel_enabled(&mut self, enabled: bool) {
        self.wear_fuel_enabled = enabled;
        for r in &mut self.racers {
            r.specs.wear_fuel_enabled = enabled;
        }
    }

    /// Attach the parsed disc `cameras/start.cam` (`GTRC`) track and immediately refresh the
    /// countdown camera if the session is currently on the starting grid.
    pub fn set_start_cam(&mut self, track: Option<GtrcTrack>) {
        self.start_cam = track;
        self.reapply_start_camera();
    }

    /// Snap camera to either the countdown starting-grid flyover or the active driving view.
    pub fn reapply_start_camera(&mut self) {
        if let Some(p) = self.racers.get(self.player_idx) {
            if self.phase == RacePhase::Countdown {
                self.camera.apply_grid_flyover(
                    &p.state,
                    self.countdown,
                    COUNTDOWN_TOTAL_SECS,
                    self.start_cam.as_ref(),
                );
            } else {
                self.camera.snap_to(&p.state);
            }
        }
    }

    /// Open the interactive GT4 pit-stop strategy popup initialized to the player's active tires.
    pub fn open_pit_menu(&mut self) {
        let cur_tire = self.player().specs.tire_compound.index();
        self.pit_menu.open = true;
        self.pit_menu.row = 0;
        self.pit_menu.tire_idx = cur_tire;
        self.pit_menu.fuel_idx = 3; // Default to FULL top-up
    }

    /// Apply the chosen tire compound & fuel load from `pit_menu` and begin a 2.4 s pit service.
    pub fn confirm_pit_menu(&mut self, zh: bool) -> bool {
        if !self.pit_menu.open {
            return false;
        }
        let compound = TireCompound::from_index(self.pit_menu.tire_idx);
        let fuel_add = PIT_FUEL_FRACS[(self.pit_menu.fuel_idx as usize).min(3)];
        let pi = self.player_idx;
        self.racers[pi].specs.tire_compound = compound;
        self.racers[pi].state.apply_pit_service(true, fuel_add);
        self.racers[pi].state.vel = [0.0; 3];
        self.racers[pi].state.speed_mps = 0.0;
        self.racers[pi].state.forward_speed = 0.0;
        self.pit_menu.open = false;
        self.pit_menu.service_timer = 2.4;
        self.pit_requested = false;
        self.pit_cooldown = 25.0;
        self.banner_text = if zh {
            format!("进站换胎中: {}", compound.label(true))
        } else {
            format!("PIT SERVICE: {}", compound.label(false))
        };
        self.banner_timer = 2.4;
        true
    }

    /// Estimate A-Spec points (`10..=200`) comparing player PS/ton to the AI field average.
    pub fn compute_aspec_points(&self) -> u32 {
        let p = &self.racers[self.player_idx];
        let p_pwr = p.specs.peak_power_kw / (p.specs.mass_kg.max(300.0) / 1000.0);
        let mut ai_sum = 0.0f32;
        let mut ai_cnt = 0usize;
        for (i, r) in self.racers.iter().enumerate() {
            if i != self.player_idx {
                ai_sum += r.specs.peak_power_kw / (r.specs.mass_kg.max(300.0) / 1000.0);
                ai_cnt += 1;
            }
        }
        if ai_cnt == 0 || p_pwr <= 1.0 {
            return 10;
        }
        let ratio = (ai_sum / ai_cnt as f32) / p_pwr;
        let diff_bonus = match self.difficulty {
            AiDifficulty::Easy => -15.0,
            AiDifficulty::Normal => 0.0,
            AiDifficulty::Hard => 25.0,
        };
        (60.0 * ratio.powf(1.8) + diff_bonus).round().clamp(10.0, 200.0) as u32
    }

    /// Return the interpolated Time Trial / License Test Gold ghost pose for the current lap clock.
    pub fn ghost_pose(&self) -> Option<GhostSample> {
        if !matches!(self.mode, RaceMode::TimeTrial | RaceMode::LicenseTest)
            || self.phase == RacePhase::Countdown
        {
            return None;
        }
        let g = self.best_ghost.as_ref()?;
        let t = self.racers[self.player_idx].lap_time;
        g.sample_at(t)
    }

    pub fn player(&self) -> &Racer {
        &self.racers[self.player_idx]
    }

    /// Seed the persisted all-time best lap for this course so the HUD displays it from lap 1
    /// and computes live lap deltas against it.
    pub fn set_initial_best_lap(&mut self, sec: Option<f32>) {
        let valid = sec.filter(|v| v.is_finite() && *v > 1.0);
        self.course_record = valid;
        if let Some(p) = self.racers.get_mut(self.player_idx) {
            p.best_lap = match (p.best_lap, valid) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
        }
    }

    /// Estimated signed time gap in seconds to the nearest reference car:
    /// - When trailing (`rank > 1`), returns `Some((rank - 1, +gap_sec))` (behind the car ahead).
    /// - When leading (`rank == 1`), returns `Some((2, -gap_sec))` (ahead of P2).
    pub fn gap_to_ahead_seconds(&self, idx: usize) -> Option<(usize, f32)> {
        if self.racers.len() < 2 || idx >= self.racers.len() || self.race_clock < 0.75 {
            return None;
        }
        let me = &self.racers[idx];
        let (target_rank, sign) = if me.rank > 1 {
            (me.rank - 1, 1.0f32)
        } else {
            (2, -1.0f32)
        };
        let other = self.racers.iter().find(|r| r.rank == target_rank)?;
        let gap = if me.finished && other.finished {
            (me.finish_time - other.finish_time).abs()
        } else {
            let ref_speed = me.state.speed_mps.max(other.state.speed_mps).max(18.0);
            (other.total_progress - me.total_progress).abs() / ref_speed
        };
        Some((target_rank, sign * gap.clamp(0.0, 99.99)))
    }

    pub fn reset_player(&mut self) {
        let p = &mut self.racers[self.player_idx];
        let v = p.v_coord;
        p.state.reset_to_ribbon(&self.runway, v);
        p.prev_skid_rear = None;
        self.camera.snap_to(&p.state);
    }

    pub fn restart(&mut self, auto_tx: bool) {
        let grid_len = self.runway.grid.len().max(1);
        for (i, r) in self.racers.iter_mut().enumerate() {
            let abs = r.state.abs_enabled;
            let tcs = r.state.tcs_enabled;
            let slot = self.runway.grid[i % grid_len];
            r.state = CarState::spawn(slot.pos, slot.yaw, auto_tx || !r.is_player);
            if r.is_player {
                r.state.abs_enabled = abs;
                r.state.tcs_enabled = tcs;
            }
            r.v_coord = self
                .runway
                .project_onto_ribbon(slot.pos[0], slot.pos[2])
                .map_or(0.0, |p| p.1);
            r.total_progress = if self.stage_finish.is_some() {
                r.v_coord
            } else {
                -((i as f32) * 7.5 + 4.0)
            };
            r.lap = 1;
            r.lap_time = 0.0;
            r.best_lap = if r.is_player { self.course_record } else { None };
            r.total_time = 0.0;
            r.finished = false;
            r.finish_time = 0.0;
            r.wrong_way = false;
            r.rank = i + 1;
            r.ai_lane_offset = 0.0;
            r.ai_stuck_timer = 0.0;
            r.ai_progress_ref = f32::NEG_INFINITY;
            r.ai_progress_timer = 0.0;
            r.prev_skid_rear = None;
        }
        self.particles.clear();
        self.skidmarks.clear();
        self.race_clock = 0.0;
        self.banner_timer = 0.0;
        self.new_record_this_race = false;
        self.last_lap_delta = None;
        self.last_lap_was_record = false;
        self.lap_delta_timer = 0.0;
        self.pit_requested = false;
        self.pit_menu = PitMenuState::default();
        self.pit_cooldown = 0.0;
        self.penalty_cooldown = 0.0;
        self.current_sector = 0;
        self.sector_start_t = 0.0;
        self.sector_times = [None; 3];
        self.last_sector_delta = None;
        self.sector_delta_timer = 0.0;
        self.active_ghost.clear();
        self.ghost_accum = 0.0;
        self.replay.frames.clear();
        self.replay.lap_times.clear();
        self.replay_accum = 0.0;
        self.license_failed = None;
        self.off_track_dq_timer = 0.0;
        if self.mode == RaceMode::LicenseTest {
            self.setup_license_props();
        }
        self.camera.look_back = false;
        if self.mode == RaceMode::FreeRun {
            self.phase = RacePhase::Racing;
            self.countdown = 0.0;
            self.last_countdown_int = 0;
            if let Some(p) = self.racers.get(self.player_idx) {
                self.camera.snap_to(&p.state);
            }
        } else {
            self.phase = RacePhase::Countdown;
            self.countdown = COUNTDOWN_TOTAL_SECS;
            self.last_countdown_int = 4;
            if let Some(p) = self.racers.get(self.player_idx) {
                self.camera.apply_grid_flyover(
                    &p.state,
                    self.countdown,
                    COUNTDOWN_TOTAL_SECS,
                    self.start_cam.as_ref(),
                );
            }
        }
    }

    pub fn update(&mut self, dt: f32, player_input: DriveInput) -> RaceEvents {
        let mut events = RaceEvents::default();
        if self.phase == RacePhase::Paused || self.pit_menu.open {
            return events;
        }
        let dt = dt.clamp(0.0, 0.06);
        if self.pit_menu.service_timer > 0.0 {
            self.pit_menu.service_timer = (self.pit_menu.service_timer - dt).max(0.0);
            if self.pit_menu.service_timer == 0.0 {
                self.banner_text = "PIT EXIT — GO!".to_string();
                self.banner_timer = 1.4;
            }
        }
        if self.banner_timer > 0.0 {
            self.banner_timer = (self.banner_timer - dt).max(0.0);
        }
        if self.lap_delta_timer > 0.0 {
            self.lap_delta_timer = (self.lap_delta_timer - dt).max(0.0);
        }
        if self.sector_delta_timer > 0.0 {
            self.sector_delta_timer = (self.sector_delta_timer - dt).max(0.0);
        }
        if self.pit_cooldown > 0.0 {
            self.pit_cooldown = (self.pit_cooldown - dt).max(0.0);
        }
        if self.penalty_cooldown > 0.0 {
            self.penalty_cooldown = (self.penalty_cooldown - dt).max(0.0);
        }

        let locked = match self.phase {
            RacePhase::Countdown => {
                self.countdown -= dt;
                let ci = self.countdown.ceil() as i32;
                if ci < self.last_countdown_int && (1..=3).contains(&ci) {
                    self.last_countdown_int = ci;
                    events.countdown_tick = Some(ci as u8);
                }
                if self.countdown <= 0.0 {
                    self.phase = RacePhase::Racing;
                    self.countdown = 0.0;
                    self.last_countdown_int = 0;
                    events.countdown_tick = Some(0);
                    self.banner_text = "GO!".to_string();
                    self.banner_timer = 1.1;
                    if self.mode == RaceMode::LicenseTest {
                        self.launch_license_car();
                    }
                    false
                } else {
                    true
                }
            }
            RacePhase::Racing | RacePhase::Finished => false,
            RacePhase::Paused => true,
        };

        if !locked {
            self.race_clock += dt;
        }

        // Snapshot positions & speeds for AI avoidance and slipstream drafting.
        let snapshot: Vec<(Vec3, f32)> = self
            .racers
            .iter()
            .map(|r| (r.state.pos, r.state.speed_mps))
            .collect();
        let track_len = self.runway.track_length.max(100.0);

        // Update the guide before either racer is evaluated. The physical
        // contact solver and no-passing checks below still apply to both.
        if !locked {
            if let (Some(guide), Some(i)) = (&self.guide_lap, self.pace_car_idx) {
                guide.advance(&self.runway, &mut self.racers[i], self.race_clock, dt);
            }
        }
        for i in 0..self.racers.len() {
            if self.guide_lap.is_some() && self.pace_car_idx == Some(i) {
                continue;
            }
            let is_player = self.racers[i].is_player;
            let input = if locked {
                if is_player {
                    player_input
                } else {
                    DriveInput {
                        throttle: 0.45 + (i as f32 * 0.06).min(0.25),
                        ..Default::default()
                    }
                }
            } else if is_player && !self.racers[i].finished {
                if let Some(order) = self.bspec_order {
                    let (inp, next_offset) = compute_ai_input(
                        &self.racers[i],
                        i,
                        dt,
                        &snapshot,
                        &self.runway,
                        Some(order),
                    );
                    self.racers[i].ai_lane_offset = next_offset;
                    inp
                } else {
                    player_input
                }
            } else {
                let (inp, next_offset) =
                    compute_ai_input(&self.racers[i], i, dt, &snapshot, &self.runway, None);
                self.racers[i].ai_lane_offset = next_offset;
                inp
            };

            // Compute overpass-safe aerodynamic slipstream factor BEFORE physics `step()`
            // so drag (`f_aero ~ v^2 * drag_area`) and dirty-air downforce respond physically.
            let mut target_draft = 0.0f32;
            if !locked && self.racers[i].state.forward_speed > 22.0 {
                let pos = self.racers[i].state.pos;
                let fwd = self.racers[i].state.forward();
                let right = self.racers[i].state.right();
                for (j, &(opos, _)) in snapshot.iter().enumerate() {
                    if j == i {
                        continue;
                    }
                    let rel = sub(opos, pos);
                    if rel[1].abs() > 3.0 {
                        continue;
                    }
                    let d_fwd = dot(rel, fwd);
                    if d_fwd > 3.0 && d_fwd < 38.0 {
                        let d_lat = dot(rel, right).abs();
                        if d_lat < 2.2 {
                            let prox = (1.0 - (d_fwd - 3.0) / 35.0).powf(0.85);
                            let align = (1.0 - d_lat / 2.2).powf(0.75);
                            target_draft = target_draft.max(prox * align);
                        }
                    }
                }
            }
            let cur_draft = self.racers[i].state.slipstream_factor;
            let draft_rate = if target_draft > cur_draft { 4.5 } else { 3.2 };
            self.racers[i].state.slipstream_factor =
                (cur_draft + (target_draft - cur_draft) * (dt * draft_rate).min(1.0)).clamp(0.0, 1.0);

            let car_locked = locked
                || (is_player && self.pit_menu.service_timer > 0.0)
                || (self.stage_finish.is_some()
                    && self.racers[i].finished
                    && self.racers[i].state.speed_mps < 1.2);
            let specs = self.racers[i].specs;
            self.racers[i]
                .state
                .step(dt, input, &self.runway, &specs, car_locked);

            if is_player {
                events.player_impact = self.racers[i].state.last_impact;
                events.player_shifted = self.racers[i].state.shifted_this_step;
            }
            // Wall-scrape incandescent metal spark bursts for any car scraping barriers at speed.
            if !locked
                && self.racers[i].state.last_impact > 0.14
                && self.racers[i].state.speed_mps > 7.0
                && self.particles.len() < self.max_particles.max(32)
            {
                let st_i = self.racers[i].state;
                let fwd_i = st_i.forward();
                let right_i = st_i.right();
                let side_sign = if self.next_rand() > 0.5 { 1.0 } else { -1.0 };
                let hw_i = self.racers[i].specs.half_track.clamp(0.7, 1.05);
                let burst_n = (5 + (st_i.last_impact * 8.0) as usize).min(11);
                let origin = [
                    st_i.pos[0] + right_i[0] * (side_sign * hw_i) + fwd_i[0] * 0.4,
                    st_i.pos[1] + 0.42,
                    st_i.pos[2] + right_i[2] * (side_sign * hw_i) + fwd_i[2] * 0.4,
                ];
                let floor_y = st_i.pos[1] + 0.04;
                for _ in 0..burst_n {
                    let spread_x = (self.next_rand() - 0.5) * 6.5;
                    let spread_z = (self.next_rand() - 0.5) * 6.5;
                    let vy = 1.6 + self.next_rand() * 4.4;
                    let life = 0.24 + self.next_rand() * 0.28;
                    let cg = 0.70 + self.next_rand() * 0.34;
                    let p_size = 0.10 + self.next_rand() * 0.045;
                    self.particles.push(SimParticle {
                        pos: origin,
                        vel: [
                            st_i.vel[0] * 0.42 - fwd_i[0] * 3.0 + spread_x,
                            vy,
                            st_i.vel[2] * 0.42 - fwd_i[2] * 3.0 + spread_z,
                        ],
                        size: p_size,
                        grow: -0.14,
                        age: 0.0,
                        life,
                        peak_alpha: 0.98,
                        color: [1.65, cg, 0.22, 0.98],
                        gravity: 16.0,
                        floor_y,
                        additive: true,
                    });
                }
            }
            if is_player {
                // Optional wall-hit / corner-cut 5-second speed-cap penalty.
                if !locked && self.penalties_enabled && self.penalty_cooldown <= 0.0 {
                    let hard_wall = self.racers[i].state.last_impact > 0.68;
                    let cut = self.racers[i].state.off_track_timer > 2.2
                        && self.racers[i].state.speed_mps > 18.0;
                    if hard_wall || cut {
                        self.racers[i].state.penalty_timer = 5.0;
                        self.penalty_cooldown = 7.0;
                        events.player_penalty = true;
                        self.banner_text = "PENALTY 5.0s".to_string();
                        self.banner_timer = 2.0;
                    }
                }
                // Pit stop: when slowing through the start/finish zone with a pit request
                // (or critically low fuel/tires when wear is enabled).
                if !locked && self.pit_cooldown <= 0.0 {
                    let v = self.racers[i].v_coord;
                    let in_zone = v < 120.0 || v > track_len - 180.0;
                    let low_res = self.wear_fuel_enabled
                        && (self.racers[i].state.fuel < 0.15
                            || self.racers[i]
                                .state
                                .tire_wear
                                .iter()
                                .copied()
                                .fold(1.0f32, f32::min)
                                < 0.25);
                    if in_zone && (self.pit_requested || low_res) {
                        // Authentic 80 km/h (22.2 m/s) pit-lane speed limiter while approaching the pit box.
                        let pit_limit = 22.2f32;
                        let spd = self.racers[i].state.speed_mps;
                        if spd > pit_limit && spd < 34.0 {
                            let s = (pit_limit / spd).max(1.0 - dt * 2.2);
                            self.racers[i].state.vel[0] *= s;
                            self.racers[i].state.vel[2] *= s;
                        }
                        if self.racers[i].state.speed_mps < 24.0 {
                            if self.bspec_order.is_some() {
                                self.racers[i].state.refuel_and_change_tires();
                                self.pit_requested = false;
                                self.pit_cooldown = 25.0;
                                events.player_pit_stop = true;
                                self.banner_text = "PIT STOP OK".to_string();
                                self.banner_timer = 2.0;
                            } else {
                                self.open_pit_menu();
                            }
                        }
                    }
                }
                // Time Trial 10 Hz ghost recorder.
                if !locked && self.mode == RaceMode::TimeTrial && !self.racers[i].finished {
                    self.ghost_accum += dt;
                    if self.ghost_accum >= GHOST_SAMPLE_DT && self.active_ghost.len() < 18_000 {
                        self.ghost_accum -= GHOST_SAMPLE_DT;
                        let st = self.racers[i].state;
                        self.active_ghost.push(GhostSample {
                            t: self.racers[i].lap_time,
                            pos: st.pos,
                            yaw: st.yaw,
                            steer: st.steer_angle,
                        });
                    }
                }
            } else if !locked && !self.racers[i].finished {
                if self.racers[i].state.speed_mps < 1.8 {
                    self.racers[i].ai_stuck_timer += dt;
                    if self.racers[i].ai_stuck_timer > 3.0 {
                        let v = self.racers[i].v_coord + 5.0;
                        self.racers[i].state.reset_to_ribbon(&self.runway, v);
                        self.racers[i].ai_stuck_timer = 0.0;
                        self.racers[i].ai_lane_offset = 0.0;
                        self.racers[i].prev_skid_rear = None;
                    }
                } else {
                    self.racers[i].ai_stuck_timer = 0.0;
                }
                // No-progress watchdog: less than 8 m of forward progress in 4 s means the car is
                // shuttling against an obstacle; place it back on the ribbon a little ahead.
                // Never during the first 6 s after the start (slow low-grip launches on snow/dirt
                // are legitimate) and never into a spot another car occupies.
                let prog = self.racers[i].total_progress;
                if self.race_clock < 6.0 || prog > self.racers[i].ai_progress_ref + 8.0 {
                    self.racers[i].ai_progress_ref = prog;
                    self.racers[i].ai_progress_timer = 0.0;
                } else {
                    self.racers[i].ai_progress_timer += dt;
                    if self.racers[i].ai_progress_timer > 4.0 {
                        let v = self.racers[i].v_coord + 8.0;
                        let v = if self.runway.is_circuit { v.rem_euclid(track_len) } else { v };
                        let clear = self.runway.sample_ribbon_at(v).is_none_or(|rp| {
                            self.racers.iter().enumerate().all(|(j, o)| {
                                j == i
                                    || (o.state.pos[0] - rp.center[0]).powi(2)
                                        + (o.state.pos[2] - rp.center[2]).powi(2)
                                        > 7.0 * 7.0
                            })
                        });
                        if clear {
                            self.racers[i].state.reset_to_ribbon(&self.runway, v);
                            self.racers[i].ai_stuck_timer = 0.0;
                            self.racers[i].ai_lane_offset = 0.0;
                            self.racers[i].prev_skid_rear = None;
                        }
                        self.racers[i].ai_progress_ref = prog;
                        self.racers[i].ai_progress_timer = 0.0;
                    }
                }
            }

            // Progress & lap tracking via signed wrapped delta.
            let p_i = self.racers[i].state.pos;
            if let Some((ri, new_v, _, _)) =
                self.runway
                    .project_onto_ribbon_hint(p_i[0], p_i[1], p_i[2], self.racers[i].v_coord)
            {
                let mut dv = new_v - self.racers[i].v_coord;
                if self.runway.is_circuit {
                    if dv < -0.5 * track_len {
                        dv += track_len;
                    } else if dv > 0.5 * track_len {
                        dv -= track_len;
                    }
                }
                self.racers[i].v_coord = new_v;
                self.racers[i].state.ribbon_v = new_v;
                if !locked {
                    self.racers[i].total_progress += dv;
                }
                let fwd = self.racers[i].state.forward();
                let tan = self.runway.ribbon[ri].tangent;
                self.racers[i].wrong_way =
                    !locked && self.racers[i].state.speed_mps > 3.5 && dot(fwd, tan) < -0.35;
                if is_player && !self.tunnel_factors.is_empty() {
                    let target_t = self.tunnel_factors.get(ri).copied().unwrap_or(0.0);
                    let prev_t = self.player_tunnel;
                    let blend = 1.0 - (-dt * 4.5).exp();
                    self.player_tunnel += (target_t - self.player_tunnel) * blend;
                    if prev_t > 0.34 && target_t < 0.20 {
                        let exit_delta = (prev_t - target_t).clamp(0.0, 1.0);
                        self.tunnel_exposure = self.tunnel_exposure.max(exit_delta * 0.56).min(0.40);
                    }
                    self.tunnel_exposure *= (-dt * 2.1).exp();
                    if self.tunnel_exposure < 0.004 {
                        self.tunnel_exposure = 0.0;
                    }
                }
            }

            if !locked && !self.racers[i].finished {
                self.racers[i].lap_time += dt;
                self.racers[i].total_time += dt;
                let new_lap = if let Some(finish) = self.stage_finish {
                    1 + u32::from(self.racers[i].v_coord >= finish)
                } else {
                    1 + (self.racers[i].total_progress / track_len).floor().max(0.0) as u32
                };
                // Sector split tracking for player HUD.
                if is_player && self.current_sector < 2 {
                    let boundary = self.sector_splits[self.current_sector];
                    if self.racers[i].v_coord >= boundary && self.racers[i].lap_time > 2.0 {
                        let s_idx = self.current_sector;
                        let stime = self.racers[i].lap_time - self.sector_start_t;
                        self.sector_times[s_idx] = Some(stime);
                        if let Some(best) = self.best_sector_times[s_idx] {
                            self.last_sector_delta = Some(stime - best);
                            self.sector_delta_timer = 3.5;
                            if stime < best {
                                self.best_sector_times[s_idx] = Some(stime);
                            }
                        } else {
                            self.best_sector_times[s_idx] = Some(stime);
                        }
                        self.sector_start_t = self.racers[i].lap_time;
                        self.current_sector += 1;
                    }
                }
                if self.mode == RaceMode::LicenseTest
                    && is_player
                    && self.phase == RacePhase::Racing
                    && !self.racers[i].finished
                {
                    if let Some(cfg) = self.license_cfg.as_ref() {
                        let st_p = self.racers[i].state;
                        if cfg.use_course_cones && cfg.rule == LicenseRule::ConeSlalom {
                            if let Some((origin, yaw)) = cfg.start_pose {
                                let forward = [yaw.sin(), 0.0, yaw.cos()];
                                self.racers[i].total_progress = dot(sub(st_p.pos, origin), forward);
                                self.racers[i].wrong_way = dot(st_p.vel, forward) < -3.5;
                            }
                        }
                        let prog = self.racers[i].total_progress;
                        let mut fail_reason: Option<(&'static str, &'static str)> = None;
                        if st_p.last_impact > 0.45 {
                            fail_reason = Some(("WALL CONTACT — DISQUALIFIED", "FAIL — WALL CONTACT"));
                        } else {
                            if st_p.surface == SurfaceKind::OffTrack && st_p.speed_mps > 4.0 {
                                self.off_track_dq_timer += dt;
                            } else {
                                self.off_track_dq_timer =
                                    (self.off_track_dq_timer - dt * 0.6).max(0.0);
                            }
                            if self.off_track_dq_timer >= 1.25 {
                                fail_reason = Some(("OFF TRACK — DISQUALIFIED", "FAIL — OFF TRACK"));
                            }
                        }
                        // Archetype-specific checks: Cone Slalom, Braking Zone, Pace Car.
                        if fail_reason.is_none() {
                            match cfg.rule {
                                LicenseRule::KnockDown { .. }
                                | LicenseRule::ConeStop { .. }
                                | LicenseRule::ConeSlalom => {
                                    for cone in &mut self.slalom_cones {
                                        if cone.knocked {
                                            continue;
                                        }
                                        let dx = st_p.pos[0] - cone.pos[0];
                                        let dz = st_p.pos[2] - cone.pos[2];
                                        if dx * dx + dz * dz < 1.32 * 1.32 {
                                            cone.knocked = true;
                                            if matches!(cfg.rule, LicenseRule::KnockDown { .. }) { continue; }
                                            fail_reason = Some(("HIT CONE — DISQUALIFIED", "FAIL — HIT CONE"));
                                            break;
                                        }
                                    }
                                }
                                LicenseRule::BrakingZone { stop_end_m, .. } => {
                                    if prog > stop_end_m {
                                        fail_reason = Some(("OVERSHOT STOP BOX — DISQUALIFIED", "FAIL — OVERSHOT BOX"));
                                    }
                                }
                                LicenseRule::PaceCar => {
                                    if let Some(pc_idx) = self.pace_car_idx {
                                        if let Some(pc) = self.racers.get(pc_idx) {
                                            if prog > pc.total_progress + 2.5 {
                                                fail_reason = Some(("PASSED PACE CAR — DISQUALIFIED", "FAIL — PASSED PACE CAR"));
                                            }
                                        }
                                    }
                                }
                                LicenseRule::SectorTimeAttack => {}
                            }
                        }

                        if let Some((reason, banner)) = fail_reason {
                            self.license_failed = Some(reason);
                            self.racers[i].finished = true;
                            self.racers[i].finish_time = self.racers[i].lap_time;
                            self.phase = RacePhase::Finished;
                            events.player_finished = true;
                            events.player_penalty = true;
                            self.banner_text = banner.to_string();
                            self.banner_timer = 5.0;
                        } else {
                            let completed = match cfg.rule {
                                LicenseRule::KnockDown { required } => {
                                    self.slalom_cones.iter().filter(|c| c.knocked).count()
                                        >= usize::from(required)
                                }
                                LicenseRule::ConeStop { center, half } => {
                                    (st_p.pos[0] - center[0]).abs() <= half[0]
                                        && (st_p.pos[2] - center[2]).abs() <= half[1]
                                        && st_p.speed_mps < 0.35
                                }
                                LicenseRule::BrakingZone { stop_start_m, stop_end_m } => {
                                    prog >= stop_start_m
                                        && prog <= stop_end_m
                                        && st_p.speed_mps < 0.35
                                        && self.racers[i].lap_time > 2.5
                                }
                                _ => prog >= cfg.target_dist_m && self.racers[i].lap_time > 3.0,
                            };
                            if completed {
                                let lt = self.racers[i].lap_time;
                                self.racers[i].finished = true;
                                self.racers[i].finish_time = lt;
                                self.phase = RacePhase::Finished;
                                events.last_completed_lap = Some(lt);
                                events.player_finished = true;
                                self.banner_text = "FINISH!".to_string();
                                self.banner_timer = 5.0;
                            }
                        }
                    }
                }
                if self.mode != RaceMode::LicenseTest
                    && new_lap > self.racers[i].lap
                    && self.racers[i].lap_time > 5.0
                {
                    let lt = self.racers[i].lap_time;
                    let prev_best = self.racers[i].best_lap.or(if is_player {
                        self.course_record
                    } else {
                        None
                    });
                    self.racers[i].best_lap = Some(prev_best.map_or(lt, |b| b.min(lt)));
                    self.racers[i].lap_time = 0.0;
                    self.racers[i].lap = new_lap;
                    if is_player {
                        events.player_lap_completed = true;
                        events.last_completed_lap = Some(lt);
                        let is_record = prev_best.is_none_or(|pb| lt < pb);
                        self.last_lap_delta = prev_best.map(|pb| lt - pb);
                        self.last_lap_was_record = is_record;
                        self.lap_delta_timer = 4.5;
                        self.course_record = Some(self.course_record.map_or(lt, |b| b.min(lt)));
                        if is_record {
                            events.new_course_record = true;
                            self.new_record_this_race = true;
                        }
                        let s3 = lt - self.sector_start_t;
                        self.sector_times[2] = Some(s3);
                        if self.best_sector_times[2].is_none_or(|b| s3 < b) {
                            self.best_sector_times[2] = Some(s3);
                        }
                        self.replay.lap_times.push(self.race_clock);
                        self.current_sector = 0;
                        self.sector_start_t = 0.0;
                        if self.mode == RaceMode::TimeTrial
                            && self.active_ghost.len() >= 10
                            && self.best_ghost.as_ref().is_none_or(|g| lt < g.lap_time)
                        {
                            self.best_ghost = Some(GhostRecording {
                                course_id: self.course_id.clone(),
                                car_id: self.racers[i].car_id.clone(),
                                lap_time: lt,
                                samples: std::mem::take(&mut self.active_ghost),
                            });
                            events.new_best_ghost = true;
                        } else if self.mode == RaceMode::TimeTrial {
                            self.active_ghost.clear();
                        }
                        self.ghost_accum = 0.0;
                        if self.mode == RaceMode::ArcadeRace && new_lap > self.total_laps {
                            self.racers[i].finished = true;
                            self.racers[i].finish_time = self.racers[i].total_time;
                            self.phase = RacePhase::Finished;
                            events.player_finished = true;
                            self.banner_text = "FINISH!".to_string();
                            self.banner_timer = 5.0;
                        } else if self.mode == RaceMode::ArcadeRace && new_lap == self.total_laps {
                            self.banner_text = "FINAL LAP!".to_string();
                            self.banner_timer = 2.0;
                        } else {
                            self.banner_text = format!("LAP {new_lap}");
                            self.banner_timer = 1.6;
                        }
                    } else if self.mode == RaceMode::ArcadeRace && new_lap > self.total_laps {
                        self.racers[i].finished = true;
                        self.racers[i].finish_time = self.racers[i].total_time;
                    }
                }
            }
        }

        // 3-pass 2D OBB SAT car-to-car collision with full fender/bumper bounds, positional
        // separation, normal impulse (pass 0), damped yaw-rate impulse, tangential scrape friction,
        // and per-pass wall re-clamping (prevents cars from pushing rivals through walls OR
        // overlapping each other when pinned against a barrier).
        let n = self.racers.len();
        let pre_car_pos: Vec<(Vec3, Vec3)> = self
            .racers
            .iter()
            .map(|r| (r.state.pos, r.state.forward()))
            .collect();
        let mut car_pushed = vec![false; n];
        for pass_i in 0..3 {
            let mut any_overlap = false;
            for a in 0..n {
                for b in (a + 1)..n {
                    let pa = self.racers[a].state.pos;
                    let pb = self.racers[b].state.pos;
                    if (pb[1] - pa[1]).abs() > 2.0 {
                        continue;
                    }
                    let hwa = self.racers[a].specs.half_width.max(0.88);
                    let hla = self.racers[a].specs.half_length.max(1.90);
                    let hwb = self.racers[b].specs.half_width.max(0.88);
                    let hlb = self.racers[b].specs.half_length.max(1.90);
                    let Some(([nx, nz], depth, [cx, cz])) = resolve_obb_2d(
                        [pa[0], pa[2]],
                        self.racers[a].state.yaw,
                        hwa,
                        hla,
                        [pb[0], pb[2]],
                        self.racers[b].state.yaw,
                        hwb,
                        hlb,
                    ) else {
                        continue;
                    };
                    any_overlap = true;
                    let ma = self.racers[a].specs.mass_kg.max(400.0);
                    let mb = self.racers[b].specs.mass_kg.max(400.0);
                    let inv_a = 1.0 / ma;
                    let inv_b = 1.0 / mb;
                    let inv_sum = inv_a + inv_b;
                    let wa = inv_a / inv_sum;
                    let wb = inv_b / inv_sum;

                    let pen = depth * 1.04;
                    self.racers[a].state.pos[0] -= nx * pen * wa;
                    self.racers[a].state.pos[2] -= nz * pen * wa;
                    self.racers[b].state.pos[0] += nx * pen * wb;
                    self.racers[b].state.pos[2] += nz * pen * wb;
                    car_pushed[a] = true;
                    car_pushed[b] = true;
                    // Car-to-car pinning counts as obstacle contact for the barrier-escape assist.
                    self.racers[a].state.wall_touch_timer = self.racers[a].state.wall_touch_timer.max(0.6);
                    self.racers[b].state.wall_touch_timer = self.racers[b].state.wall_touch_timer.max(0.6);
                    if self.mode == RaceMode::LicenseTest
                        && self.phase == RacePhase::Racing
                        && !self.racers[self.player_idx].finished
                    {
                        if let Some(pc) = self.pace_car_idx {
                            if (a == self.player_idx && b == pc) || (b == self.player_idx && a == pc) {
                                self.license_failed = Some("HIT PACE CAR — DISQUALIFIED");
                                self.racers[self.player_idx].finished = true;
                                self.racers[self.player_idx].finish_time =
                                    self.racers[self.player_idx].lap_time;
                                self.phase = RacePhase::Finished;
                                events.player_finished = true;
                                events.player_penalty = true;
                                self.banner_text = "FAIL — HIT PACE CAR".to_string();
                                self.banner_timer = 5.0;
                            }
                        }
                    }

                    if pass_i > 0 {
                        continue;
                    }

                    let rvx = self.racers[b].state.vel[0] - self.racers[a].state.vel[0];
                    let rvz = self.racers[b].state.vel[2] - self.racers[a].state.vel[2];
                    let vn = rvx * nx + rvz * nz;
                    if vn < 0.0 {
                        let restitution = 0.24;
                        let j = -(1.0 + restitution) * vn / inv_sum;
                        self.racers[a].state.vel[0] -= nx * j * inv_a;
                        self.racers[a].state.vel[2] -= nz * j * inv_a;
                        self.racers[b].state.vel[0] += nx * j * inv_b;
                        self.racers[b].state.vel[2] += nz * j * inv_b;

                        // Tangential scrape friction.
                        let tx = -nz;
                        let tz = nx;
                        let vt = rvx * tx + rvz * tz;
                        let jt = (-vt / inv_sum * 0.22).clamp(-j * 0.16, j * 0.16);
                        self.racers[a].state.vel[0] -= tx * jt * inv_a;
                        self.racers[a].state.vel[2] -= tz * jt * inv_a;
                        self.racers[b].state.vel[0] += tx * jt * inv_b;
                        self.racers[b].state.vel[2] += tz * jt * inv_b;

                        // Gentle angular yaw-rate impulse from contact lever arm (clamped to keep
                        // door-to-door racing fair without instant spinouts).
                        let iz_a = (ma * self.racers[a].specs.wheelbase.powi(2) * 0.65).max(800.0);
                        let iz_b = (mb * self.racers[b].specs.wheelbase.powi(2) * 0.65).max(800.0);
                        let rax = cx - pa[0];
                        let raz = cz - pa[2];
                        let rbx = cx - pb[0];
                        let rbz = cz - pb[2];
                        let tau_a = (rax * (-nz * j) - raz * (-nx * j)) / iz_a;
                        let tau_b = (rbx * (nz * j) - rbz * (nx * j)) / iz_b;
                        self.racers[a].state.yaw_rate =
                            (self.racers[a].state.yaw_rate - tau_a.clamp(-0.65, 0.65)).clamp(-2.8, 2.8);
                        self.racers[b].state.yaw_rate =
                            (self.racers[b].state.yaw_rate - tau_b.clamp(-0.65, 0.65)).clamp(-2.8, 2.8);

                        if self.racers[a].is_player || self.racers[b].is_player {
                            events.player_impact =
                                events.player_impact.max((-vn / 14.0).clamp(0.1, 1.0));
                        }
                        // Spawn incandescent orange-gold metal scrape sparks on firm impacts.
                        if -vn > 2.6 && self.particles.len() < 240 {
                            let base_y = 0.5 * (pa[1] + pb[1]) + 0.52;
                            let floor_y = 0.5 * (pa[1] + pb[1]) + 0.04;
                            for _ in 0..9 {
                                let sx = (self.next_rand() - 0.5) * 9.5;
                                let sy = 2.2 + self.next_rand() * 5.2;
                                let sz = (self.next_rand() - 0.5) * 9.5;
                                let life = 0.24 + self.next_rand() * 0.24;
                                let cg = 0.74 + self.next_rand() * 0.28;
                                self.particles.push(SimParticle {
                                    pos: [cx, base_y, cz],
                                    vel: [
                                        sx + nx * 3.8,
                                        sy,
                                        sz + nz * 3.8,
                                    ],
                                    size: 0.11,
                                    grow: -0.14,
                                    age: 0.0,
                                    life,
                                    peak_alpha: 0.98,
                                    color: [1.75, cg, 0.24, 0.98],
                                    gravity: 16.0,
                                    floor_y,
                                    additive: true,
                                });
                            }
                        }
                    }
                }
            }
            if !any_overlap {
                break;
            }
            // Re-clamp any car displaced by car-to-car collision against guardrails so rivals can
            // never shove each other through a barrier into out-of-bounds, and subsequent passes
            // separate the outer car cleanly away from the wall-pinned car.
            for i in 0..n {
                if !car_pushed[i] {
                    continue;
                }
                let (prev_p, prev_f) = pre_car_pos[i];
                let specs = self.racers[i].specs;
                if let Some((wn, _)) =
                    self.racers[i].state.resolve_body_walls(&self.runway, &specs, prev_p, prev_f)
                {
                    let vn =
                        self.racers[i].state.vel[0] * wn[0] + self.racers[i].state.vel[2] * wn[1];
                    if vn < 0.0 {
                        self.racers[i].state.vel[0] -= vn * wn[0];
                        self.racers[i].state.vel[2] -= vn * wn[1];
                    }
                }
                self.racers[i].state.keep_supported_after_push(&self.runway, prev_p);
            }
        }

        // Update race ranks (finished cars ordered by finish_time, racing cars by total_progress).
        let mut order: Vec<usize> = (0..n).collect();
        order.sort_by(|&a, &b| {
            let ra = &self.racers[a];
            let rb = &self.racers[b];
            match (ra.finished, rb.finished) {
                (true, true) => ra.finish_time.total_cmp(&rb.finish_time),
                (true, false) => std::cmp::Ordering::Less,
                (false, true) => std::cmp::Ordering::Greater,
                (false, false) => rb.total_progress.total_cmp(&ra.total_progress),
            }
        });
        for (rank_0, idx) in order.into_iter().enumerate() {
            self.racers[idx].rank = rank_0 + 1;
        }

        self.update_particles(dt, locked);

        // Record multi-car 15 Hz replay keyframes during active racing.
        if !locked && self.replay.frames.len() < REPLAY_MAX_FRAMES {
            self.replay_accum += dt;
            if self.replay_accum >= REPLAY_SAMPLE_DT || self.replay.frames.is_empty() {
                if self.replay_accum >= REPLAY_SAMPLE_DT {
                    self.replay_accum -= REPLAY_SAMPLE_DT;
                }
                let cars = self
                    .racers
                    .iter()
                    .map(|r| {
                        let surf_code: u8 = match r.state.surface {
                            SurfaceKind::Asphalt => 0,
                            SurfaceKind::Curb => 1,
                            SurfaceKind::Wet => 2,
                            SurfaceKind::Dirt => 3,
                            SurfaceKind::Snow => 4,
                            SurfaceKind::OffTrack => 5,
                        };
                        let tun = if !self.tunnel_factors.is_empty() {
                            self.runway
                                .project_onto_ribbon(r.state.pos[0], r.state.pos[2])
                                .and_then(|(ri, _, _, _)| self.tunnel_factors.get(ri).copied())
                                .unwrap_or(0.0)
                        } else {
                            0.0
                        };
                        ReplayCarFrame {
                            pos: r.state.pos,
                            yaw: r.state.yaw,
                            pitch: r.state.pitch_visual,
                            roll: r.state.roll_visual,
                            steer: r.state.steer_angle,
                            wheel_spin: r.state.wheel_spin,
                            rpm: r.state.rpm,
                            speed_mps: r.state.speed_mps,
                            gear: r.state.gear,
                            braking: r.state.braking,
                            afterfire: (r.state.afterfire_timer / 0.16).clamp(0.0, 1.0),
                            lat_g: r.state.g_lat,
                            throttle: r.state.throttle_applied,
                            surface: surf_code,
                            tire_slip: r.state.tire_slip,
                            tunnel_factor: tun,
                        }
                    })
                    .collect();
                self.replay.frames.push(ReplayFrame { t: self.race_clock, cars });
            }
        }

        let p_state = self.racers[self.player_idx].state;
        if events.player_impact > 0.08 {
            self.camera.add_shake(events.player_impact * 0.85);
        }
        if !locked && p_state.on_ground {
            match p_state.surface {
                SurfaceKind::Curb if p_state.speed_mps > 8.0 => {
                    self.camera
                        .add_shake((p_state.speed_mps / 55.0).min(1.0) * dt * 2.8);
                }
                SurfaceKind::Dirt | SurfaceKind::Snow if p_state.speed_mps > 7.0 => {
                    self.camera
                        .add_shake((p_state.speed_mps / 48.0).min(1.0) * dt * 2.4);
                }
                SurfaceKind::OffTrack if p_state.speed_mps > 5.0 => {
                    self.camera
                        .add_shake((p_state.speed_mps / 45.0).min(1.0) * dt * 4.2);
                }
                _ => {}
            }
        }
        // Co-driver pace note extraction on rally Dirt/Snow & 8 km+ endurance stages.
        let show_pace = matches!(self.runway.condition, TrackCondition::Dirt | TrackCondition::Snow)
            || self.runway.track_length >= 8000.0;
        if !locked && show_pace {
            let pv = self.racers[self.player_idx].v_coord;
            self.active_pace_note = extract_upcoming_pace_note(&self.runway, pv, p_state.speed_mps);
        } else {
            self.active_pace_note = None;
        }
        if self.phase == RacePhase::Countdown {
            self.camera.apply_grid_flyover(
                &p_state,
                self.countdown,
                COUNTDOWN_TOTAL_SECS,
                self.start_cam.as_ref(),
            );
        } else {
            self.camera.update(dt, &p_state);
        }

        events
    }

    fn next_rand(&mut self) -> f32 {
        let mut x = self.rng;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.rng = x;
        (x as f32) / (u32::MAX as f32)
    }

    fn update_particles(&mut self, dt: f32, locked: bool) {
        for p in &mut self.particles {
            p.age += dt;
            if p.gravity > 0.0 {
                p.vel[1] -= p.gravity * dt;
            }
            p.pos = add(p.pos, scale_v3(p.vel, dt));
            if p.gravity > 0.0 && p.pos[1] < p.floor_y {
                p.pos[1] = p.floor_y;
                p.vel[1] = p.vel[1].abs() * 0.42;
                p.vel[0] *= 0.80;
                p.vel[2] *= 0.80;
            }
            p.size = (p.size + p.grow * dt).max(0.025);
            let drag = (-dt * if p.additive { 1.35 } else { 2.4 }).exp();
            p.vel[0] *= drag;
            p.vel[2] *= drag;
            let t = (p.age / p.life.max(0.01)).clamp(0.0, 1.0);
            let fade_in = if p.additive { 1.0 } else { (t / 0.12).min(1.0) };
            let fade_out = (1.0 - t) * (1.0 - t);
            p.color[3] = p.peak_alpha * fade_in * fade_out;
        }
        self.particles.retain(|p| p.age < p.life);

        for sk in &mut self.skidmarks {
            sk.age += dt;
        }
        while self.skidmarks.front().is_some_and(|sk| sk.age >= sk.life) {
            self.skidmarks.pop_front();
        }

        for i in 0..self.racers.len() {
            let st = self.racers[i].state;
            let specs = self.racers[i].specs;
            let fwd = st.forward();
            let right = st.right();
            let ht = specs.half_track.clamp(0.55, 0.95);
            let fz = specs.wheelbase * 0.48;
            let rz = specs.wheelbase * 0.48;

            // Continuous fading tire marks: dark rubber on asphalt, brown gravel ruts on dirt/offtrack,
            // icy blue-slate tracks on snow.
            let loose_rut = matches!(
                st.surface,
                SurfaceKind::Dirt | SurfaceKind::Snow | SurfaceKind::OffTrack
            ) && st.speed_mps > 5.0;
            let asphalt_skid = st.surface == SurfaceKind::Asphalt
                && st.speed_mps > 6.0
                && (st.tire_slip > 0.18
                    || (st.braking
                        && st.speed_mps > 13.0
                        && (st.tire_slip > 0.10 || !st.abs_enabled)));
            let skid_now = !locked && st.on_ground && (asphalt_skid || loose_rut);
            if skid_now {
                let (mark_rgb, mark_hw, peak_alpha) = match st.surface {
                    SurfaceKind::Dirt | SurfaceKind::OffTrack => (
                        [0.28, 0.21, 0.12],
                        0.175f32,
                        (0.32 + st.tire_slip * 0.30).clamp(0.32, 0.56),
                    ),
                    SurfaceKind::Snow => (
                        [0.56, 0.66, 0.78],
                        0.175f32,
                        (0.34 + st.tire_slip * 0.28).clamp(0.34, 0.58),
                    ),
                    _ => (
                        [0.04, 0.04, 0.05],
                        0.145f32,
                        (0.36 + (st.tire_slip - 0.16).max(0.14) * 0.62).clamp(0.36, 0.68),
                    ),
                };
                let y = st.pos[1] + 0.032;
                let cur_l = [
                    st.pos[0] - fwd[0] * rz - right[0] * ht,
                    y,
                    st.pos[2] - fwd[2] * rz - right[2] * ht,
                ];
                let cur_r = [
                    st.pos[0] - fwd[0] * rz + right[0] * ht,
                    y,
                    st.pos[2] - fwd[2] * rz + right[2] * ht,
                ];
                if let Some([pl, pr]) = self.racers[i].prev_skid_rear {
                    let step_d = length([cur_l[0] - pl[0], 0.0, cur_l[2] - pl[2]]);
                    if (0.55..=4.5).contains(&step_d) {
                        for &(a, b) in &[(pl, cur_l), (pr, cur_r)] {
                            let seg = [b[0] - a[0], 0.0, b[2] - a[2]];
                            let sl = length(seg).max(1e-3);
                            let sx = -seg[2] / sl * mark_hw;
                            let sz = seg[0] / sl * mark_hw;
                            let quad = [
                                [a[0] - sx, a[1], a[2] - sz],
                                [a[0] + sx, a[1], a[2] + sz],
                                [b[0] + sx, b[1], b[2] + sz],
                                [b[0] - sx, b[1], b[2] - sz],
                            ];
                            if self.skidmarks.len() >= MAX_SKID_MARKS {
                                self.skidmarks.pop_front();
                            }
                            self.skidmarks.push_back(SkidMark {
                                p: quad,
                                color: mark_rgb,
                                age: 0.0,
                                life: 18.0,
                                peak_alpha,
                            });
                        }
                        self.racers[i].prev_skid_rear = Some([cur_l, cur_r]);
                    } else if step_d > 4.5 {
                        self.racers[i].prev_skid_rear = Some([cur_l, cur_r]);
                    }
                } else {
                    self.racers[i].prev_skid_rear = Some([cur_l, cur_r]);
                }
            } else {
                self.racers[i].prev_skid_rear = None;
            }

            let dust = matches!(st.surface, SurfaceKind::OffTrack | SurfaceKind::Dirt)
                && st.speed_mps > 4.5;
            let snow = st.surface == SurfaceKind::Snow && st.speed_mps > 4.5;
            let wet_road = st.surface == SurfaceKind::Wet
                || (self.runway.condition == TrackCondition::Wet
                    && matches!(st.surface, SurfaceKind::Asphalt | SurfaceKind::Curb));
            let spray = wet_road && st.speed_mps > 7.5;
            let lockup = st.braking && st.speed_mps > 12.0 && (!st.abs_enabled || st.tire_slip > 0.16);
            let launch_spin = !locked && st.throttle_applied > 0.72 && st.speed_mps > 1.5 && st.speed_mps < 16.0 && st.tire_slip > 0.18;
            let smoke = !wet_road
                && st.surface == SurfaceKind::Asphalt
                && ((st.tire_slip > 0.19 && st.speed_mps > 3.5) || lockup || launch_spin);
            let max_p = self.max_particles.max(32);
            if (dust || snow || spray || smoke) && self.particles.len() < max_p {
                let (rgb, peak_alpha, size0, grow, carry, life_base) = if dust {
                    let s_k = ((st.speed_mps - 4.5) / 34.0).clamp(0.28, 1.0);
                    ([0.70, 0.57, 0.39], 0.28 + s_k * 0.24, 0.46, 2.05, 0.36, 0.84)
                } else if snow {
                    let s_k = ((st.speed_mps - 4.5) / 34.0).clamp(0.28, 1.0);
                    ([0.94, 0.97, 1.0], 0.28 + s_k * 0.22, 0.44, 1.95, 0.40, 0.82)
                } else if spray {
                    let s_k = ((st.speed_mps - 7.5) / 36.0).clamp(0.28, 1.0);
                    ([0.84, 0.91, 0.98], 0.25 + s_k * 0.28, 0.52, 2.65, 0.56, 0.72)
                } else {
                    let s_int = ((st.tire_slip - 0.15) / 0.50).clamp(0.42, 1.0);
                    ([0.93, 0.95, 0.98], 0.26 + s_int * 0.24, 0.44, 2.05, 0.40, 0.86)
                };
                // Spawn dense plumes behind rear tires, plus lighter front-wheel spray/dust/snow
                // and front brake-lockup smoke for realistic 4-wheel trail volume.
                let axles: &[(f32, f32, f32)] = if spray || dust || snow {
                    &[(-rz - 0.12, 0.86, 1.0), (fz - 0.24, 0.42, 0.72)]
                } else if lockup {
                    &[(fz - 0.18, 0.78, 0.88), (-rz - 0.10, 0.45, 0.78)]
                } else {
                    &[(-rz - 0.10, 0.84, 1.0)]
                };
                for &(long_off, prob, scale_mul) in axles {
                    for &side in &[-ht, ht] {
                        if self.particles.len() >= max_p || self.next_rand() > prob {
                            continue;
                        }
                        let jx = (self.next_rand() - 0.5) * 0.26;
                        let jz = (self.next_rand() - 0.5) * 0.26;
                        let pos = [
                            st.pos[0] + fwd[0] * long_off + right[0] * side + jx,
                            st.pos[1] + 0.18,
                            st.pos[2] + fwd[2] * long_off + right[2] * side + jz,
                        ];
                        let vy = if dust || snow {
                            (1.05 + self.next_rand() * 0.85) * scale_mul
                        } else if spray {
                            (0.88 + self.next_rand() * 0.72 + (st.speed_mps * 0.018).min(0.75)) * scale_mul
                        } else {
                            (0.70 + self.next_rand() * 0.58) * scale_mul
                        };
                        let life = life_base + self.next_rand() * 0.36;
                        self.particles.push(SimParticle {
                            pos,
                            vel: [
                                st.vel[0] * carry + jx * 2.0,
                                vy,
                                st.vel[2] * carry + jz * 2.0,
                            ],
                            size: size0 * scale_mul,
                            grow: grow * scale_mul,
                            age: 0.0,
                            life,
                            peak_alpha: peak_alpha * scale_mul,
                            color: [rgb[0], rgb[1], rgb[2], 0.0],
                            gravity: 0.0,
                            floor_y: st.pos[1],
                            additive: false,
                        });
                    }
                }
            }
        }
    }
}

/// Extract the most urgent upcoming corner or blind crest from `runway.ribbon`
/// for rally Dirt/Snow stages and long 8 km+ endurance circuits.
pub fn extract_upcoming_pace_note(runway: &Runway, car_v: f32, speed_mps: f32) -> Option<PaceNote> {
    if runway.ribbon.len() < 6 {
        return None;
    }
    let look_max = (75.0 + speed_mps * 2.1).clamp(85.0, 195.0);
    let mut best_k = 0.0f32;
    let mut best_sk = 0.0f32;
    let mut best_dist = 0.0f32;
    let mut crest_dist: Option<f32> = None;

    let mut d = 22.0f32;
    while d <= look_max {
        if let Some(rp) = runway.sample_ribbon_at(car_v + d) {
            let k = rp.signed_curvature.abs();
            // Weight nearer sharp bends slightly higher so imminent hairpins take priority.
            let score = k * (1.15 - (d / look_max) * 0.35);
            if score > best_k {
                best_k = score;
                best_sk = rp.signed_curvature;
                best_dist = d;
            }
            if crest_dist.is_none() && d >= 28.0 && d <= 115.0 {
                if let (Some(p0), Some(p1), Some(p2)) = (
                    runway.sample_ribbon_at(car_v + d - 16.0),
                    Some(rp),
                    runway.sample_ribbon_at(car_v + d + 18.0),
                ) {
                    let s_up = (p1.center[1] - p0.center[1]) / 16.0;
                    let s_dn = (p2.center[1] - p1.center[1]) / 18.0;
                    if s_up > 0.035 && (s_up - s_dn) > 0.068 {
                        crest_dist = Some(d);
                    }
                }
            }
        }
        d += 12.0;
    }

    let raw_k = best_sk.abs();
    if raw_k >= 0.030 {
        return Some(PaceNote {
            severity: PaceNoteSeverity::Hairpin,
            is_right: best_sk > 0.0,
            dist_m: best_dist,
        });
    }
    if raw_k >= 0.019 {
        return Some(PaceNote {
            severity: PaceNoteSeverity::Sharp,
            is_right: best_sk > 0.0,
            dist_m: best_dist,
        });
    }
    if let Some(cd) = crest_dist {
        if raw_k < 0.015 {
            return Some(PaceNote {
                severity: PaceNoteSeverity::Crest,
                is_right: true,
                dist_m: cd,
            });
        }
    }
    if raw_k >= 0.012 {
        return Some(PaceNote {
            severity: PaceNoteSeverity::Medium,
            is_right: best_sk > 0.0,
            dist_m: best_dist,
        });
    }
    if raw_k >= 0.0082 {
        return Some(PaceNote {
            severity: PaceNoteSeverity::Fast,
            is_right: best_sk > 0.0,
            dist_m: best_dist,
        });
    }
    None
}

/// 2D Separating Axis Theorem intersection test between two oriented vehicle boxes.
/// Returns `Some((normal_a_to_b, penetration_depth, contact_xz))` when overlapping.
#[allow(clippy::too_many_arguments)]
pub fn resolve_obb_2d(
    pa: [f32; 2],
    yaw_a: f32,
    hwa: f32,
    hla: f32,
    pb: [f32; 2],
    yaw_b: f32,
    hwb: f32,
    hlb: f32,
) -> Option<([f32; 2], f32, [f32; 2])> {
    let dx = pb[0] - pa[0];
    let dz = pb[1] - pa[1];
    let max_r = (hwa * hwa + hla * hla).sqrt() + (hwb * hwb + hlb * hlb).sqrt();
    if dx * dx + dz * dz >= max_r * max_r {
        return None;
    }
    let axes = [
        [yaw_a.sin(), yaw_a.cos()],
        [-yaw_a.cos(), yaw_a.sin()],
        [yaw_b.sin(), yaw_b.cos()],
        [-yaw_b.cos(), yaw_b.sin()],
    ];
    let mut best_pen = f32::INFINITY;
    let mut best_axis = [1.0f32, 0.0];
    for &[ax, az] in &axes {
        let ra = hwa * (axes[1][0] * ax + axes[1][1] * az).abs()
            + hla * (axes[0][0] * ax + axes[0][1] * az).abs();
        let rb = hwb * (axes[3][0] * ax + axes[3][1] * az).abs()
            + hlb * (axes[2][0] * ax + axes[2][1] * az).abs();
        let dist = dx * ax + dz * az;
        let overlap = ra + rb - dist.abs();
        if overlap <= 0.0 {
            return None;
        }
        if overlap < best_pen {
            best_pen = overlap;
            let s = if dist >= 0.0 { 1.0 } else { -1.0 };
            best_axis = [ax * s, az * s];
        }
    }
    let contact = [
        pa[0] + dx * 0.5 - best_axis[0] * (best_pen * 0.25),
        pa[1] + dz * 0.5 - best_axis[1] * (best_pen * 0.25),
    ];
    Some((best_axis, best_pen, contact))
}

fn compute_ai_input(
    r: &Racer,
    my_idx: usize,
    dt: f32,
    snapshot: &[(Vec3, f32)],
    runway: &Runway,
    bspec_order: Option<(u8, bool)>,
) -> (DriveInput, f32) {
    if runway.ribbon.len() < 2 {
        return (DriveInput::default(), 0.0);
    }
    let st = r.state;
    let speed = st.speed_mps;

    let (pace_mul, allow_overtake) = match bspec_order {
        Some((pace, ov)) => {
            let p = match pace.clamp(1, 5) {
                1 => 0.78,
                2 => 0.88,
                3 => 0.96,
                4 => 1.03,
                _ => 1.08,
            };
            (p, ov)
        }
        None => (1.0, true),
    };
    let eff_skill = (r.ai_skill * pace_mul).clamp(0.65, 1.15);

    // Dense kinematic hairpin braking scan across 6..210 m ahead matched to physics grip & slope.
    let cond_grip = runway.condition.grip_multiplier();
    let grip = (r.specs.grip_scale * cond_grip).clamp(0.55, 1.45);
    let a_lat_max = 5.55 * grip * (0.76 + 0.24 * eff_skill);
    let base_brake = (6.3 * grip * (0.78 + 0.22 * eff_skill)).clamp(4.2, 9.6);
    let mut v_target = 112.0 * eff_skill;
    let mut near_curv = 0.0f32;
    let cur_y = st.pos[1];
    let scan_steps = [
        6.0f32, 12.0, 19.0, 27.0, 36.0, 46.0, 58.0, 72.0, 88.0, 106.0, 126.0, 148.0, 172.0, 200.0,
    ];
    for &ds in &scan_steps {
        if let Some(rp) = runway.sample_ribbon_at(r.v_coord + ds) {
            let mut curv = rp.curvature.abs().max(0.0005);
            // Catch smoothed or double-apex hairpins via chord turning angle over a 28 m window.
            if let (Some(ra), Some(rb)) = (
                runway.sample_ribbon_at(r.v_coord + ds - 14.0),
                runway.sample_ribbon_at(r.v_coord + ds + 14.0),
            ) {
                let d = (ra.tangent[0] * rb.tangent[0] + ra.tangent[2] * rb.tangent[2])
                    .clamp(-1.0, 1.0);
                let arc_curv = d.acos() / 28.0;
                curv = curv.max(arc_curv);
            }
            if ds <= 40.0 {
                near_curv = near_curv.max(curv);
            }
            // Account for downhill braking zones (e.g. corkscrew / Andretti hairpin).
            let slope = ((rp.center[1] - cur_y) / ds.max(8.0)).clamp(-0.18, 0.18);
            let a_brake = (base_brake + slope * 6.5).clamp(3.6, 10.5);
            let v_corner = (a_lat_max / curv).sqrt();
            let brake_dist = (ds - 14.0).max(0.0);
            let v_allow = (v_corner * v_corner + 2.0 * a_brake * brake_dist).sqrt();
            v_target = v_target.min(v_allow);
        }
    }
    if st.surface == SurfaceKind::OffTrack {
        v_target = v_target.min(16.0);
    }
    v_target = v_target.max(7.5);

    // Above town speeds a short pursuit distance causes successive steering
    // corrections to overshoot, particularly when braking into a corner.
    // On ultra-tight hairpins (radius < ~40 m, e.g. 20r60r), shorten lookahead
    // slightly so the chord doesn't cut across the inside barrier.
    let hairpin_k = 1.0 - ((near_curv - 0.024) * 14.0).clamp(0.0, 0.35);
    let lookahead =
        ((8.0 + speed * 0.34 + (speed - 20.0).max(0.0) * 0.55) * hairpin_k).clamp(6.0, 45.0);
    let Some(tgt_rp) = runway.sample_ribbon_at(r.v_coord + lookahead) else {
        return (DriveInput::default(), r.ai_lane_offset);
    };

    // Clamp lateral lane strictly to paved road width, blending the optimal racing line.
    let corner_tight = if near_curv > 0.014 { 0.62 } else { 1.0 };
    let lane_lim = ((tgt_rp.road_half_width - 1.55) * corner_tight).clamp(0.8, 4.6);
    let base_lane = if st.surface == SurfaceKind::OffTrack {
        0.0
    } else {
        (tgt_rp.racing_offset * 0.65 + r.ai_lane * 0.35).clamp(-lane_lim * 0.78, lane_lim * 0.78)
    };
    let fwd = st.forward();
    let right = st.right();

    // Racecraft AI: alongside-car safety, defensive inside-line covering, slipstream slingshot,
    // and smooth longitudinal spacing to avoid squeezing or rear-ending in corners.
    let mut target_offset = 0.0f32;
    let mut closest_fwd = 30.0f32;
    let mut blocking_lat: Option<f32> = None;
    let mut ahead_speed: Option<f32> = None;
    let mut left_blocked = false;
    let mut right_blocked = false;
    let mut alongside_left = false;
    let mut alongside_right = false;
    let mut defending_rival_behind = false;
    let mut draft_target_lat: Option<(f32, f32)> = None; // (d_fwd, d_lat)
    for (j, &(opos, ospd)) in snapshot.iter().enumerate() {
        if j == my_idx {
            continue;
        }
        let rel = sub(opos, st.pos);
        if rel[1].abs() > 3.0 {
            continue;
        }
        let d_fwd = dot(rel, fwd);
        let d_lat = dot(rel, right);
        if d_fwd > -4.6 && d_fwd < 4.6 {
            if d_lat < -1.2 && d_lat > -4.2 {
                alongside_left = true;
                left_blocked = true;
            } else if d_lat > 1.2 && d_lat < 4.2 {
                alongside_right = true;
                right_blocked = true;
            }
        } else if d_fwd >= 4.6 && d_fwd < 20.0 {
            if d_lat < -1.4 && d_lat > -5.0 {
                left_blocked = true;
            } else if d_lat > 1.4 && d_lat < 5.0 {
                right_blocked = true;
            }
        }
        if d_fwd < -3.5 && d_fwd > -16.0 && d_lat.abs() < 4.0 && ospd > speed - 1.5 {
            defending_rival_behind = true;
        }
        if d_fwd > 10.0 && d_fwd < 28.0 && d_lat.abs() < 3.4 {
            if draft_target_lat.is_none_or(|(best_d, _)| d_fwd < best_d) {
                draft_target_lat = Some((d_fwd, d_lat));
            }
        }
        if d_fwd > 1.5 && d_fwd < closest_fwd && d_lat.abs() < 2.8 {
            closest_fwd = d_fwd;
            blocking_lat = Some(d_lat);
            ahead_speed = Some(ospd);
        }
    }
    if let Some(d_lat) = blocking_lat {
        let can_pass = allow_overtake && !(left_blocked && right_blocked) && near_curv < 0.022;
        if can_pass && closest_fwd < 15.0 {
            let cur_lane = base_lane + r.ai_lane_offset;
            let room_left = lane_lim + cur_lane;
            let room_right = lane_lim - cur_lane;
            let go_left = if left_blocked && !right_blocked {
                false
            } else if right_blocked && !left_blocked {
                true
            } else if d_lat.abs() > 0.6 {
                d_lat > 0.0
            } else {
                room_left >= room_right
            };
            target_offset = if go_left { -2.6 } else { 2.6 };
        } else if can_pass && near_curv < 0.008 && speed > 26.0 {
            // Hold in the slipstream tow while closing from 15..28 m before pulling out to slingshot.
            target_offset = (r.ai_lane_offset + d_lat * 0.65).clamp(-lane_lim * 0.75, lane_lim * 0.75);
        }
        if closest_fwd < 11.5 && d_lat.abs() < 2.25 && (!can_pass || closest_fwd < 7.0) {
            if let Some(os) = ahead_speed {
                let gap_k = ((closest_fwd - 4.5) / 7.0).clamp(0.0, 1.0);
                let match_spd = os * (0.86 + 0.11 * gap_k);
                v_target = v_target.min(match_spd.max(5.0));
            }
        }
    } else if allow_overtake && near_curv < 0.008 && speed > 26.0 {
        if let Some((_, d_lat)) = draft_target_lat {
            // Seek slipstream tow down fast straights.
            target_offset = (r.ai_lane_offset + d_lat * 0.55).clamp(-lane_lim * 0.70, lane_lim * 0.70);
        }
    } else if defending_rival_behind && near_curv > 0.010 && !alongside_left && !alongside_right {
        // Defend the inside apex cleanly when a trailing rival closes into a braking zone.
        let apex_sign = tgt_rp.signed_curvature.signum();
        if apex_sign.abs() > 0.5 {
            target_offset = apex_sign * (lane_lim * 0.42).clamp(0.7, 1.45);
        }
    }

    // Never squeeze a car currently wheel-to-wheel alongside us.
    if alongside_left && !alongside_right {
        target_offset = target_offset.max(r.ai_lane_offset.max(0.85));
    } else if alongside_right && !alongside_left {
        target_offset = target_offset.min(r.ai_lane_offset.min(-0.85));
    }

    let rate = if target_offset != 0.0 { 2.4 } else { 1.1 };
    let next_offset = r.ai_lane_offset + (target_offset - r.ai_lane_offset) * (dt * rate).min(1.0);
    let lane = (base_lane + next_offset).clamp(-lane_lim, lane_lim);

    let rp_right = [-tgt_rp.tangent[2], 0.0, tgt_rp.tangent[0]];
    let aim = runway.driving_target(st.pos, add(tgt_rp.center, scale_v3(rp_right, lane)));
    let to_aim = sub(aim, st.pos);
    let dist = length([to_aim[0], 0.0, to_aim[2]]).max(0.5);
    let dir = [to_aim[0] / dist, 0.0, to_aim[2] / dist];
    let sin_err = dot(dir, right);
    let cos_err = dot(dir, fwd);
    let steer_err = sin_err.atan2(cos_err);
    // Note: in `physics.rs`, positive `steer` turns right (`yaw_rate < 0`), so `+yaw_rate` damps yaw.
    let damp = if speed > 12.0 { st.yaw_rate * 0.16 } else { 0.0 };
    let steer = (steer_err * 2.2 + damp).clamp(-1.0, 1.0);

    // Facing away from the racing line (after a spin or a wall deflection): scrub speed to a
    // tight U-turn pace instead of driving the wrong way at full throttle.
    if cos_err < -0.15 {
        v_target = v_target.min(6.0);
    } else if cos_err < 0.35 {
        v_target = v_target.min(11.0);
    }
    // Point-to-point stages (hill climbs, drag strips): roll to a stop before the end barrier.
    if !runway.is_circuit {
        // The ribbon may extend past the last road triangle (drag-strip run-offs), so the
        // usable end is the first sampled point ahead with no road under the centerline.
        let mut remaining = runway.track_length - r.v_coord;
        if !runway.road_tris.is_empty() {
            for ds in [15.0f32, 30.0, 50.0, 75.0, 105.0, 140.0] {
                if ds >= remaining {
                    break;
                }
                if let Some(rp) = runway.sample_ribbon_at(r.v_coord + ds) {
                    if runway.sample_ground(rp.center[0], rp.center[2], rp.center[1] + 4.0).is_none() {
                        remaining = ds;
                        break;
                    }
                }
            }
        }
        let stop_room = (remaining - 22.0).max(0.0);
        v_target = v_target.min((2.0 * 5.5 * stop_room).sqrt());
    }

    // Rally Dirt/Snow loose-surface drift modulation: smooth throttle through wide powerslides.
    let v_lat = dot(st.vel, right);
    let beta_abs = (v_lat / st.forward_speed.abs().max(5.0)).atan().abs();
    let loose_drift = matches!(st.surface, SurfaceKind::Dirt | SurfaceKind::Snow) && beta_abs > 0.16;

    let (throttle, brake) = if v_target < 1.0 {
        (0.0, 1.0)
    } else if speed > v_target + 1.5 {
        (0.0, ((speed - v_target) / 6.0).clamp(0.35, 1.0))
    } else if speed > v_target - 0.5 {
        (0.28, 0.0)
    } else if loose_drift {
        ((0.86 - (beta_abs - 0.16) * 0.95).clamp(0.45, 0.86), 0.0)
    } else if steer_err.abs() > 0.48 && speed > 15.0 {
        (0.38, 0.0)
    } else {
        (1.0, 0.0)
    };

    (
        DriveInput {
            throttle,
            brake,
            steer,
            ..Default::default()
        },
        next_offset,
    )
}

pub fn format_lap_time(sec: f32) -> String {
    let total_ms = (sec.max(0.0) * 1000.0).round() as u64;
    let mins = total_ms / 60_000;
    let secs = (total_ms % 60_000) / 1000;
    let ms = total_ms % 1000;
    format!("{mins:01}:{secs:02}.{ms:03}")
}

pub fn ordinal(rank: usize) -> String {
    match rank {
        1 => "1ST".to_string(),
        2 => "2ND".to_string(),
        3 => "3RD".to_string(),
        n => format!("{n}TH"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn camera_look_back_snaps_opposite_direction() {
        let car = CarState::spawn([0.0, 0.0, 0.0], 0.0, true);
        let fwd = car.forward();
        let mut cam = RaceCamera::default();
        cam.snap_to(&car);
        let d_fwd = dot(sub(cam.target, cam.eye), fwd);
        assert!(d_fwd > 1.0);

        cam.look_back = true;
        cam.update(0.016, &car);
        let d_back = dot(sub(cam.target, cam.eye), fwd);
        assert!(d_back < -1.0, "expected look_back to flip immediately");

        cam.look_back = false;
        cam.update(0.016, &car);
        assert!(dot(sub(cam.target, cam.eye), fwd) > 1.0);
    }

    #[test]
    fn rally_defaults_use_surface_tires_and_leave_custom_compounds_alone() {
        for (condition, expected) in [
            (TrackCondition::Snow, TireCompound::Snow),
            (TrackCondition::Dirt, TireCompound::Dirt),
            (TrackCondition::Dry, TireCompound::SportsMedium),
        ] {
            let mut rw = Runway::fallback_from_bounds(opengt4_formats::math::Aabb {
                min: [-100., 0., -100.],
                max: [100., 1., 100.],
            });
            rw.set_condition(condition);
            let entries = [TireCompound::SportsMedium, TireCompound::RacingSoft]
                .into_iter()
                .enumerate()
                .map(|(i, tire_compound)| RaceEntry {
                    car_id: i.to_string(),
                    display_name: String::new(),
                    paint_index: 0,
                    gpu_slot: i,
                    specs: CarSpecs {
                        tire_compound,
                        ..CarSpecs::default()
                    },
                    is_player: i == 0,
                })
                .collect();
            let mut race = RaceSession::new(
                "test".into(),
                String::new(),
                rw,
                RaceMode::ArcadeRace,
                AiDifficulty::Normal,
                1,
                entries,
                true,
                true,
                true,
                false,
            );
            assert_eq!(race.player().specs.tire_compound, expected);
            assert_eq!(race.racers[1].specs.tire_compound, TireCompound::RacingSoft);
            race.restart(true);
            assert_eq!(race.player().specs.tire_compound, expected);
        }
    }

    #[test]
    fn sprint_grid_stays_inside_the_box_and_finishes_once() {
        let mut rw = Runway::fallback_from_bounds(opengt4_formats::math::Aabb {
            min: [-300., 0., -300.],
            max: [300., 1., 300.],
        });
        rw.is_circuit = false;
        rw.grid = vec![GridSlot {
            pos: [0., 0., 0.],
            yaw: 0.,
        }];
        rw.push_wall_segment([20., -12.], [-20., -12.], 0., 0.);
        extend_starting_grid(&mut rw, 6);
        assert_eq!(rw.grid.len(), 6);
        assert!(rw.grid.iter().all(|slot| slot.pos[2] > -12.0));
        assert!(rw
            .grid
            .windows(2)
            .all(|slots| slots[0].pos[2] - slots[1].pos[2] >= 6.5));

        let start = rw.sample_ribbon_at(10.).unwrap();
        rw.grid = vec![GridSlot {
            pos: start.center,
            yaw: start.tangent[0].atan2(start.tangent[2]),
        }];
        rw.license_sections = vec![Some(opengt4_formats::runway::LicenseSection {
            start_m: 0.,
            finish_m: 125.,
            grid: None,
        })];
        let entry = RaceEntry {
            car_id: "sprint".into(),
            display_name: String::new(),
            paint_index: 0,
            gpu_slot: 0,
            specs: CarSpecs::default(),
            is_player: true,
        };
        let mut race = RaceSession::new(
            "stage".into(),
            String::new(),
            rw,
            RaceMode::ArcadeRace,
            AiDifficulty::Normal,
            3,
            vec![entry],
            true,
            true,
            true,
            true,
        );
        assert_eq!(race.total_laps, 1);
        race.racers[0].lap_time = 6.;
        for v in [124., 126., 128.] {
            let p = race.runway.sample_ribbon_at(v).unwrap();
            race.racers[0].state.pos = p.center;
            race.racers[0].v_coord = v;
            let ev = race.update(1. / 60., DriveInput::default());
            assert_eq!(ev.player_finished, v == 126.);
        }
        assert_eq!(race.phase, RacePhase::Finished);
        race.restart(true);
        assert!(!race.player().finished);
        assert!((race.player().total_progress - 10.).abs() < 0.1);
    }

    #[test]
    fn missing_grid_slots_are_separate_on_start_and_restart() {
        let mut runway = Runway::fallback_from_bounds(opengt4_formats::math::Aabb {
            min: [-400.0, 0.0, -400.0],
            max: [400.0, 10.0, 400.0],
        });
        runway.grid.truncate(1);
        let first = runway.grid[0].pos;
        let entries = (0..6)
            .map(|i| RaceEntry {
                car_id: i.to_string(),
                display_name: String::new(),
                paint_index: 0,
                gpu_slot: i,
                specs: CarSpecs::default(),
                is_player: i == 3,
            })
            .collect();
        let mut race = RaceSession::new(
            "short".into(),
            String::new(),
            runway,
            RaceMode::ArcadeRace,
            AiDifficulty::Normal,
            3,
            entries,
            true,
            true,
            true,
            false,
        );
        assert_eq!(race.racers[0].state.pos, first);
        let positions: Vec<_> = race.racers.iter().map(|r| r.state.pos).collect();
        for (i, p) in positions.iter().enumerate() {
            assert!(positions[..i].iter().all(|q| length(sub(*q, *p)) >= 6.5));
        }
        race.restart(true);
        for (r, p) in race.racers.iter().zip(positions) {
            assert_eq!(r.state.pos, p);
        }
    }

    #[test]
    fn race_session_gap_and_initial_best_lap() {
        let runway = Runway::fallback_from_bounds(opengt4_formats::math::Aabb {
            min: [-200.0, 0.0, -200.0],
            max: [200.0, 10.0, 200.0],
        });
        let specs = CarSpecs::derive("car_a", runway.bounds, Default::default());
        let entries = vec![
            RaceEntry {
                car_id: "ai".into(),
                display_name: "AI".into(),
                paint_index: 0,
                gpu_slot: 0,
                specs,
                is_player: false,
            },
            RaceEntry {
                car_id: "pl".into(),
                display_name: "PL".into(),
                paint_index: 0,
                gpu_slot: 0,
                specs,
                is_player: true,
            },
        ];
        let mut sess = RaceSession::new(
            "trk".into(),
            "Track".into(),
            runway,
            RaceMode::ArcadeRace,
            AiDifficulty::Normal,
            3,
            entries,
            true,
            true,
            true,
            true,
        );
        sess.set_initial_best_lap(Some(65.25));
        assert_eq!(sess.player().best_lap, Some(65.25));

        sess.race_clock = 5.0;
        sess.racers[0].total_progress = 200.0;
        sess.racers[0].rank = 1;
        sess.racers[1].total_progress = 150.0;
        sess.racers[1].rank = 2;
        sess.racers[0].state.speed_mps = 25.0;
        sess.racers[1].state.speed_mps = 20.0;
        assert_eq!(sess.gap_to_ahead_seconds(1), Some((1, 2.0)));
        assert_eq!(sess.gap_to_ahead_seconds(0), Some((2, -2.0)));

        sess.restart(true);
        assert_eq!(sess.player().best_lap, Some(65.25));
        assert!(sess.skidmarks.is_empty());

        // Camera shake decays smoothly and snaps cleanly to zero.
        let car = CarState::spawn([0.0, 0.0, 0.0], 0.0, true);
        let mut cam = RaceCamera::default();
        cam.snap_to(&car);
        cam.add_shake(0.8);
        for _ in 0..30 {
            cam.update(1.0 / 60.0, &car);
        }
        assert!(cam.shake < 0.02, "expected camera shake to decay, got {}", cam.shake);

        // Skidmark alpha holds early and fades to zero at life end.
        let mut sk = SkidMark {
            p: [[0.0; 3]; 4],
            color: [0.04, 0.04, 0.05],
            age: 1.0,
            life: 10.0,
            peak_alpha: 0.5,
        };
        assert!((sk.alpha() - 0.5).abs() < 1e-4);
        sk.age = 10.0;
        assert_eq!(sk.alpha(), 0.0);
    }

    #[test]
    fn obb_2d_detects_side_and_separated_boxes() {
        assert!(resolve_obb_2d([0.0, 0.0], 0.0, 0.9, 2.2, [0.0, 5.0], 0.0, 0.9, 2.2).is_none());
        let (n, depth, _) =
            resolve_obb_2d([0.0, 0.0], 0.0, 0.9, 2.2, [1.5, 0.0], 0.0, 0.9, 2.2).expect("hit");
        assert!((n[0] - 1.0).abs() < 1e-4 && n[1].abs() < 1e-4);
        assert!((depth - 0.3).abs() < 1e-3, "depth={depth}");
    }

    #[test]
    fn spark_gravity_bounce_and_tunnel_exposure_transition() {
        let runway = Runway::fallback_from_bounds(opengt4_formats::math::Aabb {
            min: [-200.0, 0.0, -200.0],
            max: [200.0, 10.0, 200.0],
        });
        let specs = CarSpecs::derive("car_t", runway.bounds, Default::default());
        let mut sess = RaceSession::new(
            "trk".into(),
            "Track".into(),
            runway,
            RaceMode::FreeRun,
            AiDifficulty::Normal,
            3,
            vec![RaceEntry {
                car_id: "pl".into(),
                display_name: "PL".into(),
                paint_index: 0,
                gpu_slot: 0,
                specs,
                is_player: true,
            }],
            true,
            true,
            true,
            true,
        );
        let n = sess.runway.ribbon.len();
        let mut factors = vec![0.0; n];
        for f in factors.iter_mut().take(n / 2) {
            *f = 1.0;
        }
        sess.set_tunnel_factors(factors);
        sess.player_tunnel = 0.85;
        sess.particles.push(SimParticle {
            pos: [0.0, 0.35, 0.0],
            vel: [2.0, -4.0, 0.0],
            size: 0.11,
            grow: -0.1,
            age: 0.0,
            life: 0.5,
            peak_alpha: 1.0,
            color: [1.6, 0.9, 0.2, 1.0],
            gravity: 16.0,
            floor_y: 0.05,
            additive: true,
        });
        for _ in 0..10 {
            sess.update_particles(1.0 / 60.0, false);
        }
        assert!(!sess.particles.is_empty());
        assert!(sess.particles[0].pos[1] >= 0.05);
        assert!(sess.particles[0].additive);

        // Dynamic speed FOV stretch & shift kick respond cleanly in RaceCamera.
        let mut fast_car = CarState::spawn([0.0, 0.0, 0.0], 0.0, true);
        let mut cam = RaceCamera::default();
        cam.snap_to(&fast_car);
        let fov_idle = cam.fov_deg;
        fast_car.speed_mps = 72.0;
        fast_car.g_long = 0.8;
        fast_car.g_lat = 0.9;
        fast_car.shifted_this_step = true;
        for _ in 0..45 {
            cam.update(1.0 / 60.0, &fast_car);
            fast_car.shifted_this_step = false;
        }
        assert!(
            cam.fov_deg > fov_idle + 6.0,
            "expected dynamic speed FOV stretch, idle={fov_idle} fast={}",
            cam.fov_deg
        );
    }

    #[test]
    fn car_to_car_wall_sandwich_never_clips_through_barrier() {
        let mut runway = Runway::fallback_from_bounds(opengt4_formats::math::Aabb {
            min: [-100.0, 0.0, -100.0],
            max: [100.0, 10.0, 100.0],
        });
        // Wall at x = +5.0 with inward normal (-1, 0) pointing into x < 5.0.
        runway.push_wall_segment([5.0, 60.0], [5.0, -60.0], 0.0, 0.0);
        let specs = CarSpecs::default();
        let mut sess = RaceSession::new(
            "trk".into(),
            "Track".into(),
            runway,
            RaceMode::ArcadeRace,
            AiDifficulty::Normal,
            2,
            vec![
                RaceEntry {
                    car_id: "pl".into(),
                    display_name: "PL".into(),
                    paint_index: 0,
                    gpu_slot: 0,
                    specs,
                    is_player: true,
                },
                RaceEntry {
                    car_id: "ai".into(),
                    display_name: "AI".into(),
                    paint_index: 0,
                    gpu_slot: 1,
                    specs,
                    is_player: false,
                },
            ],
            true,
            true,
            true,
            true,
        );
        sess.phase = RacePhase::Racing;
        // Pin car 0 right next to x = +5.0 and ram car 1 sideways into it at +22 m/s!
        sess.racers[0].state.pos = [3.95, 0.0, 0.0];
        sess.racers[0].state.yaw = 0.0;
        sess.racers[0].state.vel = [0.0, 0.0, 12.0];
        sess.racers[1].state.pos = [1.80, 0.0, 0.0];
        sess.racers[1].state.yaw = 0.0;
        sess.racers[1].state.vel = [22.0, 0.0, 12.0];

        let body_r = (specs.half_width * 0.98).clamp(0.86, 1.08);
        for _ in 0..30 {
            sess.update(1.0 / 60.0, DriveInput { throttle: 1.0, ..Default::default() });
            for (i, r) in sess.racers.iter().enumerate() {
                assert!(
                    r.state.pos[0] <= 5.0 - body_r + 0.08,
                    "racer {i} was shoved through x=5 wall: pos={:?}",
                    r.state.pos
                );
            }
            let p0 = sess.racers[0].state.pos;
            let p1 = sess.racers[1].state.pos;
            if let Some((_, depth, _)) = resolve_obb_2d(
                [p0[0], p0[2]],
                sess.racers[0].state.yaw,
                specs.half_width.max(0.88),
                specs.half_length.max(1.90),
                [p1[0], p1[2]],
                sess.racers[1].state.yaw,
                specs.half_width.max(0.88),
                specs.half_length.max(1.90),
            ) {
                assert!(depth < 0.14, "cars clipped deeply into each other: depth={depth}");
            }
        }
    }

    #[test]
    fn pace_note_detects_upcoming_hairpin_and_crest() {
        use opengt4_formats::runway::RibbonPoint;

        let mut rnw = Runway::fallback_from_bounds(opengt4_formats::math::Aabb {
            min: [-200.0, 0.0, -200.0],
            max: [200.0, 10.0, 200.0],
        });
        rnw.track_length = 200.0;
        rnw.ribbon = (0..40)
            .map(|i| {
                let v = i as f32 * 5.0;
                let k: f32 = if (85.0..=110.0).contains(&v) { 0.036 } else { 0.0 };
                RibbonPoint {
                    left: [-6.0, 0.0, v],
                    center: [0.0, 0.0, v],
                    right: [6.0, 0.0, v],
                    v_coord: v,
                    half_width: 6.0,
                    road_half_width: 5.5,
                    tangent: [0.0, 0.0, 1.0],
                    curvature: k.abs(),
                    signed_curvature: k,
                    racing_offset: 0.0,
                }
            })
            .collect();
        let note = extract_upcoming_pace_note(&rnw, 20.0, 30.0).expect("should detect hairpin");
        assert_eq!(note.severity, PaceNoteSeverity::Hairpin);
        assert!(note.is_right);
        assert!(note.dist_m > 30.0 && note.dist_m < 110.0);

        // Flat straight with a blind crest around v = 80 m (rising +8% then dropping -8%).
        for rp in &mut rnw.ribbon {
            rp.signed_curvature = 0.0;
            let d = (rp.v_coord - 80.0).abs();
            rp.center[1] = (4.0 - d * 0.08).max(0.0);
        }
        let crest = extract_upcoming_pace_note(&rnw, 20.0, 28.0).expect("should detect crest");
        assert_eq!(crest.severity, PaceNoteSeverity::Crest);
    }

    #[test]
    fn rolling_section_uses_timed_gates_speed_and_the_same_ghost_on_retry() {
        use opengt4_formats::runway::LicenseSection;
        use opengt4_formats::specdb::{LicenseFinish, LicenseSettings};
        let mut runway = Runway::fallback_from_bounds(opengt4_formats::math::Aabb {
            min: [-400.0, 0.0, -400.0],
            max: [400.0, 10.0, 400.0],
        });
        let start = runway.track_length - 50.0;
        runway.license_sections.push(Some(LicenseSection {
            start_m: start,
            finish_m: 80.0,
            grid: None,
        }));
        let mut test = LicenseTestRecord {
            code: "lib0001".into(),
            number: 1,
            tier: 2,
            course_code: "circuit".into(),
            name_en: String::new(),
            name_zh: String::new(),
            settings: Some(LicenseSettings {
                finish: LicenseFinish::Sector,
                section: Some(0),
                start_speed_kmh: 108,
            }),
            medal_times_sec: Some([9.15, 9.478, 10.220]),
            loaner_car_label: None,
        };
        let cfg = LicenseConfig::from_test(&test, "circuit", &runway, None);
        assert!((cfg.target_dist_m - 130.0).abs() < 0.001);
        assert_eq!(cfg.medal(9.1501), 1);
        assert_eq!(cfg.medal(9.151), 2);
        assert_eq!(cfg.medal(9.479), 3);
        assert_eq!(cfg.medal(10.221), 0);
        assert_eq!(cfg.medal(f32::NAN), 0);
        let alternate =
            LicenseConfig::from_test(&test, "other", &runway, Some((([0.0; 3], 0.0), 12.0)));
        // A displaced grid must not override a well-supported timing gate.
        let rp = runway.sample_ribbon_at(start).unwrap();
        runway.license_sections[0].as_mut().unwrap().grid = Some(GridSlot {
            pos: [rp.center[0] + 1., rp.center[1], rp.center[2]],
            yaw: rp.tangent[0].atan2(rp.tangent[2]),
        });
        let regular = LicenseConfig::from_test(&test, "circuit", &runway, None);
        assert_eq!(regular.start_pose, cfg.start_pose);
        let mut data = [0u8; 256];
        data[..4].copy_from_slice(b"RNW4");
        data[8..12].copy_from_slice(&256u32.to_le_bytes());
        data[0x46] = 3;
        data[0x48] = 1;
        data[0x74] = 160;
        data[0x78] = 208;
        data[176..180].copy_from_slice(&8f32.to_le_bytes());
        data[200..204].copy_from_slice(&8f32.to_le_bytes());
        data[210] = 1;
        data[212] = 2;
        let mut patch = Runway::parse(&data).unwrap();
        patch.track_length = 200.;
        patch.is_circuit = false;
        patch.ribbon = [-4., 6.]
            .into_iter()
            .map(|z| opengt4_formats::runway::RibbonPoint {
                center: [-1., 0., z],
                v_coord: z + 5.,
                tangent: [0., 0., 1.],
                half_width: 6.,
                ..rp
            })
            .collect();
        let slot = GridSlot {
            pos: [2., 0., 2.],
            yaw: 0.,
        };
        patch.license_sections.push(Some(LicenseSection {
            start_m: 7.,
            finish_m: 137.,
            grid: Some(slot),
        }));
        let repaired = LicenseConfig::from_test(&test, "circuit", &patch, None);
        assert_eq!(repaired.start_pose, Some((slot.pos, slot.yaw)));
        assert_eq!(repaired.start_speed_kmh, 108);
        assert_eq!(repaired.target_dist_m, 130.);
        assert!(alternate.start_pose.is_none());
        assert_eq!(alternate.target_times, cfg.target_times);
        test.settings.as_mut().unwrap().finish = LicenseFinish::GuideLap;
        test.settings.as_mut().unwrap().section = None;
        let guide = LicenseConfig::from_test(&test, "circuit", &runway, None);
        assert_eq!(guide.rule, LicenseRule::PaceCar);
        assert_eq!(guide.target_dist_m, runway.track_length);
        let mut race = RaceSession::new(
            "circuit".into(),
            String::new(),
            runway,
            RaceMode::LicenseTest,
            AiDifficulty::Normal,
            1,
            vec![RaceEntry {
                car_id: "loaner".into(),
                display_name: String::new(),
                paint_index: 0,
                gpu_slot: 0,
                specs: CarSpecs::default(),
                is_player: true,
            }],
            true,
            false,
            true,
            true,
        );
        race.set_license_config(cfg);
        let origin = race.player().state.pos;
        assert_eq!(race.player().state.speed_mps, 30.0);
        let ghost = race.best_ghost.as_ref().unwrap();
        assert!(length(sub(ghost.samples[0].pos, origin)) < 8.0);
        assert!((ghost.samples.last().unwrap().t - 9.15).abs() < 0.001);
        assert!(
            length(sub(
                ghost.samples.last().unwrap().pos,
                race.runway.sample_ribbon_at(80.0).unwrap().center
            )) < 8.0
        );
        race.restart(true);
        assert_eq!(race.player().state.pos, origin);
        assert!(!race.player().state.abs_enabled && race.player().state.tcs_enabled);
        assert_eq!(race.player().state.speed_mps, 0.0);
        for _ in 0..600 {
            race.update(1.0 / 60.0, DriveInput::default());
            if race.phase == RacePhase::Racing {
                break;
            }
        }
        assert!((race.player().state.speed_mps - 30.0).abs() < 0.5);
    }

    #[test]
    fn license_test_synthesizes_gold_ghost_and_enforces_finish_and_dq() {
        let mut rnw = Runway::fallback_from_bounds(opengt4_formats::math::Aabb {
            min: [-400.0, 0.0, -400.0],
            max: [400.0, 10.0, 400.0],
        });
        // Add a wall right ahead to test instant wall DQ in a second session.
        let specs = CarSpecs::default();
        let make_sess = |rw: Runway| {
            let mut s = RaceSession::new(
                "lic_trk".into(),
                "License Track".into(),
                rw,
                RaceMode::LicenseTest,
                AiDifficulty::Normal,
                1,
                vec![RaceEntry {
                    car_id: "loaner".into(),
                    display_name: "Loaner".into(),
                    paint_index: 0,
                    gpu_slot: 0,
                    specs,
                    is_player: true,
                }],
                true,
                true,
                true,
                true,
            );
            s.set_license_config(LicenseConfig {
                test_code: "b0001".into(),
                target_times: [18.0, 19.5, 21.5],
                target_dist_m: 320.0,
                start_speed_kmh: 0,
                rule: LicenseRule::SectorTimeAttack,
                start_pose: None,
                start_v: None,
                use_course_cones: false,
            });
            s
        };

        let mut s_ok = make_sess(rnw.clone());
        assert!(s_ok.best_ghost.is_some(), "should synthesize Gold-pace ghost");
        assert!(s_ok.ghost_pose().is_some(), "ghost_pose should be active during LicenseTest");

        // Follow the circuit cleanly (via B-Spec driver) past 320 m -> finishes cleanly with no DQ!
        s_ok.bspec_order = Some((4, false));
        let mut finished_t = None;
        for _ in 0..1200 {
            let ev = s_ok.update(1.0 / 60.0, DriveInput::default());
            if ev.player_finished {
                finished_t = ev.last_completed_lap;
                break;
            }
        }
        assert!(
            s_ok.license_failed.is_none(),
            "clean run should not fail: {:?}",
            s_ok.license_failed
        );
        assert!(finished_t.is_some_and(|t| t > 3.0 && t < 25.0), "finished_t={finished_t:?}");

        // Driving across OffTrack terrain for >1.25 s -> instant Off-Track DQ!
        let mut s_off = make_sess(rnw.clone());
        s_off.racers[0].state.surface = SurfaceKind::OffTrack;
        for _ in 0..180 {
            let ev = s_off.update(1.0 / 60.0, DriveInput { throttle: 1.0, ..Default::default() });
            if ev.player_finished {
                break;
            }
        }
        assert!(
            s_off.license_failed.is_some_and(|r| r.contains("OFF TRACK")),
            "expected off-track DQ, got {:?}",
            s_off.license_failed
        );

        // Place a wall 25 m in front of the starting grid and slam straight into it -> instant Wall DQ!
        let p0 = rnw.grid[0].pos;
        let fwd = [rnw.grid[0].yaw.sin(), 0.0, rnw.grid[0].yaw.cos()];
        let rt = [rnw.grid[0].yaw.cos(), 0.0, -rnw.grid[0].yaw.sin()];
        let wc = [p0[0] + fwd[0] * 25.0, p0[2] + fwd[2] * 25.0];
        rnw.push_wall_segment(
            [wc[0] - rt[0] * 10.0, wc[1] - rt[2] * 10.0],
            [wc[0] + rt[0] * 10.0, wc[1] + rt[2] * 10.0],
            p0[1],
            p0[1],
        );
        let mut s_dq = make_sess(rnw);
        for _ in 0..300 {
            let ev = s_dq.update(1.0 / 60.0, DriveInput { throttle: 1.0, ..Default::default() });
            if ev.player_finished {
                break;
            }
        }
        assert!(
            s_dq.license_failed.is_some_and(|r| r.contains("WALL")),
            "expected wall-contact DQ, got {:?}",
            s_dq.license_failed
        );
    }

    #[test]
    fn slipstream_ramps_behind_lead_car_and_ai_leaves_alongside_space() {
        let rnw = Runway::fallback_from_bounds(opengt4_formats::math::Aabb {
            min: [-400.0, 0.0, -400.0],
            max: [400.0, 10.0, 400.0],
        });
        let specs = CarSpecs::default();
        let mut sess = RaceSession::new(
            "trk".into(),
            "Track".into(),
            rnw,
            RaceMode::ArcadeRace,
            AiDifficulty::Normal,
            2,
            vec![
                RaceEntry {
                    car_id: "p".into(),
                    display_name: "P".into(),
                    paint_index: 0,
                    gpu_slot: 0,
                    specs,
                    is_player: true,
                },
                RaceEntry {
                    car_id: "a".into(),
                    display_name: "A".into(),
                    paint_index: 0,
                    gpu_slot: 1,
                    specs,
                    is_player: false,
                },
            ],
            true,
            true,
            true,
            true,
        );
        sess.phase = RacePhase::Racing;
        let p0 = sess.racers[0].state.pos;
        let yaw = sess.racers[0].state.yaw;
        let fwd = [yaw.sin(), 0.0, yaw.cos()];
        sess.racers[0].state.vel = [fwd[0] * 45.0, 0.0, fwd[2] * 45.0];
        sess.racers[0].state.forward_speed = 45.0;
        sess.racers[0].state.speed_mps = 45.0;
        sess.racers[1].state.pos = [p0[0] + fwd[0] * 14.0, p0[1], p0[2] + fwd[2] * 14.0];
        sess.racers[1].state.yaw = yaw;
        sess.racers[1].state.vel = [fwd[0] * 45.0, 0.0, fwd[2] * 45.0];

        for _ in 0..20 {
            sess.update(1.0 / 60.0, DriveInput { throttle: 1.0, ..Default::default() });
        }
        assert!(
            sess.racers[0].state.slipstream_factor > 0.35,
            "expected slipstream tow behind lead car, got {}",
            sess.racers[0].state.slipstream_factor
        );
    }

    #[test]
    fn cone_field_counts_each_target_once_then_resets() {
        use opengt4_formats::runway::CourseMarker;
        let mut rw = Runway::fallback_from_bounds(opengt4_formats::math::Aabb {
            min: [-200.0, 0.0, -200.0],
            max: [200.0, 10.0, 200.0],
        });
        let start = rw.grid[0].pos;
        let far = rw.sample_ribbon_at(100.0).unwrap().center;
        rw.markers = vec![
            CourseMarker {
                kind: 0,
                pos: start,
            },
            CourseMarker { kind: 0, pos: far },
        ];
        let mut session = RaceSession::new(
            "arena".into(),
            String::new(),
            rw,
            RaceMode::LicenseTest,
            AiDifficulty::Normal,
            1,
            vec![RaceEntry {
                car_id: "car".into(),
                display_name: String::new(),
                paint_index: 0,
                gpu_slot: 0,
                specs: CarSpecs::default(),
                is_player: true,
            }],
            true,
            true,
            true,
            true,
        );
        session.set_license_config(LicenseConfig {
            test_code: "test".into(),
            target_times: [10.0, 12.0, 0.0],
            target_dist_m: 50.0,
            start_speed_kmh: 0,
            rule: LicenseRule::KnockDown { required: 2 },
            start_pose: None,
            start_v: None,
            use_course_cones: true,
        });
        for _ in 0..10 {
            session.update(1.0 / 60.0, DriveInput::default());
        }
        assert_eq!(session.slalom_cones.iter().filter(|c| c.knocked).count(), 1);
        assert_eq!(session.phase, RacePhase::Racing);
        session.racers[0].state.pos = far;
        assert!(
            session
                .update(1.0 / 60.0, DriveInput::default())
                .player_finished
        );
        assert!(session.license_failed.is_none());
        assert_eq!(session.license_cfg.as_ref().unwrap().medal(15.0), 3);
        session.restart(true);
        assert_eq!(session.slalom_cones.len(), 2);
        assert!(session.slalom_cones.iter().all(|c| !c.knocked));
    }

    #[test]
    fn gt4_license_braking_box_cone_slalom_and_pace_car_rules() {
        let rnw = Runway::fallback_from_bounds(opengt4_formats::math::Aabb {
            min: [-400.0, 0.0, -400.0],
            max: [400.0, 10.0, 400.0],
        });
        let specs = CarSpecs::default();
        let entry = |id: &str, pl: bool, slot: usize| RaceEntry {
            car_id: id.into(),
            display_name: id.into(),
            paint_index: 0,
            gpu_slot: slot,
            specs,
            is_player: pl,
        };

        // 1. Braking Zone: stopping inside [120, 156] passes; overshooting > 156 triggers DQ!
        let mut sb = RaceSession::new(
            "trk".into(),
            "Track".into(),
            rnw.clone(),
            RaceMode::LicenseTest,
            AiDifficulty::Normal,
            1,
            vec![entry("pl", true, 0)],
            true,
            true,
            true,
            true,
        );
        sb.set_license_config(LicenseConfig {
            test_code: "b0001".into(),
            target_times: [12.0, 13.5, 15.0],
            target_dist_m: 140.0,
            start_speed_kmh: 0,
            rule: LicenseRule::BrakingZone {
                stop_start_m: 120.0,
                stop_end_m: 156.0,
            },
            start_pose: None,
            start_v: None,
            use_course_cones: false,
        });
        assert!(!sb.braking_box_quads.is_empty());
        sb.racers[0].total_progress = 135.0;
        sb.racers[0].lap_time = 6.0;
        sb.racers[0].state.vel = [0.0; 3];
        let ev_ok = sb.update(1.0 / 60.0, DriveInput { brake: 1.0, ..Default::default() });
        assert!(ev_ok.player_finished && sb.license_failed.is_none(), "expected clean stop-box pass");

        sb.restart(true);
        sb.phase = RacePhase::Racing;
        sb.racers[0].total_progress = 160.0;
        sb.racers[0].lap_time = 6.0;
        let ev_ov = sb.update(1.0 / 60.0, DriveInput::default());
        assert!(
            ev_ov.player_finished && sb.license_failed.is_some_and(|r| r.contains("OVERSHOT")),
            "expected overshoot DQ, got {:?}",
            sb.license_failed
        );

        // 2. Cone Slalom: hitting a cone triggers instant DQ!
        let mut sc = RaceSession::new(
            "trk".into(),
            "Track".into(),
            rnw.clone(),
            RaceMode::LicenseTest,
            AiDifficulty::Normal,
            1,
            vec![entry("pl", true, 0)],
            true,
            true,
            true,
            true,
        );
        sc.set_license_config(LicenseConfig {
            test_code: "b0004".into(),
            target_times: [16.0, 17.5, 19.0],
            target_dist_m: 380.0,
            start_speed_kmh: 0,
            rule: LicenseRule::ConeSlalom,
            start_pose: None,
            start_v: None,
            use_course_cones: false,
        });
        assert!(sc.slalom_cones.len() >= 4);
        let cone0 = sc.slalom_cones[0].pos;
        sc.racers[0].state.pos = cone0;
        let ev_cone = sc.update(1.0 / 60.0, DriveInput::default());
        assert!(
            ev_cone.player_finished && sc.license_failed.is_some_and(|r| r.contains("CONE")),
            "expected cone hit DQ, got {:?}",
            sc.license_failed
        );

        // 3. Pace Car: passing the Pace Car triggers instant DQ!
        let mut sp = RaceSession::new(
            "trk".into(),
            "Track".into(),
            rnw,
            RaceMode::LicenseTest,
            AiDifficulty::Normal,
            1,
            vec![entry("pl", true, 0), entry("pace", false, 1)],
            true,
            true,
            true,
            true,
        );
        sp.set_license_config(LicenseConfig {
            test_code: "ib0008".into(),
            target_times: [40.0, 44.0, 48.0],
            target_dist_m: 900.0,
            start_speed_kmh: 0,
            rule: LicenseRule::PaceCar,
            start_pose: None,
            start_v: None,
            use_course_cones: false,
        });
        assert_eq!(sp.pace_car_idx, Some(1));
        let crossing = sp.guide_finish_time().unwrap();
        assert!(crossing > 35.0 && crossing < 40.0);
        let start = sp.racers[1].state.pos;
        let mut prev = sp.racers[1].clone();
        let guide = sp.guide_lap.as_ref().unwrap();
        for tick in 1..=2400 {
            let mut car = prev.clone();
            guide.advance(&sp.runway, &mut car, tick as f32 / 60., 1. / 60.);
            assert!(car.total_progress >= prev.total_progress);
            assert!(length(sub(car.state.pos, prev.state.pos)) < 1.5);
            assert!(car.state.speed_mps <= 78.01);
            prev = car;
        }
        assert!((prev.total_progress - 918.).abs() < 0.05);
        assert!(prev.state.speed_mps > 0.);
        sp.update(1. / 60., DriveInput::default());
        sp.restart(true);
        sp.update(1. / 60., DriveInput::default());
        assert_eq!(sp.racers[1].state.pos, start);
        assert_eq!(sp.guide_finish_time(), Some(crossing));
        sp.phase = RacePhase::Racing;
        sp.racers[0].total_progress = sp.racers[1].total_progress + 8.0;
        let ev_pass = sp.update(1.0 / 60.0, DriveInput::default());
        assert!(
            ev_pass.player_finished && sp.license_failed.is_some_and(|r| r.contains("PACE")),
            "expected pass-pace-car DQ, got {:?}",
            sp.license_failed
        );
        sp.restart(true);
        sp.phase = RacePhase::Racing;
        sp.racers[0].state.pos = sp.racers[1].state.pos;
        sp.racers[0].v_coord = sp.racers[1].v_coord;
        let hit = sp.update(1. / 60., DriveInput::default());
        assert!(hit.player_finished && hit.player_penalty);
        assert!(sp
            .license_failed
            .is_some_and(|reason| reason.contains("HIT PACE CAR")));
    }
}
