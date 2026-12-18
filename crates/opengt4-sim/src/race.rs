//! Race session state machine, AI drivers, lap/position tracking, smooth chase
//! cameras, car-to-car collision, slipstream drafting, and tire smoke/dust particles.

use std::collections::VecDeque;

use opengt4_formats::math::{add, dot, length, normalize, scale_v3, sub, Mat4, Vec3, Vec4};
use opengt4_formats::runway::{Runway, SurfaceKind};

use crate::physics::{CarSpecs, CarState, DriveInput};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RaceMode {
    ArcadeRace,
    TimeTrial,
    FreeRun,
}

impl RaceMode {
    pub fn next(self) -> Self {
        match self {
            Self::ArcadeRace => Self::TimeTrial,
            Self::TimeTrial => Self::FreeRun,
            Self::FreeRun => Self::ArcadeRace,
        }
    }
    pub fn prev(self) -> Self {
        match self {
            Self::ArcadeRace => Self::FreeRun,
            Self::TimeTrial => Self::ArcadeRace,
            Self::FreeRun => Self::TimeTrial,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::ArcadeRace => "ARCADE RACE (6 CARS)",
            Self::TimeTrial => "TIME TRIAL",
            Self::FreeRun => "FREE RUN",
        }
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

pub const MAX_SKID_MARKS: usize = 180;

#[derive(Debug, Clone, Copy)]
pub struct SkidMark {
    pub p: [Vec3; 4],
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
            was_look_back: false,
            initialized: false,
        }
    }
}

impl RaceCamera {
    pub fn add_shake(&mut self, amount: f32) {
        self.shake = (self.shake + amount.max(0.0)).min(1.0);
    }

    pub fn snap_to(&mut self, car: &CarState) {
        self.cam_fwd = car.forward();
        self.shake = 0.0;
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
        let raw_fwd = car.forward();
        if matches!(self.mode, RaceCameraMode::Chase | RaceCameraMode::ChaseFar) && !self.look_back
        {
            // Blend heading slightly toward travel velocity for subtle drift yaw-lag.
            let goal = if car.speed_mps > 6.0 && car.forward_speed > 2.0 {
                let vdir = normalize([car.vel[0], 0.0, car.vel[2]]);
                normalize([
                    raw_fwd[0] * 0.72 + vdir[0] * 0.28,
                    0.0,
                    raw_fwd[2] * 0.72 + vdir[2] * 0.28,
                ])
            } else {
                raw_fwd
            };
            let k_yaw = 1.0 - (-dt * 6.4).exp();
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
            RaceCameraMode::Chase | RaceCameraMode::ChaseFar => 1.0 - (-dt * 9.5).exp(),
        };
        let k_tgt = match self.mode {
            RaceCameraMode::Hood | RaceCameraMode::Bumper => 1.0,
            _ => 1.0 - (-dt * 13.0).exp(),
        };
        for i in 0..3 {
            self.eye[i] += (d_eye[i] - self.eye[i]) * k_eye;
            self.target[i] += (d_target[i] - self.target[i]) * k_tgt;
        }
        self.fov_deg += (d_fov - self.fov_deg) * (1.0 - (-dt * 5.0).exp());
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
        match self.mode {
            RaceCameraMode::Chase => {
                let dist = 5.6 + speed_k * 0.9;
                let eye = [
                    car.pos[0] - fwd[0] * dist,
                    car.pos[1] + 2.05 + speed_k * 0.2,
                    car.pos[2] - fwd[2] * dist,
                ];
                let tgt = [
                    car.pos[0] + fwd[0] * 6.5,
                    car.pos[1] + 1.05,
                    car.pos[2] + fwd[2] * 6.5,
                ];
                (eye, tgt, 52.0 + speed_k * 12.0)
            }
            RaceCameraMode::ChaseFar => {
                let dist = 7.4 + speed_k * 1.1;
                let eye = [
                    car.pos[0] - fwd[0] * dist,
                    car.pos[1] + 2.75 + speed_k * 0.25,
                    car.pos[2] - fwd[2] * dist,
                ];
                let tgt = [
                    car.pos[0] + fwd[0] * 7.5,
                    car.pos[1] + 1.1,
                    car.pos[2] + fwd[2] * 7.5,
                ];
                (eye, tgt, 54.0 + speed_k * 12.0)
            }
            RaceCameraMode::Hood => {
                let eye = [
                    car.pos[0] + fwd[0] * 0.55,
                    car.pos[1] + 1.28,
                    car.pos[2] + fwd[2] * 0.55,
                ];
                let tgt = add(eye, scale_v3(fwd, 25.0));
                (eye, tgt, 58.0 + speed_k * 10.0)
            }
            RaceCameraMode::Bumper => {
                let eye = [
                    car.pos[0] + fwd[0] * 2.15,
                    car.pos[1] + 0.68,
                    car.pos[2] + fwd[2] * 2.15,
                ];
                let tgt = add(eye, scale_v3(fwd, 30.0));
                (eye, tgt, 60.0 + speed_k * 12.0)
            }
        }
    }

