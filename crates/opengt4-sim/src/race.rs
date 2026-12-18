//! Race session state machine, AI drivers, lap/position tracking, smooth chase
//! cameras, car-to-car collision, and tire smoke/dust particles.

use opengt4_formats::math::{add, dot, length, scale_v3, sub, Mat4, Vec3, Vec4};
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
}

#[derive(Debug, Clone)]
pub struct SimParticle {
    pub pos: Vec3,
    pub vel: Vec3,
    pub size: f32,
    pub grow: f32,
    pub age: f32,
    pub life: f32,
    pub color: Vec4,
}

#[derive(Debug, Clone, Default)]
pub struct RaceEvents {
    pub countdown_tick: Option<u8>, // 3, 2, 1, 0 (GO)
    pub player_lap_completed: bool,
    pub player_finished: bool,
    pub player_shifted: bool,
    pub player_impact: f32,
}

#[derive(Debug, Clone)]
pub struct Racer {
    pub car_id: String,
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
    pub ai_skill: f32,
    pub ai_stuck_timer: f32,
}

pub struct RaceCamera {
    pub mode: RaceCameraMode,
    pub eye: Vec3,
    pub target: Vec3,
    pub fov_deg: f32,
    initialized: bool,
}

impl Default for RaceCamera {
    fn default() -> Self {
        Self {
            mode: RaceCameraMode::Chase,
            eye: [0.0, 2.0, -5.0],
            target: [0.0, 0.8, 4.0],
            fov_deg: 52.0,
            initialized: false,
        }
    }
}

impl RaceCamera {
    pub fn snap_to(&mut self, car: &CarState) {
        let (eye, target, fov) = self.desired(car);
        self.eye = eye;
        self.target = target;
        self.fov_deg = fov;
        self.initialized = true;
    }

    pub fn update(&mut self, dt: f32, car: &CarState) {
        if !self.initialized {
            self.snap_to(car);
            return;
        }
        let (d_eye, d_target, d_fov) = self.desired(car);
        let k_eye = match self.mode {
            RaceCameraMode::Hood | RaceCameraMode::Bumper => 1.0,
            RaceCameraMode::Chase | RaceCameraMode::ChaseFar => 1.0 - (-dt * 8.5).exp(),
        };
        let k_tgt = match self.mode {
            RaceCameraMode::Hood | RaceCameraMode::Bumper => 1.0,
            _ => 1.0 - (-dt * 12.0).exp(),
        };
        for i in 0..3 {
            self.eye[i] += (d_eye[i] - self.eye[i]) * k_eye;
            self.target[i] += (d_target[i] - self.target[i]) * k_tgt;
        }
        self.fov_deg += (d_fov - self.fov_deg) * (1.0 - (-dt * 5.0).exp());
    }

