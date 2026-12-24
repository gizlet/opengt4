//! Authentic disc in-race HUD artwork (`race_display/gt4/*/display.gpb`) and
//! twin-pod analog gauge cluster, broadcast timers, minimap markers, and replay
//! watermarks rendered via `Hud2D`.

use opengt4_formats::gpb::{Gpb2Archive, GpbImage};
use opengt4_formats::runway::SurfaceKind;
use opengt4_formats::AssetSource;
use opengt4_gfx::{Hud2D, Renderer};
use opengt4_sim::race::{format_lap_time, RaceMode, RacePhase, RaceSession};

use crate::ui::UiSprite;

/// One calibrated analog tachometer dial face from `display.gpb`.
#[derive(Debug, Clone, Copy)]
pub struct TachDialFace {
    pub sprite: UiSprite,
    pub min_rpm: f32,
    pub max_rpm: f32,
    pub start_deg: f32,
    pub end_deg: f32,
}

/// Uploaded GPU textures from `race_display/gt4/*/display.gpb` (all 72 sprites supported).
#[derive(Default)]
pub struct RaceHudArt {
    pub panel_base: Option<UiSprite>,
    pub gear_base: Option<UiSprite>,
    pub pedals: Option<UiSprite>,
    pub pedal_bar: Option<UiSprite>,
    pub g_meter_base: Option<UiSprite>,
    pub g_meter_point: Option<UiSprite>,
    pub fuel_bg: Option<UiSprite>,
    pub fuel_fill: Option<UiSprite>,
    pub nos_bg: Option<UiSprite>,
    pub nos_fill: Option<UiSprite>,
    pub boost: Option<UiSprite>,
    pub tire_wear: Option<UiSprite>,
    pub kmph: Option<UiSprite>,
    pub rev_bar: Option<UiSprite>,
    pub sign_asm: Option<UiSprite>,
    pub sign_brake: Option<UiSprite>,
    pub sign_oil: Option<UiSprite>,
    pub speed_240: Option<UiSprite>,
    pub speed_320: Option<UiSprite>,
    pub tach_dials: Vec<TachDialFace>,
    pub position_lbl: Option<UiSprite>,
    pub position_base: Option<UiSprite>,
    pub lap_lbl: Option<UiSprite>,
    pub total_time_lbl: Option<UiSprite>,
    pub best_time_lbl: Option<UiSprite>,
    pub last_time_lbl: Option<UiSprite>,
    pub mark_podium: [Option<UiSprite>; 3],
    pub point_player: Option<UiSprite>,
    pub point_rival: Option<UiSprite>,
    pub wrongway: Option<UiSprite>,
    pub replay_badge: Option<UiSprite>,
    pub logo_mini: Option<UiSprite>,
}

fn upload(renderer: &mut Renderer, img: Option<GpbImage>, label: &str) -> Option<UiSprite> {
    let img = img?;
    let tex = renderer
        .create_ui_texture(img.width, img.height, &img.rgba, label)
        .ok()?;
    Some(UiSprite {
        tex,
        w: img.width,
        h: img.height,
    })
}

impl RaceHudArt {
    pub fn load_from_source(source: &AssetSource, renderer: &mut Renderer) -> Self {
        let mut art = Self::default();
        let Some(path) = source
            .list_paths()
            .iter()
            .find(|p| p.starts_with("race_display/") && p.ends_with("/display.gpb"))
        else {
            return art;
        };
        let Ok(bytes) = source.read_file(path) else {
            return art;
        };
        let Ok(arc) = Gpb2Archive::parse(bytes) else {
            return art;
        };

        art.panel_base = upload(renderer, arc.decode_image("/panel_base.png"), "hud_panel");
        art.gear_base = upload(renderer, arc.decode_image("/gear_base.png"), "hud_gear");
        art.pedals = upload(renderer, arc.decode_image("/pedals.png"), "hud_pedals");
        art.pedal_bar = upload(renderer, arc.decode_image("/pedal_bar.png"), "hud_pbar");
        art.g_meter_base = upload(renderer, arc.decode_image("/g_meter_base.png"), "hud_gbase");
        art.g_meter_point = upload(renderer, arc.decode_image("/g_meter_point.png"), "hud_gpt");
        art.fuel_bg = upload(renderer, arc.decode_image("/fuel_a0.png"), "hud_fuel0");
        art.fuel_fill = upload(renderer, arc.decode_image("/fuel_a1.png"), "hud_fuel1");
        art.nos_bg = upload(renderer, arc.decode_image("/nos_a0.png"), "hud_nos0");
        art.nos_fill = upload(renderer, arc.decode_image("/nos_a1.png"), "hud_nos1");
        art.boost = upload(renderer, arc.decode_image("/boost.png"), "hud_boost");
        art.tire_wear = upload(renderer, arc.decode_image("/tire_wear.png"), "hud_tires");
        art.kmph = upload(renderer, arc.decode_image("/kmph.png"), "hud_kmph");
        art.rev_bar = upload(renderer, arc.decode_image("/rev_bar.png"), "hud_revbar");
        art.sign_asm = upload(renderer, arc.decode_image("/sign_asm.png"), "hud_asm");
        art.sign_brake = upload(renderer, arc.decode_image("/sign_brake.png"), "hud_brk");
        art.sign_oil = upload(renderer, arc.decode_image("/sign_oil.png"), "hud_oil");
        art.speed_240 = upload(renderer, arc.decode_image("/speed_240km.png"), "hud_spd240");
        art.speed_320 = upload(renderer, arc.decode_image("/speed_320km.png"), "hud_spd320");

        // Calibrated dial sweep angles measured directly from the disc dial textures:
        // `0` starts at lower-left (~168°), top is 270°, max sits at lower-right (~386°).
        const TACH_SPECS: &[(&str, f32, f32, f32, f32)] = &[
            ("/rev_5000.png", 0.0, 5_000.0, 174.0, 386.0),
            ("/rev_6000.png", 1_000.0, 6_000.0, 174.0, 386.0),
            ("/rev_7000.png", 0.0, 7_000.0, 172.0, 386.0),
            ("/rev_8000.png", 1_000.0, 8_000.0, 172.0, 386.0),
            ("/rev_9000.png", 1_000.0, 9_000.0, 172.0, 386.0),
            ("/rev_10000.png", 0.0, 10_000.0, 172.0, 386.0),
            ("/rev_12000.png", 2_000.0, 12_000.0, 172.0, 386.0),
            ("/rev_18000.png", 2_000.0, 18_000.0, 172.0, 386.0),
        ];
        for &(suf, min_rpm, max_rpm, start_deg, end_deg) in TACH_SPECS {
            if let Some(sp) = upload(renderer, arc.decode_image(suf), "hud_tach") {
                art.tach_dials.push(TachDialFace {
                    sprite: sp,
                    min_rpm,
                    max_rpm,
                    start_deg,
                    end_deg,
                });
            }
        }

        art.position_lbl = upload(renderer, arc.decode_image("/position.png"), "hud_pos");
        art.position_base = upload(renderer, arc.decode_image("/position_base.png"), "hud_posbg");
        art.lap_lbl = upload(renderer, arc.decode_image("/lap.png"), "hud_lap");
        art.total_time_lbl = upload(renderer, arc.decode_image("/total_time.png"), "hud_tot");
        art.best_time_lbl = upload(renderer, arc.decode_image("/best_time.png"), "hud_best");
        art.last_time_lbl = upload(renderer, arc.decode_image("/last_time.png"), "hud_last");
        art.mark_podium[0] = upload(renderer, arc.decode_image("/mark_1st.png"), "hud_1st");
        art.mark_podium[1] = upload(renderer, arc.decode_image("/mark_2nd.png"), "hud_2nd");
        art.mark_podium[2] = upload(renderer, arc.decode_image("/mark_3rd.png"), "hud_3rd");
        art.point_player = upload(renderer, arc.decode_image("/point_target.png"), "hud_pt_p");
        art.point_rival = upload(renderer, arc.decode_image("/point_rival.png"), "hud_pt_r");
        art.wrongway = upload(renderer, arc.decode_image("wrongway.png"), "hud_wrong");
        art.replay_badge = upload(renderer, arc.decode_image("/replay.png"), "hud_replay");
        art.logo_mini = upload(renderer, arc.decode_image("/gt_logo_mini.png"), "hud_logo");
        art
    }

