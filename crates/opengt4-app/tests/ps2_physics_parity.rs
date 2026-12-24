//! Real-PS2 GT4 physics parity telemetry benchmark & regression checks.
//!
//! When `OPENGT4_TORTURE_PACK=/path/to/pack` is set, loads the real SpecDB records
//! for AE86 Levin '83 (`toyt0001`, FR), Prius '03 (`toyt0008`, FF), Civic Type R (`hond*`),
//! and Lancer Evo / Impreza (AWD), and runs the exact maneuvers recorded from real PS2 GT4
//! (`SCAJ-30007`) via PINE IPC:
//!   1. 100 -> 0 km/h full braking (stopping distance, time, decel G, pitch)
//!   2. 0 -> 10s standing-start full throttle (0-40/60/80/100 km/h, shift points)
//!   3. 100 km/h full D-pad steer vs 50% analog stick steer (yaw rate, lat G, roll, slip)
//!   4. 65 km/h full D-pad steer (low-speed vs high-speed steering lock ratio)
//!   5. 100 km/h trail-braking turn-in (combined braking + cornering yaw build)

use std::path::Path;

use opengt4_formats::math::Aabb;
use opengt4_formats::runway::Runway;
use opengt4_formats::AssetSource;
use opengt4_formats::specdb::SpecDatabase;
use opengt4_pack::v2::PackV2Reader;
use opengt4_sim::physics::{CarSpecs, CarState, DriveInput};

fn flat_straight_runway() -> Runway {
    let mut rw = Runway::fallback_from_bounds(Aabb {
        min: [-2000.0, 0.0, -2000.0],
        max: [2000.0, 10.0, 2000.0],
    });
    rw.ribbon.clear();
    rw
}

fn load_specs_from_pack(pack_dir: &str, car_id: &str) -> Option<(String, CarSpecs)> {
    let source = AssetSource::open_dir(Path::new(pack_dir)).ok()?;
    let db = SpecDatabase::load(&source).ok()??;
    let reader = PackV2Reader::open(Path::new(pack_dir)).ok()??;
    let car = reader.load_car(car_id).ok()??;
    let rec = db.car(car_id)?;
    let mut wheels = car.wheels;
    wheels.refine_from_specdb(rec, car.bounds);
    let specs = CarSpecs::from_specdb(rec, car.bounds, wheels);
    Some((db.car_name(car_id, false, false).to_string(), specs))
}

