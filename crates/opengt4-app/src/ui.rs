//! Racing HUD (tachometer, speedometer, minimap, lap timer, countdown, pause,
//! standings) and interactive Showroom frontend rendered via `Hud2D`.

use opengt4_formats::runway::SurfaceKind;
use opengt4_gfx::Hud2D;
use opengt4_sim::physics::CarSpecs;
use opengt4_sim::race::{format_lap_time, ordinal, RaceMode, RacePhase, RaceSession};

pub struct ShowroomUiState<'a> {
    pub selected_row: usize,
    pub mode: RaceMode,
    pub car_id: &'a str,
    pub car_index: usize,
    pub car_count: usize,
    pub paint_index: usize,
    pub paint_count: usize,
    pub paint_rgb: [f32; 3],
    pub course_id: &'a str,
    pub course_index: usize,
    pub course_count: usize,
    pub laps: u32,
    pub auto_tx: bool,
    pub specs: CarSpecs,
    pub wheelbase_m: f32,
    pub track_m: f32,
    pub disc_serial: &'a str,
    pub status_msg: Option<&'a str>,
    pub muted: bool,
}

pub const SHOWROOM_ROWS: usize = 7;
pub const PAUSE_ITEMS: &[&str] = &[
    "RESUME",
    "RESTART RACE",
    "TOGGLE GEARBOX (AT/MT)",
    "TOGGLE AUDIO",
    "NEXT BGM TRACK",
    "BACK TO SHOWROOM",
    "QUIT",
];