    pub fn is_loaded(&self) -> bool {
        self.panel_base.is_some()
    }

    pub fn pick_tach_dial(&self, rev_limit_rpm: f32) -> Option<TachDialFace> {
        self.tach_dials
            .iter()
            .find(|d| d.max_rpm >= rev_limit_rpm * 0.96)
            .or_else(|| self.tach_dials.last())
            .copied()
    }

    pub fn destroy(&mut self, renderer: &mut Renderer) {
        let mut kill = |slot: &mut Option<UiSprite>| {
            if let Some(sp) = slot.take() {
                renderer.destroy_ui_texture(sp.tex);
            }
        };
        kill(&mut self.panel_base);
        kill(&mut self.gear_base);
        kill(&mut self.pedals);
        kill(&mut self.pedal_bar);
        kill(&mut self.g_meter_base);
        kill(&mut self.g_meter_point);
        kill(&mut self.fuel_bg);
        kill(&mut self.fuel_fill);
        kill(&mut self.nos_bg);
        kill(&mut self.nos_fill);
        kill(&mut self.boost);
        kill(&mut self.tire_wear);
        kill(&mut self.kmph);
        kill(&mut self.rev_bar);
        kill(&mut self.sign_asm);
        kill(&mut self.sign_brake);
        kill(&mut self.sign_oil);
        kill(&mut self.speed_240);
        kill(&mut self.speed_320);
        kill(&mut self.position_lbl);
        kill(&mut self.position_base);
        kill(&mut self.lap_lbl);
        kill(&mut self.total_time_lbl);
        kill(&mut self.best_time_lbl);
        kill(&mut self.last_time_lbl);
        for slot in &mut self.mark_podium {
            kill(slot);
        }
        kill(&mut self.point_player);
        kill(&mut self.point_rival);
        kill(&mut self.wrongway);
        kill(&mut self.replay_badge);
        kill(&mut self.logo_mini);
        drop(kill);
        for d in self.tach_dials.drain(..) {
            renderer.destroy_ui_texture(d.sprite.tex);
        }
    }
}