fn bench_car(name: &str, specs: CarSpecs) {
    let rw = flat_straight_runway();
    let dt = 1.0 / 60.0;
    println!("\n============================================================");
    println!(
        "CAR: {} | {} | {} PS / {:.0} Nm / {:.0} kg | grip={:.3} max_brk={:.0}N ({:.2}G) | redline={:.0} gears={}",
        name,
        specs.drivetrain.label(),
        specs.horsepower_ps(),
        specs.peak_torque_nm,
        specs.mass_kg,
        specs.grip_scale,
        specs.max_brake_n,
        specs.max_brake_n / (specs.mass_kg * 9.81),
        specs.redline_rpm,
        specs.max_gear()
    );

    // 1. 100 -> 0 km/h full brake
    {
        let mut c = CarState::spawn([0.0; 3], 0.0, true);
        let v0 = 100.0 / 3.6;
        c.vel = [0.0, 0.0, v0];
        c.speed_mps = v0;
        c.forward_speed = v0;
        c.gear = 3;
        c.rpm = 5500.0;
        let mut min_pitch = 0.0f32;
        let mut stop_t = 0.0f32;
        let mut max_g = 0.0f32;
        for step in 0..360 {
            c.step(dt, DriveInput { brake: 1.0, ..Default::default() }, &rw, &specs, false);
            min_pitch = min_pitch.min(c.pitch_visual);
            max_g = max_g.max(-c.g_long);
            if c.speed_mps < 0.15 {
                stop_t = (step + 1) as f32 * dt;
                break;
            }
        }
        println!(
            "  [1] 100->0 BRAKE : t={stop_t:.2}s  dist={:.2}m  peak_G={max_g:.2}G  min_pitch={min_pitch:+.4} rad  end_gear={}",
            c.pos[2], c.gear
        );
    }

    // 2. 0 -> 10s standing start full throttle
    {
        let mut c = CarState::spawn([0.0; 3], 0.0, true);
        let mut t40 = None;
        let mut t60 = None;
        let mut t80 = None;
        let mut t100 = None;
        let mut shifts = Vec::new();
        let mut prev_g = c.gear;
        for step in 0..600 {
            let t = (step + 1) as f32 * dt;
            c.step(dt, DriveInput { throttle: 1.0, ..Default::default() }, &rw, &specs, false);
            let kmh = c.speed_kmh();
            if t40.is_none() && kmh >= 40.0 { t40 = Some(t); }
            if t60.is_none() && kmh >= 60.0 { t60 = Some(t); }
            if t80.is_none() && kmh >= 80.0 { t80 = Some(t); }
            if t100.is_none() && kmh >= 100.0 { t100 = Some(t); }
            if c.gear != prev_g {
                shifts.push(format!("{}->{}@{:.2}s({:.0}km/h)", prev_g, c.gear, t, kmh));
                prev_g = c.gear;
            }
        }
        println!(
            "  [2] 0->10s ACCEL : 0-40={:.2?} 0-60={:.2?} 0-80={:.2?} 0-100={:.2?} | v@10s={:.1} km/h | shifts={:?}",
            t40, t60, t80, t100, c.speed_kmh(), shifts
        );
    }

    // 3..6 Steering maneuvers
    let cases: [(&str, f32, f32, f32, f32); 4] = [
        ("100 km/h FULL STEER", 100.0, 1.0, 0.0, -1.0),
        ("100 km/h 50% ANALOG", 100.0, 1.0, 0.0, -0.5),
        (" 65 km/h FULL STEER", 65.0, 1.0, 0.0, -1.0),
        ("100 km/h TRAIL-BRAKE", 100.0, 0.0, 1.0, -1.0),
    ];
    for (lbl, v_kmh, thr, brk, st) in cases {
        let mut c = CarState::spawn([0.0; 3], 0.0, true);
        let v0 = v_kmh / 3.6;
        c.vel = [0.0, 0.0, v0];
        c.speed_mps = v0;
        c.forward_speed = v0;
        c.gear = if v_kmh > 85.0 { 3 } else { 2 };
        c.rpm = 5200.0;
        let mut yr_02 = 0.0f32;
        let mut yr_05 = 0.0f32;
        let mut yr_09 = 0.0f32;
        let mut max_yr = 0.0f32;
        let mut max_latg = 0.0f32;
        let mut max_roll = 0.0f32;
        let mut max_beta = 0.0f32;
        let mut max_sa = 0.0f32;
        for step in 0..60 {
            c.step(dt, DriveInput { throttle: thr, brake: brk, steer: st, ..Default::default() }, &rw, &specs, false);
            let yr_deg = c.yaw_rate.to_degrees().abs();
            max_yr = max_yr.max(yr_deg);
            max_latg = max_latg.max(c.g_lat.abs());
            max_roll = max_roll.max(c.roll_visual.abs());
            max_sa = max_sa.max(c.steer_angle.to_degrees().abs());
            let fwd = c.forward();
            let right = c.right();
            let vf = c.vel[0] * fwd[0] + c.vel[2] * fwd[2];
            let vl = c.vel[0] * right[0] + c.vel[2] * right[2];
            let beta = if vf.abs() > 3.0 { (vl / vf).atan().to_degrees().abs() } else { 0.0 };
            max_beta = max_beta.max(beta);
            if step == 10 { yr_02 = yr_deg; }
            if step == 30 { yr_05 = yr_deg; }
            if step == 54 { yr_09 = yr_deg; }
        }
        println!(
            "  [S] {lbl}: steer={max_sa:4.1}d  yr(0.17/0.5/0.9s)=({yr_02:4.1}/{yr_05:4.1}/{yr_09:4.1}) peak={max_yr:4.1}d/s  latG={max_latg:.2}G  roll={max_roll:.4}  beta={max_beta:4.1}d"
        );
    }
}

