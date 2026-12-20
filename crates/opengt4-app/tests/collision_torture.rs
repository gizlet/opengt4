//! Real-pack collision & anti-wedge torture test across every packed circuit.
//!
//! Runs automatically when `OPENGT4_TORTURE_PACK=/path/to/pack` is set (returns
//! immediately otherwise so offline CI runs cleanly without proprietary assets).

use std::path::Path;

use opengt4_formats::runway::Runway;
use opengt4_pack::v2::PackV2Reader;
use opengt4_sim::physics::{CarSpecs, DriveInput};
use opengt4_sim::race::{AiDifficulty, RaceEntry, RaceMode, RacePhase, RaceSession};

#[test]
fn packed_courses_collision_and_unstick_torture() {
    let Ok(pack_dir) = std::env::var("OPENGT4_TORTURE_PACK") else {
        return;
    };
    let reader = PackV2Reader::open(Path::new(&pack_dir))
        .expect("open pack")
        .expect("expected og4-v2 pack");
    let mut courses = reader.list_courses();
    // Optional comma-separated course filter for targeted re-runs (`OPENGT4_TORTURE_ONLY=a,b`).
    if let Ok(only) = std::env::var("OPENGT4_TORTURE_ONLY") {
        let keep: Vec<&str> = only.split(',').map(str::trim).filter(|s| !s.is_empty()).collect();
        if !keep.is_empty() {
            courses.retain(|c| keep.contains(&c.as_str()));
        }
    }
    assert!(!courses.is_empty(), "no packed courses in {pack_dir}");

    let dt = 1.0 / 60.0;
    let specs = CarSpecs::default();
    let mut failures: Vec<String> = Vec::new();

    for cid in &courses {
        let baked = reader
            .load_course(cid)
            .expect("load course")
            .expect("course missing");
        let mut runway = Runway::parse(&baked.rnw4_bytes).expect("parse RNW4");
        runway.infer_condition(cid);

        // 1. Aggressive wall-slamming & anti-wedge torture (6 cars, 60 s = 3600 frames):
        //    Alternates hard left wall slams, hard right wall slams, and straight-ahead crashes.
        let mut entries = Vec::new();
        for i in 0..6 {
            entries.push(RaceEntry {
                car_id: format!("c{i}"),
                display_name: format!("C{i}"),
                paint_index: 0,
                gpu_slot: i,
                specs,
                is_player: i == 0,
            });
        }
        let mut sess = RaceSession::new(
            cid.clone(),
            cid.clone(),
            runway.clone(),
            RaceMode::ArcadeRace,
            AiDifficulty::Normal,
            3,
            entries,
            true,
            true,
            true,
            true,
        );
        // A subset course may have fewer native slots than the six-car field.
        // Any overlapping start would give the contact solver a false impulse.
        for (i, racer) in sess.racers.iter().enumerate() {
            for other in &sess.racers[..i] {
                let a = racer.state.pos;
                let b = other.state.pos;
                let separation = (a[0] - b[0]).hypot(a[2] - b[2]);
                if separation < 1.68 && (a[1] - b[1]).abs() < 2.0 {
                    failures.push(format!("course {cid}: overlapping grid slot {i}, distance {separation:.2} m"));
                }
            }
        }
        sess.phase = RacePhase::Racing;

        let mut player_off_ground = 0usize;
        let mut ai_off_ground = 0usize;
        let mut stuck_run = 0usize;
        let mut max_stuck_run = 0usize;
        let mut wall_hits = 0usize;
        let mut max_car_overlap = 0.0f32;
        let mut worst_stuck_pos = [0.0f32; 3];
        let mut worst_stuck_info = String::new();

        for f in 0..3600usize {
            // Cycle every 4 seconds: hard left into wall, full straight, hard right into wall, straight.
            let phase = (f / 240) % 4;
            let steer = match phase {
                0 => -1.0,
                1 => 0.0,
                2 => 1.0,
                _ => 0.35,
            };
            let input = DriveInput {
                throttle: 1.0,
                steer,
                ..Default::default()
            };
            let events = sess.update(dt, input);

            for (ri, r) in sess.racers.iter().enumerate() {
                let p = r.state.pos;
                assert!(
                    p[0].is_finite() && p[1].is_finite() && p[2].is_finite(),
                    "course {cid} racer {ri} frame {f} NaN pos={p:?}"
                );
                let has_ground = sess
                    .runway
                    .sample_ground(p[0], p[2], p[1] + 1.5)
                    .or_else(|| sess.runway.sample_ground(p[0] + 0.35, p[2], p[1] + 1.5))
                    .or_else(|| sess.runway.sample_ground(p[0] - 0.35, p[2], p[1] + 1.5))
                    .or_else(|| sess.runway.sample_ground(p[0], p[2] + 0.35, p[1] + 1.5))
                    .or_else(|| sess.runway.sample_ground(p[0], p[2] - 0.35, p[1] + 1.5))
                    .is_some();
                if !has_ground {
                    if std::env::var("OPENGT4_TORTURE_TRACE").is_ok() && f % 30 == 0 {
                        eprintln!(
                            "  [offg {cid}] f={f} racer={ri} pos=({:.1},{:.1},{:.1}) v={:.0} prog={:.0} spd={:.1} wedge={:.2}",
                            p[0], p[1], p[2], r.v_coord, r.total_progress, r.state.speed_mps, r.state.wedge_timer
                        );
                    }
                    if ri == 0 {
                        player_off_ground += 1;
                    } else {
                        ai_off_ground += 1;
                    }
                }
            }
            let pl = &sess.racers[0].state;
            if pl.last_impact > 0.15 {
                wall_hits += 1;
            }
            if f > 90 && pl.speed_mps < 2.2 {
                stuck_run += 1;
                if stuck_run > max_stuck_run {
                    max_stuck_run = stuck_run;
                    worst_stuck_pos = pl.pos;
                    if stuck_run == 120 {
                        let w3 = sess.runway.resolve_walls_swept(
                            pl.pos[0], pl.pos[2], pl.pos[0], pl.pos[2], pl.pos[1], 1.1,
                        );
                        let pf = pl.forward();
                        let wf = sess.runway.resolve_walls_swept(
                            pl.pos[0] + pf[0] * 1.2, pl.pos[2] + pf[2] * 1.2,
                            pl.pos[0] + pf[0] * 1.2, pl.pos[2] + pf[2] * 1.2,
                            pl.pos[1], 1.0,
                        );
                        worst_stuck_info = format!(
                            "f={f} spd={:.2} vel=({:.2},{:.2}) yaw={:.2} yr={:.2} gear={} rpm={:.0} steer={steer:.2} surf={:?} gn={:?} w_c={:?} w_f={:?}",
                            pl.speed_mps,
                            pl.vel[0],
                            pl.vel[2],
                            pl.yaw,
                            pl.yaw_rate,
                            pl.gear,
                            pl.rpm,
                            pl.surface,
                            pl.ground_normal,
                            w3,
                            wf,
                        );
                    }
                }
            } else {
                stuck_run = 0;
            }
            // Check pairwise center proximity to detect deep car-on-car clipping.
            for a in 0..sess.racers.len() {
                for b in (a + 1)..sess.racers.len() {
                    let pa = sess.racers[a].state.pos;
                    let pb = sess.racers[b].state.pos;
                    if (pa[1] - pb[1]).abs() > 2.0 {
                        continue;
                    }
                    let d = ((pa[0] - pb[0]).powi(2) + (pa[2] - pb[2]).powi(2)).sqrt();
                    let min_clear = 1.68;
                    if d < min_clear {
                        max_car_overlap = max_car_overlap.max(min_clear - d);
                    }
                }
            }
            // After a sprint finish, the AI takes over and parks in the run-off.
            // Start another active run so all 3,600 ticks exercise driving inputs.
            if events.player_finished && !sess.runway.is_circuit {
                assert_eq!(sess.phase, RacePhase::Finished);
                assert!(sess.player().finished && sess.player().v_coord > 50.0);
                sess.restart(true);
                sess.phase = RacePhase::Racing;
                assert!(!sess.player().finished);
                stuck_run = 0;
            }
        }

        // 2. Cruise for at least 90 seconds on circuits and continue to one
        // full lap. A repeated recovery can move at speed yet never leave a turn.
        let mut clean = RaceSession::new(
            cid.clone(),
            cid.clone(),
            runway,
            RaceMode::FreeRun,
            AiDifficulty::Normal,
            2,
            vec![RaceEntry {
                car_id: "cruise".into(),
                display_name: "Cruise".into(),
                paint_index: 0,
                gpu_slot: 0,
                specs,
                is_player: false,
            }],
            true,
            true,
            true,
            true,
        );
        clean.phase = RacePhase::Racing;
        let mut cruise_stuck = 0usize;
        let mut cruise_max_stuck = 0usize;
        let mut cruise_off_ground = 0usize;
        let p2p_finish = (!clean.runway.is_circuit).then(|| clean.runway.track_length * 0.80);
        let goal = p2p_finish.unwrap_or(clean.runway.track_length);
        let frame_limit = ((goal / 7.0 + 45.0) / dt).ceil().clamp(5400.0, 216000.0) as usize;
        let mut progress_at_90s = None;
        for f in 0..frame_limit {
            clean.update(dt, DriveInput::default());
            if f == 5399 {
                progress_at_90s = Some(clean.racers[0].total_progress);
            }
            // Point-to-point stages end at the finish barrier: stop the cruise check there.
            if p2p_finish.is_some_and(|fin| clean.racers[0].total_progress >= fin) {
                break;
            }
            let st = &clean.racers[0].state;
            if f > 90 && st.speed_mps < 2.5 {
                cruise_stuck += 1;
                cruise_max_stuck = cruise_max_stuck.max(cruise_stuck);
            } else {
                cruise_stuck = 0;
            }
            if clean.runway.sample_ground(st.pos[0], st.pos[2], st.pos[1] + 1.5).is_none() {
                cruise_off_ground += 1;
                if std::env::var("OPENGT4_TORTURE_TRACE").is_ok() && cruise_off_ground % 20 == 1 {
                    let below = clean.runway.sample_ground(st.pos[0], st.pos[2], st.pos[1] + 40.0);
                    eprintln!(
                        "  [coffg {cid}] f={f} pos=({:.1},{:.2},{:.1}) v={:.0} spd={:.1} ground_above40={:?}",
                        st.pos[0], st.pos[1], st.pos[2], clean.racers[0].v_coord, st.speed_mps,
                        below.map(|h| h.y)
                    );
                }
            }
            if f >= 5399 && clean.racers[0].total_progress >= goal {
                break;
            }
            if std::env::var("OPENGT4_TORTURE_TRACE").is_ok() && f % 60 == 0 {
                let r = &clean.racers[0];
                eprintln!(
                    "  [trace {cid}] t={:>3}s pos=({:.0},{:.1},{:.0}) spd={:.1} v={:.0} prog={:.0} lap={} surf={:?} ww={}",
                    f / 60, st.pos[0], st.pos[1], st.pos[2], st.speed_mps, r.v_coord, r.total_progress, r.lap, st.surface, r.wrong_way
                );
            }
        }
        let cruise_dist = clean.racers[0].total_progress;
        eprintln!(
            "[TORTURE {cid:14}] circuit={} wall_hits={wall_hits:4} max_stuck={:.2}s@{:?} ({worst_stuck_info}) off_g=(pl:{player_off_ground},ai:{ai_off_ground}) car_ov={max_car_overlap:.3}m | cruise: dist={cruise_dist:.0}m/{:.0}m max_stuck={:.2}s off_g={cruise_off_ground}",
            clean.runway.is_circuit,
            max_stuck_run as f32 * dt,
            worst_stuck_pos,
            clean.runway.track_length,
            cruise_max_stuck as f32 * dt,
        );

        if max_stuck_run >= 130 {
            failures.push(format!(
                "course {cid}: player wedged for {:.2}s at {:?} ({worst_stuck_info})",
                max_stuck_run as f32 * dt,
                worst_stuck_pos
            ));
        }
        if player_off_ground > 0 || ai_off_ground > 0 || cruise_off_ground > 0 {
            failures.push(format!(
                "course {cid}: escaped road geometry off_g=(pl:{player_off_ground}, ai:{ai_off_ground}, cruise:{cruise_off_ground})"
            ));
        }
        let min_cruise_dist = match p2p_finish {
            Some(fin) => fin.min(1250.0),
            None => (clean.runway.track_length * 0.45).min(1250.0),
        };
        if cruise_dist < goal {
            failures.push(format!(
                "course {cid}: incomplete cruise {cruise_dist:.1}m of {goal:.1}m"
            ));
        }
        let early_dist = progress_at_90s.unwrap_or(cruise_dist);
        if cruise_max_stuck >= 90 || early_dist <= min_cruise_dist {
            failures.push(format!(
                "course {cid}: cruise stalled max_stuck={:.2}s initial={early_dist:.0}m (min={min_cruise_dist:.0}m)",
                cruise_max_stuck as f32 * dt
            ));
        }
    }
    assert!(failures.is_empty(), "TORTURE FAILURES:\n{}", failures.join("\n"));
}