/// Draw the authentic top-left Position + Lap + Course floating header using `display.gpb`.
#[allow(clippy::too_many_arguments)]
pub fn draw_authentic_top_headers(
    hud: &mut Hud2D,
    fw: f32,
    fh: f32,
    race: &RaceSession,
    art: &RaceHudArt,
    zh: bool,
    muted: bool,
    bgm_label: Option<&str>,
) -> f32 {
    let ui_s = (fh / 480.0).clamp(0.85, 2.2);
    let p = race.player();
    let st = p.state;

    // Subtle soft top vignette so metallic white headers pop cleanly against bright sky.
    hud.rect_vgrad(0.0, 0.0, fw, 64.0 * ui_s, [0.0, 0.0, 0.0, 0.42], [0.0, 0.0, 0.0, 0.0]);

    // === Top-Left: Position & Lap (`position.png`, `position_base.png`, `lap.png`, `race.fnt`) ===
    let lx = 14.0 * ui_s;
    let ly = 10.0 * ui_s;
    if race.mode == RaceMode::ArcadeRace {
        if let Some(sp) = art.position_lbl {
            hud.sprite(sp.tex, lx, ly, sp.w as f32 * 0.78 * ui_s, sp.h as f32 * 0.78 * ui_s, 0.0, 0.0, 1.0, 1.0, [1.0; 4]);
        }
        if let Some(pb) = art.position_base {
            hud.sprite(pb.tex, lx + 2.0 * ui_s, ly + 16.0 * ui_s, pb.w as f32 * 0.86 * ui_s, pb.h as f32 * 0.80 * ui_s, 0.0, 0.0, 1.0, 1.0, [1.0, 1.0, 1.0, 0.88]);
        }
        let pos_num = format!("{}", p.rank);
        let pos_den = format!("/{}", race.racers.len());
        hud.race_num(1, &pos_num, lx + 10.0 * ui_s, ly + 19.0 * ui_s, 24.0 * ui_s, [1.0, 0.90, 0.34, 1.0]);
        let pw = hud.race_num_width(1, &pos_num, 24.0 * ui_s);
        hud.race_num(0, &pos_den, lx + 12.0 * ui_s + pw, ly + 28.0 * ui_s, 13.5 * ui_s, [0.88, 0.92, 0.96, 0.94]);

        if p.rank >= 1 && p.rank <= 3 {
            if let Some(tr_sp) = art.mark_podium[(p.rank - 1) as usize] {
                hud.sprite(
                    tr_sp.tex,
                    lx + 62.0 * ui_s,
                    ly + 19.0 * ui_s,
                    tr_sp.w as f32 * 0.68 * ui_s,
                    tr_sp.h as f32 * 0.68 * ui_s,
                    0.0,
                    0.0,
                    1.0,
                    1.0,
                    [1.0; 4],
                );
            }
        }

        let lap_x = lx + 96.0 * ui_s;
        if let Some(sp) = art.lap_lbl {
            hud.sprite(sp.tex, lap_x, ly, sp.w as f32 * 0.78 * ui_s, sp.h as f32 * 0.78 * ui_s, 0.0, 0.0, 1.0, 1.0, [1.0; 4]);
        }
        let lap_num = format!("{}", p.lap.min(race.total_laps));
        let lap_den = format!("/{}", race.total_laps);
        hud.race_num(1, &lap_num, lap_x + 2.0 * ui_s, ly + 19.0 * ui_s, 24.0 * ui_s, [1.0, 1.0, 1.0, 1.0]);
        let lw = hud.race_num_width(1, &lap_num, 24.0 * ui_s);
        hud.race_num(0, &lap_den, lap_x + 4.0 * ui_s + lw, ly + 28.0 * ui_s, 13.5 * ui_s, [0.88, 0.92, 0.96, 0.94]);
    } else {
        if let Some(sp) = art.lap_lbl {
            hud.sprite(sp.tex, lx, ly, sp.w as f32 * 0.82 * ui_s, sp.h as f32 * 0.82 * ui_s, 0.0, 0.0, 1.0, 1.0, [1.0; 4]);
        }
        hud.race_num(1, &format!("{}", p.lap), lx + 4.0 * ui_s, ly + 19.0 * ui_s, 24.0 * ui_s, [1.0, 1.0, 1.0, 1.0]);
    }

    let crs_fit = hud.truncate_text(&race.course_name, 1.05 * ui_s, 190.0 * ui_s);
    hud.text_plain_ttf(&crs_fit, lx + 3.0 * ui_s, ly + 50.0 * ui_s, 1.05 * ui_s, [0.0, 0.0, 0.0, 0.78]);
    hud.text_plain_ttf(&crs_fit, lx + 2.0 * ui_s, ly + 49.0 * ui_s, 1.05 * ui_s, [0.92, 0.94, 0.98, 0.94]);

    // === Top-Right: Total Time / Best Lap / Lap Time (`total_time.png`, `best_time.png`, `last_time.png`) ===
    let rx = fw - 14.0 * ui_s;
    let ry = 10.0 * ui_s;
    if let Some(sp) = art.total_time_lbl {
        let tw = sp.w as f32 * 0.72 * ui_s;
        let th = sp.h as f32 * 0.72 * ui_s;
        hud.sprite(sp.tex, rx - 94.0 * ui_s - tw, ry + 1.0 * ui_s, tw, th, 0.0, 0.0, 1.0, 1.0, [1.0; 4]);
    }
    hud.race_num_right(0, &format_lap_time(race.race_clock), rx, ry - 1.0 * ui_s, 15.5 * ui_s, [1.0, 1.0, 1.0, 1.0]);

    if let Some(sp) = art.best_time_lbl {
        let tw = sp.w as f32 * 0.72 * ui_s;
        let th = sp.h as f32 * 0.72 * ui_s;
        hud.sprite(sp.tex, rx - 94.0 * ui_s - tw, ry + 19.0 * ui_s, tw, th, 0.0, 0.0, 1.0, 1.0, [1.0; 4]);
    }
    let best_s = p
        .best_lap
        .map(format_lap_time)
        .unwrap_or_else(|| "-:--.---".to_string());
    hud.race_num_right(0, &best_s, rx, ry + 17.0 * ui_s, 14.0 * ui_s, [0.58, 0.98, 0.68, 1.0]);

    if p.lap_time > 0.01 && p.lap > 1 {
        if let Some(sp) = art.last_time_lbl {
            let tw = sp.w as f32 * 0.72 * ui_s;
            let th = sp.h as f32 * 0.72 * ui_s;
            hud.sprite(sp.tex, rx - 94.0 * ui_s - tw, ry + 36.0 * ui_s, tw, th, 0.0, 0.0, 1.0, 1.0, [1.0; 4]);
        }
        hud.race_num_right(0, &format_lap_time(p.lap_time), rx, ry + 34.0 * ui_s, 13.0 * ui_s, [0.88, 0.92, 0.98, 0.94]);
    }

    // Subtle BGM / AT-MT tag beneath minimap (drawn by caller at top-right).
    let _ = (zh, muted, bgm_label, st);
    ly + 66.0 * ui_s
}