    fn desired(&self, car: &CarState) -> (Vec3, Vec3, f32) {
        let fwd = car.forward();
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
    pub mode: RaceMode,
    pub total_laps: u32,
    pub phase: RacePhase,
    pub countdown: f32,
    last_countdown_int: i32,
    pub banner_timer: f32,
    pub banner_text: String,
    pub racers: Vec<Racer>,
    pub player_idx: usize,
    pub camera: RaceCamera,
    pub particles: Vec<SimParticle>,
    pub rng: u32,
    pub race_clock: f32,
    pub runway: Runway,
}

impl RaceSession {
    pub fn new(
        course_id: String,
        runway: Runway,
        mode: RaceMode,
        total_laps: u32,
        entries: Vec<(String, usize, usize, CarSpecs, bool)>, // (car_id, paint, gpu_slot, specs, is_player)
        auto_tx: bool,
        skip_countdown: bool,
    ) -> Self {
        let mut racers = Vec::with_capacity(entries.len());
        let mut player_idx = 0usize;
        let grid_len = runway.grid.len().max(1);
        let track_len = runway.track_length.max(100.0);

        for (i, (car_id, paint, gpu_slot, specs, is_player)) in entries.into_iter().enumerate() {
            let slot = runway.grid[i % grid_len];
            let state = CarState::spawn(slot.pos, slot.yaw, auto_tx || !is_player);
            let v_coord = runway
                .project_onto_ribbon(slot.pos[0], slot.pos[2])
                .map_or(0.0, |p| p.1);
            // Cars spawn behind the start line; seed slightly negative progress in grid order.
            let initial_progress = -((i as f32) * 7.5 + 4.0);
            if is_player {
                player_idx = i;
            }
            let lane_pattern = [-3.2f32, 3.0, -1.5, 1.8, -0.4, 0.9];
            let skill = 0.80 + (i as f32) * 0.032;
            racers.push(Racer {
                car_id,
                is_player,
                paint_index: paint,
                gpu_slot,
                specs,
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
                ai_skill: skill.min(0.97),
                ai_stuck_timer: 0.0,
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
            mode,
            total_laps: total_laps.clamp(1, 20),
            phase,
            countdown,
            last_countdown_int: last_ci,
            banner_timer: 0.0,
            banner_text: String::new(),
            racers,
            player_idx,
            camera,
            particles: Vec::with_capacity(256),
            rng: 0x9E37_79B9,
            race_clock: 0.0,
            runway,
        }
    }

    pub fn player(&self) -> &Racer {
        &self.racers[self.player_idx]
    }

    pub fn reset_player(&mut self) {
        let p = &mut self.racers[self.player_idx];
        let v = p.v_coord;
        p.state.reset_to_ribbon(&self.runway, v);
        self.camera.snap_to(&p.state);
    }

    pub fn restart(&mut self, auto_tx: bool) {
        let grid_len = self.runway.grid.len().max(1);
        for (i, r) in self.racers.iter_mut().enumerate() {
            let slot = self.runway.grid[i % grid_len];
            r.state = CarState::spawn(slot.pos, slot.yaw, auto_tx || !r.is_player);
            r.v_coord = self
                .runway
                .project_onto_ribbon(slot.pos[0], slot.pos[2])
                .map_or(0.0, |p| p.1);
            r.total_progress = -((i as f32) * 7.5 + 4.0);
            r.lap = 1;
            r.lap_time = 0.0;
            r.best_lap = None;
            r.total_time = 0.0;
            r.finished = false;
            r.finish_time = 0.0;
            r.wrong_way = false;
            r.rank = i + 1;
            r.ai_stuck_timer = 0.0;
        }
        self.particles.clear();
        self.race_clock = 0.0;
        self.banner_timer = 0.0;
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

        // Snapshot positions for AI avoidance.
        let snapshot: Vec<(Vec3, f32)> = self.racers.iter().map(|r| (r.state.pos, r.v_coord)).collect();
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
                compute_ai_input(&self.racers[i], i, &snapshot, &self.runway)
            };

            let specs = self.racers[i].specs;
            self.racers[i]
                .state
                .step(dt, input, &self.runway, &specs, locked);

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
                    }
                } else {
                    self.racers[i].ai_stuck_timer = 0.0;
                }
            }

