//! Four-wheel / bicycle sim-cade vehicle physics with Pacejka-inspired lateral
//! grip, 6-speed gearbox (AT/MT), suspension pitch/roll, `RNW4` ground surface
//! snapping, and guardrail collision resolution.

use opengt4_formats::math::{cross, dot, normalize, Aabb, Mat4, Vec3};
use opengt4_formats::mdls::WheelPlacement;
use opengt4_formats::runway::{Runway, SurfaceKind};

const MAX_SUBSTEP: f32 = 1.0 / 120.0;
const GRAVITY: f32 = 9.81;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Drivetrain {
    Ff,
    Fr,
    Awd,
}

impl Drivetrain {
    pub fn label(self) -> &'static str {
        match self {
            Self::Ff => "FF",
            Self::Fr => "FR",
            Self::Awd => "AWD",
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct CarSpecs {
    pub mass_kg: f32,
    pub peak_torque_nm: f32,
    pub peak_power_kw: f32,
    pub idle_rpm: f32,
    pub redline_rpm: f32,
    pub cylinders: u8,
    pub drivetrain: Drivetrain,
    pub gear_ratios: [f32; 6],
    pub final_drive: f32,
    pub reverse_ratio: f32,
    pub wheelbase: f32,
    pub half_track: f32,
    pub wheel_radius: f32,
    pub drag_area: f32,
    pub downforce: f32,
    pub max_brake_n: f32,
    pub grip_scale: f32,
}

impl Default for CarSpecs {
    fn default() -> Self {
        Self {
            mass_kg: 1320.0,
            peak_torque_nm: 340.0,
            peak_power_kw: 220.0,
            idle_rpm: 900.0,
            redline_rpm: 7600.0,
            cylinders: 6,
            drivetrain: Drivetrain::Fr,
            gear_ratios: [3.45, 2.24, 1.58, 1.20, 0.96, 0.78],
            final_drive: 3.95,
            reverse_ratio: 3.25,
            wheelbase: 2.55,
            half_track: 0.78,
            wheel_radius: 0.315,
            drag_area: 0.64,
            downforce: 0.55,
            max_brake_n: 19_500.0,
            grip_scale: 1.18,
        }
    }
}

impl CarSpecs {
    /// Derive balanced performance specs from real vehicle geometry plus a
    /// deterministic hash of `car_id` (until full `GTDB` Huffman decoding lands).
    pub fn derive(car_id: &str, bounds: Aabb, wheels: WheelPlacement) -> Self {
        let sz = bounds.size();
        let len = sz[2].clamp(3.0, 5.4);
        let wid = sz[0].clamp(1.4, 2.2);
        let wb = (wheels.rear_z - wheels.front_z).abs().clamp(2.1, 3.2);
        let wr = wheels.radius_rear.clamp(0.24, 0.39);

        let mut h: u32 = 2_166_136_261;
        for b in car_id.as_bytes() {
            h ^= *b as u32;
            h = h.wrapping_mul(16_777_619);
        }

        let mass_kg = (780.0 + (len * wid) * 68.0).clamp(860.0, 1820.0);
        let tier = (h % 4) as usize;
        let (power_kw, torque_nm, redline, cyl) = match tier {
            0 => (175.0, 265.0, 7400.0, 4u8),
            1 => (220.0, 340.0, 7600.0, 6u8),
            2 => (275.0, 420.0, 8100.0, 6u8),
            _ => (340.0, 490.0, 8400.0, 8u8),
        };
        let drivetrain = match (h >> 4) % 3 {
            0 => Drivetrain::Ff,
            1 => Drivetrain::Fr,
            _ => Drivetrain::Awd,
        };
        Self {
            mass_kg,
            peak_torque_nm: torque_nm,
            peak_power_kw: power_kw,
            idle_rpm: 900.0,
            redline_rpm: redline,
            cylinders: cyl,
            drivetrain,
            wheelbase: wb,
            half_track: wheels.half_track,
            wheel_radius: wr,
            max_brake_n: mass_kg * 15.2,
            grip_scale: match drivetrain {
                Drivetrain::Awd => 1.24,
                Drivetrain::Fr => 1.18,
                Drivetrain::Ff => 1.15,
            },
            ..Default::default()
        }
    }

    pub fn horsepower_ps(&self) -> u32 {
        (self.peak_power_kw * 1.3596).round() as u32
    }

    /// Torque curve (Nm) across the rev range.
    pub fn torque_at_rpm(&self, rpm: f32) -> f32 {
        let t = ((rpm - self.idle_rpm) / (self.redline_rpm - self.idle_rpm)).clamp(0.0, 1.05);
        if t > 1.0 {
            return self.peak_torque_nm * 0.12;
        }
        // Broad, muscular midrange curve peaking around 65% of redline.
        let low = 0.62 + 0.38 * (t / 0.55).min(1.0);
        let high = 1.0 - 0.18 * ((t - 0.68).max(0.0) / 0.32).powi(2);
        let raw = self.peak_torque_nm * low * high;
        // Cap by peak power.
        let omega = (rpm * std::f32::consts::TAU / 60.0).max(40.0);
        let p_cap = (self.peak_power_kw * 1000.0) / omega;
        raw.min(p_cap * 1.12)
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct DriveInput {
    pub throttle: f32,
    pub brake: f32,
    /// `-1.0` = steer left, `+1.0` = steer right.
    pub steer: f32,
    pub handbrake: bool,
    pub shift_up: bool,
    pub shift_down: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct CarState {
    pub pos: Vec3,
    pub vel: Vec3,
    /// Heading angle in radians (`forward = (sin(yaw), 0, cos(yaw))`).
    pub yaw: f32,
    pub yaw_rate: f32,
    pub ground_normal: Vec3,
    pub pitch_visual: f32,
    pub roll_visual: f32,
    /// Visual/physics front-wheel steer angle (`+` = steer right, radians).
    pub steer_angle: f32,
    pub wheel_spin: f32,
    pub rpm: f32,
    /// `-1` = Reverse, `1..=6` = forward gears.
    pub gear: i8,
    pub shift_timer: f32,
    pub auto_transmission: bool,
    pub speed_mps: f32,
    pub forward_speed: f32,
    pub tire_slip: f32,
    pub surface: SurfaceKind,
    pub on_ground: bool,
    pub braking: bool,
    pub throttle_applied: f32,
    pub last_impact: f32,
    pub shifted_this_step: bool,
    pub off_track_timer: f32,
}

impl CarState {
    pub fn spawn(pos: Vec3, yaw: f32, auto_tx: bool) -> Self {
        Self {
            pos,
            vel: [0.0; 3],
            yaw,
            yaw_rate: 0.0,
            ground_normal: [0.0, 1.0, 0.0],
            pitch_visual: 0.0,
            roll_visual: 0.0,
            steer_angle: 0.0,
            wheel_spin: 0.0,
            rpm: 1000.0,
            gear: 1,
            shift_timer: 0.0,
            auto_transmission: auto_tx,
            speed_mps: 0.0,
            forward_speed: 0.0,
            tire_slip: 0.0,
            surface: SurfaceKind::Asphalt,
            on_ground: true,
            braking: false,
            throttle_applied: 0.0,
            last_impact: 0.0,
            shifted_this_step: false,
            off_track_timer: 0.0,
        }
    }

    pub fn forward(&self) -> Vec3 {
        [self.yaw.sin(), 0.0, self.yaw.cos()]
    }

    pub fn right(&self) -> Vec3 {
        // Right-handed Y-up: cross(forward, up) = (-cos(yaw), 0, sin(yaw)).
        [-self.yaw.cos(), 0.0, self.yaw.sin()]
    }

    pub fn speed_kmh(&self) -> f32 {
        self.speed_mps * 3.6
    }

    pub fn gear_label(&self) -> &'static str {
        match self.gear {
            -1 => "R",
            1 => "1",
            2 => "2",
            3 => "3",
            4 => "4",
            5 => "5",
            6 => "6",
            _ => "N",
        }
    }

    pub fn reset_to_ribbon(&mut self, runway: &Runway, v_coord: f32) {
        if let Some(rp) = runway.sample_ribbon_at(v_coord) {
            let yaw = rp.tangent[0].atan2(rp.tangent[2]);
            let y = runway
                .sample_ground(rp.center[0], rp.center[2], rp.center[1] + 10.0)
                .map_or(rp.center[1], |h| h.y);
            self.pos = [rp.center[0], y, rp.center[2]];
            self.yaw = yaw;
            self.vel = [0.0; 3];
            self.yaw_rate = 0.0;
            self.gear = 1;
            self.rpm = 1200.0;
            self.steer_angle = 0.0;
            self.pitch_visual = 0.0;
            self.roll_visual = 0.0;
            self.tire_slip = 0.0;
        }
    }

    pub fn step(
        &mut self,
        dt: f32,
        mut input: DriveInput,
        runway: &Runway,
        specs: &CarSpecs,
        locked_on_grid: bool,
    ) {
        self.last_impact = 0.0;
        self.shifted_this_step = false;
        let clamped_dt = dt.clamp(0.0, 0.08);
        let steps = ((clamped_dt / MAX_SUBSTEP).ceil() as usize).clamp(1, 10);
        let h = clamped_dt / steps as f32;

        for s in 0..steps {
            let sub_in = if s == 0 {
                input
            } else {
                input.shift_up = false;
                input.shift_down = false;
                input
            };
            self.substep(h, sub_in, runway, specs, locked_on_grid);
        }
    }

    fn substep(
        &mut self,
        dt: f32,
        input: DriveInput,
        runway: &Runway,
        specs: &CarSpecs,
        locked_on_grid: bool,
    ) {
        let mut throttle = input.throttle.clamp(0.0, 1.0);
        let mut brake = input.brake.clamp(0.0, 1.0);
        let steer_cmd = input.steer.clamp(-1.0, 1.0);

        if locked_on_grid {
            // Allow revving engine on the starting grid during countdown!
            let target_rpm = specs.idle_rpm + throttle * (specs.redline_rpm * 0.72 - specs.idle_rpm);
            self.rpm += (target_rpm - self.rpm) * (dt * 8.0).min(1.0);
            self.throttle_applied = throttle;
            self.braking = brake > 0.1;
            self.vel = [0.0; 3];
            self.yaw_rate = 0.0;
            self.speed_mps = 0.0;
            self.forward_speed = 0.0;
            self.tire_slip = 0.0;
            return;
        }

        let fwd = self.forward();
        let right = self.right();
        let v_fwd = dot(self.vel, fwd);
        let v_lat = dot(self.vel, right);
        let speed = (v_fwd * v_fwd + v_lat * v_lat).sqrt();

        // Automatic gear shifting & seamless reverse toggle.
        if self.shift_timer > 0.0 {
            self.shift_timer = (self.shift_timer - dt).max(0.0);
        }
        if self.auto_transmission {
            if self.gear > 0 && v_fwd < 0.7 && brake > 0.25 && throttle < 0.1 {
                self.gear = -1;
            } else if self.gear == -1 && v_fwd > -0.7 && throttle > 0.2 {
                self.gear = 1;
            }
            if self.gear == -1 {
                // While reversing, brake pedal accelerates backward and throttle brakes.
                std::mem::swap(&mut throttle, &mut brake);
            }
        } else {
            if input.shift_up && self.gear < 6 && self.shift_timer <= 0.0 {
                self.gear = if self.gear == -1 { 1 } else { self.gear + 1 };
                self.shift_timer = 0.14;
                self.shifted_this_step = true;
            } else if input.shift_down && self.gear > -1 && self.shift_timer <= 0.0 {
                if self.gear == 1 && v_fwd < 4.0 {
                    self.gear = -1;
                } else if self.gear > 1 {
                    self.gear -= 1;
                }
                self.shift_timer = 0.14;
                self.shifted_this_step = true;
            }
        }

        // Compute engine RPM from wheel speed.
        let ratio = if self.gear == -1 {
            specs.reverse_ratio
        } else {
            specs.gear_ratios[(self.gear.clamp(1, 6) - 1) as usize]
        };
        let total_ratio = ratio * specs.final_drive;
        let wheel_rpm = (v_fwd.abs() / specs.wheel_radius) * (60.0 / std::f32::consts::TAU);
        let clutch_rpm = wheel_rpm * total_ratio;
        let target_rpm = clutch_rpm
            .max(specs.idle_rpm + throttle * 1650.0)
            .clamp(specs.idle_rpm, specs.redline_rpm * 1.02);
        self.rpm += (target_rpm - self.rpm) * (dt * 18.0).min(1.0);

        if self.auto_transmission && self.gear >= 1 && self.shift_timer <= 0.0 {
            if self.gear < 6 && self.rpm > specs.redline_rpm * 0.94 && throttle > 0.2 {
                self.gear += 1;
                self.shift_timer = 0.18;
                self.shifted_this_step = true;
            } else if self.gear > 1 && self.rpm < specs.redline_rpm * 0.44 && v_fwd > 2.0 {
                self.gear -= 1;
                self.shift_timer = 0.20;
                self.shifted_this_step = true;
            }
        }

        // Speed-sensitive steering (crisp at low speed, stable at 220+ km/h).
        let max_steer = (0.52 / (1.0 + speed * 0.042)).clamp(0.11, 0.52);
        let desired_steer = steer_cmd * max_steer;
        let steer_rate = if steer_cmd.abs() > 0.05 { 7.5 } else { 10.0 };
        self.steer_angle += (desired_steer - self.steer_angle) * (dt * steer_rate).min(1.0);

        // Surface grip & rolling resistance.
        let (surf_grip, surf_drag) = match self.surface {
            SurfaceKind::Asphalt => (1.0, 1.0),
            SurfaceKind::Curb => (0.90, 1.15),
            SurfaceKind::OffTrack => (0.64, 3.2),
        };
        let aero_down = 0.5 * 1.225 * specs.downforce * speed * speed;
        let normal_load = specs.mass_kg * GRAVITY + aero_down;
        let mu = specs.grip_scale * surf_grip;

        // Longitudinal force.
        let drive_cut = if self.shift_timer > 0.05 { 0.25 } else { 1.0 };
        let engine_torque = specs.torque_at_rpm(self.rpm) * throttle * drive_cut;
        let drive_dir = if self.gear == -1 { -1.0 } else { 1.0 };
        let max_drive_n = normal_load * mu * match specs.drivetrain {
            Drivetrain::Awd => 0.96,
            Drivetrain::Fr => 0.68,
            Drivetrain::Ff => 0.60,
        };
        let mut f_long = drive_dir * (engine_torque * total_ratio * 0.88 / specs.wheel_radius).min(max_drive_n);
        if self.gear == -1 && v_fwd < -18.0 {
            f_long = 0.0; // Cap reverse speed ~65 km/h.
        }

        // Engine braking when off throttle.
        if throttle < 0.05 && v_fwd.abs() > 0.5 {
            f_long -= v_fwd.signum() * (280.0 + self.rpm * 0.14);
        }

        // Brakes & handbrake (ABS-limited so steering stays responsive).
        let brake_force = (brake * specs.max_brake_n).min(normal_load * mu * 1.08);
        if brake > 0.02 {
            if v_fwd.abs() > 0.2 {
                f_long -= v_fwd.signum() * brake_force;
            } else if !self.auto_transmission || throttle < 0.05 {
                f_long = 0.0;
                self.vel[0] *= 0.6;
                self.vel[2] *= 0.6;
            }
        }
        if input.handbrake && v_fwd.abs() > 0.2 {
            f_long -= v_fwd.signum() * specs.max_brake_n * 0.35;
        }

        // Aerodynamic drag & rolling resistance + mild slope gravity.
        let f_aero = 0.5 * 1.225 * specs.drag_area * speed * speed;
        let f_roll = specs.mass_kg * 0.16 * surf_drag;
        if speed > 0.05 {
            f_long -= (v_fwd / speed) * (f_aero + f_roll);
        }
        let slope_g = -dot(self.ground_normal, fwd) * specs.mass_kg * GRAVITY * 0.65;
        f_long += slope_g;

        // Bicycle-model lateral tire forces (with dynamic weight transfer & mild drift stability).
        let lf = specs.wheelbase * 0.48;
        let lr = specs.wheelbase * 0.52;
        let load_f = normal_load * (0.52 + if brake > 0.2 { 0.08 } else { 0.0 } - throttle * 0.06);
        let load_r = (normal_load - load_f).max(normal_load * 0.3);

        let a_long = f_long / specs.mass_kg;
        let mut f_lat_total = 0.0f32;
        let mut torque_z = 0.0f32;
        let mut slip_amt = 0.0f32;

        if speed > 0.35 {
            let vx = v_fwd.abs().max(1.5) * if v_fwd >= 0.0 { 1.0 } else { -1.0 };
            // Positive yaw_rate turns LEFT (reducing right-axis lateral velocity at front).
            let vf_lat = v_lat - self.yaw_rate * lf;
            let vr_lat = v_lat + self.yaw_rate * lr;

            let alpha_f = (vf_lat / vx.abs()).atan() - self.steer_angle * vx.signum();
            let alpha_r = (vr_lat / vx.abs()).atan();

            let stiff_f = 9.5;
            let stiff_r = if input.handbrake { 3.2 } else { 10.8 };
            let rear_mu = if input.handbrake { mu * 0.48 } else { mu * 1.04 };

            let fy_f = -(alpha_f * stiff_f).tanh() * load_f * mu;
            let fy_r = -(alpha_r * stiff_r).tanh() * load_r * rear_mu;

            f_lat_total = fy_f + fy_r;
            // Torque around +Y (positive yaw_rate = CCW = turn LEFT):
            // front pushing RIGHT (+fy_f) turns car RIGHT (negative yaw_rate).
            torque_z = -fy_f * lf + fy_r * lr;

            // Gentle yaw damping for clean keyboard/stick feel.
            torque_z -= self.yaw_rate * specs.mass_kg * specs.wheelbase * 0.55;

            slip_amt = ((alpha_f.abs().max(alpha_r.abs()) - 0.14) / 0.45).clamp(0.0, 1.0);
        } else {
            self.yaw_rate *= 0.8;
        }

        // Integrate world velocity & yaw.
        let iz = specs.mass_kg * specs.wheelbase * specs.wheelbase * 0.30;
        let a_lat = f_lat_total / specs.mass_kg;
        self.vel[0] += (fwd[0] * a_long + right[0] * a_lat) * dt;
        self.vel[2] += (fwd[2] * a_long + right[2] * a_lat) * dt;
        self.yaw_rate = (self.yaw_rate + (torque_z / iz) * dt).clamp(-3.2, 3.2);
        self.yaw = (self.yaw + self.yaw_rate * dt).rem_euclid(std::f32::consts::TAU);

        // Gently bleed tiny creep when stationary.
        if throttle < 0.02 && speed < 0.3 && (brake > 0.1 || input.handbrake) {
            self.vel = [0.0; 3];
            self.yaw_rate = 0.0;
        }

        // Cap top speed realistically (~310 km/h) so physics never diverges.
        let cur_spd = (self.vel[0] * self.vel[0] + self.vel[2] * self.vel[2]).sqrt();
        if cur_spd > 88.0 {
            let s = 88.0 / cur_spd;
            self.vel[0] *= s;
            self.vel[2] *= s;
        }

        self.pos[0] += self.vel[0] * dt;
        self.pos[2] += self.vel[2] * dt;

        // Guardrail / wall collision resolution.
        if let Some((push, wn)) = runway.resolve_walls(self.pos[0], self.pos[2], self.pos[1], 1.08) {
            self.pos[0] += push[0];
            self.pos[2] += push[1];
            let vn = self.vel[0] * wn[0] + self.vel[2] * wn[1];
            if vn < 0.0 {
                let impact = (-vn / 18.0).clamp(0.0, 1.5);
                self.last_impact = self.last_impact.max(impact);
                self.vel[0] -= 1.32 * vn * wn[0];
                self.vel[2] -= 1.32 * vn * wn[1];
                // Scrub tangential scrape slightly.
                self.vel[0] *= 0.92;
                self.vel[2] *= 0.92;
                self.yaw_rate *= 0.45;
            }
        }

        // Safety tether inside corridor so cars can never escape a course missing a wall loop.
        if let Some((ri, _, lat, center)) = runway.project_onto_ribbon(self.pos[0], self.pos[2]) {
            let rp = runway.ribbon[ri];
            let max_lat = rp.half_width + 18.0;
            if lat.abs() > max_lat {
                let rx = -rp.tangent[2];
                let rz = rp.tangent[0];
                let clamped = lat.signum() * max_lat;
                self.pos[0] = center[0] + rx * clamped;
                self.pos[2] = center[2] + rz * clamped;
                self.vel[0] *= 0.72;
                self.vel[2] *= 0.72;
                self.last_impact = self.last_impact.max(0.25);
            }
        }

        // Ground height & surface query.
        if let Some(hit) = runway.sample_ground(self.pos[0], self.pos[2], self.pos[1]) {
            let diff = hit.y - self.pos[1];
            if diff >= -0.45 {
                self.pos[1] = hit.y;
                self.vel[1] = 0.0;
                self.on_ground = true;
            } else {
                self.vel[1] -= GRAVITY * dt;
                self.pos[1] = (self.pos[1] + self.vel[1] * dt).max(hit.y);
                self.on_ground = self.pos[1] <= hit.y + 0.02;
            }
            self.surface = hit.surface;
            let blend = (dt * 12.0).min(1.0);
            self.ground_normal = normalize([
                self.ground_normal[0] + (hit.normal[0] - self.ground_normal[0]) * blend,
                self.ground_normal[1] + (hit.normal[1] - self.ground_normal[1]) * blend,
                self.ground_normal[2] + (hit.normal[2] - self.ground_normal[2]) * blend,
            ]);
        }

        // Visual body pitch/roll & wheel spin.
        let target_pitch = (-a_long * 0.0042).clamp(-0.048, 0.042);
        let target_roll = (-a_lat * 0.0055).clamp(-0.068, 0.068);
        self.pitch_visual += (target_pitch - self.pitch_visual) * (dt * 9.0).min(1.0);
        self.roll_visual += (target_roll - self.roll_visual) * (dt * 9.0).min(1.0);
        self.wheel_spin = (self.wheel_spin - (v_fwd / specs.wheel_radius) * dt)
            .rem_euclid(std::f32::consts::TAU);

        let wheelspin = if throttle > 0.7 && self.gear == 1 && speed < 14.0 && specs.drivetrain != Drivetrain::Awd {
            0.35
        } else {
            0.0
        };
        self.speed_mps = (self.vel[0] * self.vel[0] + self.vel[2] * self.vel[2]).sqrt();
        self.forward_speed = dot(self.vel, self.forward());
        self.tire_slip = slip_amt.max(wheelspin).max(if input.handbrake && speed > 4.0 { 0.8 } else { 0.0 });
        self.braking = brake > 0.12 || input.handbrake;
        self.throttle_applied = throttle;
        if self.surface == SurfaceKind::OffTrack {
            self.off_track_timer += dt;
        } else {
            self.off_track_timer = 0.0;
        }
    }

    pub fn shadow_matrix(&self) -> Mat4 {
        let basis = aligned_basis(self.pos, self.yaw, self.ground_normal);
        basis
    }

    pub fn body_matrix(&self) -> Mat4 {
        let basis = aligned_basis(self.pos, self.yaw, self.ground_normal);
        basis
            .mul(Mat4::rotation_x(self.pitch_visual))
            .mul(Mat4::rotation_z(self.roll_visual))
    }
}

/// Build a model matrix whose local `-Z` faces `(sin(yaw), 0, cos(yaw))` and
/// local `+Y` aligns with `up_normal` (matching `CAR4` mesh convention).
fn aligned_basis(pos: Vec3, yaw: f32, up_normal: Vec3) -> Mat4 {
    let up = normalize(up_normal);
    let fwd_flat = [yaw.sin(), 0.0, yaw.cos()];
    let right = normalize(cross(fwd_flat, up));
    let fwd = normalize(cross(up, right));
    let back = [-fwd[0], -fwd[1], -fwd[2]];
    Mat4::from_cols(
        [right[0], right[1], right[2], 0.0],
        [up[0], up[1], up[2], 0.0],
        [back[0], back[1], back[2], 0.0],
        [pos[0], pos[1], pos[2], 1.0],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn car_accelerates_forward_and_stays_grounded() {
        let rw = Runway::fallback_from_bounds(Aabb {
            min: [-800.0, 0.0, -800.0],
            max: [800.0, 10.0, 800.0],
        });
        let slot = rw.grid[0];
        let mut car = CarState::spawn(slot.pos, slot.yaw, true);
        let specs = CarSpecs::default();
        for _ in 0..270 {
            car.step(
                1.0 / 60.0,
                DriveInput {
                    throttle: 1.0,
                    ..Default::default()
                },
                &rw,
                &specs,
                false,
            );
        }
        assert!(car.speed_kmh() > 95.0, "expected >95 km/h after 4.5s, got {}", car.speed_kmh());
        assert!(car.pos[0].is_finite() && car.pos[1].is_finite() && car.pos[2].is_finite());
        assert!(car.gear >= 2);
    }
}