/// Draw the authentic GT4 HUD bottom instrument layout:
/// - **Chase / ChaseFar**: unobstructed split PS2 GT4 Chase HUD — bottom-left vertical red/blue
///   Brake/Throttle bars + compact tire/fuel/assist indicators, bottom-center slim G-force bar,
///   bottom-right gear badge + digital speed + segmented horizontal digital tachometer bar.
/// - **Bumper / Hood**: iconic centered twin-pod analog gauge cluster (`panel_base.png` +
///   `speed_*.png` + `rev_*.png` + `pedals.png` + `gear_base.png` + `tire_wear.png` + `g_meter`).
/// Returns the cluster top Y coordinate so overlays (grid card / pit banner) avoid overlap.
pub fn draw_authentic_gauge_cluster(
    hud: &mut Hud2D,
    fw: f32,
    fh: f32,
    race: &RaceSession,
    art: &RaceHudArt,
    zh: bool,
) -> f32 {
    if matches!(
        race.camera.mode,
        opengt4_sim::race::RaceCameraMode::Chase | opengt4_sim::race::RaceCameraMode::ChaseFar
    ) {
        return draw_authentic_chase_hud(hud, fw, fh, race, art, zh);
    }
    let ui_s = (fh / 480.0).clamp(0.85, 2.2);
    let p = race.player();
    let st = p.state;

    // Anchor twin-pod bezel (`336×102` logical) bottom-center with room for the G-meter beneath!
    let base_w = 336.0 * ui_s;
    let base_h = 102.0 * ui_s;
    let bx = (fw - base_w) * 0.5;
    let by = fh - base_h - 24.0 * ui_s;

    // 1. Metallic twin-pod bezel (`panel_base.png`).
    if let Some(pb) = art.panel_base {
        hud.sprite(pb.tex, bx, by, base_w, base_h, 0.0, 0.0, 1.0, 1.0, [1.0, 1.0, 1.0, 0.96]);
    }

    // 2. Left pod: Analog Speedometer (`speed_240km.png` or `speed_320km.png`, `136×100`).
    let kmh = st.speed_kmh().max(0.0);
    let use_320 = p.specs.horsepower_ps() >= 260 || kmh > 215.0;
    let (spd_sp, spd_max) = if use_320 {
        (art.speed_320.or(art.speed_240), 320.0f32)
    } else {
        (art.speed_240.or(art.speed_320), 240.0f32)
    };
    let lpod_x = bx + 4.0 * ui_s;
    let lpod_y = by + 4.0 * ui_s;
    if let Some(sp) = spd_sp {
        hud.sprite(sp.tex, lpod_x, lpod_y, 136.0 * ui_s, 100.0 * ui_s, 0.0, 0.0, 1.0, 1.0, [1.0; 4]);
    }
    let lcx = lpod_x + 68.0 * ui_s;
    let lcy = lpod_y + 68.0 * ui_s;
    let spd_t = (kmh / spd_max).clamp(0.0, 1.04);
    let spd_ang = (144.0 + spd_t * 230.0).to_radians();
    draw_gauge_needle(hud, lcx, lcy, 53.0 * ui_s, spd_ang, ui_s, [1.0, 0.24, 0.16, 1.0]);

    // Digital speed readout tucked cleanly inside the bottom half of the left speedo pod!
    let kmh_str = format!("{}", kmh.round() as i32);
    hud.race_num_center(1, &kmh_str, lcx, lcy + 3.0 * ui_s, 20.0 * ui_s, [1.0, 1.0, 1.0, 1.0]);
    if let Some(k) = art.kmph {
        let kw = k.w as f32 * 0.92 * ui_s;
        let kh = k.h as f32 * 0.92 * ui_s;
        hud.sprite(k.tex, lcx - kw * 0.5, lcy + 23.0 * ui_s, kw, kh, 0.0, 0.0, 1.0, 1.0, [0.92, 0.95, 1.0, 0.92]);
    }

    // 3. Right pod: Calibrated Analog Tachometer (`rev_5000..18000.png`, `136×100`).
    let rpod_x = bx + 196.0 * ui_s;
    let rpod_y = by + 4.0 * ui_s;
    let rcx = rpod_x + 68.0 * ui_s;
    let rcy = rpod_y + 68.0 * ui_s;
    let max_rpm = p.specs.rev_limit_rpm.max(p.specs.redline_rpm).max(4000.0);
    if let Some(dial) = art.pick_tach_dial(max_rpm) {
        // Redline glow arc behind the printed dial face (`redline_rpm..dial.max_rpm`).
        let span = (dial.max_rpm - dial.min_rpm).max(1000.0);
        let red_t0 = ((p.specs.redline_rpm - dial.min_rpm) / span).clamp(0.55, 0.96);
        let a_red0 = (dial.start_deg + red_t0 * (dial.end_deg - dial.start_deg)).to_radians();
        let a_red1 = dial.end_deg.to_radians();
        hud.arc_ring(
            rcx,
            rcy,
            51.0 * ui_s,
            58.0 * ui_s,
            a_red0,
            a_red1,
            12,
            [0.92, 0.14, 0.12, 0.85],
        );
        hud.sprite(dial.sprite.tex, rpod_x, rpod_y, 136.0 * ui_s, 100.0 * ui_s, 0.0, 0.0, 1.0, 1.0, [1.0; 4]);
        let rpm_t = ((st.rpm - dial.min_rpm) / span).clamp(0.0, 1.04);
        let tach_ang = (dial.start_deg + rpm_t * (dial.end_deg - dial.start_deg)).to_radians();
        draw_gauge_needle(hud, rcx, rcy, 53.0 * ui_s, tach_ang, ui_s, [1.0, 0.24, 0.16, 1.0]);
    }
    // Digital RPM + surface tag softly inside lower half of tachometer pod.
    let (surf_txt, surf_col) = match st.surface {
        SurfaceKind::Asphalt => (if zh { "柏油" } else { "TARMAC" }, [0.68, 0.86, 0.74, 0.86]),
        SurfaceKind::Curb => (if zh { "路肩" } else { "CURB" }, [1.0, 0.78, 0.26, 0.94]),
        SurfaceKind::Wet => (if zh { "湿地" } else { "WET" }, [0.44, 0.82, 1.0, 0.94]),
        SurfaceKind::Dirt => (if zh { "砂石" } else { "DIRT" }, [0.90, 0.68, 0.40, 0.94]),
        SurfaceKind::Snow => (if zh { "冰雪" } else { "SNOW" }, [0.84, 0.94, 1.0, 0.94]),
        SurfaceKind::OffTrack => (if zh { "草地" } else { "OFF" }, [1.0, 0.40, 0.30, 0.96]),
    };
    hud.text_center(surf_txt, rcx, rcy + 14.0 * ui_s, 0.92 * ui_s, surf_col);

    // 4. Center Bridge: Gear Indicator (`gear_base.png` + `race.fnt` face 5) & Twin Pedals (`pedals.png`).
    let cx = bx + base_w * 0.5;
    let near_redline = st.rpm >= p.specs.redline_rpm * 0.96
        && st.gear >= 1
        && st.gear < p.specs.max_gear() as i8
        && race.phase == RacePhase::Racing;
    let shift_flash = near_redline && ((race.race_clock * 11.0) as u32) % 2 == 0;
    let gb_w = 28.0 * ui_s;
    let gb_h = 30.0 * ui_s;
    let gb_x = cx - gb_w * 0.5;
    let gb_y = by + 6.0 * ui_s;
    if let Some(gb) = art.gear_base {
        let tint = if shift_flash { [1.0, 0.42, 0.26, 0.98] } else { [0.88, 0.92, 1.0, 0.92] };
        hud.sprite(gb.tex, gb_x, gb_y, gb_w, gb_h, 0.0, 0.0, 1.0, 1.0, tint);
    } else {
        hud.rect(gb_x, gb_y, gb_w, gb_h, [0.16, 0.20, 0.28, 0.92]);
    }
    hud.race_num_center(
        5,
        st.gear_label(),
        cx,
        gb_y + 1.0 * ui_s,
        25.0 * ui_s,
        if shift_flash { [1.0, 0.98, 0.86, 1.0] } else { [1.0, 0.22, 0.16, 1.0] },
    );

    // Twin vertical Brake (left red) & Throttle (right bright cyan-white) bars inside `pedals.png`
    // using disc `pedal_bar` texture when available for authentic shaded gradients.
    let pd_w = 24.0 * ui_s;
    let pd_h = 56.0 * ui_s;
    let pd_x = cx - pd_w * 0.5;
    let pd_y = by + 39.0 * ui_s;
    let bar_h = pd_h - 8.0 * ui_s;
    let brk_frac = st.brake_applied.clamp(0.0, 1.0);
    let thr_frac = st.throttle_applied.clamp(0.0, 1.0);
    let brk_fill = bar_h * brk_frac;
    let thr_fill = bar_h * thr_frac;
    if let Some(pb) = art.pedal_bar {
        if brk_frac > 0.01 {
            let v0 = 1.0 - brk_frac;
            hud.sprite(
                pb.tex,
                pd_x + 3.0 * ui_s,
                pd_y + 4.0 * ui_s + (bar_h - brk_fill),
                7.0 * ui_s,
                brk_fill,
                0.0,
                v0,
                1.0,
                1.0,
                [1.0, 0.24, 0.18, 0.98],
            );
        }
        if thr_frac > 0.01 {
            let v0 = 1.0 - thr_frac;
            hud.sprite(
                pb.tex,
                pd_x + 14.0 * ui_s,
                pd_y + 4.0 * ui_s + (bar_h - thr_fill),
                7.0 * ui_s,
                thr_fill,
                0.0,
                v0,
                1.0,
                1.0,
                [0.78, 0.96, 1.0, 0.98],
            );
        }
    } else {
        hud.rect(pd_x + 3.0 * ui_s, pd_y + 4.0 * ui_s + (bar_h - brk_fill), 7.0 * ui_s, brk_fill, [0.98, 0.20, 0.16, 0.96]);
        hud.rect(pd_x + 14.0 * ui_s, pd_y + 4.0 * ui_s + (bar_h - thr_fill), 7.0 * ui_s, thr_fill, [0.78, 0.94, 1.0, 0.96]);
    }
    if let Some(pd) = art.pedals {
        hud.sprite(pd.tex, pd_x, pd_y, pd_w, pd_h, 0.0, 0.0, 1.0, 1.0, [1.0, 1.0, 1.0, 0.92]);
    }

    // Subtle dashboard warning lamps flanking center bridge (`sign_asm`, `sign_brake`, `sign_oil`).
    let lamp_sz = 15.0 * ui_s;
    if let Some(asm) = art.sign_asm {
        let col = if st.tcs_active {
            [1.0, 0.78, 0.14, 1.0]
        } else if st.tcs_enabled {
            [0.65, 0.75, 0.85, 0.30]
        } else {
            [0.35, 0.35, 0.38, 0.14]
        };
        hud.sprite(asm.tex, gb_x - lamp_sz - 3.0 * ui_s, gb_y + 2.0 * ui_s, lamp_sz, lamp_sz, 0.0, 0.0, 1.0, 1.0, col);
    }
    if let Some(brk) = art.sign_brake {
        let col = if st.abs_active {
            [1.0, 0.28, 0.18, 1.0]
        } else if st.abs_enabled {
            [0.65, 0.75, 0.85, 0.30]
        } else {
            [0.35, 0.35, 0.38, 0.14]
        };
        hud.sprite(brk.tex, gb_x + gb_w + 3.0 * ui_s, gb_y + 2.0 * ui_s, lamp_sz, lamp_sz, 0.0, 0.0, 1.0, 1.0, col);
    }
    if let Some(oil) = art.sign_oil {
        let hot = st.rpm > p.specs.redline_rpm * 0.98 || st.fuel < 0.08;
        let col = if hot {
            [1.0, 0.62, 0.14, 0.92]
        } else {
            [0.55, 0.60, 0.68, 0.22]
        };
        hud.sprite(oil.tex, cx - lamp_sz * 0.5, by - lamp_sz + 2.0 * ui_s, lamp_sz, lamp_sz * 0.85, 0.0, 0.0, 1.0, 1.0, col);
    }

    // Authentic GT4 Bumper-cam horizontal shift-bar tachometer (`rev_bar.png`) above twin pods.
    if race.camera.mode == opengt4_sim::race::RaceCameraMode::Bumper {
        let rb_w = 240.0 * ui_s;
        let rb_h = 11.0 * ui_s;
        let rb_x = (fw - rb_w) * 0.5;
        let rb_y = by - rb_h - 8.0 * ui_s;
        let rpm_frac = ((st.rpm - p.specs.idle_rpm) / (max_rpm - p.specs.idle_rpm).max(1000.0)).clamp(0.0, 1.0);
        let red_frac = ((p.specs.redline_rpm - p.specs.idle_rpm) / (max_rpm - p.specs.idle_rpm).max(1000.0)).clamp(0.65, 0.96);
        hud.rect(rb_x, rb_y, rb_w, rb_h, [0.05, 0.06, 0.09, 0.82]);
        let fill_col = if rpm_frac >= red_frac {
            [1.0, 0.22, 0.14, 0.98]
        } else if rpm_frac >= red_frac - 0.14 {
            [1.0, 0.78, 0.18, 0.96]
        } else {
            [0.24, 0.78, 1.0, 0.96]
        };
        if let Some(rb) = art.rev_bar {
            hud.sprite(rb.tex, rb_x, rb_y, rb_w * rpm_frac, rb_h, 0.0, 0.0, rpm_frac, 1.0, fill_col);
        } else {
            hud.rect(rb_x + 1.0, rb_y + 1.0, (rb_w - 2.0) * rpm_frac, rb_h - 2.0, fill_col);
        }
        hud.rect(rb_x + rb_w * red_frac, rb_y, 2.0 * ui_s, rb_h, [1.0, 0.24, 0.18, 0.92]);
        hud.rect_outline(rb_x, rb_y, rb_w, rb_h, 1.0, [0.76, 0.80, 0.88, 0.72]);
    }

    // 5. Left Flank: Curved Fuel Arc (`fuel_a0/a1.png`) + 4-Tire Car Silhouette (`tire_wear.png`).
    let mut left_x = bx - 40.0 * ui_s;
    if race.wear_fuel_enabled {
        if let Some(f0) = art.fuel_bg {
            let fw_g = f0.w as f32 * 0.92 * ui_s;
            let fh_g = f0.h as f32 * 0.92 * ui_s;
            let fx = bx - fw_g - 2.0 * ui_s;
            let fy = by + 26.0 * ui_s;
            hud.sprite(f0.tex, fx, fy, fw_g, fh_g, 0.0, 0.0, 1.0, 1.0, [1.0, 1.0, 1.0, 0.90]);
            if let Some(f1) = art.fuel_fill {
                let frac = st.fuel.clamp(0.0, 1.0);
                let v0 = 1.0 - frac;
                let col = if frac < 0.18 { [1.0, 0.26, 0.18, 1.0] } else { [1.0, 0.86, 0.28, 0.98] };
                hud.sprite(f1.tex, fx, fy + fh_g * v0, fw_g, fh_g * frac, 0.0, v0, 1.0, 1.0, col);
            }
            left_x = fx - 44.0 * ui_s;
        }
    }
    // 4-Tire Thermal / Wear Car Silhouette (`tire_wear.png`, `40×68`).
    let tw_w = 36.0 * ui_s;
    let tw_h = 61.0 * ui_s;
    let tw_x = (left_x - 4.0 * ui_s).max(10.0 * ui_s);
    let tw_y = by + 32.0 * ui_s;
    let wheel_boxes = [
        (0.03, 0.08), // FL
        (0.76, 0.08), // FR
        (0.03, 0.63), // RL
        (0.76, 0.63), // RR
    ];
    for (c, &(wx, wy)) in wheel_boxes.iter().enumerate() {
        let tc = st.tire_temp_c[c];
        let col = if tc < 55.0 {
            [0.32, 0.72, 1.0, 0.95]
        } else if tc < 98.0 {
            [0.32, 0.92, 0.48, 0.95]
        } else if tc < 116.0 {
            [1.0, 0.74, 0.18, 0.95]
        } else {
            [1.0, 0.22, 0.18, 0.98]
        };
        let rx = tw_x + wx * tw_w;
        let ry = tw_y + wy * tw_h;
        let rw = 0.21 * tw_w;
        let rh = 0.28 * tw_h;
        let fill = if race.wear_fuel_enabled { rh * st.tire_wear[c].clamp(0.0, 1.0) } else { rh };
        hud.rect(rx, ry, rw, rh, [0.08, 0.10, 0.14, 0.85]);
        hud.rect(rx, ry + (rh - fill), rw, fill, col);
    }
    if let Some(tw_sp) = art.tire_wear {
        hud.sprite(tw_sp.tex, tw_x, tw_y, tw_w, tw_h, 0.0, 0.0, 1.0, 1.0, [0.92, 0.95, 1.0, 0.94]);
    }

    // 6. Right Flank: Curved NOS Arc (`nos_a0/a1.png`) & Turbo Boost Dial (`boost.png`).
    let mut right_x = bx + base_w - 4.0 * ui_s;
    if p.specs.nos_boost_n > 1.0 {
        if let Some(n0) = art.nos_bg {
            let nw = n0.w as f32 * 0.92 * ui_s;
            let nh = n0.h as f32 * 0.92 * ui_s;
            let fy = by + 26.0 * ui_s;
            hud.sprite(n0.tex, right_x, fy, nw, nh, 0.0, 0.0, 1.0, 1.0, [1.0, 1.0, 1.0, 0.86]);
            if let Some(n1) = art.nos_fill {
                let frac = st.nos_remaining.clamp(0.0, 1.0);
                let v0 = 1.0 - frac;
                let col = if st.nos_active { [0.42, 0.98, 1.0, 1.0] } else { [0.22, 0.68, 1.0, 0.94] };
                hud.sprite(n1.tex, right_x, fy + nh * v0, nw, nh * frac, 0.0, v0, 1.0, 1.0, col);
            }
            right_x += nw + 4.0 * ui_s;
        }
    }
    if p.specs.is_forced_induction {
        if let Some(bs) = art.boost {
            let bw = bs.w as f32 * 0.86 * ui_s;
            let bh = bs.h as f32 * 0.86 * ui_s;
            if right_x + bw < fw - 8.0 * ui_s {
                let fy = by + 44.0 * ui_s;
                hud.sprite(bs.tex, right_x, fy, bw, bh, 0.0, 0.0, 1.0, 1.0, [1.0, 1.0, 1.0, 0.90]);
                let bcx = right_x + bw * 0.5;
                let bcy = fy + bh * 0.52;
                let b_norm = ((st.boost_bar + 0.55) / 1.85).clamp(0.0, 1.05);
                let bang = (195.0 + b_norm * 195.0).to_radians();
                draw_gauge_needle(hud, bcx, bcy, bw * 0.36, bang, ui_s * 0.72, [1.0, 0.36, 0.18, 1.0]);
            }
        }
    }

    // 7. Horizontal Lateral G-Force Bar directly beneath `panel_base` (`g_meter_base.png` + `g_meter_point.png`).
    if let Some(gb) = art.g_meter_base {
        let gw = gb.w as f32 * 0.95 * ui_s;
        let gh = gb.h as f32 * 0.95 * ui_s;
        let gx = (fw - gw) * 0.5;
        let gy = by + base_h - 3.0 * ui_s;
        hud.sprite(gb.tex, gx, gy, gw, gh, 0.0, 0.0, 1.0, 1.0, [1.0, 1.0, 1.0, 0.92]);
        let g_norm = (st.g_lat / 2.0).clamp(-1.0, 1.0);
        let px = gx + gw * (0.5 + g_norm * 0.44);
        let py = gy + gh * 0.36;
        if let Some(pt) = art.g_meter_point {
            let pw = pt.w as f32 * 1.15 * ui_s;
            let ph = pt.h as f32 * 1.15 * ui_s;
            hud.sprite(pt.tex, px - pw * 0.5, py - ph * 0.5, pw, ph, 0.0, 0.0, 1.0, 1.0, [1.0, 0.90, 0.30, 1.0]);
        } else {
            hud.circle(px, py, 3.2 * ui_s, 10, [1.0, 0.84, 0.22, 1.0]);
        }
    }

    by
}

