//! Four-corner sim-cade vehicle physics with Pacejka-inspired lateral grip,
//! load transfer with tire load sensitivity, 2..=7-speed gearbox (AT/MT),
//! toggleable ABS/TCS, suspension pitch/roll, banking gravity, `RNW4` ground
//! snapping, and guardrail collision resolution.

use opengt4_formats::math::{cross, dot, normalize, Aabb, Mat4, Vec3};
use opengt4_formats::mdls::WheelPlacement;
use opengt4_formats::runway::{Runway, SurfaceKind};
use opengt4_formats::specdb::CarSpecRecord;

const MAX_SUBSTEP: f32 = 1.0 / 120.0;
const GRAVITY: f32 = 9.81;
const KGM_TO_NM: f32 = 9.80665;
const PS_PER_KW: f32 = 1.35962;

pub const MAX_TORQUE_POINTS: usize = 25;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Drivetrain {
    Ff,
    Fr,
    Awd,
    Mr,
    Rr,
}

impl Drivetrain {
    pub fn label(self) -> &'static str {
        match self {
            Self::Ff => "FF",
            Self::Fr => "FR",
            Self::Awd => "AWD",
            Self::Mr => "MR",
            Self::Rr => "RR",
        }
    }

    pub fn from_code(code: u8) -> Self {
        match code {
            0 => Self::Fr,
            1 => Self::Ff,
            2 => Self::Awd,
            3 => Self::Mr,
            4 => Self::Rr,
            _ => Self::Fr,
        }
    }

    /// Static front-axle weight fraction.
    pub fn static_front_bias(self) -> f32 {
        match self {
            Self::Ff => 0.61,
            Self::Awd => 0.55,
            Self::Fr => 0.52,
            Self::Mr => 0.43,
            Self::Rr => 0.39,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TireCompound {
    Comfort,
    SportsHard,
    #[default]
    SportsMedium,
    SportsSoft,
    RacingHard,
    RacingMedium,
    RacingSoft,
    Dirt,
    Snow,
}

impl TireCompound {
    pub fn from_index(i: u8) -> Self {
        match i {
            0 => Self::Comfort,
            1 => Self::SportsHard,
            2 => Self::SportsMedium,
            3 => Self::SportsSoft,
            4 => Self::RacingHard,
            5 => Self::RacingMedium,
            6 => Self::RacingSoft,
            7 => Self::Dirt,
            8 => Self::Snow,
            _ => Self::SportsMedium,
        }
    }

    pub fn index(self) -> u8 {
        match self {
            Self::Comfort => 0,
            Self::SportsHard => 1,
            Self::SportsMedium => 2,
            Self::SportsSoft => 3,
            Self::RacingHard => 4,
            Self::RacingMedium => 5,
            Self::RacingSoft => 6,
            Self::Dirt => 7,
            Self::Snow => 8,
        }
    }

    pub fn label(self, zh: bool) -> &'static str {
        match (self, zh) {
            (Self::Comfort, false) => "COMFORT",
            (Self::Comfort, true) => "舒适胎",
            (Self::SportsHard, false) => "SPORTS H",
            (Self::SportsHard, true) => "运动硬胎",
            (Self::SportsMedium, false) => "SPORTS M",
            (Self::SportsMedium, true) => "运动中胎",
            (Self::SportsSoft, false) => "SPORTS S",
            (Self::SportsSoft, true) => "运动软胎",
            (Self::RacingHard, false) => "RACING H",
            (Self::RacingHard, true) => "赛用硬胎",
            (Self::RacingMedium, false) => "RACING M",
            (Self::RacingMedium, true) => "赛用中胎",
            (Self::RacingSoft, false) => "RACING S",
            (Self::RacingSoft, true) => "赛用软胎",
            (Self::Dirt, false) => "DIRT",
            (Self::Dirt, true) => "沙地胎",
            (Self::Snow, false) => "SNOW",
            (Self::Snow, true) => "雪地胎",
        }
    }

    pub fn grip_mul(self, surface: SurfaceKind) -> f32 {
        match surface {
            SurfaceKind::Dirt => match self {
                Self::Dirt => 1.32,
                Self::Snow => 1.05,
                Self::Comfort | Self::SportsHard => 0.96,
                _ => 0.78,
            },
            SurfaceKind::Snow => match self {
                Self::Snow => 1.48,
                Self::Dirt => 1.12,
                _ => 0.72,
            },
            SurfaceKind::Wet => match self {
                Self::RacingSoft => 0.92,
                Self::RacingMedium => 0.96,
                Self::RacingHard => 0.98,
                Self::SportsSoft => 1.06,
                Self::SportsMedium => 1.04,
                Self::SportsHard => 1.00,
                Self::Comfort => 0.94,
                Self::Dirt => 0.88,
                Self::Snow => 0.82,
            },
            _ => match self {
                Self::Comfort => 0.90,
                Self::SportsHard => 0.96,
                Self::SportsMedium => 1.00,
                Self::SportsSoft => 1.05,
                Self::RacingHard => 1.12,
                Self::RacingMedium => 1.18,
                Self::RacingSoft => 1.24,
                Self::Dirt => 0.82,
                Self::Snow => 0.74,
            },
        }
    }

    pub fn wear_rate(self) -> f32 {
        match self {
            Self::Comfort | Self::SportsHard => 0.55,
            Self::SportsMedium => 0.75,
            Self::SportsSoft | Self::Dirt | Self::Snow => 0.95,
            Self::RacingHard => 0.85,
            Self::RacingMedium => 1.25,
            Self::RacingSoft => 1.85,
        }
    }
}

/// Composable tuning & setup modifiers applied on top of factory [`CarSpecs`].
#[derive(Debug, Clone, Copy)]
pub struct TuningSetup {
    pub power_mul: f32,
    pub mass_mul: f32,
    pub brake_mul: f32,
    pub downforce_front: f32,
    pub downforce_rear: f32,
    pub final_drive_override: Option<f32>,
    pub spring_stiffness: f32,
    pub lsd_lock: f32,
    pub nos_boost_n: f32,
    pub tire_compound: TireCompound,
    pub muffler_stage: u8,
    pub is_turbo: bool,
    pub wear_fuel_enabled: bool,
}

impl Default for TuningSetup {
    fn default() -> Self {
        Self {
            power_mul: 1.0,
            mass_mul: 1.0,
            brake_mul: 1.0,
            downforce_front: 0.0,
            downforce_rear: 0.0,
            final_drive_override: None,
            spring_stiffness: 1.0,
            lsd_lock: 0.25,
            nos_boost_n: 0.0,
            tire_compound: TireCompound::SportsMedium,
            muffler_stage: 0,
            is_turbo: false,
            wear_fuel_enabled: false,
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
    pub rev_limit_rpm: f32,
    pub cylinders: u8,
    pub drivetrain: Drivetrain,
    pub gear_ratios: [f32; 7],
    pub gear_count: u8,
    pub final_drive: f32,
    pub reverse_ratio: f32,
    pub wheelbase: f32,
    pub half_track: f32,
    pub half_width: f32,
    pub half_length: f32,
    pub wheel_radius: f32,
    pub drag_area: f32,
    pub downforce: f32,
    pub downforce_front: f32,
    pub downforce_rear: f32,
    pub max_brake_n: f32,
    pub grip_scale: f32,
    pub spring_stiffness: f32,
    pub lsd_lock: f32,
    pub nos_boost_n: f32,
    pub tire_compound: TireCompound,
    pub wear_fuel_enabled: bool,
    /// Optional dyno curve `(rpm, torque_nm)` sorted ascending by RPM.
    pub torque_curve: [(f32, f32); MAX_TORQUE_POINTS],
    pub torque_curve_len: u8,
    /// True when populated from decoded `SpecDB` tables rather than geometry fallback.
    pub from_db: bool,
    /// True when vehicle has turbocharger or supercharger (stock or tuned).
    pub is_forced_induction: bool,
    /// True when vehicle uses a supercharger (linear belt-driven whine vs turbo spool lag).
    pub is_supercharged: bool,
    /// True when equipped with a racing straight-cut transmission or race-spec drivetrain.
    pub is_straight_cut: bool,
    /// Engine architecture for audio harmonics (`0=Inline, 1=V, 2=Boxer/Flat, 3=Rotary`).
    pub engine_layout: u8,
}

impl Default for CarSpecs {
    fn default() -> Self {
        Self {
            mass_kg: 1320.0,
            peak_torque_nm: 340.0,
            peak_power_kw: 220.0,
            idle_rpm: 900.0,
            redline_rpm: 7600.0,
            rev_limit_rpm: 8000.0,
            cylinders: 6,
            drivetrain: Drivetrain::Fr,
            gear_ratios: [3.45, 2.24, 1.58, 1.20, 0.96, 0.78, 0.66],
            gear_count: 6,
            final_drive: 3.95,
            reverse_ratio: 3.25,
            wheelbase: 2.55,
            half_track: 0.78,
            half_width: 0.90,
            half_length: 2.22,
            wheel_radius: 0.315,
            drag_area: 0.64,
            downforce: 0.55,
            downforce_front: 0.22,
            downforce_rear: 0.33,
            max_brake_n: 20_500.0,
            grip_scale: 1.29,
            spring_stiffness: 1.0,
            lsd_lock: 0.25,
            nos_boost_n: 0.0,
            tire_compound: TireCompound::SportsMedium,
            wear_fuel_enabled: false,
            torque_curve: [(0.0, 0.0); MAX_TORQUE_POINTS],
            torque_curve_len: 0,
            from_db: false,
            is_forced_induction: false,
            is_supercharged: false,
            is_straight_cut: false,
            engine_layout: 0,
        }
    }
}

impl CarSpecs {
    /// Derive balanced fallback specs from real vehicle geometry plus a
    /// deterministic hash of `car_id` when `SpecDB` is unavailable.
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
            rev_limit_rpm: redline + 400.0,
            cylinders: cyl,
            drivetrain,
            wheelbase: wb,
            half_track: wheels.half_track.clamp(0.55, 1.05),
            half_width: (wid * 0.5).clamp(0.68, 1.12),
            half_length: (len * 0.5).clamp(1.45, 2.75),
            wheel_radius: wr,
            max_brake_n: mass_kg * 14.8,
            grip_scale: match drivetrain {
                Drivetrain::Awd => 1.32,
                Drivetrain::Mr => 1.30,
                Drivetrain::Fr => 1.28,
                Drivetrain::Rr => 1.26,
                Drivetrain::Ff => 1.24,
            },
            from_db: false,
            ..Default::default()
        }
    }

    /// Build vehicle specs directly from a decoded `SpecDB` record combined with
    /// mesh geometry, with safe guards for missing/vintage database fields.
    pub fn with_tuning(&self, setup: &TuningSetup) -> Self {
        let mut s = *self;
        let pm = setup.power_mul.clamp(0.75, 2.8);
        s.peak_power_kw *= pm;
        s.peak_torque_nm *= pm;
        for pt in s.torque_curve.iter_mut().take(s.torque_curve_len as usize) {
            pt.1 *= pm;
        }
        s.mass_kg = (s.mass_kg * setup.mass_mul.clamp(0.72, 1.25)).max(360.0);
        s.max_brake_n *= setup.brake_mul.clamp(0.8, 1.65);
        s.downforce_front = (s.downforce_front + setup.downforce_front).clamp(0.0, 2.2);
        s.downforce_rear = (s.downforce_rear + setup.downforce_rear).clamp(0.0, 2.6);
        s.downforce = s.downforce_front + s.downforce_rear;
        s.drag_area += (setup.downforce_front + setup.downforce_rear) * 0.08;
        if let Some(fd) = setup.final_drive_override {
            s.final_drive = fd.clamp(2.2, 6.2);
        }
        s.spring_stiffness = setup.spring_stiffness.clamp(0.65, 1.85);
        s.lsd_lock = setup.lsd_lock.clamp(0.0, 1.0);
        s.nos_boost_n = setup.nos_boost_n.clamp(0.0, 6500.0);
        s.tire_compound = setup.tire_compound;
        s.wear_fuel_enabled = setup.wear_fuel_enabled;
        if setup.is_turbo {
            s.is_forced_induction = true;
            s.is_supercharged = false;
        }
        if setup.power_mul > 1.32 || s.peak_power_kw > 320.0 {
            s.is_straight_cut = true;
        }
        s
    }

    pub fn from_specdb(rec: &CarSpecRecord, bounds: Aabb, wheels: WheelPlacement) -> Self {
        let mut s = Self::derive(&rec.model_code, bounds, wheels);
        s.from_db = true;
        s.drivetrain = Drivetrain::from_code(rec.drivetrain_code);
        if rec.mass_kg > 0 {
            s.mass_kg = (rec.mass_kg as f32).clamp(380.0, 2900.0);
        }
        if rec.wheelbase_mm > 0 {
            s.wheelbase = (rec.wheelbase_mm as f32 * 0.001).clamp(1.6, 3.8);
        }
        if rec.length_mm > 0 {
            s.half_length = (rec.length_mm as f32 * 0.0005).clamp(1.45, 2.85);
        }
        s.cylinders = infer_cylinders(&rec.layout);
        s.engine_layout = infer_engine_layout(&rec.layout);

        // Copy dyno curve (sorted & deduplicated by RPM).
        let mut pts: Vec<(f32, f32)> = rec
            .torque_curve
            .iter()
            .filter(|&&(rpm, tq)| rpm > 0 && tq > 0)
            .map(|&(rpm, tq)| (rpm as f32, tq as f32 * 0.01 * KGM_TO_NM))
            .collect();
        pts.sort_by(|a, b| a.0.total_cmp(&b.0));
        pts.dedup_by(|a, b| (a.0 - b.0).abs() < 1.0);
        let n_pts = pts.len().min(MAX_TORQUE_POINTS);
        s.torque_curve = [(0.0, 0.0); MAX_TORQUE_POINTS];
        for (i, &(rpm, nm)) in pts.iter().take(n_pts).enumerate() {
            s.torque_curve[i] = (rpm, nm);
        }
        s.torque_curve_len = n_pts as u8;

        let curve_max_rpm = if n_pts > 0 { s.torque_curve[n_pts - 1].0 } else { 0.0 };
        let curve_max_nm = s.torque_curve[..n_pts]
            .iter()
            .map(|p| p.1)
            .fold(0.0f32, f32::max);
        let curve_max_kw = s.torque_curve[..n_pts]
            .iter()
            .map(|&(rpm, nm)| nm * (rpm * std::f32::consts::TAU / 60.0) / 1000.0)
            .fold(0.0f32, f32::max);

        s.redline_rpm = if rec.redline_rpm >= 1500 {
            (rec.redline_rpm as f32).clamp(2000.0, 20_000.0)
        } else if curve_max_rpm >= 2000.0 {
            (curve_max_rpm * 0.92).clamp(2000.0, 20_000.0)
        } else {
            7000.0
        };
        s.rev_limit_rpm = if rec.rev_limit_rpm > rec.redline_rpm && rec.rev_limit_rpm >= 2000 {
            (rec.rev_limit_rpm as f32).clamp(s.redline_rpm + 200.0, 21_000.0)
        } else {
            (s.redline_rpm + 450.0).max(curve_max_rpm)
        };
        s.idle_rpm = (s.redline_rpm * 0.12).clamp(500.0, 2500.0);

        s.peak_power_kw = if rec.peak_ps > 0 {
            (rec.peak_ps as f32 / PS_PER_KW).clamp(0.5, 1200.0)
        } else if curve_max_kw > 0.3 {
            curve_max_kw.clamp(0.5, 1200.0)
        } else {
            s.peak_power_kw
        };

        s.peak_torque_nm = if rec.peak_torque_kgm_x100 > 0 {
            (rec.peak_torque_kgm_x100 as f32 * 0.01 * KGM_TO_NM).clamp(15.0, 2200.0)
        } else if curve_max_nm > 10.0 {
            curve_max_nm.clamp(15.0, 2200.0)
        } else {
            // Fallback from peak power at ~72% redline for sparse vintage records.
            let omega = (s.redline_rpm * 0.72 * std::f32::consts::TAU / 60.0).max(60.0);
            ((s.peak_power_kw * 1000.0) / omega * 1.08).clamp(20.0, 2200.0)
        };

        // Gearbox ratios (2..=7 forward speeds).
        let raw_gc = rec.gear_count.clamp(0, 7) as usize;
        if raw_gc >= 2 && rec.gear_ratios_x1000[0] >= 300 && rec.gear_ratios_x1000[raw_gc - 1] >= 200 {
            s.gear_count = raw_gc as u8;
            for k in 0..7 {
                s.gear_ratios[k] = if k < raw_gc {
                    (rec.gear_ratios_x1000[k] as f32 / 1000.0).clamp(0.35, 8.0)
                } else {
                    s.gear_ratios[raw_gc - 1]
                };
            }
        }
        if rec.final_drive_x1000 >= 500 {
            s.final_drive = (rec.final_drive_x1000 as f32 / 1000.0).clamp(1.2, 8.5);
        }
        if rec.reverse_ratio_x1000 >= 500 {
            s.reverse_ratio = (rec.reverse_ratio_x1000 as f32 / 1000.0).clamp(1.0, 8.0);
        }

        // Scale tire grip, aero downforce, and drag modestly by power-to-weight tier.
        let pwr_ton = s.peak_power_kw / (s.mass_kg / 1000.0).max(0.4);
        let tier_t = ((pwr_ton - 80.0) / 380.0).clamp(0.0, 1.0);
        let base_grip = match s.drivetrain {
            Drivetrain::Awd => 1.32,
            Drivetrain::Mr => 1.30,
            Drivetrain::Fr => 1.28,
            Drivetrain::Rr => 1.26,
            Drivetrain::Ff => 1.24,
        };
        s.grip_scale = base_grip + tier_t * 0.28;
        s.downforce = 0.22 + tier_t * 1.65;
        let sz = bounds.size();
        let frontal = (sz[0].clamp(1.3, 2.2) * sz[1].clamp(0.95, 2.0) * 0.78).clamp(1.4, 3.4);
        let cd = (0.36 - tier_t * 0.06).clamp(0.28, 0.48);
        s.drag_area = (frontal * cd).clamp(0.48, 1.15);
        let asp_up = rec.aspiration.to_ascii_uppercase();
        s.is_supercharged = asp_up.contains("SC") || asp_up.contains("SUPER");
        s.is_forced_induction =
            s.is_supercharged || asp_up.contains("TURBO") || asp_up == "TB" || asp_up == "TT";
        s.is_straight_cut = s.peak_power_kw > 340.0 && s.mass_kg < 1260.0;
        s.max_brake_n = s.mass_kg * (13.4 + tier_t * 4.8);
        s
    }

    pub fn max_gear(&self) -> i8 {
        self.gear_count.clamp(2, 7) as i8
    }

    pub fn horsepower_ps(&self) -> u32 {
        (self.peak_power_kw * PS_PER_KW).round() as u32
    }

    pub fn power_to_weight_ps_per_ton(&self) -> f32 {
        (self.peak_power_kw * PS_PER_KW) / (self.mass_kg / 1000.0).max(0.4)
    }

    /// Torque curve (Nm) across the rev range (piecewise-linear dyno curve when available).
    pub fn torque_at_rpm(&self, rpm: f32) -> f32 {
        if rpm > self.rev_limit_rpm {
            return self.peak_torque_nm * 0.08;
        }
        let n = self.torque_curve_len as usize;
        if n >= 2 {
            let pts = &self.torque_curve[..n];
            if rpm <= pts[0].0 {
                let t = (rpm / pts[0].0.max(100.0)).clamp(0.35, 1.0);
                return pts[0].1 * (0.70 + 0.30 * t);
            }
            for w in pts.windows(2) {
                if rpm <= w[1].0 {
                    let span = (w[1].0 - w[0].0).max(1.0);
                    let f = ((rpm - w[0].0) / span).clamp(0.0, 1.0);
                    return w[0].1 + (w[1].1 - w[0].1) * f;
                }
            }
            let last = pts[n - 1];
            let tail_span = (self.rev_limit_rpm - last.0).max(250.0);
            let f = ((rpm - last.0) / tail_span).clamp(0.0, 1.0);
            return last.1 * (1.0 - 0.38 * f);
        }

        let t = ((rpm - self.idle_rpm) / (self.redline_rpm - self.idle_rpm).max(500.0)).clamp(0.0, 1.05);
        if t > 1.0 {
            return self.peak_torque_nm * 0.12;
        }
        let low = 0.62 + 0.38 * (t / 0.55).min(1.0);
        let high = 1.0 - 0.18 * ((t - 0.68).max(0.0) / 0.32).powi(2);
        let raw = self.peak_torque_nm * low * high;
        let omega = (rpm * std::f32::consts::TAU / 60.0).max(40.0);
        let p_cap = (self.peak_power_kw * 1000.0) / omega;
        raw.min(p_cap * 1.12)
    }
}

fn infer_cylinders(layout: &str) -> u8 {
    let trimmed = layout.trim();
    let digits: String = trimmed.chars().filter(|c| c.is_ascii_digit()).collect();
    let n = digits.parse::<u8>().unwrap_or(4);
    if trimmed.to_ascii_lowercase().starts_with("rot") {
        // Rotary engines have 3 combustion faces per rotor; scale for smooth synth harmonics.
        (n.saturating_mul(2)).clamp(4, 12)
    } else {
        n.clamp(2, 16)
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
    pub nos: bool,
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
    /// `-1` = Reverse, `1..=7` = forward gears.
    pub gear: i8,
    pub shift_timer: f32,
    /// Standstill brake-hold timer before automatic transmission engages Reverse.
    reverse_hold_timer: f32,
    pub auto_transmission: bool,
    pub abs_enabled: bool,
    pub tcs_enabled: bool,
    pub abs_active: bool,
    pub tcs_active: bool,
    prev_a_lat: f32,
    prev_throttle_raw: f32,
    pub speed_mps: f32,
    pub forward_speed: f32,
    pub tire_slip: f32,
    pub surface: SurfaceKind,
    pub on_ground: bool,
    pub braking: bool,
    pub brake_applied: f32,
    pub throttle_applied: f32,
    /// Inertia-lagged manifold boost pressure in bar (`-0.55..+1.35` on forced-induction cars).
    pub boost_bar: f32,
    pub last_impact: f32,
    pub shifted_this_step: bool,
    pub off_track_timer: f32,
    /// Per-corner tire remaining tread `[FL, FR, RL, RR]` in `0.0..=1.0`.
    pub tire_wear: [f32; 4],
    /// Per-corner tire core temperature (`°C`) `[FL, FR, RL, RR]`.
    pub tire_temp_c: [f32; 4],
    /// Remaining fuel fraction in `0.0..=1.0`.
    pub fuel: f32,
    /// Remaining NOS charge fraction in `0.0..=1.0`.
    pub nos_remaining: f32,
    pub nos_active: bool,
    /// Longitudinal & lateral acceleration in multiples of `g` (for HUD G-meter).
    pub g_long: f32,
    pub g_lat: f32,
    /// Countdown timer for exhaust backfire flame & pop after high-RPM lift/downshift.
    pub afterfire_timer: f32,
    /// Active speed-cap penalty seconds (wall hit / corner cut).
    pub penalty_timer: f32,
    /// Aerodynamic slipstream tow strength (`0.0..=1.0`), reducing drag by up to 28% and downforce by 12%.
    pub slipstream_factor: f32,
    /// Thermal brake rotor glow intensity (`0.0..=1.0`), heating under heavy braking and cooling with airflow.
    pub brake_heat: f32,
    /// Seconds spent pinned (throttle held in a forward gear while barely moving); drives the
    /// barrier-escape assist so no car can stay wedged against geometry.
    pub wedge_timer: f32,
    /// Seconds remaining of "recently touched a barrier or another car" (set on every contact);
    /// the escape assist only engages while this is positive, so slow launches on low-grip
    /// surfaces (snow, dirt) are never mistaken for a wedged car.
    pub wall_touch_timer: f32,
    /// Last ribbon `v` (meters) the race session projected this car onto; continuity hint for
    /// physics-side ribbon lookups on self-overlapping layouts.
    pub ribbon_v: f32,
    /// Seconds spent with no road triangle under the car (holes in the collision patchwork);
    /// past `0.5 s` the car is rescued back onto the nearest drivable ribbon point.
    pub void_timer: f32,
    /// 4-corner suspension compression estimate `[FL, FR, RL, RR]` (meters).
    pub susp_travel: [f32; 4],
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
            reverse_hold_timer: 0.0,
            auto_transmission: auto_tx,
            abs_enabled: true,
            tcs_enabled: true,
            abs_active: false,
            tcs_active: false,
            prev_a_lat: 0.0,
            prev_throttle_raw: 0.0,
            speed_mps: 0.0,
            forward_speed: 0.0,
            tire_slip: 0.0,
            surface: SurfaceKind::Asphalt,
            on_ground: true,
            braking: false,
            brake_applied: 0.0,
            throttle_applied: 0.0,
            boost_bar: -0.45,
            last_impact: 0.0,
            shifted_this_step: false,
            off_track_timer: 0.0,
            tire_wear: [1.0; 4],
            tire_temp_c: [52.0; 4],
            fuel: 1.0,
            nos_remaining: 1.0,
            nos_active: false,
            g_long: 0.0,
            g_lat: 0.0,
            afterfire_timer: 0.0,
            penalty_timer: 0.0,
            slipstream_factor: 0.0,
            brake_heat: 0.0,
            wedge_timer: 0.0,
            wall_touch_timer: 0.0,
            ribbon_v: f32::NAN,
            void_timer: 0.0,
            susp_travel: [0.0; 4],
        }
    }

    pub fn refuel_and_change_tires(&mut self) {
        self.apply_pit_service(true, 1.0);
    }

    /// Apply interactive pit-stop service: optional fresh tires + fuel top-up fraction (`0.0..=1.0`).
    pub fn apply_pit_service(&mut self, change_tires: bool, fuel_add: f32) {
        if change_tires {
            self.tire_wear = [1.0; 4];
            self.tire_temp_c = [68.0; 4];
        }
        if fuel_add > 0.0 {
            self.fuel = (self.fuel + fuel_add).clamp(self.fuel, 1.0);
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
            7 => "7",
            _ => "N",
        }
    }

    pub fn reset_to_ribbon(&mut self, runway: &Runway, v_coord: f32) {
        let pick = nearest_drivable_ribbon_point(runway, v_coord);
        if let Some((rp, y)) = pick {
            let yaw = rp.tangent[0].atan2(rp.tangent[2]);
            self.pos = [rp.center[0], y, rp.center[2]];
            self.yaw = yaw;
            self.vel = [0.0; 3];
            self.yaw_rate = 0.0;
            self.gear = 1;
            self.rpm = 1200.0;
            self.steer_angle = 0.0;
            self.pitch_visual = 0.0;
            self.roll_visual = 0.0;
            self.prev_a_lat = 0.0;
            self.tire_slip = 0.0;
            self.abs_active = false;
            self.tcs_active = false;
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
        let pos0 = self.pos;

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
        // Measure real displacement: a car pinned against a barrier can report a nonzero
        // `speed_mps` while the wall clamps its position every frame.
        let disp = ((self.pos[0] - pos0[0]).powi(2) + (self.pos[2] - pos0[2]).powi(2)).sqrt();
        let moved_speed = if clamped_dt > 1e-4 { disp / clamped_dt } else { self.speed_mps };
        let before_escape = self.pos;
        self.update_wedge_escape(clamped_dt, input, runway, locked_on_grid, moved_speed);
        if self.pos != before_escape {
            self.keep_supported_after_push(runway, before_escape);
        }
        if self.void_timer > 0.5 && runway.ribbon.len() >= 2 {
            let hint = self.ribbon_v;
            let v = runway
                .project_onto_ribbon_hint(self.pos[0], self.pos[1], self.pos[2], hint)
                .map_or(hint, |(_, v, _, _)| v);
            let keep = self.speed_mps.min(12.0);
            self.reset_to_ribbon(runway, v);
            let f = self.forward();
            self.vel = [f[0] * keep, 0.0, f[2] * keep];
            self.speed_mps = keep;
            self.forward_speed = keep;
            self.void_timer = 0.0;
        }
    }

    fn constrain_to_corridor(&mut self, runway: &Runway) {
        // Deck-aware safety tether inside corridor for open courses without guardrails (or extreme
        // out-of-bounds recovery on walled circuits; never fights normal RNW4 walls or runoffs).
        if let Some((ri, _, lat, center)) = runway.project_onto_ribbon(self.pos[0], self.pos[2]) {
            if (center[1] - self.pos[1]).abs() < 4.5 {
                let rp = runway.ribbon[ri];
                let pad = if runway.wall_segments.is_empty() {
                    18.0
                } else {
                    55.0
                };
                let max_lat = rp.half_width + pad;
                if lat.abs() > max_lat {
                    // A short practice ring can be far from the outer edge of the
                    // paved pad. Reconstructing an offset from a segment tangent
                    // can put the car beyond the wall on a tight bend. Pull along
                    // the actual projection vector, and require a supported landing.
                    let dx = center[0] - self.pos[0];
                    let dz = center[2] - self.pos[2];
                    let amount = ((lat.abs() - max_lat) / dx.hypot(dz).max(0.01)).min(1.0);
                    let x = self.pos[0] + dx * amount;
                    let z = self.pos[2] + dz * amount;
                    let supported = runway.road_tris.is_empty()
                        || runway
                            .sample_ground(x, z, self.pos[1])
                            .is_some_and(|h| (h.y - self.pos[1]).abs() < 2.0);
                    if supported
                        && runway
                            .resolve_walls_swept(self.pos[0], self.pos[2], x, z, self.pos[1], 0.25)
                            .is_none()
                    {
                        self.pos[0] = x;
                        self.pos[2] = z;
                        self.vel[0] *= 0.72;
                        self.vel[2] *= 0.72;
                        self.last_impact = self.last_impact.max(0.25);
                    }
                }
            }
        }
    }

    /// A positional unstick or car contact can occur after the last ground query.
    /// If the correction crosses the road edge, retain the last supported position.
    pub(crate) fn keep_supported_after_push(&mut self, runway: &Runway, previous: Vec3) {
        if !self.on_ground || runway.road_tris.is_empty() {
            return;
        }
        if runway
            .sample_ground(self.pos[0], self.pos[2], self.pos[1])
            .is_none()
            && runway
                .sample_ground(previous[0], previous[2], previous[1])
                .is_some()
        {
            self.pos = previous;
        }
    }

    /// If the center leaves a triangle at a mesh seam, prefer a small step
    /// towards the driving line. Using the nearby height alone leaves the
    /// center outside the road, so the next tick can keep driving into the gap.
    fn ground_contact(&mut self, runway: &Runway) -> Option<opengt4_formats::runway::GroundHit> {
        let [x, y, z] = self.pos;
        if let Some(hit) = runway.sample_ground(x, z, y) {
            return Some(hit);
        }
        if runway.road_tris.is_empty() {
            return None;
        }
        let to_center = runway
            .project_onto_ribbon_hint(x, y, z, self.ribbon_v)
            .map(|p| normalize([p.3[0] - x, 0.0, p.3[2] - z]))
            .unwrap_or([0.0; 3]);
        let offsets = [
            [to_center[0], to_center[2]],
            [1., 0.],
            [-1., 0.],
            [0., 1.],
            [0., -1.],
        ];
        for direction in offsets {
            let px = x + 0.28 * direction[0];
            let pz = z + 0.28 * direction[1];
            if let Some(hit) = runway.sample_ground(px, pz, y) {
                if (hit.y - y).abs() < 0.6
                    && runway.resolve_walls_swept(x, z, px, pz, y, 0.1).is_none()
                {
                    self.pos[0] = px;
                    self.pos[2] = pz;
                    return Some(hit);
                }
            }
        }
        None
    }

    /// Barrier-escape assist: a car holding throttle in a forward gear but pinned below
    /// `2.2 m/s` while in contact (nose/door against a guardrail, corner pocket, or kerb wall) first pivots toward
    /// the racing ribbon and gets nudged back toward the road center; if it is still pinned after
    /// `1.1 s` it is rolled back onto the ribbon centerline at walking pace.
    fn update_wedge_escape(
        &mut self,
        dt: f32,
        input: DriveInput,
        runway: &Runway,
        locked_on_grid: bool,
        moved_speed: f32,
    ) {
        let pushing = !locked_on_grid
            && input.throttle > 0.35
            && input.brake < 0.2
            && self.gear >= 1
            && self.on_ground
            && self.wall_touch_timer > 0.0;
        if pushing && self.speed_mps.min(moved_speed) < 2.2 {
            self.wedge_timer += dt;
        } else {
            self.wedge_timer = (self.wedge_timer - dt * 2.0).max(0.0);
            return;
        }
        if self.wedge_timer < 0.6 || runway.ribbon.len() < 2 {
            return;
        }
        let Some((ri, v, _lat, center)) =
            runway.project_onto_ribbon_hint(self.pos[0], self.pos[1], self.pos[2], self.ribbon_v)
        else {
            return;
        };
        if self.wedge_timer >= 1.1 {
            let tan = runway.ribbon[ri].tangent;
            self.reset_to_ribbon(runway, v + 1.5);
            self.vel = [tan[0] * 4.0, 0.0, tan[2] * 4.0];
            self.speed_mps = 4.0;
            self.forward_speed = 4.0;
            self.wedge_timer = 0.0;
            return;
        }
        // Soft stage: swing the nose toward the ribbon tangent and drift toward the center.
        let tan = runway.ribbon[ri].tangent;
        let want_yaw = tan[0].atan2(tan[2]);
        let mut dyaw = (want_yaw - self.yaw).rem_euclid(std::f32::consts::TAU);
        if dyaw > std::f32::consts::PI {
            dyaw -= std::f32::consts::TAU;
        }
        let turn = dyaw.clamp(-2.2 * dt, 2.2 * dt);
        self.yaw = (self.yaw + turn).rem_euclid(std::f32::consts::TAU);
        self.yaw_rate = turn / dt.max(1e-4);
        let to_c = [center[0] - self.pos[0], center[2] - self.pos[2]];
        let d = (to_c[0] * to_c[0] + to_c[1] * to_c[1]).sqrt();
        if d > 0.25 {
            let push = (1.6 * dt).min(d);
            self.pos[0] += to_c[0] / d * push;
            self.pos[2] += to_c[1] / d * push;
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
        self.abs_active = false;
        self.tcs_active = false;

        if locked_on_grid {
            let target_rpm = specs.idle_rpm + throttle * (specs.redline_rpm * 0.72 - specs.idle_rpm);
            self.rpm += (target_rpm - self.rpm) * (dt * 8.0).min(1.0);
            self.throttle_applied = throttle;
            self.braking = brake > 0.1;
            self.vel = [0.0; 3];
            self.yaw_rate = 0.0;
            self.prev_a_lat = 0.0;
            self.prev_throttle_raw = throttle;
            self.speed_mps = 0.0;
            self.forward_speed = 0.0;
            self.tire_slip = 0.0;
            return;
        }

        let max_g = specs.max_gear();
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
            // During a spin longitudinal velocity crosses zero even at racing
            // speed. Require a brief standstill brake hold before engaging Reverse
            // so braking cleanly to a stop never lurches backwards.
            if self.gear > 0 && speed < 0.85 && brake > 0.25 && throttle < 0.12 {
                self.reverse_hold_timer += dt;
                if self.reverse_hold_timer >= 0.20 {
                    self.gear = -1;
                    self.reverse_hold_timer = 0.0;
                }
            } else {
                self.reverse_hold_timer = 0.0;
            }
            if self.gear == -1 && speed < 1.2 && throttle > 0.2 {
                self.gear = 1;
                self.reverse_hold_timer = 0.0;
            }
            if self.gear == -1 {
                std::mem::swap(&mut throttle, &mut brake);
            }
        } else if input.shift_up && self.gear < max_g && self.shift_timer <= 0.0 {
            let high_rpm = self.rpm > specs.redline_rpm * 0.88 && specs.peak_power_kw > 170.0;
            self.gear = if self.gear == -1 { 1 } else { self.gear + 1 };
            self.shift_timer = 0.14;
            self.shifted_this_step = true;
            if high_rpm {
                self.afterfire_timer = self.afterfire_timer.max(0.15);
            }
        } else if input.shift_down && self.gear > -1 && self.shift_timer <= 0.0 {
            if self.gear == 1 && v_fwd < 4.0 {
                self.gear = -1;
            } else if self.gear > 1 {
                self.gear -= 1;
                if self.rpm > specs.redline_rpm * 0.62 {
                    self.afterfire_timer = self.afterfire_timer.max(0.16);
                }
            }
            self.shift_timer = 0.14;
            self.shifted_this_step = true;
        }

        // Compute engine RPM from wheel speed.
        let ratio = if self.gear == -1 {
            specs.reverse_ratio
        } else {
            specs.gear_ratios[(self.gear.clamp(1, max_g) - 1) as usize]
        };
        let total_ratio = ratio * specs.final_drive;
        let wheel_rpm = (v_fwd.abs() / specs.wheel_radius) * (60.0 / std::f32::consts::TAU);
        let clutch_rpm = wheel_rpm * total_ratio;
        let rev_cap = specs.rev_limit_rpm.max(specs.redline_rpm + 200.0);
        let target_rpm = clutch_rpm
            .max(specs.idle_rpm + throttle * (specs.redline_rpm * 0.22).clamp(600.0, 1800.0))
            .clamp(specs.idle_rpm, rev_cap * 1.01);
        self.rpm += (target_rpm - self.rpm) * (dt * 18.0).min(1.0);

        let street_shift_s = if specs.is_straight_cut || specs.peak_power_kw > 210.0 {
            0.16
        } else {
            0.26
        };
        if self.auto_transmission && self.gear >= 1 && self.shift_timer <= 0.0 {
            if self.gear < max_g && self.rpm > specs.redline_rpm * 0.97 && throttle > 0.2 {
                let high_pwr = specs.peak_power_kw > 170.0 && throttle > 0.75;
                self.gear += 1;
                self.shift_timer = street_shift_s;
                self.shifted_this_step = true;
                if high_pwr {
                    self.afterfire_timer = self.afterfire_timer.max(0.14);
                }
            } else if self.gear > 1 && v_fwd < 2.5 {
                // Emergency crash / sudden-stop AT recovery: immediately engage 1st gear
                // so the car never bogs down launching in 3rd/4th gear after a wall impact.
                self.gear = 1;
                self.shift_timer = 0.08;
                self.shifted_this_step = true;
            } else if self.gear > 1 && self.rpm < specs.redline_rpm * 0.44 {
                self.gear -= 1;
                self.rpm = (self.rpm + 950.0).min(rev_cap * 0.96);
                self.shift_timer = 0.20;
                self.shifted_this_step = true;
                if self.rpm > specs.redline_rpm * 0.64 {
                    self.afterfire_timer = 0.16;
                }
            }
        }
        // High-RPM sharp throttle-lift exhaust backfire pop.
        if (self.prev_throttle_raw - throttle) > 0.55
            && self.rpm > specs.redline_rpm * 0.72
            && speed > 14.0
        {
            self.afterfire_timer = self.afterfire_timer.max(0.16);
        }
        self.prev_throttle_raw = throttle;

        // Progressive speed-sensitive steering tuned for handheld analog sticks & D-pads,
        // with light counter-steer stabilization that preserves FF/FR/MR handling character.
        // GT4-calibrated speed-sensitive steering tuned to real PS2 DualShock 2 telemetry:
        // - Low-speed hairpins (65 km/h) retain ~1.5x more lock than 100 km/h
        // - Progressive exponential curve (50% stick -> ~30% front lock) eliminates center twitch
        // - Self-aligning counter-steer engages smoothly on stick release or past sporty slip (> 9.5 deg)
        //   so steady-state cornering yaw never collapses mid-turn.
        let max_steer = (0.58 / (1.0 + speed * 0.045)).clamp(0.085, 0.58);
        let sa = steer_cmd.abs();
        // Low-speed hairpins (< 36 km/h) stay crisp & nearly linear for tight lock; above 94 km/h
        // shifts smoothly to GT4's exponential center curve (50% stick -> ~30% lock, zero twitch).
        let hi_spd_t = ((speed - 10.0) / 16.0).clamp(0.0, 1.0);
        let lin_w = 0.68 - 0.40 * hi_spd_t;
        let exp_part = sa * sa * (1.0 - hi_spd_t + hi_spd_t * sa.sqrt());
        let steer_shaped = steer_cmd.signum() * (lin_w * sa + (1.0 - lin_w) * exp_part);
        let slip_assist = if speed > 8.0 && v_fwd > 5.0 {
            let beta = (v_lat / v_fwd.max(5.0)).atan();
            // Positive lateral velocity means motion to the right of the nose.
            // Steer right to align with travel and arrest excess slide gently.
            let assist = if steer_cmd.abs() < 0.08 {
                beta * 0.36
            } else {
                let dead = 0.145f32; // ~8.3 deg sporty cornering slip allowance
                if beta.abs() > dead {
                    beta.signum() * (beta.abs() - dead) * 0.60
                } else {
                    0.0
                }
            };
            assist.clamp(-0.20, 0.20)
        } else {
            0.0
        };
        let desired_steer = (steer_shaped * max_steer + slip_assist).clamp(-max_steer, max_steer);
        let steer_rate = if steer_cmd.abs() > 0.05 {
            (8.6 - 3.6 * hi_spd_t).clamp(4.4, 8.6)
        } else {
            11.5
        };
        self.steer_angle += (desired_steer - self.steer_angle) * (dt * steer_rate).min(1.0);

        // Surface grip & rolling resistance (AWD excels on loose Dirt/Snow rally surfaces).
        let (base_surf_grip, surf_drag) = match self.surface {
            SurfaceKind::Asphalt => (1.0, 1.0),
            SurfaceKind::Curb => (0.90, 1.15),
            SurfaceKind::Wet => (0.76, 1.18),
            SurfaceKind::Dirt => (0.72, 1.65),
            SurfaceKind::Snow => (0.56, 1.85),
            SurfaceKind::OffTrack => (0.62, 3.2),
        };
        let surf_grip = if matches!(self.surface, SurfaceKind::Dirt | SurfaceKind::Snow)
            && specs.drivetrain == Drivetrain::Awd
        {
            base_surf_grip * 1.10
        } else {
            base_surf_grip
        };
        let avg_wear = 0.25
            * (self.tire_wear[0] + self.tire_wear[1] + self.tire_wear[2] + self.tire_wear[3]);
        let avg_temp = 0.25
            * (self.tire_temp_c[0] + self.tire_temp_c[1] + self.tire_temp_c[2] + self.tire_temp_c[3]);
        let wear_mul = 0.72 + 0.28 * avg_wear.clamp(0.0, 1.0);
        let temp_mul = (1.0 - ((avg_temp - 82.0).abs() / 160.0).min(0.14)).clamp(0.86, 1.02);
        let comp_mul = specs.tire_compound.grip_mul(self.surface);
        let slip_f = self.slipstream_factor.clamp(0.0, 1.0);
        let aero_dirty_mul = 1.0 - 0.12 * slip_f;
        let aero_f = 0.5 * 1.225 * specs.downforce_front * speed * speed * aero_dirty_mul;
        let aero_r = 0.5 * 1.225 * specs.downforce_rear * speed * speed * aero_dirty_mul;
        let aero_down = aero_f + aero_r;
        let normal_load = specs.mass_kg * GRAVITY + aero_down;
        let mu = specs.grip_scale * surf_grip * comp_mul * wear_mul * temp_mul;

        // Longitudinal force with toggleable TCS, LSD lock bonus, NOS boost, fuel & penalty cap.
        if self.penalty_timer > 0.0 {
            self.penalty_timer = (self.penalty_timer - dt).max(0.0);
        }
        if self.afterfire_timer > 0.0 {
            self.afterfire_timer = (self.afterfire_timer - dt).max(0.0);
        }
        let fuel_limp = if specs.wear_fuel_enabled && self.fuel <= 0.001 { 0.35 } else { 1.0 };
        let pen_cut = if self.penalty_timer > 0.0 { 0.38 } else { 1.0 };
        let drive_cut = if self.shift_timer > 0.04 {
            let reengage = (1.0 - (self.shift_timer - 0.04) / 0.10).clamp(0.0, 1.0);
            (0.08 + 0.55 * reengage) * fuel_limp * pen_cut
        } else {
            fuel_limp * pen_cut
        };
        let engine_torque = specs.torque_at_rpm(self.rpm) * throttle * drive_cut;
        let drive_dir = if self.gear == -1 { -1.0 } else { 1.0 };
        let base_drive_frac = match specs.drivetrain {
            Drivetrain::Awd => 0.96,
            Drivetrain::Rr => 0.76,
            Drivetrain::Mr => 0.72,
            Drivetrain::Fr => 0.66,
            Drivetrain::Ff => 0.58,
        };
        let drive_frac = (base_drive_frac + (specs.lsd_lock - 0.25) * 0.14).clamp(0.45, 1.0);
        let max_drive_n = normal_load * mu * drive_frac;
        self.nos_active = input.nos
            && specs.nos_boost_n > 1.0
            && self.nos_remaining > 0.001
            && throttle > 0.5
            && self.gear >= 1
            && self.penalty_timer <= 0.0;
        let nos_n = if self.nos_active {
            self.nos_remaining = (self.nos_remaining - dt * 0.085).max(0.0);
            specs.nos_boost_n
        } else {
            0.0
        };
        let dt_eff = match specs.drivetrain {
            Drivetrain::Ff => 0.87,
            Drivetrain::Awd => 0.83,
            _ => 0.85,
        };
        let rot_inertia_scale = 1.0 / (1.0 + 0.00052 * total_ratio * total_ratio);
        let raw_drive_n =
            (engine_torque * total_ratio * dt_eff * rot_inertia_scale / specs.wheel_radius).max(0.0)
                + nos_n;
        let mut extra_slip = 0.0f32;
        let applied_drive = if raw_drive_n > max_drive_n * 0.98 && throttle > 0.25 {
            if self.tcs_enabled {
                self.tcs_active = true;
                max_drive_n * 0.96
            } else {
                let over = ((raw_drive_n / max_drive_n.max(1.0)) - 0.98).clamp(0.0, 1.0);
                extra_slip = extra_slip.max(0.35 + over * 0.55);
                max_drive_n * (0.90 - over * 0.14)
            }
        } else {
            raw_drive_n
        };
        let mut f_long = drive_dir * applied_drive;
        if self.gear == -1 && v_fwd < -18.0 {
            f_long = 0.0;
        }

        // Engine braking when off throttle.
        if throttle < 0.05 && v_fwd.abs() > 0.5 {
            f_long -= v_fwd.signum() * (240.0 + self.rpm * 0.13);
        }

        // Brakes with toggleable ABS + handbrake + mild thermal fade when super-hot (> 0.78).
        // Calibrated to GT4 stopping G (~0.98-1.08G road cars on Sports, ~1.35-1.6G race cars).
        let fade_mul = 1.0 - ((self.brake_heat - 0.78).max(0.0) * 0.42);
        let mut brake_lock_front = false;
        let max_brake_grip = normal_load * mu * 1.04;
        let raw_brake = brake * specs.max_brake_n * fade_mul;
        let base_brake_force = if raw_brake > max_brake_grip && speed > 2.5 && brake > 0.15 {
            if self.abs_enabled {
                self.abs_active = true;
                // Realistic ABS modulation: holds ~98.5% peak grip with subtle hydraulic pulse.
                let pulse = 0.980 + 0.015 * (self.wheel_spin * 14.0).sin();
                max_brake_grip * pulse
            } else {
                brake_lock_front = true;
                extra_slip = extra_slip.max(0.75);
                max_brake_grip * 0.82
            }
        } else {
            raw_brake.min(max_brake_grip)
        };
        let low_spd_taper = if v_fwd.abs() < 4.0 {
            0.52 + 0.48 * (v_fwd.abs() / 4.0)
        } else {
            1.0
        };
        let brake_force = base_brake_force * low_spd_taper;
        if brake > 0.02 {
            if v_fwd.abs() > 0.15 {
                // Clamp stopping force so a single substep never reverses direction abruptly.
                let max_stop_n = (v_fwd.abs() * specs.mass_kg / dt.max(1e-4)).max(0.0);
                f_long -= v_fwd.signum() * brake_force.min(max_stop_n);
            } else if !self.auto_transmission || throttle < 0.05 {
                f_long = 0.0;
                // Smooth static brake hold without glue-snapping sideways slides.
                if speed < 0.8 {
                    let damp = (1.0 - dt * 14.0).max(0.0);
                    self.vel[0] *= damp;
                    self.vel[2] *= damp;
                }
            }
        }
        if input.handbrake && v_fwd.abs() > 0.2 {
            f_long -= v_fwd.signum() * specs.max_brake_n * 0.35;
        }
        // Thermal brake rotor heating & airflow cooling for persistent glowing front/rear discs.
        let heat_in = if brake > 0.15 && speed > 10.0 {
            brake * (speed / 34.0).clamp(0.15, 2.2) * 0.92 * dt
        } else {
            0.0
        };
        let heat_cool = (0.14 + speed * 0.0065) * self.brake_heat * dt;
        self.brake_heat = (self.brake_heat + heat_in - heat_cool).clamp(0.0, 1.0);

        // Aerodynamic drag (with v^2 slipstream tow reduction) & rolling resistance + slope gravity.
        let aero_drag_mul = 1.0 - 0.28 * slip_f;
        let f_aero = 0.5 * 1.225 * specs.drag_area * speed * speed * aero_drag_mul;
        let f_roll = specs.mass_kg * 0.15 * surf_drag;
        if speed > 0.05 {
            f_long -= (v_fwd / speed) * (f_aero + f_roll);
        }
        let slope_g = -dot(self.ground_normal, fwd) * specs.mass_kg * GRAVITY * 0.75;
        f_long += slope_g;

        // 4-corner dynamic load transfer with tire load sensitivity.
        // Effective longitudinal mass includes ~70 kg driver + fluids during acceleration.
        let accel_mass = specs.mass_kg + if f_long > 0.0 { 55.0 } else { 0.0 };
        let a_long = f_long / accel_mass;
        let static_f = specs.drivetrain.static_front_bias();
        let cg_h = 0.44f32;
        let long_shift = (-a_long * specs.mass_kg * cg_h / specs.wheelbase.max(1.2))
            .clamp(-normal_load * 0.145, normal_load * 0.145);
        let load_f = (specs.mass_kg * GRAVITY * static_f + aero_f + long_shift)
            .clamp(normal_load * 0.30, normal_load * 0.66);
        let load_r = (normal_load - load_f).max(normal_load * 0.34);

        let track = (specs.half_track * 2.0).max(1.0);
        let lat_shift_total = (self.prev_a_lat * specs.mass_kg * cg_h / track)
            .clamp(-normal_load * 0.32, normal_load * 0.32);
        let lat_f = lat_shift_total * 0.54;
        let lat_r = lat_shift_total * 0.46;
        let ref_fz = (specs.mass_kg * GRAVITY * 0.25).max(800.0);
        let eff_fz = |fz: f32| -> f32 {
            let c = fz.max(60.0);
            c * (c / ref_fz).powf(-0.08)
        };
        let eff_front = eff_fz(load_f * 0.5 - lat_f) + eff_fz(load_f * 0.5 + lat_f);
        let eff_rear = eff_fz(load_r * 0.5 - lat_r) + eff_fz(load_r * 0.5 + lat_r);

        let lf = specs.wheelbase * (1.0 - static_f);
        let lr = specs.wheelbase * static_f;

        let mut f_lat_total = 0.0f32;
        let mut torque_z = 0.0f32;
        let mut slip_amt = 0.0f32;

        if speed > 0.15 {
            let vx = v_fwd.abs().max(1.5) * if v_fwd >= 0.0 { 1.0 } else { -1.0 };
            let vf_lat = v_lat - self.yaw_rate * lf;
            let vr_lat = v_lat + self.yaw_rate * lr;

            let alpha_f = (vf_lat / vx.abs()).atan() - self.steer_angle * vx.signum();
            let alpha_r = (vr_lat / vx.abs()).atan();

            let lock_mul = if brake_lock_front { 0.55 } else { 1.0 };
            let (base_stiff_f, base_stiff_r) = match self.surface {
                SurfaceKind::Dirt => (5.4, 5.0),
                SurfaceKind::Snow => (4.3, 4.0),
                SurfaceKind::Wet => (6.8, 7.2),
                _ => (8.2, 8.6),
            };
            let stiff_f = base_stiff_f * lock_mul;
            let stiff_r = if input.handbrake { 3.2 } else { base_stiff_r };
            let rear_spin_mul = if !self.tcs_enabled
                && extra_slip > 0.3
                && matches!(specs.drivetrain, Drivetrain::Fr | Drivetrain::Mr | Drivetrain::Rr)
            {
                0.78
            } else {
                1.0
            };
            let drivetrain_rear_bias = match specs.drivetrain {
                Drivetrain::Ff => 1.09,
                Drivetrain::Awd => 1.05,
                Drivetrain::Fr => 1.02,
                Drivetrain::Rr => 1.02,
                Drivetrain::Mr => 1.01,
            };
            let front_mu = mu * lock_mul;
            let rear_mu = if input.handbrake {
                mu * 0.48
            } else {
                mu * drivetrain_rear_bias * rear_spin_mul
            };

            // Combined longitudinal + lateral Friction Circle with realistic EBD/ABS brake bias
            // (~78% front / ~22% rear): trail-braking rotates the nose crisply (~5..10 deg slip)
            // without overloading the unloaded rear axle into uncontrollable spin-outs.
            let (drv_f_share, drv_r_share) = match specs.drivetrain {
                Drivetrain::Ff => (1.0f32, 0.0f32),
                Drivetrain::Awd => (0.36, 0.64),
                Drivetrain::Fr | Drivetrain::Mr | Drivetrain::Rr => (0.0, 1.0),
            };
            let brk_n = if brake > 0.02 { brake_force } else { 0.0 };
            let fx_front = (applied_drive * drv_f_share - brk_n * 0.78).abs();
            let rear_brk_frac = if self.abs_enabled { 0.16 } else { 0.28 };
            let fx_rear = (applied_drive * drv_r_share
                - brk_n * rear_brk_frac
                - if input.handbrake { specs.max_brake_n * 0.42 } else { 0.0 })
            .abs();
            let fc_blend = ((speed - 5.0) / 9.0).clamp(0.0, 1.0);
            let fc_f = 1.0 - fc_blend * (1.0 - friction_circle_factor(fx_front, eff_front * front_mu, 0.64));
            let fc_r = 1.0 - fc_blend * (1.0 - friction_circle_factor(fx_rear, eff_rear * rear_mu, 0.34));

            let fy_f = -(alpha_f * stiff_f).tanh() * eff_front * front_mu * fc_f;
            let fy_r = -(alpha_r * stiff_r).tanh() * eff_rear * rear_mu * fc_r;

            f_lat_total = fy_f + fy_r;
            torque_z = -fy_f * lf + fy_r * lr;
            let yaw_damp = 0.46 + (speed * 0.010).min(0.36);
            torque_z -= self.yaw_rate * specs.mass_kg * specs.wheelbase * yaw_damp;

            slip_amt = ((alpha_f.abs().max(alpha_r.abs()) - 0.14) / 0.45).clamp(0.0, 1.0);
        } else {
            self.yaw_rate *= 0.8;
        }

        // Lateral banking gravity (helps hold line on banked corners).
        let bank_g = -dot(self.ground_normal, right) * specs.mass_kg * GRAVITY * 0.85;
        let a_lat = (f_lat_total + bank_g) / specs.mass_kg;
        self.prev_a_lat += (a_lat - self.prev_a_lat) * (dt * 14.0).min(1.0);

        // Integrate world velocity & yaw.
        let iz = specs.mass_kg * specs.wheelbase * specs.wheelbase * 0.30;
        self.vel[0] += (fwd[0] * a_long + right[0] * a_lat) * dt;
        self.vel[2] += (fwd[2] * a_long + right[2] * a_lat) * dt;
        self.yaw_rate = (self.yaw_rate + (torque_z / iz) * dt).clamp(-3.2, 3.2);
        self.yaw = (self.yaw + self.yaw_rate * dt).rem_euclid(std::f32::consts::TAU);

        if throttle < 0.02 && speed < 0.3 && (brake > 0.1 || input.handbrake) {
            self.vel = [0.0; 3];
            self.yaw_rate = 0.0;
        }

        // Power-scaled sanity top-speed cap (drag & gearing govern normal top speed).
        let v_cap = (56.0 + specs.peak_power_kw.sqrt() * 2.6).clamp(62.0, 122.0);
        let cur_spd = (self.vel[0] * self.vel[0] + self.vel[2] * self.vel[2]).sqrt();
        if cur_spd > v_cap {
            let s = v_cap / cur_spd;
            self.vel[0] *= s;
            self.vel[2] *= s;
        }

        let prev_pos = self.pos;
        let prev_fwd = fwd;
        self.pos[0] += self.vel[0] * dt;
        self.pos[2] += self.vel[2] * dt;

        // 3-sphere oriented body-vs-wall swept collision (center + front bumper + rear bumper):
        // eliminates nose/tail clipping through guardrails, prevents high-speed tunneling, and
        // naturally deflects oblique/head-on impacts parallel to the wall so cars never wedge.
        self.wall_touch_timer = (self.wall_touch_timer - dt).max(0.0);
        if let Some((wn, front_hit)) = self.resolve_body_walls(runway, specs, prev_pos, prev_fwd) {
            self.wall_touch_timer = 0.6;
            let vn = self.vel[0] * wn[0] + self.vel[2] * wn[1];
            let cur_fwd = self.forward();
            let cur_right = self.right();
            let fwd_into_wall = cur_fwd[0] * wn[0] + cur_fwd[2] * wn[1];
            // Positive `dot(wn, cur_right)` means wall is on the left -> rotate RIGHT (`yaw` decreases).
            let wn_right = wn[0] * cur_right[0] + wn[1] * cur_right[2];
            let away_yaw_sign = if wn_right.abs() > 0.08 {
                -wn_right.signum()
            } else if steer_cmd.abs() > 0.05 {
                -steer_cmd.signum()
            } else {
                // Dead head-on: pick the wall tangent aligned with the forward racing ribbon.
                let t1 = [-wn[1], wn[0]];
                let rib_tan = runway
                    .project_onto_ribbon(self.pos[0], self.pos[2])
                    .map_or([t1[0], 0.0, t1[1]], |(ri, _, _, _)| runway.ribbon[ri].tangent);
                let align_t1 = t1[0] * rib_tan[0] + t1[1] * rib_tan[2];
                let esc = if align_t1 >= 0.0 { t1 } else { [wn[1], -wn[0]] };
                let esc_right = esc[0] * cur_right[0] + esc[1] * cur_right[2];
                if esc_right >= 0.0 { -1.0 } else { 1.0 }
            };

            if vn < 0.0 {
                let impact = (-vn / 18.0).clamp(0.0, 1.5);
                self.last_impact = self.last_impact.max(impact);
                let vt_x = self.vel[0] - vn * wn[0];
                let vt_z = self.vel[2] - vn * wn[1];
                let vt_mag = (vt_x * vt_x + vt_z * vt_z).sqrt();
                // Coulomb impulse-proportional guardrail friction (never glues low-speed cars
                // rubbing gently along a barrier, while still shedding speed on hard impacts).
                let friction_dv = (-vn * 0.18).min(vt_mag * 0.30);
                let vt_scale = if vt_mag > 1e-4 {
                    ((vt_mag - friction_dv).max(0.0) / vt_mag) * (1.0 - 0.18 * dt)
                } else {
                    0.0
                };
                let bounce_n = if -vn > 2.0 {
                    (-0.24 * vn).clamp(0.45, 5.5)
                } else {
                    (-0.12 * vn).max(0.0)
                };
                self.vel[0] = vt_x * vt_scale + wn[0] * bounce_n;
                self.vel[2] = vt_z * vt_scale + wn[1] * bounce_n;
                // Only damp yaw turning INTO the wall; preserve yaw already swinging away.
                if self.yaw_rate * away_yaw_sign < 0.0 {
                    self.yaw_rate *= 0.25;
                } else {
                    self.yaw_rate *= 0.75;
                }
                // Natural glancing deflection torque when front bumper scrapes/strikes barrier.
                if front_hit && fwd_into_wall < -0.10 {
                    let deflect = ((-vn / 14.0).clamp(0.28, 1.0) * (-fwd_into_wall).clamp(0.2, 1.0)) * 1.85;
                    self.yaw_rate = (self.yaw_rate + away_yaw_sign * deflect).clamp(-2.8, 2.8);
                }
            }

            // Anti-wedge unstick: if pressing throttle while nose (or tail in reverse) is angled
            // into a wall at low speed, smoothly swing the nose parallel to the guardrail and add
            // tangential creep so the car glides free instead of freezing dead at speed = 0.
            let spd_now = (self.vel[0] * self.vel[0] + self.vel[2] * self.vel[2]).sqrt();
            if spd_now < 8.5 && fwd_into_wall < -0.08 && throttle > 0.12 && self.gear >= 1 {
                let user_turn = -steer_cmd.signum();
                let turn_sign = if steer_cmd.abs() > 0.08
                    && (wn_right.abs() <= 0.18 || user_turn * away_yaw_sign > 0.0)
                {
                    user_turn
                } else {
                    away_yaw_sign
                };
                let pin_strength = (-fwd_into_wall).clamp(0.25, 1.0);
                let pivot_rate = 2.45 * pin_strength;
                self.yaw = (self.yaw + turn_sign * pivot_rate * dt).rem_euclid(std::f32::consts::TAU);
                self.yaw_rate = turn_sign * (2.15 * pin_strength).max(0.85);
                // Add gentle crawl along the wall tangent in the escape direction matching turn_sign.
                let tx = -wn[1];
                let tz = wn[0];
                let want_right = -turn_sign; // turn_sign < 0 turns right (+cur_right)
                let t_dot_r = tx * cur_right[0] + tz * cur_right[2];
                let t_dir = if t_dot_r * want_right >= 0.0 {
                    [tx, tz]
                } else {
                    [-tx, -tz]
                };
                let creep = 4.2 * throttle * dt;
                self.vel[0] += t_dir[0] * creep + wn[0] * 0.45 * dt;
                self.vel[2] += t_dir[1] * creep + wn[1] * 0.45 * dt;
            } else if spd_now < 5.5 && fwd_into_wall > 0.12 && throttle > 0.12 && self.gear == -1 {
                // Reversing tail-first into a wall: gently pivot tail parallel to barrier.
                let turn_sign = if steer_cmd.abs() > 0.08 {
                    steer_cmd.signum()
                } else {
                    -away_yaw_sign
                };
                self.yaw = (self.yaw + turn_sign * 1.85 * dt).rem_euclid(std::f32::consts::TAU);
                self.yaw_rate = turn_sign * 1.35;
                let tx = -wn[1];
                let tz = wn[0];
                let t_dir = if (tx * cur_fwd[0] + tz * cur_fwd[2]) <= 0.0 {
                    [tx, tz]
                } else {
                    [-tx, -tz]
                };
                let creep = 3.2 * throttle * dt;
                self.vel[0] += t_dir[0] * creep + wn[0] * 0.45 * dt;
                self.vel[2] += t_dir[1] * creep + wn[1] * 0.45 * dt;
            }
        }

        // Practice pads have a recovery guide, not a racing corridor. Their
        // physical walls and the ground mesh delimit the usable area. Applying
        // corridor drag out on the apron repeatedly brakes a freely moving car.
        if !runway.is_practice_pad() {
            self.constrain_to_corridor(runway);
        }

        // Ground height & surface query (with tiny seam tolerance and void recovery when real
        // road geometry exists).
        let ground_hit = self.ground_contact(runway);
        if ground_hit.is_some() || runway.road_tris.is_empty() {
            self.void_timer = 0.0;
        } else {
            self.void_timer += dt;
        }
        if let Some(hit) = ground_hit {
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
        } else if !runway.road_tris.is_empty() {
            // First look for road right next to the car (mesh seams, small holes in the road
            // patchwork): step onto the nearest real triangle instead of hovering at the edge
            // while throttle and the ribbon pull fight each other.
            let mut near: Option<(f32, f32, f32)> = None;
            'rings: for &r in &[0.6f32, 1.2, 2.0, 3.2, 4.8] {
                for k in 0..12 {
                    let a = k as f32 * (std::f32::consts::TAU / 12.0);
                    let (px, pz) = (self.pos[0] + a.cos() * r, self.pos[2] + a.sin() * r);
                    if let Some(h) = runway.sample_ground(px, pz, self.pos[1] + 2.0) {
                        if (h.y - self.pos[1]).abs() < 2.5 {
                            near = Some((px, h.y, pz));
                            break 'rings;
                        }
                    }
                }
            }
            if let Some((px, py, pz)) = near {
                self.pos = [px, py, pz];
                self.vel[0] *= 0.85;
                self.vel[2] *= 0.85;
                self.vel[1] = 0.0;
                self.on_ground = true;
            }
            let target = if near.is_some() {
                None
            } else {
                runway
                .project_onto_ribbon_hint(self.pos[0], self.pos[1], self.pos[2], self.ribbon_v)
                .and_then(|(_, v, _, _)| nearest_drivable_ribbon_point(runway, v))
                .map(|(rp, y)| [rp.center[0], y, rp.center[2]])
            };
            if let Some(center) = target {
                // Gently pull back toward the nearest drivable track surface if off road geometry.
                let pull = (dt * 4.5).min(0.45);
                self.pos[0] += (center[0] - self.pos[0]) * pull;
                self.pos[2] += (center[2] - self.pos[2]) * pull;
                self.vel[0] *= 0.90;
                self.vel[2] *= 0.90;
                if let Some(hit) = runway.sample_ground(self.pos[0], self.pos[2], center[1] + 2.0) {
                    self.pos[1] = hit.y;
                    self.vel[1] = 0.0;
                    self.on_ground = true;
                    self.surface = hit.surface;
                }
            }
        }

        // 4-wheel independent ground probing (FL, FR, RL, RR) for per-wheel suspension travel and
        // curb deflection. Visual-only: the physics ground normal stays on the authoritative road
        // triangle under the car, because curb/overpass samples at the wheel corners produced
        // spurious bank-gravity forces (city circuits stalled AI cars completely).
        let mut wheel_bump = [0.0f32; 4];
        if self.on_ground && !runway.road_tris.is_empty() {
            let cf = self.forward();
            let cr = self.right();
            let ht = specs.half_track.clamp(0.60, 1.08);
            let w_offs = [
                (-ht, lf),  // FL
                (ht, lf),   // FR
                (-ht, -lr), // RL
                (ht, -lr),  // RR
            ];
            for (k, &(ox, oz)) in w_offs.iter().enumerate() {
                let wx = self.pos[0] + cr[0] * ox + cf[0] * oz;
                let wz = self.pos[2] + cr[2] * ox + cf[2] * oz;
                if let Some(wh) = runway.sample_ground(wx, wz, self.pos[1] + 0.5) {
                    // Height relative to the plane under the car center (removes the road slope).
                    let plane_y = self.pos[1]
                        - (self.ground_normal[0] * (wx - self.pos[0])
                            + self.ground_normal[2] * (wz - self.pos[2]))
                            / self.ground_normal[1].max(0.3);
                    let dy = (wh.y - plane_y).clamp(-0.20, 0.20);
                    let curb_kick = if wh.surface == SurfaceKind::Curb { 0.022 } else { 0.0 };
                    wheel_bump[k] = (dy * 0.32 + curb_kick).clamp(-0.045, 0.045);
                }
            }
        }

        // Visual body pitch/roll & 4-corner independent suspension compression.
        // Local -Z is forward and +X is right: negative `rotation_x` pitches the nose DOWN
        // under braking (`a_long < 0`), positive `rotation_x` squats the rear under throttle;
        // positive `rotation_z` rolls the body outward to the left when turning right (`a_lat > 0`).
        let inv_stiff = 1.0 / specs.spring_stiffness.clamp(0.65, 1.85);
        let target_pitch = (a_long * 0.0052 * inv_stiff).clamp(-0.058, 0.048);
        let target_roll = (a_lat * 0.0062 * inv_stiff).clamp(-0.078, 0.078);
        self.pitch_visual += (target_pitch - self.pitch_visual) * (dt * 9.5).min(1.0);
        self.roll_visual += (target_roll - self.roll_visual) * (dt * 9.5).min(1.0);
        let p_c = -self.pitch_visual * 0.9;
        let r_c = -self.roll_visual * 0.6;
        self.susp_travel = [
            (p_c - r_c + wheel_bump[0]).clamp(-0.08, 0.08),
            (p_c + r_c + wheel_bump[1]).clamp(-0.08, 0.08),
            (-p_c - r_c + wheel_bump[2]).clamp(-0.08, 0.08),
            (-p_c + r_c + wheel_bump[3]).clamp(-0.08, 0.08),
        ];
        self.g_long += (a_long / GRAVITY - self.g_long) * (dt * 12.0).min(1.0);
        self.g_lat += (a_lat / GRAVITY - self.g_lat) * (dt * 12.0).min(1.0);

        // Penalty speed cap (~50 km/h while serving a wall/cut penalty).
        if self.penalty_timer > 0.0 {
            let cap = 14.5f32;
            let spd_p = (self.vel[0] * self.vel[0] + self.vel[2] * self.vel[2]).sqrt();
            if spd_p > cap {
                let drag = (cap / spd_p).max(1.0 - dt * 1.4);
                self.vel[0] *= drag;
                self.vel[2] *= drag;
            }
        }
        self.wheel_spin = (self.wheel_spin - (v_fwd / specs.wheel_radius) * dt)
            .rem_euclid(std::f32::consts::TAU);

        let wheelspin = if throttle > 0.7
            && self.gear == 1
            && speed < 14.0
            && specs.drivetrain != Drivetrain::Awd
            && !self.tcs_enabled
        {
            0.35
        } else {
            0.0
        };
        self.speed_mps = (self.vel[0] * self.vel[0] + self.vel[2] * self.vel[2]).sqrt();
        self.forward_speed = dot(self.vel, self.forward());
        self.tire_slip = slip_amt
            .max(extra_slip)
            .max(wheelspin)
            .max(if input.handbrake && speed > 4.0 { 0.8 } else { 0.0 });
        if self.throttle_applied - throttle > 0.55 && self.rpm > specs.redline_rpm * 0.72 {
            self.afterfire_timer = self.afterfire_timer.max(0.14);
        }
        self.braking = brake > 0.12 || input.handbrake;
        self.brake_applied = brake.max(if input.handbrake { 0.75 } else { 0.0 }).clamp(0.0, 1.0);
        self.throttle_applied = throttle;
        // Inertia-lagged boost pressure model (instant belt-driven response on superchargers,
        // realistic spool build & vacuum blow-off drop on turbochargers).
        let rpm_norm = ((self.rpm - specs.idle_rpm) / (specs.redline_rpm - specs.idle_rpm).max(1000.0)).clamp(0.0, 1.1);
        let target_boost = if specs.is_forced_induction {
            if specs.is_supercharged {
                -0.30 + throttle * (0.35 + rpm_norm * 0.95)
            } else {
                let spool_rpm = ((rpm_norm - 0.22) / 0.58).clamp(0.0, 1.0);
                -0.50 + throttle * (0.25 + spool_rpm * spool_rpm * 1.55)
            }
        } else {
            -0.55 + throttle * 0.55
        };
        let spool_rate = if specs.is_supercharged {
            16.0
        } else if target_boost > self.boost_bar {
            4.2
        } else {
            11.5
        };
        self.boost_bar += (target_boost - self.boost_bar) * (dt * spool_rate).min(1.0);

        // Per-corner tire thermal model & optional endurance wear / fuel consumption.
        let ambient = match self.surface {
            SurfaceKind::Snow => 18.0,
            SurfaceKind::Wet => 34.0,
            _ => 42.0,
        };
        let lat_bias = (self.g_lat * 0.35).clamp(-0.4, 0.4);
        let f_bias = if self.braking { 1.35 } else { 0.85 };
        let r_bias = match specs.drivetrain {
            Drivetrain::Ff => 0.72,
            Drivetrain::Awd => 1.05,
            _ => 1.15 + throttle * 0.35,
        };
        let corner_w = [
            f_bias * (1.0 + lat_bias),
            f_bias * (1.0 - lat_bias),
            r_bias * (1.0 + lat_bias),
            r_bias * (1.0 - lat_bias),
        ];
        let work = (self.tire_slip * 1.4 + (self.g_lat.abs() + self.g_long.abs()) * 0.22)
            * (self.speed_mps / 30.0).clamp(0.0, 2.0);
        let cool = 0.045 + (self.speed_mps / 120.0).clamp(0.0, 0.08);
        let wr = specs.tire_compound.wear_rate();
        for c in 0..4 {
            let heat = work * corner_w[c] * 14.0 * dt;
            let drop = (self.tire_temp_c[c] - ambient) * cool * dt;
            self.tire_temp_c[c] = (self.tire_temp_c[c] + heat - drop).clamp(ambient, 145.0);
            if specs.wear_fuel_enabled {
                let wear = (0.00018 + work * corner_w[c] * 0.00095) * wr * dt;
                self.tire_wear[c] = (self.tire_wear[c] - wear).max(0.0);
            }
        }
        if specs.wear_fuel_enabled && throttle > 0.02 {
            let rpm_f = (self.rpm / specs.redline_rpm.max(3000.0)).clamp(0.15, 1.2);
            let burn = (0.00012 + throttle * rpm_f * 0.00085) * dt;
            self.fuel = (self.fuel - burn).max(0.0);
        }

        if self.surface == SurfaceKind::OffTrack {
            self.off_track_timer += dt;
        } else {
            self.off_track_timer = 0.0;
        }
    }

    pub fn shadow_matrix(&self) -> Mat4 {
        aligned_basis(self.pos, self.yaw, self.ground_normal)
    }

    /// Resolve oriented 3-sphere car body (center + front bumper + rear bumper) against
    /// `runway`'s swept oriented walls. Returns `Some((avg_inward_normal, front_bumper_hit))`.
    pub fn resolve_body_walls(
        &mut self,
        runway: &Runway,
        specs: &CarSpecs,
        prev_pos: Vec3,
        prev_fwd: Vec3,
    ) -> Option<([f32; 2], bool)> {
        let body_r = (specs.half_width * 0.98).clamp(0.86, 1.08);
        let nose_off = (specs.half_length * 0.96 - body_r).clamp(0.45, 1.40);
        let cur_fwd = self.forward();
        let mut n_sum = [0.0f32; 2];
        let mut hit = false;
        let mut front_hit = false;

        // 1. Center sphere (primary swept CCD guard).
        if let Some((push, wn)) = runway.resolve_walls_swept(
            prev_pos[0],
            prev_pos[2],
            self.pos[0],
            self.pos[2],
            self.pos[1],
            body_r,
        ) {
            self.pos[0] += push[0];
            self.pos[2] += push[1];
            let w = (push[0] * push[0] + push[1] * push[1]).sqrt().max(0.05);
            n_sum[0] += wn[0] * w;
            n_sum[1] += wn[1] * w;
            hit = true;
        }

        // 2. Front bumper sphere (prevents hood/nose clipping and drives glancing wall slide).
        let pf_x = prev_pos[0] + prev_fwd[0] * nose_off;
        let pf_z = prev_pos[2] + prev_fwd[2] * nose_off;
        let cf_x = self.pos[0] + cur_fwd[0] * nose_off;
        let cf_z = self.pos[2] + cur_fwd[2] * nose_off;
        if let Some((push, wn)) = runway.resolve_walls_swept(
            pf_x,
            pf_z,
            cf_x,
            cf_z,
            self.pos[1],
            body_r * 0.96,
        ) {
            self.pos[0] += push[0];
            self.pos[2] += push[1];
            let w = (push[0] * push[0] + push[1] * push[1]).sqrt().max(0.05);
            n_sum[0] += wn[0] * w;
            n_sum[1] += wn[1] * w;
            hit = true;
            front_hit = true;
        }

        // 3. Rear bumper sphere (prevents tail clipping during drifts/oversteer).
        let pr_x = prev_pos[0] - prev_fwd[0] * nose_off;
        let pr_z = prev_pos[2] - prev_fwd[2] * nose_off;
        let cr_x = self.pos[0] - cur_fwd[0] * nose_off;
        let cr_z = self.pos[2] - cur_fwd[2] * nose_off;
        if let Some((push, wn)) = runway.resolve_walls_swept(
            pr_x,
            pr_z,
            cr_x,
            cr_z,
            self.pos[1],
            body_r * 0.96,
        ) {
            self.pos[0] += push[0];
            self.pos[2] += push[1];
            let w = (push[0] * push[0] + push[1] * push[1]).sqrt().max(0.05);
            n_sum[0] += wn[0] * w;
            n_sum[1] += wn[1] * w;
            hit = true;
        }

        if !hit {
            return None;
        }
        let nl = (n_sum[0] * n_sum[0] + n_sum[1] * n_sum[1]).sqrt().max(1e-6);
        Some(([n_sum[0] / nl, n_sum[1] / nl], front_hit))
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

/// Nearest ribbon sample (walking back, then forward, in 2.5 m steps up to ~40 m) whose
/// centerline lies over real road geometry, plus the ground height there. Some stage ends
/// (drag-strip run-offs, pit stubs) have centerlines past the last road triangle, so recovery
/// code must never target them blindly.
pub fn nearest_drivable_ribbon_point(
    runway: &Runway,
    v_coord: f32,
) -> Option<(opengt4_formats::runway::RibbonPoint, f32)> {
    let has_tris = !runway.road_tris.is_empty();
    for k in 0..32 {
        let off = if k % 2 == 0 { -(k as f32) * 2.5 } else { (k as f32) * 2.5 };
        let rp = runway.sample_ribbon_at(v_coord + off)?;
        match runway.sample_ground(rp.center[0], rp.center[2], rp.center[1]) {
            Some(h) if (h.y - rp.center[1]).abs() < 3.0 => return Some((rp, h.y)),
            None if !has_tris => return Some((rp, rp.center[1])),
            _ => {}
        }
    }
    runway.sample_ribbon_at(v_coord).map(|rp| (rp, rp.center[1]))
}

/// Remaining lateral-grip fraction for one axle given its longitudinal force demand `fx` and
/// peak grip `fy_max` (combined-slip friction ellipse). Utilization is measured against a
/// slightly enlarged ellipse and only bites above ~45% longitudinal usage, so pure traction or
/// braking never zeroes cornering force (floor `sqrt(1 - k)`).
pub fn friction_circle_factor(fx: f32, fy_max: f32, k: f32) -> f32 {
    let fmax = (fy_max * 1.25).max(120.0);
    let ux = ((fx.abs() / fmax - 0.45) / 0.55).clamp(0.0, 1.0);
    (1.0 - ux * ux * k.clamp(0.0, 0.9)).sqrt()
}

/// Classify engine architecture from `SpecDB` layout string for audio harmonics:
/// `0 = Inline`, `1 = V / W`, `2 = Boxer / Flat`, `3 = Rotary`.
pub fn infer_engine_layout(layout: &str) -> u8 {
    let up = layout.to_ascii_uppercase();
    if up.contains("ROTARY") || up.contains("WANKEL") || up.contains("RE") || up.contains("ロータリー") {
        3
    } else if up.contains("FLAT")
        || up.contains("BOXER")
        || up.contains("H4")
        || up.contains("H6")
        || up.contains("B4")
        || up.contains("B6")
        || up.contains("水平")
    {
        2
    } else if up.starts_with('V') || up.contains("V6") || up.contains("V8") || up.contains("V10") || up.contains("V12") || up.contains("W12") {
        1
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_runway() -> Runway {
        Runway::fallback_from_bounds(Aabb {
            min: [-800.0, 0.0, -800.0],
            max: [800.0, 10.0, 800.0],
        })
    }

    #[test]
    fn small_seam_recovery_keeps_the_center_on_the_same_deck() {
        // Single triangular patch with an edge along x = 0.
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
        let rw = Runway::parse(&data).unwrap();
        let mut car = CarState::spawn([-0.12, 0., 1.], 0., true);
        assert!(car.ground_contact(&rw).is_some());
        assert!(car.pos[0] > 0.0 && car.pos[0] < 0.28);
        let old = car.pos;
        car.pos[0] = -1.;
        car.keep_supported_after_push(&rw, old);
        assert_eq!(car.pos, old);
        car.pos = [-0.12, 4., 1.];
        assert!(car.ground_contact(&rw).is_none());
        assert_eq!(car.pos, [-0.12, 4., 1.]);
        car.on_ground = false;
        car.keep_supported_after_push(&rw, old);
        assert_eq!(car.pos[1], 4.0);
    }

    #[test]
    fn car_accelerates_forward_and_stays_grounded() {
        let rw = test_runway();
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

    #[test]
    fn countersteer_points_toward_the_direction_of_travel() {
        let rw = test_runway();
        for side in [-1.0f32, 1.0] {
            let mut car = CarState::spawn(rw.grid[0].pos, 0.0, true);
            car.vel = [-5.0 * side, 0.0, 20.0];
            car.substep(
                1.0 / 120.0,
                DriveInput::default(),
                &rw,
                &CarSpecs::default(),
                false,
            );
            assert!(car.steer_angle * side > 0.0);
        }
    }

    #[test]
    fn automatic_reverse_waits_for_the_whole_car_to_stop() {
        let rw = test_runway();
        let specs = CarSpecs::default();
        for gear in [1, -1] {
            let mut car = CarState::spawn(rw.grid[0].pos, 0.0, true);
            car.gear = gear;
            let input = DriveInput {
                brake: if gear == 1 { 1.0 } else { 0.0 },
                throttle: if gear == -1 { 1.0 } else { 0.0 },
                ..Default::default()
            };
            for velocity in [[20.0, 0.0, 0.0], [0.0, 0.0, -12.0 * gear as f32]] {
                car.vel = velocity;
                car.substep(1.0 / 120.0, input, &rw, &specs, false);
                assert_eq!(car.gear.signum(), gear);
                assert!(car.speed_mps > velocity[0].hypot(velocity[2]) - 1.0);
            }
            car.vel = [0.0; 3];
            car.substep(1.0 / 120.0, input, &rw, &specs, false);
            if gear == 1 {
                // Brief brake tap at standstill holds 1st gear instead of jerking into Reverse.
                assert_eq!(car.gear, 1);
                for _ in 0..42 {
                    car.substep(1.0 / 120.0, input, &rw, &specs, false);
                }
            }
            assert_eq!(car.gear, -gear);
        }
    }

    #[test]
    fn from_specdb_handles_zero_torque_and_two_speed() {
        let rec = CarSpecRecord {
            model_code: "vintage01".to_string(),
            label: "vintage_tourer".to_string(),
            name_en: "Vintage Tourer".to_string(),
            short_en: String::new(),
            name_zh: String::new(),
            short_zh: String::new(),
            paints_en: Vec::new(),
            paints_zh: Vec::new(),
            displacement: "2896cc".to_string(),
            layout: "L4".to_string(),
            valvetrain: String::new(),
            aspiration: "NA".to_string(),
            peak_ps_rpm: String::new(),
            peak_tq_rpm: String::new(),
            peak_ps: 20,
            peak_torque_kgm_x100: 0,
            redline_rpm: 3200,
            rev_limit_rpm: 3500,
            torque_curve: vec![(1000, 271), (2500, 419), (3000, 476)],
            length_mm: 3400,
            height_mm: 1800,
            wheelbase_mm: 2540,
            mass_kg: 544,
            drivetrain_code: 3, // MR
            gear_ratios_x1000: [2750, 1000, 0, 0, 0, 0, 0],
            gear_count: 2,
            reverse_ratio_x1000: 4000,
            final_drive_x1000: 3630,
            ..Default::default()
        };
        let bounds = Aabb {
            min: [-0.8, 0.0, -1.7],
            max: [0.8, 1.8, 1.7],
        };
        let wheels = WheelPlacement {
            front_z: -1.2,
            rear_z: 1.2,
            half_track: 0.7,
            radius_front: 0.35,
            radius_rear: 0.35,
            width_front: 0.14,
            width_rear: 0.14,
        };
        let s = CarSpecs::from_specdb(&rec, bounds, wheels);
        assert!(s.from_db);
        assert_eq!(s.drivetrain, Drivetrain::Mr);
        assert_eq!(s.gear_count, 2);
        assert_eq!(s.max_gear(), 2);
        assert!(s.peak_torque_nm > 40.0 && s.peak_torque_nm.is_finite());
        assert!(s.torque_at_rpm(2500.0) > 35.0);
        assert_eq!(infer_cylinders("Rotar2"), 4);
    }

    #[test]
    fn braking_dives_nose_down_and_stops_within_realistic_gt4_distance() {
        let rw = test_runway();
        let specs = CarSpecs::default();
        let mut car = CarState::spawn(rw.grid[0].pos, 0.0, true);
        // Launch at 100 km/h (27.78 m/s) along +Z forward.
        let v0 = 100.0 / 3.6;
        car.vel = [0.0, 0.0, v0];
        car.speed_mps = v0;
        car.forward_speed = v0;
        let start_z = car.pos[2];
        let mut min_pitch = 0.0f32;
        let mut stop_t = 0.0f32;
        for step in 0..300 {
            car.step(1.0 / 60.0, DriveInput { brake: 1.0, ..Default::default() }, &rw, &specs, false);
            min_pitch = min_pitch.min(car.pitch_visual);
            if car.speed_mps < 0.2 && stop_t == 0.0 {
                stop_t = (step + 1) as f32 / 60.0;
                break;
            }
        }
        let dist = car.pos[2] - start_z;
        // Negative pitch_visual pitches the local -Z nose DOWN under braking.
        assert!(min_pitch < -0.02, "expected nose-dive under braking, got min_pitch={min_pitch}");
        // Realistic street sports car 100->0 km/h distance (~30..44 m) and time (~2.2..3.3 s).
        assert!((28.0..=45.0).contains(&dist), "unexpected 100-0 stopping distance: {dist:.2}m");
        assert!((2.0..=3.4).contains(&stop_t), "unexpected 100-0 stopping time: {stop_t:.2}s");
        // Stopping cleanly must not immediately lurch into Reverse on the stop frame.
        assert_eq!(car.gear, 1, "expected 1st gear hold on stopping before Reverse delay");
    }

    #[test]
    fn abs_and_tcs_toggle_flags() {
        let rw = test_runway();
        let slot = rw.grid[0];
        let mut specs = CarSpecs::default();
        specs.peak_torque_nm = 900.0;
        specs.peak_power_kw = 600.0;
        specs.max_brake_n = 45_000.0;

        let mut car = CarState::spawn(slot.pos, slot.yaw, true);
        car.step(1.0 / 60.0, DriveInput { throttle: 1.0, ..Default::default() }, &rw, &specs, false);
        assert!(car.tcs_active, "expected TCS to trigger under extreme torque");

        car.tcs_enabled = false;
        car.step(1.0 / 60.0, DriveInput { throttle: 1.0, ..Default::default() }, &rw, &specs, false);
        assert!(!car.tcs_active, "expected TCS inactive when disabled");

        let fwd = car.forward();
        car.vel = [fwd[0] * 35.0, 0.0, fwd[2] * 35.0];
        car.abs_enabled = true;
        car.step(1.0 / 60.0, DriveInput { brake: 1.0, ..Default::default() }, &rw, &specs, false);
        assert!(car.abs_active, "expected ABS to trigger under threshold-exceeding brake");
    }

    fn walled_box_runway() -> Runway {
        let mut rw = Runway::fallback_from_bounds(Aabb {
            min: [-100.0, 0.0, -100.0],
            max: [100.0, 10.0, 100.0],
        });
        // Closed clockwise box x in [-8, +8], z in [-20, +40] -> right normals point strictly INWARD.
        let corners = [
            [-8.0f32, -20.0f32],
            [-8.0, 40.0],
            [8.0, 40.0],
            [8.0, -20.0],
        ];
        for i in 0..4 {
            rw.push_wall_segment(corners[i], corners[(i + 1) % 4], 0.0, 0.0);
        }
        rw
    }

    #[test]
    fn high_speed_wall_crash_never_clips_and_unsticks_cleanly() {
        let rw = walled_box_runway();
        let specs = CarSpecs::default();
        let body_r = (specs.half_width * 0.98).clamp(0.86, 1.08);
        let nose_off = (specs.half_length * 0.96 - body_r).clamp(0.45, 1.40);

        // 1. High-speed (70 m/s = 252 km/h) head-on crash into z = +40 wall: zero tunneling or nose clip!
        let mut car = CarState::spawn([0.0, 0.0, 32.0], 0.0, true);
        car.vel = [0.0, 0.0, 70.0];
        for _ in 0..30 {
            car.step(1.0 / 60.0, DriveInput { throttle: 1.0, ..Default::default() }, &rw, &specs, false);
            let fwd = car.forward();
            let nose_z = car.pos[2] + fwd[2] * nose_off + body_r * 0.96;
            assert!(
                car.pos[2] <= 40.0 - body_r + 0.08 && nose_z <= 40.10,
                "car clipped through z=40 wall: center={:?}, nose_z={nose_z}",
                car.pos
            );
            assert!(
                car.pos[0].abs() <= 8.0 - body_r + 0.08,
                "car escaped side wall: {:?}",
                car.pos
            );
        }

        // 2. Dead-stopped nose-pinned head-on against z = +40: holding throttle alone MUST unstick cleanly!
        let mut stuck = CarState::spawn([0.0, 0.0, 40.0 - nose_off - body_r * 0.96], 0.0, true);
        stuck.vel = [0.0; 3];
        for _ in 0..90 {
            stuck.step(1.0 / 60.0, DriveInput { throttle: 1.0, ..Default::default() }, &rw, &specs, false);
            assert!(stuck.pos[2] <= 40.0 - body_r + 0.08);
        }
        assert!(
            stuck.speed_mps > 4.5 && stuck.pos[0].abs() > 2.5,
            "car remained wedged head-on against wall: speed={} yaw={} pos={:?}",
            stuck.speed_mps,
            stuck.yaw,
            stuck.pos
        );

        // 3. Nose pinned 45° into right wall (x = -8) while player holds throttle + panic right steer:
        //    anti-wedge MUST still glide free along the barrier instead of locking at 0 m/s!
        let mut corner_pin = CarState::spawn([-8.0 + nose_off + body_r, 0.0, 0.0], -0.85, true);
        corner_pin.vel = [0.0; 3];
        for _ in 0..120 {
            corner_pin.step(
                1.0 / 60.0,
                DriveInput { throttle: 1.0, steer: 1.0, ..Default::default() },
                &rw,
                &specs,
                false,
            );
            assert!(corner_pin.pos[0] >= -8.0 + body_r - 0.10);
        }
        assert!(
            corner_pin.speed_mps > 4.0,
            "car remained wedged under panic steer into wall: speed={} pos={:?}",
            corner_pin.speed_mps,
            corner_pin.pos
        );
    }

    #[test]
    fn slipstream_reduces_high_speed_aero_drag() {
        let mut rw = test_runway();
        rw.ribbon.clear(); // Pure flat straight test plane (no oval tether).
        let specs = CarSpecs::default();
        let mut clean = CarState::spawn([0.0, 0.0, 0.0], 0.0, true);
        clean.vel = [0.0, 0.0, 62.0];
        clean.gear = 5;
        clean.rpm = 5800.0;
        let mut draft = clean;
        draft.slipstream_factor = 1.0;

        for _ in 0..90 {
            clean.step(1.0 / 60.0, DriveInput { throttle: 1.0, ..Default::default() }, &rw, &specs, false);
            draft.slipstream_factor = 1.0;
            draft.step(1.0 / 60.0, DriveInput { throttle: 1.0, ..Default::default() }, &rw, &specs, false);
        }
        assert!(
            draft.speed_mps > clean.speed_mps + 0.35,
            "expected drafting car ({}) to pull clearly ahead of clean air ({})",
            draft.speed_mps,
            clean.speed_mps
        );
        assert_eq!(infer_engine_layout("Rotary 2-Rotor"), 3);
        assert_eq!(infer_engine_layout("Flat-6"), 2);
        assert_eq!(infer_engine_layout("V10"), 1);
        assert_eq!(infer_engine_layout("Inline-4"), 0);

        // Hard braking at speed heats rotors (`brake_heat`) and persists while cooling with airflow.
        let mut hot = CarState::spawn([0.0, 0.0, 0.0], 0.0, true);
        hot.vel = [0.0, 0.0, 52.0];
        for _ in 0..45 {
            hot.step(1.0 / 60.0, DriveInput { brake: 1.0, ..Default::default() }, &rw, &specs, false);
        }
        let peak_heat = hot.brake_heat;
        assert!(peak_heat > 0.35, "expected rotors to glow hot under heavy braking, got {peak_heat}");
        for _ in 0..60 {
            hot.step(1.0 / 60.0, DriveInput { throttle: 1.0, ..Default::default() }, &rw, &specs, false);
        }
        assert!(hot.brake_heat < peak_heat && hot.brake_heat > 0.05, "expected smooth airflow cooling: {peak_heat} -> {}", hot.brake_heat);

        // Friction ellipse: light longitudinal demand leaves full lateral grip, full demand
        // trims it smoothly but never below the `sqrt(1 - k)` floor.
        assert_eq!(friction_circle_factor(0.0, 8000.0, 0.42), 1.0);
        assert_eq!(friction_circle_factor(3000.0, 8000.0, 0.42), 1.0);
        let mid = friction_circle_factor(7000.0, 8000.0, 0.42);
        let full = friction_circle_factor(20_000.0, 8000.0, 0.42);
        assert!(mid < 1.0 && full < mid, "mid={mid} full={full}");
        assert!((full - 0.58f32.sqrt()).abs() < 1e-4, "floor={full}");
    }

    #[test]
    fn pinned_car_escapes_wall_pocket_under_full_throttle_and_lock() {
        let rw = walled_box_runway();
        let specs = CarSpecs::default();
        // Nose jammed into the z = +40 end wall with full lock into the corner pocket.
        let mut car = CarState::spawn([6.4, 0.0, 37.6], 0.6, true);
        let mut slow_run = 0usize;
        let mut worst = 0usize;
        for _ in 0..300 {
            car.step(1.0 / 60.0, DriveInput { throttle: 1.0, steer: 1.0, ..Default::default() }, &rw, &specs, false);
            if car.speed_mps < 2.2 {
                slow_run += 1;
                worst = worst.max(slow_run);
            } else {
                slow_run = 0;
            }
        }
        assert!(worst < 130, "car stayed pinned for {worst} frames at {:?}", car.pos);
    }
}