pub fn draw_showroom_ui(hud: &mut Hud2D, w: i32, h: i32, st: &ShowroomUiState<'_>) {
    let fw = w as f32;
    let fh = h as f32;
    let s = (fh / 720.0).clamp(0.62, 1.5);

    // Top banner gradient bar.
    hud.rect_vgrad(
        0.0,
        0.0,
        fw,
        78.0 * s,
        [0.03, 0.05, 0.10, 0.88],
        [0.03, 0.05, 0.10, 0.0],
    );
    hud.rect(28.0 * s, 22.0 * s, 6.0 * s, 32.0 * s, [0.16, 0.56, 0.98, 1.0]);
    hud.text_shadow("OPENGT4", 44.0 * s, 20.0 * s, 4.0 * s, [0.96, 0.98, 1.0, 1.0]);
    hud.text_shadow(
        "CLEAN-ROOM RACING ENGINE",
        228.0 * s,
        30.0 * s,
        1.8 * s,
        [0.64, 0.78, 0.96, 0.95],
    );
    let badge = format!(
        "{}  |  {} CARS  |  {} COURSES",
        st.disc_serial, st.car_count, st.course_count
    );
    hud.text_right(&badge, fw - 28.0 * s, 28.0 * s, 1.7 * s, [0.76, 0.82, 0.90, 0.9]);

    // Left selector card.
    let px = 28.0 * s;
    let py = 112.0 * s;
    let pw = 405.0 * s;
    let row_h = 52.0 * s;
    let ph = row_h * SHOWROOM_ROWS as f32 + 32.0 * s;
    hud.rect(px, py, pw, ph, [0.05, 0.08, 0.14, 0.82]);
    hud.rect_outline(px, py, pw, ph, 1.5, [0.24, 0.44, 0.72, 0.65]);
    hud.rect(px, py, pw, 4.0 * s, [0.16, 0.56, 0.98, 1.0]);

    let mode_val = st.mode.label().to_string();
    let car_val = format!("{} ({}/{})", st.car_id, st.car_index + 1, st.car_count);
    let paint_val = format!("COLOR {} / {}", st.paint_index + 1, st.paint_count.max(1));
    let course_val = format!(
        "{} ({}/{})",
        st.course_id,
        st.course_index + 1,
        st.course_count.max(1)
    );
    let laps_val = if st.mode == RaceMode::ArcadeRace {
        format!("{} LAPS", st.laps)
    } else {
        "OPEN".to_string()
    };
    let tx_val = if st.auto_tx {
        "AUTO (AT)".to_string()
    } else {
        "MANUAL (MT)".to_string()
    };

    let rows: [(&str, String, bool); SHOWROOM_ROWS] = [
        ("MODE", mode_val, false),
        ("CAR", car_val, false),
        ("PAINT", paint_val, true),
        ("COURSE", course_val, false),
        ("LAPS", laps_val, false),
        ("GEARBOX", tx_val, false),
        ("START RACE", String::new(), false),
    ];

    for (i, (label, val, is_paint)) in rows.iter().enumerate() {
        let ry = py + 16.0 * s + i as f32 * row_h;
        let sel = i == st.selected_row;
        let is_start = i == SHOWROOM_ROWS - 1;
        if is_start {
            let bg = if sel {
                [0.18, 0.62, 0.98, 0.98]
            } else {
                [0.10, 0.30, 0.56, 0.85]
            };
            hud.rect(px + 14.0 * s, ry + 6.0 * s, pw - 28.0 * s, row_h - 10.0 * s, bg);
            if sel {
                hud.rect_outline(
                    px + 14.0 * s,
                    ry + 6.0 * s,
                    pw - 28.0 * s,
                    row_h - 10.0 * s,
                    2.0,
                    [0.95, 0.98, 1.0, 1.0],
                );
            }
            hud.text_center(
                ">> START RACE <<",
                px + pw * 0.5,
                ry + 18.0 * s,
                2.5 * s,
                [1.0, 1.0, 1.0, 1.0],
            );
            continue;
        }

        if sel {
            hud.rect(px + 8.0 * s, ry + 2.0 * s, pw - 16.0 * s, row_h - 4.0 * s, [0.14, 0.32, 0.56, 0.72]);
            hud.rect(px + 8.0 * s, ry + 2.0 * s, 4.0 * s, row_h - 4.0 * s, [0.28, 0.72, 1.0, 1.0]);
        }
        hud.text_shadow(
            label,
            px + 22.0 * s,
            ry + 11.0 * s,
            1.4 * s,
            if sel {
                [0.62, 0.84, 1.0, 1.0]
            } else {
                [0.56, 0.64, 0.74, 0.9]
            },
        );
        let disp = if sel {
            format!("< {val} >")
        } else {
            val.clone()
        };
        let tx = if *is_paint {
            hud.rect(
                px + 22.0 * s,
                ry + 28.0 * s,
                22.0 * s,
                14.0 * s,
                [st.paint_rgb[0], st.paint_rgb[1], st.paint_rgb[2], 1.0],
            );
            hud.rect_outline(
                px + 22.0 * s,
                ry + 28.0 * s,
                22.0 * s,
                14.0 * s,
                1.0,
                [1.0, 1.0, 1.0, 0.85],
            );
            px + 52.0 * s
        } else {
            px + 22.0 * s
        };
        hud.text_shadow(
            &disp,
            tx,
            ry + 28.0 * s,
            1.85 * s,
            if sel {
                [1.0, 1.0, 1.0, 1.0]
            } else {
                [0.86, 0.90, 0.95, 0.92]
            },
        );
    }

    // Right compact vehicle spec card.
    let sw = 248.0 * s;
    let sh = 202.0 * s;
    let sx = fw - sw - 28.0 * s;
    let sy = 112.0 * s;
    hud.rect(sx, sy, sw, sh, [0.05, 0.08, 0.14, 0.76]);
    hud.rect_outline(sx, sy, sw, sh, 1.5, [0.24, 0.44, 0.72, 0.5]);
    hud.text_shadow("EST. SPECS", sx + 14.0 * s, sy + 12.0 * s, 1.8 * s, [0.62, 0.84, 1.0, 1.0]);
    hud.rect(sx + 14.0 * s, sy + 30.0 * s, sw - 28.0 * s, 1.5, [0.24, 0.44, 0.72, 0.55]);

    let spec_rows = [
        ("POWER", format!("{} PS", st.specs.horsepower_ps())),
        ("TORQUE", format!("{} NM", st.specs.peak_torque_nm.round() as u32)),
        ("WEIGHT", format!("{} KG", st.specs.mass_kg.round() as u32)),
        ("DRIVE", st.specs.drivetrain.label().to_string()),
        ("ENGINE", format!("{} CYL / {} RPM", st.specs.cylinders, st.specs.redline_rpm as u32)),
        ("WHEELBASE", format!("{:.2} M", st.wheelbase_m)),
        ("TRACK", format!("{:.2} M", st.track_m)),
    ];
    for (i, (k, v)) in spec_rows.iter().enumerate() {
        let ry = sy + 42.0 * s + i as f32 * 22.0 * s;
        hud.text_shadow(k, sx + 14.0 * s, ry, 1.45 * s, [0.60, 0.68, 0.78, 0.92]);
        hud.text_right(v, sx + sw - 14.0 * s, ry, 1.5 * s, [0.95, 0.97, 1.0, 1.0]);
    }

    if let Some(msg) = st.status_msg {
        hud.rect(
            fw * 0.5 - 220.0 * s,
            fh - 92.0 * s,
            440.0 * s,
            34.0 * s,
            [0.08, 0.22, 0.42, 0.92],
        );
        hud.text_center(msg, fw * 0.5, fh - 81.0 * s, 1.8 * s, [1.0, 1.0, 1.0, 1.0]);
    }

    // Bottom hint bar.
    hud.rect(0.0, fh - 38.0 * s, fw, 38.0 * s, [0.02, 0.04, 0.08, 0.82]);
    let audio_lbl = if st.muted { "M: UNMUTE" } else { "M: MUTE" };
    let hint = format!(
        "UP/DOWN: SELECT   LEFT/RIGHT: CHANGE (SHIFT: x10)   ENTER/A: START   {audio_lbl}   ESC: QUIT"
    );
    hud.text_center(&hint, fw * 0.5, fh - 25.0 * s, 1.45 * s, [0.74, 0.80, 0.88, 0.92]);
}