fn draw_gauge_needle(
    hud: &mut Hud2D,
    cx: f32,
    cy: f32,
    radius: f32,
    angle_rad: f32,
    ui_s: f32,
    color: [f32; 4],
) {
    let (sa, ca) = angle_rad.sin_cos();
    let nx = -sa;
    let ny = ca;
    let tip_x = cx + ca * radius;
    let tip_y = cy + sa * radius;
    let tail_x = cx - ca * (9.0 * ui_s);
    let tail_y = cy - sa * (9.0 * ui_s);
    let half_w = 2.0 * ui_s;
    // Soft drop shadow + warm illuminated needle glow halo.
    hud.line(tail_x + 1.2 * ui_s, tail_y + 1.5 * ui_s, tip_x + 1.2 * ui_s, tip_y + 1.5 * ui_s, 2.8 * ui_s, [0.0, 0.0, 0.0, 0.48]);
    hud.line(tail_x, tail_y, tip_x, tip_y, 5.2 * ui_s, [color[0], color[1] * 0.75, color[2] * 0.5, 0.24]);
    // Crisp tapered illuminated red needle triangle.
    hud.tri(
        tail_x + nx * half_w,
        tail_y + ny * half_w,
        tail_x - nx * half_w,
        tail_y - ny * half_w,
        tip_x,
        tip_y,
        color,
    );
    // Metallic dark hub cap.
    hud.circle(cx, cy, 4.8 * ui_s, 14, [0.16, 0.18, 0.22, 0.98]);
    hud.circle(cx, cy, 2.2 * ui_s, 10, [0.68, 0.72, 0.78, 0.96]);
}