            // Progress & lap tracking via signed wrapped delta.
            if let Some((ri, new_v, _, _)) =
                self.runway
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
                let new_lap = 1 + (self.racers[i].total_progress / track_len).floor().max(0.0) as u32;
                if new_lap > self.racers[i].lap && self.racers[i].lap_time > 5.0 {
                    let lt = self.racers[i].lap_time;
                    self.racers[i].best_lap = Some(self.racers[i].best_lap.map_or(lt, |b| b.min(lt)));
                    self.racers[i].lap_time = 0.0;
                    self.racers[i].lap = new_lap;
                    if is_player {
                        events.player_lap_completed = true;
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

        // Car-to-car horizontal collision separation.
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
                    let pen = (min_dist - d) * 0.52;
                    self.racers[a].state.pos[0] -= nx * pen;
                    self.racers[a].state.pos[2] -= nz * pen;
                    self.racers[b].state.pos[0] += nx * pen;
                    self.racers[b].state.pos[2] += nz * pen;

                    let rvx = self.racers[b].state.vel[0] - self.racers[a].state.vel[0];
                    let rvz = self.racers[b].state.vel[2] - self.racers[a].state.vel[2];
                    let vn = rvx * nx + rvz * nz;
                    if vn < 0.0 {
                        let imp = -0.65 * vn;
                        self.racers[a].state.vel[0] -= nx * imp;
                        self.racers[a].state.vel[2] -= nz * imp;
                        self.racers[b].state.vel[0] += nx * imp;
                        self.racers[b].state.vel[2] += nz * imp;
                        if self.racers[a].is_player || self.racers[b].is_player {
                            events.player_impact = events.player_impact.max((imp / 14.0).clamp(0.1, 1.0));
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

        // Spawn & update tire smoke / dust particles.
        self.update_particles(dt);

        // Update player camera.
        let p_state = self.racers[self.player_idx].state;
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

    fn update_particles(&mut self, dt: f32) {
        for p in &mut self.particles {
            p.age += dt;
            p.pos = add(p.pos, scale_v3(p.vel, dt));
            p.size += p.grow * dt;
            p.vel[0] *= 0.96;
            p.vel[2] *= 0.96;
            p.color[3] = ((1.0 - p.age / p.life) * 0.42).max(0.0);
        }
        self.particles.retain(|p| p.age < p.life);

        for i in 0..self.racers.len() {
            let st = self.racers[i].state;
            let dust = st.surface == SurfaceKind::OffTrack && st.speed_mps > 5.0;
            let smoke = st.tire_slip > 0.30 && st.speed_mps > 4.0;
            if (dust || smoke) && self.particles.len() < 180 {
                let fwd = st.forward();
                let right = st.right();
                let col = if dust {
                    [0.64, 0.56, 0.42, 0.38]
                } else {
                    [0.88, 0.90, 0.94, 0.36]
                };
                for &side in &[-0.78f32, 0.78] {
                    if self.next_rand() > 0.45 {
                        continue;
                    }
                    let jx = (self.next_rand() - 0.5) * 0.25;
                    let jz = (self.next_rand() - 0.5) * 0.25;
                    let pos = [
                        st.pos[0] - fwd[0] * 1.35 + right[0] * side + jx,
                        st.pos[1] + 0.18,
                        st.pos[2] - fwd[2] * 1.35 + right[2] * side + jz,
                    ];
                    let vy = 0.9 + self.next_rand() * 0.8;
                    let life = 0.55 + self.next_rand() * 0.35;
                    self.particles.push(SimParticle {
                        pos,
                        vel: [-fwd[0] * 1.2 + jx * 2.0, vy, -fwd[2] * 1.2 + jz * 2.0],
                        size: 0.45,
                        grow: 1.6,
                        age: 0.0,
                        life,
                        color: col,
                    });
                }
            }
        }
    }
}

fn compute_ai_input(r: &Racer, my_idx: usize, snapshot: &[(Vec3, f32)], runway: &Runway) -> DriveInput {
    if runway.ribbon.len() < 2 {
        return DriveInput::default();
    }
    let st = r.state;
    let speed = st.speed_mps;
    let lookahead = (11.0 + speed * 0.52).clamp(11.0, 52.0);
    let Some(tgt_rp) = runway.sample_ribbon_at(r.v_coord + lookahead) else {
        return DriveInput::default();
    };

    // Dynamic lane shift if another car sits closely ahead.
    let mut lane = r.ai_lane.clamp(-tgt_rp.half_width * 0.48, tgt_rp.half_width * 0.48);
    let fwd = st.forward();
    let right = st.right();
    for (j, &(opos, _)) in snapshot.iter().enumerate() {
        if j == my_idx {
            continue;
        }
        let rel = sub(opos, st.pos);
        let d_fwd = dot(rel, fwd);
        if d_fwd > 2.0 && d_fwd < 18.0 {
            let d_lat = dot(rel, right);
            if d_lat.abs() < 2.8 {
                let push = if d_lat >= 0.0 { -2.8 } else { 2.8 };
                lane = (lane + push).clamp(-tgt_rp.half_width * 0.55, tgt_rp.half_width * 0.55);
            }
        }
    }

    let rp_right = [-tgt_rp.tangent[2], 0.0, tgt_rp.tangent[0]];
    let aim = add(tgt_rp.center, scale_v3(rp_right, lane));
    let to_aim = sub(aim, st.pos);
    let dist = length([to_aim[0], 0.0, to_aim[2]]).max(0.5);
    let dir = [to_aim[0] / dist, 0.0, to_aim[2] / dist];
    let sin_err = dot(dir, right);
    let cos_err = dot(dir, fwd);
    let steer_err = sin_err.atan2(cos_err);
    let steer = (steer_err * 2.1).clamp(-1.0, 1.0);

    // Scan upcoming curvature for realistic braking.
    let mut max_curv = 0.001f32;
    let scan_steps = [12.0f32, 26.0, 42.0, 62.0, 86.0];
    for &ds in &scan_steps {
        if let Some(rp) = runway.sample_ribbon_at(r.v_coord + ds) {
            max_curv = max_curv.max(rp.curvature);
        }
    }
    let a_lat_max = 9.8 * r.ai_skill;
    let v_corner = (a_lat_max / max_curv.max(0.0008)).sqrt();
    let v_target = (v_corner * r.ai_skill).clamp(14.0, 68.0 * r.ai_skill);

    let (throttle, brake) = if speed > v_target + 3.5 {
        (0.0, ((speed - v_target) / 14.0).clamp(0.25, 0.95))
    } else if speed > v_target {
        (0.25, 0.0)
    } else {
        (1.0, 0.0)
    };

    DriveInput {
        throttle,
        brake,
        steer,
        ..Default::default()
    }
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
