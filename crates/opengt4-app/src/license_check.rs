//! Headless end-to-end check against a locally supplied catalog, including subset packs.
use super::{configure_license, load_car_any, load_course_asset, resolve_car_specs};
use crate::gtmode::{CareerRaceKind, GtAction, GtInput, GtModeController, KeyBindings};
use crate::gtmode_ui::GtSubPage;
use opengt4_formats::{runway::Runway, specdb::SpecDatabase, AssetSource};
use opengt4_pack::v2::PackV2Reader;
use opengt4_sim::career::CareerState;
use opengt4_sim::physics::DriveInput;
use opengt4_sim::race::{LicenseRule, RaceEntry, RaceMode, RacePhase, RaceSession};
use opengt4_sim::SimCatalog;

pub fn run(
    source: &AssetSource,
    pack: Option<&PackV2Reader>,
    catalog: &SimCatalog,
    db: Option<&SpecDatabase>,
) -> Result<(), String> {
    let db = db.ok_or("missing SpecDB")?;
    if db.licenses.is_empty() || catalog.cars.is_empty() || catalog.courses.is_empty() {
        return Err("licenses, cars and courses are required".into());
    }
    let mut career = CareerState::default();
    let mut keys = KeyBindings::default();
    let mut menu = GtModeController::new(&catalog.cars, Some(db), &career);
    menu.page = GtSubPage::Licenses;
    let mut label = String::new();
    let mut dirty = false;
    let right = GtInput {
        right: true,
        ..Default::default()
    };
    for tab in 0..7 {
        let frame = menu.build_frame(
            &career,
            &keys,
            &catalog.cars,
            &catalog.courses,
            Some(db),
            None,
            None,
            false,
            &mut label,
        );
        let tabs = frame.tabs.ok_or("missing license tabs")?;
        if tabs.active != tab || tabs.labels.len() != 7 {
            return Err(format!("license tab navigation failed at {tab}"));
        }
        menu.handle_input(
            &right,
            &mut career,
            &mut keys,
            &catalog.cars,
            &catalog.courses,
            Some(db),
            false,
            &mut dirty,
        );
    }
    if menu.tab != 0 || dirty {
        return Err("tab traversal changed career or did not wrap".into());
    }
    let mut stops = 0;
    let mut counts = [0usize; 6];
    let (mut exact_cars, mut exact_tracks, mut sections, mut guides, mut rolling) = (0, 0, 0, 0, 0);
    let mut errors = Vec::new();
    for test in &db.licenses {
        menu.tab = test.tier as usize;
        menu.sel = counts[menu.tab];
        counts[menu.tab] += 1;
        let input = GtInput {
            confirm: true,
            ..GtInput::default()
        };
        let action = menu.handle_input(
            &input,
            &mut career,
            &mut keys,
            &catalog.cars,
            &catalog.courses,
            Some(db),
            false,
            &mut dirty,
        );
        let GtAction::Launch(req) = action else {
            return Err(format!("{} did not launch", test.code));
        };
        if !matches!(&req.kind, CareerRaceKind::License{test: selected} if selected.code == test.code)
            || req.mode != RaceMode::LicenseTest
        {
            return Err(format!("{} selected the wrong test", test.code));
        }
        let car = load_car_any(source, pack, catalog, Some(db), &req.car_id, req.paint_idx, false)?;
        let specs = resolve_car_specs(Some(db), car.name(), car.bounds(), car.wheels())
            .with_tuning(&req.tuning);
        if db
            .car(car.name())
            .is_some_and(|r| Some(&r.label) == test.loaner_car_label.as_ref())
        {
            exact_cars += 1;
        }
        let runway = if let Some(pack) = pack {
            let course = pack
                .load_course(&req.course_id)
                .map_err(|e| e.to_string())?
                .ok_or("missing packed course")?;
            Runway::parse(&course.rnw4_bytes).map_err(|e| format!("{} {e}", req.course_id))?
        } else {
            load_course_asset(source, catalog, &req.course_id)?.runway
        };
        if req.course_id == test.course_code {
            exact_tracks += 1;
            if let Some(id) = test.settings.and_then(|s| s.section) {
                if runway
                    .license_sections
                    .get(id as usize)
                    .is_some_and(Option::is_some)
                {
                    sections += 1;
                } else {
                    errors.push(format!("{} missing section {id}", test.code));
                }
            }
        }
        let entries = (0..req.laps)
            .map(|i| RaceEntry {
                car_id: req.car_id.clone(),
                display_name: String::new(),
                paint_index: req.paint_idx,
                gpu_slot: 0,
                specs,
                is_player: i + 1 == req.laps,
            })
            .collect();
        let mut sess = RaceSession::new(
            req.course_id,
            String::new(),
            runway,
            req.mode,
            req.difficulty,
            req.laps,
            entries,
            true,
            true,
            true,
            true,
        );
        configure_license(source, &mut sess, test);
        let cfg = sess
            .license_cfg
            .as_ref()
            .ok_or("missing license configuration")?;
        let speed = cfg.start_speed_kmh;
        let rule = cfg.rule;
        if speed > 0 {
            rolling += 1;
        }
        if matches!(cfg.rule, LicenseRule::PaceCar) {
            guides += 1;
            if sess.pace_car_idx.is_none() {
                errors.push(format!("{} missing guide", test.code));
            } else if sess.course_id == test.course_code {
                let gold = cfg.target_times[0];
                match sess.guide_finish_time() {
                    Some(t) if t > 0.0 && t < gold => {
                        println!("GUIDE {} crossing={t:.3} gold={gold:.3}", test.code);
                    }
                    _ => errors.push(format!("{} no guide crossing ahead of gold", test.code)),
                }
            }
        }
        let start = sess.player().state.pos;
        if sess.course_id == test.course_code
            && !sess.runway.road_tris.is_empty()
            && sess
                .runway
                .sample_ground(start[0], start[2], start[1])
                .is_none_or(|h| !h.surface.is_drivable() || (h.y - start[1]).abs() > 2.0)
        {
            errors.push(format!("{} unsupported starting position", test.code));
        }
        if (sess.player().state.speed_kmh() - f32::from(speed)).abs() > 0.1
            || !(cfg.target_dist_m > 0.0 && cfg.target_dist_m.is_finite())
            || test.medal_times_sec.is_some_and(|t| t != cfg.target_times)
        {
            errors.push(format!("{} invalid targets or speed", test.code));
        }
        for _ in 0..60 {
            sess.update(
                1.0 / 60.0,
                DriveInput {
                    throttle: 1.0,
                    ..Default::default()
                },
            );
        }
        // Open fields can have just one ribbon point. Their objective is a count
        // or a world-space parking bay. Check actual vehicle displacement there.
        let pos = sess.player().state.pos;
        let progress = match rule {
            LicenseRule::KnockDown { .. } | LicenseRule::ConeStop { .. } => {
                (pos[0] - start[0]).hypot(pos[2] - start[2])
            }
            _ => sess.player().total_progress,
        };
        if !progress.is_finite() || progress <= 0.0 || sess.license_failed.is_some() {
            errors.push(format!(
                "{} launch {progress:.2}m {:?}",
                test.code, sess.license_failed
            ));
        }
        if let LicenseRule::BrakingZone {
            stop_start_m,
            stop_end_m,
        } = rule
        {
            if sess.course_id == test.course_code {
                // Closed-loop speed control, using only normal throttle and brake inputs.
                // Aim at the middle of the box and leave room for the stopping transient.
                let target = 0.5 * (stop_start_m + stop_end_m);
                for _ in 0..3600 {
                    let p = sess.player();
                    let remaining = (target - p.total_progress).max(0.0);
                    let target_speed = (2.0 * 7.0 * remaining).sqrt();
                    let error = target_speed - p.state.speed_mps;
                    let input = DriveInput {
                        throttle: error.clamp(0.0, 1.0),
                        brake: if remaining < 0.5 {
                            1.0
                        } else {
                            (-error * 0.7).clamp(0.0, 1.0)
                        },
                        ..Default::default()
                    };
                    if sess.update(1.0 / 60.0, input).player_finished {
                        break;
                    }
                }
                let p = sess.player();
                if !p.finished
                    || sess.license_failed.is_some()
                    || !(stop_start_m..=stop_end_m).contains(&p.total_progress)
                    || p.state.speed_mps >= 0.35
                {
                    errors.push(format!(
                        "{} stop at {:.1}m, {:.1}km/h {:?}",
                        test.code,
                        p.total_progress,
                        p.state.speed_kmh(),
                        sess.license_failed
                    ));
                } else {
                    stops += 1;
                    let medal = sess.license_cfg.as_ref().unwrap().medal(p.finish_time);
                    println!(
                        "STOP {} at={:.1}m time={:.3} medal={medal}",
                        test.code, p.total_progress, p.finish_time
                    );
                }
            }
        }
        sess.restart(true);
        if sess.phase != RacePhase::Countdown
            || sess.player().state.pos != start
            || sess.player().total_progress != 0.0
            || sess.license_failed.is_some()
        {
            errors.push(format!("{} bad restart", test.code));
        }
    }
    println!("LICENSE tabs=7 stops={stops} tests={} tiers={counts:?} exact_cars={exact_cars} exact_courses={exact_tracks} sections={sections} guides={guides} rolling={rolling} failures={}",db.licenses.len(),errors.len());
    if !errors.is_empty() {
        return Err(errors.join("\n"));
    }
    Ok(())
}