pub fn draw_race_hud(
    hud: &mut Hud2D,
    w: i32,
    h: i32,
    race: &RaceSession,
    pause_sel: usize,
    muted: bool,
    bgm_label: Option<&str>,
) {
    let fw = w as f32;
    let fh = h as f32;
    let s = (fh / 720.0).clamp(0.60, 1.5);
    let p = race.player();
    let st = p.state;

    // Top-left: Position + Lap + Course.
    let tl_x = 22.0 * s;
    let tl_y = 18.0 * s;
    hud.rect(tl_x, tl_y, 248.0 * s, 84.0 * s, [0.04, 0.06, 0.11, 0.72]);
    hud.rect(tl_x, tl_y, 5.0 * s, 84.0 * s, [0.18, 0.62, 0.98, 1.0]);
    if race.mode == RaceMode::ArcadeRace {
        hud.text_shadow("POS", tl_x + 14.0 * s, tl_y + 10.0 * s, 1.5 * s, [0.64, 0.74, 0.86, 0.95]);
        let pos_s = format!("{}/{}", ordinal(p.rank), race.racers.len());
        hud.text_shadow(&pos_s, tl_x + 14.0 * s, tl_y + 28.0 * s, 3.3 * s, [1.0, 0.88, 0.30, 1.0]);

        hud.text_shadow("LAP", tl_x + 146.0 * s, tl_y + 10.0 * s, 1.5 * s, [0.64, 0.74, 0.86, 0.95]);
        let lap_disp = p.lap.min(race.total_laps);
        let lap_s = format!("{}/{}", lap_disp, race.total_laps);
        hud.text_shadow(&lap_s, tl_x + 146.0 * s, tl_y + 28.0 * s, 3.3 * s, [0.98, 0.99, 1.0, 1.0]);
    } else {
        hud.text_shadow(race.mode.label(), tl_x + 14.0 * s, tl_y + 12.0 * s, 1.5 * s, [0.64, 0.78, 0.96, 1.0]);
        let lap_s = format!("LAP {}", p.lap);
        hud.text_shadow(&lap_s, tl_x + 14.0 * s, tl_y + 32.0 * s, 3.0 * s, [0.98, 0.99, 1.0, 1.0]);
    }
    let crs_line = format!("{}  ({:.2} KM)", race.course_id, race.runway.track_length / 1000.0);
    hud.text_shadow(&crs_line, tl_x + 14.0 * s, tl_y + 62.0 * s, 1.35 * s, [0.72, 0.80, 0.90, 0.9]);

    // Top-right: Timers + camera/gearbox badge.
    let tr_w = 248.0 * s;
    let tr_x = fw - tr_w - 22.0 * s;
    let tr_y = 18.0 * s;
    hud.rect(tr_x, tr_y, tr_w, 84.0 * s, [0.04, 0.06, 0.11, 0.72]);
    hud.rect(tr_x + tr_w - 5.0 * s, tr_y, 5.0 * s, 84.0 * s, [0.18, 0.62, 0.98, 1.0]);
    hud.text_shadow("TIME", tr_x + 14.0 * s, tr_y + 12.0 * s, 1.45 * s, [0.64, 0.74, 0.86, 0.95]);
    hud.text_right(
        &format_lap_time(p.lap_time),
        tr_x + tr_w - 14.0 * s,
        tr_y + 10.0 * s,
        2.3 * s,
        [1.0, 1.0, 1.0, 1.0],
    );
    hud.text_shadow("BEST", tr_x + 14.0 * s, tr_y + 38.0 * s, 1.45 * s, [0.64, 0.74, 0.86, 0.95]);
    let best_s = p
        .best_lap
        .map(format_lap_time)
        .unwrap_or_else(|| "-:--.---".to_string());
    hud.text_right(
        &best_s,
        tr_x + tr_w - 14.0 * s,
        tr_y + 38.0 * s,
        1.85 * s,
        [0.42, 0.92, 0.56, 1.0],
    );
    let meta = format!(
        "{}  |  {}  |  {}",
        race.camera.mode.label(),
        if st.auto_transmission { "AT" } else { "MT" },
        if muted { "MUTE" } else { "SFX" }
    );
    hud.text_right(&meta, tr_x + tr_w - 14.0 * s, tr_y + 62.0 * s, 1.3 * s, [0.72, 0.80, 0.90, 0.9]);

    if let Some(track) = bgm_label {
        if !muted {
            hud.text_right(track, fw - 24.0 * s, tr_y + 92.0 * s, 1.2 * s, [0.80, 0.86, 0.94, 0.72]);
        }
    }

    // Mid-left: 2D track minimap from RNW4 ribbon.
    draw_minimap(hud, 22.0 * s, 120.0 * s, 168.0 * s, race);

    // Bottom-left: Surface pill + controls.
    let (surf_txt, surf_col) = match st.surface {
        SurfaceKind::Asphalt => ("ASPHALT", [0.35, 0.82, 0.52, 0.95]),
        SurfaceKind::Curb => ("CURB", [0.98, 0.74, 0.22, 0.95]),
        SurfaceKind::OffTrack => ("OFF-TRACK", [0.96, 0.38, 0.26, 0.95]),
    };
    hud.rect(22.0 * s, fh - 56.0 * s, 118.0 * s, 26.0 * s, [0.04, 0.06, 0.11, 0.72]);
    hud.rect(22.0 * s, fh - 56.0 * s, 4.0 * s, 26.0 * s, surf_col);
    hud.text_shadow(surf_txt, 34.0 * s, fh - 48.0 * s, 1.45 * s, surf_col);
    hud.text_shadow(
        "WASD: DRIVE  SPACE: DRIFT  C: CAM  R: RESET  M: MUTE  ESC: PAUSE",
        22.0 * s,
        fh - 22.0 * s,
        1.25 * s,
        [0.86, 0.90, 0.96, 0.80],
    );

    // Bottom-right: GT-style circular tachometer + gear + digital km/h + throttle/brake bars.
    let dial_r = 76.0 * s;
    let cx = fw - dial_r - 30.0 * s;
    let cy = fh - dial_r - 28.0 * s;
    hud.circle(cx, cy, dial_r + 6.0 * s, 40, [0.03, 0.05, 0.09, 0.82]);
    hud.arc_ring(
        cx,
        cy,
        dial_r - 12.0 * s,
        dial_r + 2.0 * s,
        std::f32::consts::PI * 0.75,
        std::f32::consts::PI * 2.25,
        36,
        [0.16, 0.20, 0.28, 0.95],
    );
    // Redline arc (86%..100%).
    let a0 = std::f32::consts::PI * 0.75;
    let span = std::f32::consts::PI * 1.50;
    hud.arc_ring(
        cx,
        cy,
        dial_r - 12.0 * s,
        dial_r + 2.0 * s,
        a0 + span * 0.84,
        a0 + span,
        12,
        [0.72, 0.14, 0.16, 0.85],
    );
    let rpm_t = (st.rpm / p.specs.redline_rpm.max(5000.0)).clamp(0.0, 1.0);
    let rpm_col = if rpm_t > 0.88 {
        [1.0, 0.22, 0.18, 1.0]
    } else if rpm_t > 0.70 {
        [1.0, 0.78, 0.18, 1.0]
    } else {
        [0.24, 0.78, 1.0, 1.0]
    };
    hud.arc_ring(
        cx,
        cy,
        dial_r - 11.0 * s,
        dial_r + 1.0 * s,
        a0,
        a0 + span * rpm_t,
        30,
        rpm_col,
    );
    // Sweeping needle.
    let na = a0 + span * rpm_t;
    hud.line(
        cx,
        cy,
        cx + na.cos() * (dial_r - 6.0 * s),
        cy + na.sin() * (dial_r - 6.0 * s),
        2.8 * s,
        [1.0, 0.30, 0.20, 1.0],
    );
    hud.circle(cx, cy, 34.0 * s, 28, [0.05, 0.08, 0.13, 0.96]);

    // Gear digit.
    hud.text_center(st.gear_label(), cx, cy - 22.0 * s, 5.2 * s, [1.0, 0.90, 0.30, 1.0]);
    hud.text_center("GEAR", cx, cy + 16.0 * s, 1.2 * s, [0.62, 0.70, 0.80, 0.9]);

    // Digital speed readout below needle arc.
    let kmh = st.speed_kmh().round() as i32;
    let kmh_s = format!("{kmh:3}");
    hud.text_center(&kmh_s, cx, cy + 38.0 * s, 3.4 * s, [1.0, 1.0, 1.0, 1.0]);
    hud.text_center("KM/H", cx, cy + 64.0 * s, 1.25 * s, [0.66, 0.76, 0.88, 0.95]);

    // Throttle (green) and Brake (red) bars to the left of the tachometer.
    let bar_h = 112.0 * s;
    let bar_w = 12.0 * s;
    let bar_y = cy + dial_r - bar_h - 4.0 * s;
    let thr_x = cx - dial_r - 24.0 * s;
    let brk_x = thr_x - 18.0 * s;
    hud.rect(thr_x, bar_y, bar_w, bar_h, [0.04, 0.06, 0.11, 0.78]);
    let th = bar_h * st.throttle_applied.clamp(0.0, 1.0);
    hud.rect(thr_x + 1.5, bar_y + bar_h - th, bar_w - 3.0, th, [0.24, 0.92, 0.44, 0.96]);
    hud.rect(brk_x, bar_y, bar_w, bar_h, [0.04, 0.06, 0.11, 0.78]);
    let bh = if st.braking { bar_h * 0.92 } else { 0.0 };
    hud.rect(brk_x + 1.5, bar_y + bar_h - bh, bar_w - 3.0, bh, [0.98, 0.24, 0.20, 0.96]);

    // Center: countdown lights / GO! / lap banner / wrong way.
    if race.phase == RacePhase::Countdown {
        let ci = race.countdown.ceil() as i32;
        let lx = fw * 0.5;
        let ly = fh * 0.26;
        hud.rect(lx - 96.0 * s, ly - 32.0 * s, 192.0 * s, 64.0 * s, [0.04, 0.05, 0.08, 0.90]);
        hud.rect_outline(lx - 96.0 * s, ly - 32.0 * s, 192.0 * s, 64.0 * s, 2.0 * s, [0.22, 0.56, 0.96, 0.75]);
        for i in 0..3 {
            let cx = lx + (i as f32 - 1.0) * 56.0 * s;
            let lit = (3 - i) >= ci;
            if lit {
                hud.circle(cx, ly, 26.0 * s, 24, [1.0, 0.14, 0.10, 0.30]);
                hud.circle(cx, ly, 18.0 * s, 24, [1.0, 0.20, 0.16, 1.0]);
                hud.circle(cx - 4.0 * s, ly - 5.0 * s, 5.5 * s, 12, [1.0, 0.76, 0.68, 0.72]);
            } else {
                hud.circle(cx, ly, 18.0 * s, 24, [0.16, 0.10, 0.10, 0.92]);
            }
        }
        if (1..=3).contains(&ci) {
            hud.text_center(&ci.to_string(), lx, ly + 46.0 * s, 7.5 * s, [1.0, 0.96, 0.86, 1.0]);
        }
    } else if race.banner_timer > 0.0 && !race.banner_text.is_empty() && race.phase == RacePhase::Racing
    {
        let col = if race.banner_text == "GO!" {
            [0.30, 0.98, 0.48, 1.0]
        } else {
            [1.0, 0.90, 0.28, 1.0]
        };
        hud.text_center(&race.banner_text, fw * 0.5, fh * 0.28, 6.2 * s, col);
    }

    if p.wrong_way && race.phase == RacePhase::Racing {
        hud.rect(fw * 0.5 - 150.0 * s, fh * 0.16, 300.0 * s, 44.0 * s, [0.76, 0.10, 0.10, 0.88]);
        hud.text_center("WRONG WAY!", fw * 0.5, fh * 0.16 + 11.0 * s, 3.0 * s, [1.0, 1.0, 1.0, 1.0]);
    }

    // Pause menu overlay.
    if race.phase == RacePhase::Paused {
        hud.rect(0.0, 0.0, fw, fh, [0.02, 0.03, 0.06, 0.62]);
        let mw = 360.0 * s;
        let row_h = 44.0 * s;
        let mh = 76.0 * s + PAUSE_ITEMS.len() as f32 * row_h;
        let mx = (fw - mw) * 0.5;
        let my = (fh - mh) * 0.5;
        hud.rect(mx, my, mw, mh, [0.05, 0.08, 0.14, 0.94]);
        hud.rect_outline(mx, my, mw, mh, 2.0, [0.22, 0.60, 0.98, 0.9]);
        hud.text_center("PAUSED", fw * 0.5, my + 20.0 * s, 3.4 * s, [1.0, 1.0, 1.0, 1.0]);
        for (i, item) in PAUSE_ITEMS.iter().enumerate() {
            let ry = my + 62.0 * s + i as f32 * row_h;
            let sel = i == pause_sel;
            if sel {
                hud.rect(mx + 14.0 * s, ry, mw - 28.0 * s, row_h - 6.0 * s, [0.16, 0.52, 0.92, 0.92]);
            }
            hud.text_center(
                item,
                fw * 0.5,
                ry + 12.0 * s,
                1.85 * s,
                if sel { [1.0, 1.0, 1.0, 1.0] } else { [0.80, 0.86, 0.94, 0.92] },
            );
        }
    }

    // Finish standings overlay.
    if race.phase == RacePhase::Finished {
        hud.rect(0.0, 0.0, fw, fh, [0.02, 0.03, 0.06, 0.58]);
        let mw = 460.0 * s;
        let mh = 150.0 * s + race.racers.len() as f32 * 34.0 * s;
        let mx = (fw - mw) * 0.5;
        let my = (fh - mh) * 0.5;
        hud.rect(mx, my, mw, mh, [0.05, 0.08, 0.14, 0.94]);
        hud.rect_outline(mx, my, mw, mh, 2.0, [1.0, 0.84, 0.22, 0.95]);
        let headline = format!("FINISH - {}", ordinal(p.rank));
        hud.text_center(&headline, fw * 0.5, my + 22.0 * s, 3.8 * s, [1.0, 0.90, 0.28, 1.0]);
        let mut sorted: Vec<usize> = (0..race.racers.len()).collect();
        sorted.sort_by_key(|&i| race.racers[i].rank);
        for (row, idx) in sorted.into_iter().enumerate() {
            let r = &race.racers[idx];
            let ry = my + 78.0 * s + row as f32 * 34.0 * s;
            if r.is_player {
                hud.rect(mx + 14.0 * s, ry - 4.0 * s, mw - 28.0 * s, 28.0 * s, [0.16, 0.44, 0.78, 0.65]);
            }
            let col = if r.is_player { [1.0, 1.0, 1.0, 1.0] } else { [0.80, 0.86, 0.92, 0.9] };
            let tag = if r.is_player { "YOU" } else { "AI" };
            let left = format!("{}  {} ({})", ordinal(r.rank), r.car_id, tag);
            let right = if r.finished {
                format_lap_time(r.finish_time)
            } else {
                format!("LAP {}", r.lap)
            };
            hud.text_shadow(&left, mx + 24.0 * s, ry + 2.0 * s, 1.75 * s, col);
            hud.text_right(&right, mx + mw - 24.0 * s, ry + 2.0 * s, 1.75 * s, col);
        }
        hud.text_center(
            "ENTER/A: RESTART    ESC/B: SHOWROOM",
            fw * 0.5,
            my + mh - 36.0 * s,
            1.7 * s,
            [0.86, 0.92, 1.0, 0.95],
        );
    }
}