/// Authentic PS2 GT4 split Chase-Cam HUD:
/// leaves the entire rear bumper, license plate, and brake lights 100% unobstructed while
/// placing vertical red/blue Brake/Throttle bars + compact tires/fuel/assist lamps bottom-left,
/// the slim lateral G-meter bottom-center, and gear + digital speed + 32-segment digital RPM bar
/// bottom-right (matching real PS2 GT4 Chase view).
fn draw_authentic_chase_hud(
    hud: &mut Hud2D,
    fw: f32,
    fh: f32,
    race: &RaceSession,
    art: &RaceHudArt,
    zh: bool,
) -> f32 {
    let ui_s = (fh / 480.0).clamp(0.85, 2.2);
    let p = race.player();
    let st = p.state;

    // Soft bottom vignette band so edge HUD instruments stay crisp over bright or dark roads.
    hud.rect_vgrad(
        0.0,
        fh - 68.0 * ui_s,
        fw,
        68.0 * ui_s,
        [0.0, 0.0, 0.0, 0.0],
        [0.0, 0.0, 0.0, 0.46],
    );

    // === 1. Bottom-Left: Vertical Brake (red) & Throttle (ice-blue) Pedals ===
    let pd_w = 22.0 * ui_s;
    let pd_h = 56.0 * ui_s;
    let pd_x = 16.0 * ui_s;
    let pd_y = fh - pd_h - 14.0 * ui_s;
    hud.rect(pd_x + 1.0 * ui_s, pd_y + 2.0 * ui_s, pd_w - 2.0 * ui_s, pd_h - 4.0 * ui_s, [0.03, 0.04, 0.06, 0.62]);
    let bar_h = pd_h - 8.0 * ui_s;
    let brk_frac = st.brake_applied.clamp(0.0, 1.0);
    let thr_frac = st.throttle_applied.clamp(0.0, 1.0);
    let brk_fill = bar_h * brk_frac;
    let thr_fill = bar_h * thr_frac;
    // Straight vertical solid gradient bars inside `pedals.png` matching real PS2 GT4 Chase HUD
    // (`pedal_bar.png` is a curved arc for analog pods, so Chase view uses clean straight bars).
    if brk_frac > 0.01 {
        hud.rect_vgrad(
            pd_x + 2.5 * ui_s,
            pd_y + 4.0 * ui_s + (bar_h - brk_fill),
            6.5 * ui_s,
            brk_fill,
            [1.0, 0.28, 0.18, 0.98],
            [0.84, 0.08, 0.06, 0.98],
        );
    }
    if thr_frac > 0.01 {
        hud.rect_vgrad(
            pd_x + 13.0 * ui_s,
            pd_y + 4.0 * ui_s + (bar_h - thr_fill),
            6.5 * ui_s,
            thr_fill,
            [0.80, 0.94, 1.0, 0.98],
            [0.44, 0.72, 0.98, 0.98],
        );
    }
    if let Some(pd) = art.pedals {
        hud.sprite(pd.tex, pd_x, pd_y, pd_w, pd_h, 0.0, 0.0, 1.0, 1.0, [1.0, 1.0, 1.0, 0.92]);
    }

    // Compact 4-tire thermal/wear silhouette beside pedals (leaves center car zone wide open).
    let tw_w = 27.0 * ui_s;
    let tw_h = 46.0 * ui_s;
    let tw_x = pd_x + pd_w + 10.0 * ui_s;
    let tw_y = fh - tw_h - 14.0 * ui_s;
    let wheel_boxes = [(0.03, 0.08), (0.76, 0.08), (0.03, 0.63), (0.76, 0.63)];
    for (c, &(wx, wy)) in wheel_boxes.iter().enumerate() {
        let tc = st.tire_temp_c[c];
        let col = if tc < 55.0 {
            [0.36, 0.74, 1.0, 0.95]
        } else if tc < 98.0 {
            [0.34, 0.92, 0.50, 0.95]
        } else if tc < 116.0 {
            [1.0, 0.74, 0.18, 0.95]
        } else {
            [1.0, 0.22, 0.18, 0.98]
        };
        let rx = tw_x + wx * tw_w;
        let ry = tw_y + wy * tw_h;
        let rw = 0.21 * tw_w;
        let rh = 0.28 * tw_h;
        let fill = if race.wear_fuel_enabled { rh * st.tire_wear[c].clamp(0.0, 1.0) } else { rh };
        hud.rect(rx, ry, rw, rh, [0.06, 0.08, 0.12, 0.82]);
        hud.rect(rx, ry + (rh - fill), rw, fill, col);
    }
    if let Some(tw_sp) = art.tire_wear {
        hud.sprite(tw_sp.tex, tw_x, tw_y, tw_w, tw_h, 0.0, 0.0, 1.0, 1.0, [0.90, 0.94, 1.0, 0.92]);
    }

    // Segmented horizontal fuel bar (when enabled) or surface warning + classic GT4 warning lamps.
    let info_x = tw_x + tw_w + 8.0 * ui_s;
    let seg_y = fh - 48.0 * ui_s;
    if race.wear_fuel_enabled {
        let fuel_segs = 8usize;
        let lit_segs = ((st.fuel.clamp(0.0, 1.0) * fuel_segs as f32).ceil() as usize).min(fuel_segs);
        let seg_col = if st.fuel < 0.18 {
            [1.0, 0.28, 0.20, 0.98]
        } else {
            [0.64, 0.82, 1.0, 0.95]
        };
        for i in 0..fuel_segs {
            let sx = info_x + i as f32 * 7.5 * ui_s;
            let col = if i < lit_segs { seg_col } else { [0.14, 0.16, 0.20, 0.55] };
            hud.rect(sx, seg_y, 5.5 * ui_s, 8.0 * ui_s, col);
        }
    } else if st.surface != SurfaceKind::Asphalt {
        let (surf_txt, surf_col) = match st.surface {
            SurfaceKind::Curb => (if zh { "路肩" } else { "CURB" }, [1.0, 0.80, 0.26, 0.95]),
            SurfaceKind::Wet => (if zh { "湿地" } else { "WET" }, [0.46, 0.84, 1.0, 0.95]),
            SurfaceKind::Dirt => (if zh { "砂石" } else { "DIRT" }, [0.90, 0.68, 0.40, 0.95]),
            SurfaceKind::Snow => (if zh { "冰雪" } else { "SNOW" }, [0.84, 0.94, 1.0, 0.95]),
            SurfaceKind::OffTrack => (if zh { "草地" } else { "OFF" }, [1.0, 0.42, 0.30, 0.96]),
            SurfaceKind::Asphalt => ("", [1.0; 4]),
        };
        hud.text_shadow(surf_txt, info_x, seg_y - 2.0 * ui_s, 1.05 * ui_s, surf_col);
    }
    let lamp_y = fh - 32.0 * ui_s;
    let lamp_sz = 16.0 * ui_s;
    if let Some(asm) = art.sign_asm {
        let col = if st.tcs_active {
            [1.0, 0.80, 0.18, 1.0]
        } else if st.tcs_enabled {
            [0.86, 0.90, 0.96, 0.72]
        } else {
            [0.45, 0.48, 0.52, 0.24]
        };
        hud.sprite(asm.tex, info_x, lamp_y, lamp_sz, lamp_sz, 0.0, 0.0, 1.0, 1.0, col);
    }
    if let Some(brk) = art.sign_brake {
        let col = if st.abs_active {
            [1.0, 0.28, 0.18, 1.0]
        } else if st.abs_enabled {
            [0.86, 0.90, 0.96, 0.72]
        } else {
            [0.45, 0.48, 0.52, 0.24]
        };
        hud.sprite(brk.tex, info_x + 20.0 * ui_s, lamp_y, lamp_sz, lamp_sz, 0.0, 0.0, 1.0, 1.0, col);
    }
    if let Some(oil) = art.sign_oil {
        let hot = st.rpm > p.specs.redline_rpm * 0.98 || st.fuel < 0.08;
        let col = if hot {
            [1.0, 0.62, 0.14, 0.98]
        } else {
            [0.72, 0.76, 0.82, 0.52]
        };
        hud.sprite(oil.tex, info_x + 40.0 * ui_s, lamp_y + 1.0 * ui_s, lamp_sz, lamp_sz * 0.85, 0.0, 0.0, 1.0, 1.0, col);
    }

    // === 2. Bottom-Center: Ultra-slim Lateral G-Force Bar directly below rear bumper ===
    if let Some(gb) = art.g_meter_base {
        let gw = gb.w as f32 * 0.90 * ui_s;
        let gh = gb.h as f32 * 0.88 * ui_s;
        let gx = (fw - gw) * 0.5;
        let gy = fh - gh - 4.0 * ui_s;
        hud.sprite(gb.tex, gx, gy, gw, gh, 0.0, 0.0, 1.0, 1.0, [1.0, 1.0, 1.0, 0.86]);
        let g_norm = (st.g_lat / 2.0).clamp(-1.0, 1.0);
        let px = gx + gw * (0.5 + g_norm * 0.44);
        let py = gy + gh * 0.36;
        if let Some(pt) = art.g_meter_point {
            let pw = pt.w as f32 * 1.05 * ui_s;
            let ph = pt.h as f32 * 1.05 * ui_s;
            hud.sprite(pt.tex, px - pw * 0.5, py - ph * 0.5, pw, ph, 0.0, 0.0, 1.0, 1.0, [0.76, 0.92, 1.0, 1.0]);
        } else {
            hud.circle(px, py, 3.0 * ui_s, 10, [0.76, 0.92, 1.0, 1.0]);
        }
    }

    // === 3. Bottom-Right: Compact Gear Box + Digital Speed + 32-Segment Digital Tachometer ===
    let rx = fw - 16.0 * ui_s;
    let max_rpm = (p.specs.redline_rpm * 1.18).max(p.specs.rev_limit_rpm).max(4000.0);
    let rpm_frac = (st.rpm / max_rpm).clamp(0.0, 1.0);
    let red_frac = (p.specs.redline_rpm / max_rpm).clamp(0.68, 0.88);
    let near_redline = st.rpm >= p.specs.redline_rpm * 0.96
        && st.gear >= 1
        && st.gear < p.specs.max_gear() as i8
        && race.phase == RacePhase::Racing;
    let shift_flash = near_redline && ((race.race_clock * 11.0) as u32) % 2 == 0;

    // 32-segment horizontal digital RPM strip along the bottom-right edge (exact GT4 signature).
    let seg_count = 32usize;
    let bar_w = 166.0 * ui_s;
    let bar_x = rx - bar_w;
    let bar_y = fh - 22.0 * ui_s;
    let bar_h_rpm = 8.0 * ui_s;
    let step = bar_w / seg_count as f32;
    let tick_w = (step * 0.68).max(1.5);
    let red_start_seg = ((red_frac * seg_count as f32).floor() as usize).clamp(1, seg_count - 1);
    let lit_rpm_segs = ((rpm_frac * seg_count as f32).round() as usize).min(seg_count);
    // Crisp redline accent line directly above the redline zone ticks (just like PS2 GT4).
    let red_x = bar_x + red_start_seg as f32 * step;
    hud.rect(red_x, bar_y - 3.0 * ui_s, rx - red_x, 2.0 * ui_s, [0.92, 0.16, 0.14, 0.92]);
    for i in 0..seg_count {
        let sx = bar_x + i as f32 * step;
        let col = if i < lit_rpm_segs {
            if i >= red_start_seg {
                [1.0, 0.24, 0.16, 1.0]
            } else {
                [0.72, 0.88, 1.0, 0.96]
            }
        } else {
            [0.08, 0.10, 0.14, 0.56]
        };
        hud.rect(sx, bar_y, tick_w, bar_h_rpm, col);
    }

    // Gear badge + smoked digital speed plate right above the segmented RPM strip.
    let spd_w = 90.0 * ui_s;
    let spd_h = 26.0 * ui_s;
    let spd_x = rx - spd_w;
    let spd_y = bar_y - spd_h - 6.0 * ui_s;
    hud.rect(spd_x, spd_y, spd_w, spd_h, [0.03, 0.04, 0.06, 0.64]);
    let kmh_str = format!("{}", st.speed_kmh().max(0.0).round() as i32);
    hud.race_num_right(1, &kmh_str, rx - 32.0 * ui_s, spd_y + 2.0 * ui_s, 22.0 * ui_s, [0.76, 0.90, 1.0, 1.0]);
    hud.text_plain_ttf("km/h", rx - 29.0 * ui_s, spd_y + 13.0 * ui_s, 0.84 * ui_s, [0.76, 0.82, 0.88, 0.92]);

    let gb_w = 24.0 * ui_s;
    let gb_h = 26.0 * ui_s;
    let gb_x = spd_x - gb_w - 6.0 * ui_s;
    let gb_y = spd_y;
    if let Some(gb) = art.gear_base {
        let tint = if shift_flash { [1.0, 0.44, 0.24, 0.98] } else { [0.80, 0.86, 0.96, 0.92] };
        hud.sprite(gb.tex, gb_x, gb_y, gb_w, gb_h, 0.0, 0.0, 1.0, 1.0, tint);
    } else {
        hud.rect(gb_x, gb_y, gb_w, gb_h, [0.55, 0.62, 0.72, 0.82]);
    }
    hud.race_num_center(
        5,
        st.gear_label(),
        gb_x + gb_w * 0.5,
        gb_y + 1.0 * ui_s,
        22.0 * ui_s,
        if shift_flash { [1.0, 0.98, 0.86, 1.0] } else { [0.08, 0.10, 0.14, 1.0] },
    );
    // Subtle shift-up LED dot to the left of the gear badge (exact PS2 GT4 detail).
    let dot_col = if shift_flash {
        [1.0, 0.24, 0.16, 1.0]
    } else {
        [0.06, 0.07, 0.09, 0.78]
    };
    hud.circle(gb_x - 8.0 * ui_s, gb_y + gb_h - 6.0 * ui_s, 3.0 * ui_s, 10, dot_col);

    // Optional compact Boost / NOS micro-bars tucked neatly above the speed readout.
    let mut aux_y = spd_y - 9.0 * ui_s;
    if p.specs.is_forced_induction {
        let b_norm = ((st.boost_bar + 0.55) / 1.85).clamp(0.0, 1.0);
        hud.rect(spd_x, aux_y, spd_w, 4.5 * ui_s, [0.04, 0.05, 0.08, 0.65]);
        hud.rect(spd_x, aux_y, spd_w * b_norm, 4.5 * ui_s, [1.0, 0.64, 0.22, 0.92]);
        aux_y -= 7.0 * ui_s;
    }
    if p.specs.nos_boost_n > 1.0 {
        let n_norm = st.nos_remaining.clamp(0.0, 1.0);
        hud.rect(spd_x, aux_y, spd_w, 4.5 * ui_s, [0.04, 0.05, 0.08, 0.65]);
        let nc = if st.nos_active { [0.44, 0.98, 1.0, 1.0] } else { [0.24, 0.68, 1.0, 0.92] };
        hud.rect(spd_x, aux_y, spd_w * n_norm, 4.5 * ui_s, nc);
    }

    spd_y - 12.0 * ui_s
}