#[test]
fn ps2_physics_parity_benchmark() {
    let Ok(pack_dir) = std::env::var("OPENGT4_TORTURE_PACK") else {
        return;
    };
    for cid in ["toyt0001", "toyt0008", "hond0002", "subr0001", "mits0001"] {
        if let Some((name, specs)) = load_specs_from_pack(&pack_dir, cid) {
            bench_car(&format!("{cid} {name}"), specs);
        }
    }
}

#[test]
fn trail_braking_never_snap_spins_and_50pct_steering_is_progressive() {
    use opengt4_sim::physics::Drivetrain;
    let rw = flat_straight_runway();
    let dt = 1.0 / 60.0;

    for dt_kind in [Drivetrain::Ff, Drivetrain::Fr, Drivetrain::Awd] {
        let mut specs = CarSpecs::default();
        specs.drivetrain = dt_kind;
        specs.mass_kg = 1150.0;
        specs.peak_power_kw = 135.0;
        specs.peak_torque_nm = 200.0;
        specs.grip_scale = match dt_kind {
            Drivetrain::Awd => 1.32,
            Drivetrain::Fr => 1.28,
            _ => 1.24,
        };
        specs.max_brake_n = specs.mass_kg * 13.8;

        // 1. Trail-braking from 100 km/h with full lock must rotate cleanly without snap spin-out.
        let mut tb = CarState::spawn([0.0; 3], 0.0, true);
        let v0 = 100.0 / 3.6;
        tb.vel = [0.0, 0.0, v0];
        tb.speed_mps = v0;
        tb.forward_speed = v0;
        tb.gear = 3;
        let mut peak_yr = 0.0f32;
        let mut peak_beta = 0.0f32;
        for _ in 0..60 {
            tb.step(dt, DriveInput { brake: 1.0, steer: -1.0, ..Default::default() }, &rw, &specs, false);
            peak_yr = peak_yr.max(tb.yaw_rate.to_degrees().abs());
            let fwd = tb.forward();
            let right = tb.right();
            let vf = tb.vel[0] * fwd[0] + tb.vel[2] * fwd[2];
            let vl = tb.vel[0] * right[0] + tb.vel[2] * right[2];
            if vf > 4.0 {
                peak_beta = peak_beta.max((vl / vf).atan().to_degrees().abs());
            }
        }
        assert!(
            peak_yr < 55.0 && peak_beta < 22.0,
            "{:?} trail-brake spun out: peak_yr={peak_yr:.1} deg/s, peak_beta={peak_beta:.1} deg",
            dt_kind
        );
        assert!(
            peak_yr > 16.0,
            "{:?} trail-brake failed to rotate: peak_yr={peak_yr:.1} deg/s",
            dt_kind
        );

        // 2. 50% analog steering at 100 km/h must remain progressive (< 65% of full-lock yaw rate).
        let run_steer = |st: f32| -> f32 {
            let mut c = CarState::spawn([0.0; 3], 0.0, true);
            c.vel = [0.0, 0.0, v0];
            c.speed_mps = v0;
            c.forward_speed = v0;
            c.gear = 3;
            let mut pk = 0.0f32;
            for _ in 0..50 {
                c.step(dt, DriveInput { throttle: 1.0, steer: st, ..Default::default() }, &rw, &specs, false);
                pk = pk.max(c.yaw_rate.to_degrees().abs());
            }
            pk
        };
        let yr_half = run_steer(-0.5);
        let yr_full = run_steer(-1.0);
        assert!(
            yr_half < yr_full * 0.65 && yr_half > yr_full * 0.30,
            "{:?} 50% steer not progressive: half={yr_half:.1} full={yr_full:.1}",
            dt_kind
        );
    }
}