pub struct PerfOverlay<'a> {
    pub fps: f32,
    pub frame_ms: f32,
    pub p99_ms: f32,
    pub draw_calls: u32,
    pub triangles: u32,
    pub culled_draws: u32,
    pub vram_mib: f32,
    pub render_w: u32,
    pub render_h: u32,
    pub backend: &'a str,
}

pub fn draw_perf_overlay(hud: &mut Hud2D, w: i32, h: i32, p: &PerfOverlay<'_>) {
    let s = ((h as f32) / 720.0).clamp(0.62, 1.5);
    let line = if p.culled_draws > 0 {
        format!(
            "{:.0} FPS  {:.1}ms (P99 {:.1})  DC:{} (-{})  TRI:{:.1}K  {}x{}  {:.1}M  {}",
            p.fps,
            p.frame_ms,
            p.p99_ms,
            p.draw_calls,
            p.culled_draws,
            p.triangles as f32 / 1000.0,
            p.render_w,
            p.render_h,
            p.vram_mib,
            p.backend
        )
    } else {
        format!(
            "{:.0} FPS  {:.1}ms (P99 {:.1})  DC:{}  TRI:{:.1}K  {}x{}  {:.1}M  {}",
            p.fps,
            p.frame_ms,
            p.p99_ms,
            p.draw_calls,
            p.triangles as f32 / 1000.0,
            p.render_w,
            p.render_h,
            p.vram_mib,
            p.backend
        )
    };
    let ts = 1.45 * s;
    let tw = hud.text_width(&line, ts);
    let pad = 10.0 * s;
    let bw = tw + pad * 2.0;
    let bh = 22.0 * s;
    let bx = (w as f32 - bw) * 0.5;
    let by = 8.0 * s;
    let fps_col = if p.fps >= 55.0 {
        [0.34, 0.94, 0.54, 1.0]
    } else if p.fps >= 28.0 {
        [0.98, 0.80, 0.24, 1.0]
    } else {
        [0.98, 0.34, 0.26, 1.0]
    };
    hud.rect(bx, by, bw, bh, [0.02, 0.04, 0.08, 0.78]);
    hud.rect(bx, by, 3.0 * s, bh, fps_col);
    hud.text_shadow(&line, bx + pad, by + 6.0 * s, ts, fps_col);
}