    pub fn view_matrix(&self) -> Mat4 {
        if self.shake > 0.002 {
            let amp = if matches!(self.mode, RaceCameraMode::Hood | RaceCameraMode::Bumper) {
                self.shake * 0.032
            } else {
                self.shake * 0.075
            };
            let ox = (self.shake_time * 53.0).sin() * amp;
            let oy = (self.shake_time * 71.0).cos() * amp * 0.72;
            let oz = (self.shake_time * 37.0).sin() * amp * 0.5;
            let eye = [self.eye[0] + ox, self.eye[1] + oy, self.eye[2] + oz];
            let tgt = [self.target[0] + ox * 0.35, self.target[1] + oy * 0.35, self.target[2] + oz * 0.35];
            return Mat4::look_at(eye, tgt, [0.0, 1.0, 0.0]);
        }
        Mat4::look_at(self.eye, self.target, [0.0, 1.0, 0.0])
    }

    pub fn proj_matrix(&self, aspect: f32) -> Mat4 {
        self.proj_matrix_with_far(aspect, 950.0)
    }

    pub fn proj_matrix_with_far(&self, aspect: f32, far: f32) -> Mat4 {
        Mat4::perspective(self.fov_deg.to_radians(), aspect, 0.2, far.max(150.0))
    }
}

pub struct RaceSession {
    pub course_id: String,
    pub course_name: String,
    pub mode: RaceMode,
    pub difficulty: AiDifficulty,
    pub total_laps: u32,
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
        let total_n = entries.len().max(1);
        let mut racers = Vec::with_capacity(entries.len());
        let mut player_idx = 0usize;
        let grid_len = runway.grid.len().max(1);
        let track_len = runway.track_length.max(100.0);
        let (sk_min, sk_max) = difficulty.skill_range();

        for (i, entry) in entries.into_iter().enumerate() {
            let slot = runway.grid[i % grid_len];
            let mut state = CarState::spawn(slot.pos, slot.yaw, auto_tx || !entry.is_player);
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
                total_progress: initial_progress.clamp(-track_len * 0.2, 0.0),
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
            (RacePhase::Countdown, 3.2, 4)
        };