fn draw_minimap(hud: &mut Hud2D, x: f32, y: f32, size: f32, race: &RaceSession) {
    let ribbon = &race.runway.ribbon;
    if ribbon.len() < 2 {
        return;
    }
    let mut min_x = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut min_z = f32::INFINITY;
    let mut max_z = f32::NEG_INFINITY;
    for rp in ribbon {
        min_x = min_x.min(rp.center[0]);
        max_x = max_x.max(rp.center[0]);
        min_z = min_z.min(rp.center[2]);
        max_z = max_z.max(rp.center[2]);
    }
    let pad = 16.0;
    let inner = (size - pad * 2.0).max(20.0);
    let span = (max_x - min_x).max(max_z - min_z).max(10.0);
    let ox = x + pad + (inner - (max_x - min_x) / span * inner) * 0.5;
    let oz = y + pad + (inner - (max_z - min_z) / span * inner) * 0.5;
    let map_pt = |wx: f32, wz: f32| -> (f32, f32) {
        (ox + (wx - min_x) / span * inner, oz + (wz - min_z) / span * inner)
    };

    hud.rect(x, y, size, size, [0.03, 0.05, 0.09, 0.56]);
    hud.rect_outline(x, y, size, size, 1.0, [0.30, 0.44, 0.64, 0.45]);

    let n = ribbon.len();
    let segs = if race.runway.is_circuit { n } else { n - 1 };
    for i in 0..segs {
        let a = map_pt(ribbon[i].center[0], ribbon[i].center[2]);
        let b = map_pt(ribbon[(i + 1) % n].center[0], ribbon[(i + 1) % n].center[2]);
        hud.line(a.0, a.1, b.0, b.1, 6.0, [0.0, 0.0, 0.0, 0.55]);
        hud.line(a.0, a.1, b.0, b.1, 3.2, [0.76, 0.80, 0.86, 0.88]);
    }
    // Start/finish marker.
    let sf = map_pt(ribbon[0].center[0], ribbon[0].center[2]);
    hud.circle(sf.0, sf.1, 3.8, 12, [1.0, 1.0, 1.0, 1.0]);

    // AI dots first, player dot on top.
    for r in &race.racers {
        if r.is_player {
            continue;
        }
        let pt = map_pt(r.state.pos[0], r.state.pos[2]);
        hud.circle(pt.0, pt.1, 3.8, 12, [0.22, 0.78, 1.0, 0.96]);
    }
    let p = race.player();
    let pp = map_pt(p.state.pos[0], p.state.pos[2]);
    hud.circle(pp.0, pp.1, 5.8, 14, [1.0, 1.0, 1.0, 1.0]);
    hud.circle(pp.0, pp.1, 4.0, 14, [1.0, 0.22, 0.18, 1.0]);
}