        Self {
            course_id,
            course_name,
            mode,
            difficulty,
            total_laps: total_laps.clamp(1, 20),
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
        }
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
            r.total_progress = -((i as f32) * 7.5 + 4.0);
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
        self.camera.look_back = false;
        if self.mode == RaceMode::FreeRun {
            self.phase = RacePhase::Racing;
            self.countdown = 0.0;
            self.last_countdown_int = 0;
        } else {
            self.phase = RacePhase::Countdown;
            self.countdown = 3.2;
            self.last_countdown_int = 4;
        }
        if let Some(p) = self.racers.get(self.player_idx) {
            self.camera.snap_to(&p.state);
        }
    }

    pub fn update(&mut self, dt: f32, player_input: DriveInput) -> RaceEvents {
        let mut events = RaceEvents::default();
        if self.phase == RacePhase::Paused {
            return events;
        }
        let dt = dt.clamp(0.0, 0.06);
        if self.banner_timer > 0.0 {
            self.banner_timer = (self.banner_timer - dt).max(0.0);
        }
        if self.lap_delta_timer > 0.0 {
            self.lap_delta_timer = (self.lap_delta_timer - dt).max(0.0);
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

        for i in 0..self.racers.len() {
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
                player_input
            } else {
                let (inp, next_offset) =
                    compute_ai_input(&self.racers[i], i, dt, &snapshot, &self.runway);
                self.racers[i].ai_lane_offset = next_offset;
                inp
            };

            let specs = self.racers[i].specs;
            self.racers[i]
                .state
                .step(dt, input, &self.runway, &specs, locked);

            // Mild slipstream draft bonus when closely trailing a car at highway+ speed.
            if !locked && input.throttle > 0.65 && self.racers[i].state.forward_speed > 26.0 {
                let pos = self.racers[i].state.pos;
                let fwd = self.racers[i].state.forward();
                let right = self.racers[i].state.right();
                let mut best_draft = 0.0f32;
                for (j, &(opos, _)) in snapshot.iter().enumerate() {
                    if j == i {
                        continue;
                    }
                    let rel = sub(opos, pos);
                    let d_fwd = dot(rel, fwd);
                    if d_fwd > 4.0 && d_fwd < 26.0 {
                        let d_lat = dot(rel, right).abs();
                        if d_lat < 2.2 {
                            let prox = 1.0 - (d_fwd - 4.0) / 22.0;
                            let align = 1.0 - d_lat / 2.2;
                            best_draft = best_draft.max(prox * align);
                        }
                    }
                }
                if best_draft > 0.0 {
                    let boost = best_draft * 0.85 * dt;
                    self.racers[i].state.vel[0] += fwd[0] * boost;
                    self.racers[i].state.vel[2] += fwd[2] * boost;
                }
            }

            if is_player {
                events.player_impact = self.racers[i].state.last_impact;
                events.player_shifted = self.racers[i].state.shifted_this_step;
            } else if !locked {
                if self.racers[i].state.speed_mps < 1.8 {
                    self.racers[i].ai_stuck_timer += dt;
                    if self.racers[i].ai_stuck_timer > 3.0 {
                        let v = (self.racers[i].v_coord + 5.0).rem_euclid(track_len);
                        self.racers[i].state.reset_to_ribbon(&self.runway, v);
                        self.racers[i].ai_stuck_timer = 0.0;
                        self.racers[i].ai_lane_offset = 0.0;
                        self.racers[i].prev_skid_rear = None;
                    }
                } else {
                    self.racers[i].ai_stuck_timer = 0.0;
                }
            }

            // Progress & lap tracking via signed wrapped delta.
            if let Some((ri, new_v, _, _)) = self
                .runway
                .project_onto_ribbon(self.racers[i].state.pos[0], self.racers[i].state.pos[2])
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
                if !locked {
                    self.racers[i].total_progress += dv;
                }
                let fwd = self.racers[i].state.forward();
                let tan = self.runway.ribbon[ri].tangent;
                self.racers[i].wrong_way =
                    !locked && self.racers[i].state.speed_mps > 3.5 && dot(fwd, tan) < -0.35;
            }

            if !locked && !self.racers[i].finished {
                self.racers[i].lap_time += dt;
                self.racers[i].total_time += dt;
                let new_lap =
                    1 + (self.racers[i].total_progress / track_len).floor().max(0.0) as u32;
                if new_lap > self.racers[i].lap && self.racers[i].lap_time > 5.0 {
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

        // Mass-weighted car-to-car horizontal collision separation & impulse.
        let n = self.racers.len();
        let min_dist = 2.15f32;
        for a in 0..n {
            for b in (a + 1)..n {
                let dx = self.racers[b].state.pos[0] - self.racers[a].state.pos[0];
                let dz = self.racers[b].state.pos[2] - self.racers[a].state.pos[2];
                let dy = (self.racers[b].state.pos[1] - self.racers[a].state.pos[1]).abs();
                if dy > 2.0 {
                    continue;
                }
                let d2 = dx * dx + dz * dz;
                if d2 < min_dist * min_dist && d2 > 1e-6 {
                    let d = d2.sqrt();
                    let nx = dx / d;
                    let nz = dz / d;
                    let inv_a = 1.0 / self.racers[a].specs.mass_kg.max(400.0);
                    let inv_b = 1.0 / self.racers[b].specs.mass_kg.max(400.0);
                    let inv_sum = inv_a + inv_b;
                    let wa = inv_a / inv_sum;
                    let wb = inv_b / inv_sum;

                    let pen = (min_dist - d) * 1.04;
                    self.racers[a].state.pos[0] -= nx * pen * wa;
                    self.racers[a].state.pos[2] -= nz * pen * wa;
                    self.racers[b].state.pos[0] += nx * pen * wb;
                    self.racers[b].state.pos[2] += nz * pen * wb;

                    let rvx = self.racers[b].state.vel[0] - self.racers[a].state.vel[0];
                    let rvz = self.racers[b].state.vel[2] - self.racers[a].state.vel[2];
                    let vn = rvx * nx + rvz * nz;
                    if vn < 0.0 {
                        let restitution = 0.28;
                        let j = -(1.0 + restitution) * vn / inv_sum;
                        self.racers[a].state.vel[0] -= nx * j * inv_a;
                        self.racers[a].state.vel[2] -= nz * j * inv_a;
                        self.racers[b].state.vel[0] += nx * j * inv_b;
                        self.racers[b].state.vel[2] += nz * j * inv_b;
                        if self.racers[a].is_player || self.racers[b].is_player {
                            events.player_impact =
                                events.player_impact.max((-vn / 14.0).clamp(0.1, 1.0));
                        }
                    }
                }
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
                SurfaceKind::OffTrack if p_state.speed_mps > 5.0 => {
                    self.camera
                        .add_shake((p_state.speed_mps / 45.0).min(1.0) * dt * 4.2);
                }
                _ => {}
            }
        }
        self.camera.update(dt, &p_state);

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
            p.pos = add(p.pos, scale_v3(p.vel, dt));
            p.size += p.grow * dt;
            let drag = (-dt * 2.4).exp();
            p.vel[0] *= drag;
            p.vel[2] *= drag;
            let t = (p.age / p.life.max(0.01)).clamp(0.0, 1.0);
            let fade_in = (t / 0.12).min(1.0);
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
            let rz = specs.wheelbase * 0.48;

            // Continuous fading rubber skidmarks behind rear tires on asphalt.
            let skid_now = !locked
                && st.on_ground
                && st.surface == SurfaceKind::Asphalt
                && st.speed_mps > 6.0
                && (st.tire_slip > 0.24 || (st.braking && st.speed_mps > 14.0 && !st.abs_enabled));
            if skid_now {
                let y = st.pos[1] + 0.024;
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
                        let hw = 0.135f32;
                        let peak_alpha =
                            (0.28 + (st.tire_slip - 0.24).max(0.14) * 0.55).clamp(0.28, 0.58);
                        for &(a, b) in &[(pl, cur_l), (pr, cur_r)] {
                            let seg = [b[0] - a[0], 0.0, b[2] - a[2]];
                            let sl = length(seg).max(1e-3);
                            let sx = -seg[2] / sl * hw;
                            let sz = seg[0] / sl * hw;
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
                                age: 0.0,
                                life: 12.0,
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

            let dust = st.surface == SurfaceKind::OffTrack && st.speed_mps > 5.0;
            let smoke = st.tire_slip > 0.28 && st.speed_mps > 4.0;
            if (dust || smoke) && self.particles.len() < 200 {
                let (rgb, peak_alpha, size0, grow, carry) = if dust {
                    ([0.64, 0.55, 0.40], 0.30, 0.34, 1.30, 0.30)
                } else {
                    let s_int = ((st.tire_slip - 0.25) / 0.65).clamp(0.35, 1.0);
                    ([0.88, 0.90, 0.94], 0.14 + s_int * 0.10, 0.28, 1.12, 0.40)
                };
                for &side in &[-ht, ht] {
                    if self.next_rand() > 0.78 {
                        continue;
                    }
                    let jx = (self.next_rand() - 0.5) * 0.20;
                    let jz = (self.next_rand() - 0.5) * 0.20;
                    let back = rz + 0.08 + self.next_rand() * 0.18;
                    let pos = [
                        st.pos[0] - fwd[0] * back + right[0] * side + jx,
                        st.pos[1] + 0.16,
                        st.pos[2] - fwd[2] * back + right[2] * side + jz,
                    ];
                    let vy = if dust {
                        0.72 + self.next_rand() * 0.60
                    } else {
                        0.50 + self.next_rand() * 0.42
                    };
                    let life = 0.60 + self.next_rand() * 0.35;
                    self.particles.push(SimParticle {
                        pos,
                        vel: [
                            st.vel[0] * carry + jx * 1.8,
                            vy,
                            st.vel[2] * carry + jz * 1.8,
                        ],
                        size: size0,
                        grow,
                        age: 0.0,
                        life,
                        peak_alpha,
                        color: [rgb[0], rgb[1], rgb[2], 0.0],
                    });
                }
            }
        }
    }
}

fn compute_ai_input(
    r: &Racer,
    my_idx: usize,
    dt: f32,
    snapshot: &[(Vec3, f32)],
    runway: &Runway,
) -> (DriveInput, f32) {
    if runway.ribbon.len() < 2 {
        return (DriveInput::default(), 0.0);
    }
    let st = r.state;
    let speed = st.speed_mps;

    // Dense kinematic hairpin braking scan across 6..198 m ahead matched to `physics.rs` grip.
    let grip = r.specs.grip_scale.clamp(1.0, 1.45);
    let a_lat_max = 6.8 * grip * (0.78 + 0.22 * r.ai_skill);
    let a_brake = (7.2 * grip * (0.80 + 0.20 * r.ai_skill)).clamp(6.0, 10.8);
    let mut v_target = 110.0 * r.ai_skill;
    let mut near_curv = 0.0f32;
    let scan_steps = [
        6.0f32, 12.0, 19.0, 27.0, 36.0, 46.0, 58.0, 72.0, 88.0, 106.0, 126.0, 148.0, 172.0, 198.0,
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
            if ds <= 36.0 {
                near_curv = near_curv.max(curv);
            }
            let v_corner = (a_lat_max / curv).sqrt();
            let brake_dist = (ds - 12.0).max(0.0);
            let v_allow = (v_corner * v_corner + 2.0 * a_brake * brake_dist).sqrt();
            v_target = v_target.min(v_allow);
        }
    }
    if st.surface == SurfaceKind::OffTrack {
        // Rejoin asphalt safely instead of blasting through gravel into outer barriers.
        v_target = v_target.min(18.0);
    }
    v_target = v_target.max(8.5);

    let lookahead = (8.5 + speed * 0.36).clamp(8.5, 42.0);
    let Some(tgt_rp) = runway.sample_ribbon_at(r.v_coord + lookahead) else {
        return (DriveInput::default(), r.ai_lane_offset);
    };

    // Clamp lateral lane to actual paved asphalt (never the wide gravel-trap `half_width`).
    let corner_tight = if near_curv > 0.015 { 0.68 } else { 1.0 };
    let lane_lim = ((tgt_rp.road_half_width - 1.45) * corner_tight).clamp(1.0, 4.8);
    let base_lane = if st.surface == SurfaceKind::OffTrack {
        0.0
    } else {
        r.ai_lane.clamp(-lane_lim * 0.72, lane_lim * 0.72)
    };
    let fwd = st.forward();
    let right = st.right();

    // Smooth overtaking: look for the closest slower/blocking car ahead and pick the clearer/wider side.
    let mut target_offset = 0.0f32;
    let mut closest_fwd = 26.0f32;
    let mut blocking_lat: Option<f32> = None;
    let mut left_blocked = false;
    let mut right_blocked = false;
    for (j, &(opos, _)) in snapshot.iter().enumerate() {
        if j == my_idx {
            continue;
        }
        let rel = sub(opos, st.pos);
        let d_fwd = dot(rel, fwd);
        let d_lat = dot(rel, right);
        if d_fwd > -1.5 && d_fwd < 20.0 {
            if d_lat < -1.4 && d_lat > -5.0 {
                left_blocked = true;
            } else if d_lat > 1.4 && d_lat < 5.0 {
                right_blocked = true;
            }
        }
        if d_fwd > 2.0 && d_fwd < closest_fwd && d_lat.abs() < 3.0 {
            closest_fwd = d_fwd;
            blocking_lat = Some(d_lat);
        }
    }
    if let Some(d_lat) = blocking_lat {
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
        target_offset = if go_left { -2.8 } else { 2.8 };
    }

    let rate = if target_offset != 0.0 { 2.4 } else { 1.1 };
    let next_offset = r.ai_lane_offset + (target_offset - r.ai_lane_offset) * (dt * rate).min(1.0);
    let lane = (base_lane + next_offset).clamp(-lane_lim, lane_lim);

    let rp_right = [-tgt_rp.tangent[2], 0.0, tgt_rp.tangent[0]];
    let aim = add(tgt_rp.center, scale_v3(rp_right, lane));
    let to_aim = sub(aim, st.pos);
    let dist = length([to_aim[0], 0.0, to_aim[2]]).max(0.5);
    let dir = [to_aim[0] / dist, 0.0, to_aim[2] / dist];
    let sin_err = dot(dir, right);
    let cos_err = dot(dir, fwd);
    let steer_err = sin_err.atan2(cos_err);
    // Note: in `physics.rs`, positive `steer` turns right (`yaw_rate < 0`), so `+yaw_rate` damps yaw.
    let damp = if speed > 12.0 { st.yaw_rate * 0.16 } else { 0.0 };
    let steer = (steer_err * 2.2 + damp).clamp(-1.0, 1.0);

    let (throttle, brake) = if speed > v_target + 1.5 {
        (0.0, ((speed - v_target) / 6.0).clamp(0.35, 1.0))
    } else if speed > v_target - 0.5 {
        (0.28, 0.0)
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
            age: 1.0,
            life: 10.0,
            peak_alpha: 0.5,
        };
        assert!((sk.alpha() - 0.5).abs() < 1e-4);
        sk.age = 10.0;
        assert_eq!(sk.alpha(), 0.0);
    }
}
