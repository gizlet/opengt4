//! Racing HUD (tachometer, speedometer, minimap, lap timer, assist pills,
//! countdown, pause, standings) and interactive Showroom frontend rendered via `Hud2D`.

use std::collections::HashMap;
use std::env;

use opengt4_formats::gpb::{Gpb2Archive, GpbImage};
use opengt4_formats::runway::{SurfaceKind, TrackCondition};
use opengt4_formats::AssetSource;
use opengt4_gfx::gfx::TextureId;
use opengt4_gfx::{Hud2D, Renderer};
use opengt4_sim::physics::{CarSpecs, TireCompound};
use opengt4_sim::race::{
    format_lap_time, ordinal, AiDifficulty, RaceMode, RacePhase, RaceSession, PIT_FUEL_FRACS,
};

use crate::race_hud::{draw_authentic_gauge_cluster, draw_authentic_top_headers, RaceHudArt};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UiLang {
    #[default]
    Auto,
    En,
    Zh,
}

impl UiLang {
    pub fn resolve_zh(self) -> bool {
        match self {
            Self::En => false,
            Self::Zh => true,
            Self::Auto => ["GIZLET_LANG", "LC_ALL", "LC_MESSAGES", "LANG"]
                .iter()
                .filter_map(|k| env::var(k).ok())
                .any(|v| v.to_ascii_lowercase().starts_with("zh")),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::En => "en",
            Self::Zh => "zh",
        }
    }

    pub fn parse_str(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "en" => Some(Self::En),
            "zh" | "zh-cn" | "zh-tw" | "cn" => Some(Self::Zh),
            _ => None,
        }
    }
}

pub const RENDER_SCALES: [f32; 5] = [0.50, 0.60, 0.70, 0.85, 1.00];

pub fn step_render_scale(cur: f32, delta: isize) -> f32 {
    let mut best_idx = 0usize;
    let mut best_diff = f32::INFINITY;
    for (i, &v) in RENDER_SCALES.iter().enumerate() {
        let d = (cur - v).abs();
        if d < best_diff {
            best_diff = d;
            best_idx = i;
        }
    }
    let next = (best_idx as isize + delta.signum()).rem_euclid(RENDER_SCALES.len() as isize);
    RENDER_SCALES[next as usize]
}

pub struct ShowroomUiState<'a> {
    pub zh: bool,
    pub selected_row: usize,
    pub mode: RaceMode,
    pub car_id: &'a str,
    pub car_name: &'a str,
    pub car_short_name: &'a str,
    pub car_index: usize,
    pub car_count: usize,
    pub paint_index: usize,
    pub paint_count: usize,
    pub paint_name: Option<&'a str>,
    pub paint_rgb: [f32; 3],
    pub course_name: &'a str,
    pub course_index: usize,
    pub course_count: usize,
    pub course_best_lap: Option<f32>,
    pub laps: u32,
    pub auto_tx: bool,
    pub difficulty: AiDifficulty,
    pub abs_enabled: bool,
    pub tcs_enabled: bool,
    pub specs: CarSpecs,
    pub engine_summary: Option<&'a str>,
    pub disc_serial: &'a str,
    pub status_msg: Option<&'a str>,
    pub muted: bool,
    pub gtmode_selected: bool,
    pub car_filter_label: &'a str,
    pub course_filter_label: &'a str,
    pub course_contour: Option<&'a [[f32; 2]]>,
}

pub const SHOWROOM_ROWS: usize = 9;
pub const PAUSE_ITEM_COUNT: usize = 13;

#[inline]
fn tr<'a>(zh: bool, en: &'a str, cn: &'a str) -> &'a str {
    if zh { cn } else { en }
}

fn mode_label(mode: RaceMode, zh: bool) -> &'static str {
    match (mode, zh) {
        (RaceMode::ArcadeRace, false) => "ARCADE RACE (6 CARS)",
        (RaceMode::ArcadeRace, true) => "街机竞速 (6 车)",
        (RaceMode::TimeTrial, false) => "TIME TRIAL",
        (RaceMode::TimeTrial, true) => "计时挑战",
        (RaceMode::FreeRun, false) => "FREE RUN",
        (RaceMode::FreeRun, true) => "自由驾驶",
    }
}

fn difficulty_label(d: AiDifficulty, zh: bool) -> &'static str {
    match (d, zh) {
        (AiDifficulty::Easy, false) => "EASY",
        (AiDifficulty::Easy, true) => "简单",
        (AiDifficulty::Normal, false) => "NORMAL",
        (AiDifficulty::Normal, true) => "普通",
        (AiDifficulty::Hard, false) => "HARD",
        (AiDifficulty::Hard, true) => "困难",
    }
}

fn assists_label(tcs: bool, abs: bool, zh: bool) -> &'static str {
    match (tcs, abs, zh) {
        (true, true, _) => "TCS + ABS",
        (true, false, _) => "TCS",
        (false, true, _) => "ABS",
        (false, false, false) => "OFF (PRO)",
        (false, false, true) => "关闭 (拟真)",
    }
}

fn cam_label(race: &RaceSession, zh: bool) -> &'static str {
    if !zh {
        return race.camera.mode.label();
    }
    match race.camera.mode {
        opengt4_sim::race::RaceCameraMode::Chase => "追尾",
        opengt4_sim::race::RaceCameraMode::ChaseFar => "远景",
        opengt4_sim::race::RaceCameraMode::Hood => "机盖",
        opengt4_sim::race::RaceCameraMode::Bumper => "车头",
    }
}

pub fn draw_showroom_ui(hud: &mut Hud2D, w: i32, h: i32, st: &ShowroomUiState<'_>) {
    let zh = st.zh;
    let fw = w as f32;
    let fh = h as f32;
    let s = (fh / 720.0).clamp(0.62, 1.5);

    // Top banner gradient bar.
    hud.rect_vgrad(
        0.0,
        0.0,
        fw,
        74.0 * s,
        [0.03, 0.05, 0.10, 0.88],
        [0.03, 0.05, 0.10, 0.0],
    );
    hud.rect(28.0 * s, 20.0 * s, 6.0 * s, 32.0 * s, [0.16, 0.56, 0.98, 1.0]);
    hud.text_shadow("OPENGT4", 44.0 * s, 18.0 * s, 3.8 * s, [0.96, 0.98, 1.0, 1.0]);
    if fw >= 700.0 {
        hud.text_shadow(
            tr(zh, "CLEAN-ROOM RACING ENGINE", "纯净开源竞速引擎"),
            224.0 * s,
            28.0 * s,
            1.75 * s,
            [0.64, 0.78, 0.96, 0.95],
        );
    }
    let badge = if zh {
        format!("{}  |  {} 车  |  {} 赛道", st.disc_serial, st.car_count, st.course_count)
    } else {
        format!("{}  |  {} CARS  |  {} COURSES", st.disc_serial, st.car_count, st.course_count)
    };
    hud.text_right(&badge, fw - 28.0 * s, 26.0 * s, 1.65 * s, [0.76, 0.82, 0.90, 0.9]);

    // Left selector card (9 rows, compact on 640x480 so the turntable vehicle stays unobstructed).
    let narrow = fw <= 700.0;
    let px = if narrow { 16.0 * s } else { 26.0 * s };
    let py = 92.0 * s;
    let pw = if narrow { 342.0 * s } else { 404.0 * s };
    let row_h = 49.0 * s;
    let ph = row_h * SHOWROOM_ROWS as f32 + 24.0 * s;
    hud.rect(px, py, pw, ph, [0.05, 0.08, 0.14, 0.82]);
    hud.rect_outline(px, py, pw, ph, 1.5, [0.24, 0.44, 0.72, 0.65]);
    hud.rect(px, py, pw, 4.0 * s, [0.16, 0.56, 0.98, 1.0]);

    let mode_val = if st.gtmode_selected {
        tr(zh, "GT MODE (CAREER)", "GT 生涯模式").to_string()
    } else {
        mode_label(st.mode, zh).to_string()
    };
    let car_val = if st.car_short_name != st.car_id {
        format!("{} ({}/{})", st.car_short_name, st.car_index + 1, st.car_count)
    } else {
        format!("{} ({}/{})", st.car_id, st.car_index + 1, st.car_count)
    };
    let paint_val = match st.paint_name {
        Some(name) if !name.is_empty() => {
            format!("{name} ({}/{})", st.paint_index + 1, st.paint_count.max(1))
        }
        _ => format!(
            "{} {} / {}",
            tr(zh, "COLOR", "漆色"),
            st.paint_index + 1,
            st.paint_count.max(1)
        ),
    };
    let course_val = format!(
        "{} ({}/{})",
        st.course_name,
        st.course_index + 1,
        st.course_count.max(1)
    );
    let laps_val = if st.mode == RaceMode::ArcadeRace {
        if zh {
            format!("{} 圈", st.laps)
        } else {
            format!("{} LAPS", st.laps)
        }
    } else {
        tr(zh, "OPEN", "不限").to_string()
    };
    let tx_val = if st.auto_tx {
        tr(zh, "AUTO (AT)", "自动 (AT)").to_string()
    } else {
        tr(zh, "MANUAL (MT)", "手动 (MT)").to_string()
    };
    let diff_val = difficulty_label(st.difficulty, zh).to_string();
    let assists_val = assists_label(st.tcs_enabled, st.abs_enabled, zh).to_string();

    let rows: [(&str, String, bool); SHOWROOM_ROWS] = [
        (tr(zh, "MODE", "模式"), mode_val, false),
        (tr(zh, "CAR", "车辆"), car_val, false),
        (tr(zh, "PAINT", "车漆"), paint_val, true),
        (tr(zh, "COURSE", "赛道"), course_val, false),
        (tr(zh, "LAPS", "圈数"), laps_val, false),
        (tr(zh, "GEARBOX", "变速箱"), tx_val, false),
        (tr(zh, "AI LEVEL", "难度"), diff_val, false),
        (tr(zh, "ASSISTS", "辅助"), assists_val, false),
        (tr(zh, "START RACE", "开始比赛"), String::new(), false),
    ];

    for (i, (label, val, is_paint)) in rows.iter().enumerate() {
        let ry = py + 12.0 * s + i as f32 * row_h;
        let sel = i == st.selected_row;
        let is_start = i == SHOWROOM_ROWS - 1;
        if is_start {
            let bg = if sel {
                [0.18, 0.62, 0.98, 0.98]
            } else {
                [0.10, 0.30, 0.56, 0.85]
            };
            hud.rect(px + 14.0 * s, ry + 5.0 * s, pw - 28.0 * s, row_h - 8.0 * s, bg);
            if sel {
                hud.rect_outline(
                    px + 14.0 * s,
                    ry + 5.0 * s,
                    pw - 28.0 * s,
                    row_h - 8.0 * s,
                    2.0,
                    [0.95, 0.98, 1.0, 1.0],
                );
            }
            hud.text_center(
                if st.gtmode_selected {
                    tr(zh, ">> ENTER GT MODE <<", ">> 进入 GT 模式 <<")
                } else {
                    tr(zh, ">> START RACE <<", ">> 开始比赛 <<")
                },
                px + pw * 0.5,
                ry + 15.0 * s,
                2.3 * s,
                [1.0, 1.0, 1.0, 1.0],
            );
            continue;
        }

        if sel {
            hud.rect(
                px + 8.0 * s,
                ry + 2.0 * s,
                pw - 16.0 * s,
                row_h - 4.0 * s,
                [0.14, 0.32, 0.56, 0.72],
            );
            hud.rect(
                px + 8.0 * s,
                ry + 2.0 * s,
                4.0 * s,
                row_h - 4.0 * s,
                [0.28, 0.72, 1.0, 1.0],
            );
        }
        hud.text_shadow(
            label,
            px + 20.0 * s,
            ry + 6.0 * s,
            1.22 * s,
            if sel {
                [0.62, 0.84, 1.0, 1.0]
            } else {
                [0.56, 0.64, 0.74, 0.9]
            },
        );
        if i == 1 && !st.car_filter_label.is_empty() && st.car_filter_label != "ALL" {
            let fl = format!("[{}]", st.car_filter_label);
            hud.text_right(&fl, px + pw - 20.0 * s, ry + 6.0 * s, 1.15 * s, [0.98, 0.80, 0.34, 0.95]);
        }
        if i == 3 {
            if let Some(best) = st.course_best_lap {
                let rec = format!("{} {}", tr(zh, "BEST", "纪录"), format_lap_time(best));
                hud.text_right(
                    &rec,
                    px + pw - 20.0 * s,
                    ry + 6.0 * s,
                    1.20 * s,
                    [0.42, 0.94, 0.58, 0.95],
                );
            } else if !st.course_filter_label.is_empty() && st.course_filter_label != "ALL" && st.course_filter_label != "全部" {
                let fl = format!("[{}]", st.course_filter_label);
                hud.text_right(&fl, px + pw - 20.0 * s, ry + 6.0 * s, 1.15 * s, [0.42, 0.84, 1.0, 0.95]);
            }
        }
        let tx = if *is_paint {
            hud.rect(
                px + 20.0 * s,
                ry + 25.0 * s,
                20.0 * s,
                13.0 * s,
                [st.paint_rgb[0], st.paint_rgb[1], st.paint_rgb[2], 1.0],
            );
            hud.rect_outline(
                px + 20.0 * s,
                ry + 25.0 * s,
                20.0 * s,
                13.0 * s,
                1.0,
                [1.0, 1.0, 1.0, 0.85],
            );
            px + 48.0 * s
        } else {
            px + 20.0 * s
        };
        let val_scale = 1.60 * s;
        let max_val_w = (px + pw - tx - 18.0 * s).max(60.0);
        let disp = if sel {
            let inner = hud.truncate_text(val, val_scale, (max_val_w - 28.0 * s).max(40.0));
            format!("< {inner} >")
        } else {
            hud.truncate_text(val, val_scale, max_val_w)
        };
        hud.text_shadow(
            &disp,
            tx,
            ry + 25.0 * s,
            val_scale,
            if sel {
                [1.0, 1.0, 1.0, 1.0]
            } else {
                [0.86, 0.90, 0.95, 0.92]
            },
        );
    }

    // Right compact vehicle spec card.
    let sw = if narrow { 244.0 * s } else { 272.0 * s };
    let sh = 206.0 * s;
    let sx = fw - sw - if narrow { 16.0 * s } else { 26.0 * s };
    let sy = 92.0 * s;
    hud.rect(sx, sy, sw, sh, [0.05, 0.08, 0.14, 0.78]);
    hud.rect_outline(sx, sy, sw, sh, 1.5, [0.24, 0.44, 0.72, 0.55]);
    let spec_hdr = if st.specs.from_db {
        tr(zh, "SPECS (DB)", "原厂参数")
    } else {
        tr(zh, "EST. SPECS", "估算参数")
    };
    hud.text_shadow(
        spec_hdr,
        sx + 14.0 * s,
        sy + 11.0 * s,
        1.7 * s,
        if st.specs.from_db {
            [0.42, 0.92, 0.62, 1.0]
        } else {
            [0.62, 0.84, 1.0, 1.0]
        },
    );
    hud.rect(sx + 14.0 * s, sy + 30.0 * s, sw - 28.0 * s, 1.5, [0.24, 0.44, 0.72, 0.55]);

    let eng_val = match st.engine_summary {
        Some(sum) if !sum.is_empty() => sum.to_string(),
        _ => format!("{} CYL", st.specs.cylinders),
    };
    let gear_val = if zh {
        format!("{} 挡", st.specs.max_gear())
    } else {
        format!("{}-SPD", st.specs.max_gear())
    };
    let spec_rows = [
        (tr(zh, "POWER", "马力"), format!("{} PS", st.specs.horsepower_ps())),
        (tr(zh, "TORQUE", "扭矩"), format!("{} NM", st.specs.peak_torque_nm.round() as u32)),
        (tr(zh, "WEIGHT", "车重"), format!("{} KG", st.specs.mass_kg.round() as u32)),
        (tr(zh, "DRIVE", "驱动"), st.specs.drivetrain.label().to_string()),
        (tr(zh, "ENGINE", "引擎"), eng_val),
        (tr(zh, "GEARS", "挡位"), gear_val),
        (tr(zh, "REDLINE", "红线"), format!("{} RPM", st.specs.redline_rpm.round() as u32)),
    ];
    for (i, (k, v)) in spec_rows.iter().enumerate() {
        let ry = sy + 42.0 * s + i as f32 * 22.0 * s;
        hud.text_shadow(k, sx + 14.0 * s, ry, 1.4 * s, [0.60, 0.68, 0.78, 0.92]);
        let fit = hud.truncate_text(v, 1.45 * s, sw - 102.0 * s);
        hud.text_right(&fit, sx + sw - 14.0 * s, ry, 1.45 * s, [0.95, 0.97, 1.0, 1.0]);
    }

    // Compact 2D course contour preview directly beneath the spec card on desktop/wide view.
    if let Some(pts) = st.course_contour {
        if pts.len() >= 4 && !narrow {
            crate::gtmode_ui::draw_course_contour(
                hud,
                sx + sw - 128.0 * s,
                sy + sh + 10.0 * s,
                128.0 * s,
                78.0 * s,
                pts,
                [0.36, 0.84, 1.0, 0.92],
            );
        }
    }

    // Bottom-right full vehicle name header (when no error toast is active).
    if let Some(msg) = st.status_msg {
        let mw = (440.0 * s).min(fw - 40.0 * s);
        hud.rect(
            (fw - mw) * 0.5,
            fh - 90.0 * s,
            mw,
            34.0 * s,
            [0.42, 0.12, 0.12, 0.92],
        );
        let fit = hud.truncate_text(msg, 1.7 * s, mw - 20.0 * s);
        hud.text_center(&fit, fw * 0.5, fh - 79.0 * s, 1.7 * s, [1.0, 1.0, 1.0, 1.0]);
    } else if !st.car_name.is_empty() {
        let max_title_w = (fw - (px + pw) - 52.0 * s).max(160.0);
        let title_fit = hud.truncate_text(st.car_name, 2.0 * s, max_title_w);
        hud.text_right(
            &title_fit,
            fw - 28.0 * s,
            fh - 78.0 * s,
            2.0 * s,
            [0.98, 0.99, 1.0, 0.96],
        );
    }

    // Bottom hint bar.
    hud.rect(0.0, fh - 36.0 * s, fw, 36.0 * s, [0.02, 0.04, 0.08, 0.84]);
    let hint_raw = if zh {
        format!(
            "方向: 选择  F/X: 筛选  G/Y: GT模式  A: 开始  M: {}  ESC: 退出",
            if st.muted { "取消静音" } else { "静音" }
        )
    } else {
        format!(
            "U/D: SEL  L/R: CHG  F: FILTER  G: GT MODE  ENTER/A: START  M: {}",
            if st.muted { "UNMUTE" } else { "MUTE" }
        )
    };
    let hint = hud.truncate_text(&hint_raw, 1.4 * s, fw - 24.0 * s);
    hud.text_center(&hint, fw * 0.5, fh - 24.0 * s, 1.4 * s, [0.74, 0.80, 0.88, 0.92]);
}

#[derive(Clone, Copy, Default)]
pub struct HudExtras<'a> {
    pub quality_label: &'a str,
    pub mirror_on: bool,
    pub mirror_rect: Option<(i32, i32, i32, i32)>,
    pub sun_screen: Option<[f32; 3]>,
    pub hide_hud: bool,
    pub race_hud: Option<&'a RaceHudArt>,
}

#[allow(clippy::too_many_arguments)]
pub fn draw_race_hud(
    hud: &mut Hud2D,
    w: i32,
    h: i32,
    race: &RaceSession,
    pause_sel: usize,
    muted: bool,
    bgm_label: Option<&str>,
    render_scale: f32,
    zh: bool,
) {
    draw_race_hud_ex(hud, w, h, race, pause_sel, muted, bgm_label, render_scale, zh, &HudExtras::default());
}

#[allow(clippy::too_many_arguments)]
pub fn draw_race_hud_ex(
    hud: &mut Hud2D,
    w: i32,
    h: i32,
    race: &RaceSession,
    pause_sel: usize,
    muted: bool,
    bgm_label: Option<&str>,
    render_scale: f32,
    zh: bool,
    extras: &HudExtras<'_>,
) {
    let fw = w as f32;
    let fh = h as f32;
    let s = (fh / 720.0).clamp(0.60, 1.5);
    let p = race.player();
    let st = p.state;

    // Subtle rain streaks on wet circuits (drawn behind HUD cards).
    if race.runway.condition == TrackCondition::Wet && race.phase != RacePhase::Paused {
        let spd = st.speed_mps.clamp(0.0, 75.0);
        let t = race.race_clock;
        for k in 0..34u32 {
            let kf = k as f32;
            let sx = ((kf * 137.5 + t * (90.0 + (k % 5) as f32 * 28.0)).rem_euclid(fw + 40.0)) - 20.0;
            let sy = ((kf * 89.3 + t * (620.0 + (k % 7) as f32 * 95.0)).rem_euclid(fh + 60.0)) - 30.0;
            let len = (18.0 + spd * 0.25 + (k % 3) as f32 * 8.0) * s;
            let dx = -len * (0.14 + (k % 4) as f32 * 0.03);
            hud.line(sx, sy, sx + dx, sy + len, 1.2 * s, [0.78, 0.86, 0.96, 0.20]);
        }
    }

    // Subtle sun glare / lens flare when looking toward the sun.
    if let Some([sx, sy, intensity]) = extras.sun_screen {
        if intensity > 0.05 && race.phase != RacePhase::Paused {
            let a = intensity.clamp(0.0, 1.0);
            hud.circle(sx, sy, 92.0 * s, 28, [1.0, 0.92, 0.72, 0.14 * a]);
            hud.circle(sx, sy, 42.0 * s, 20, [1.0, 0.96, 0.84, 0.24 * a]);
            let cx0 = fw * 0.5;
            let cy0 = fh * 0.5;
            let vx = cx0 - sx;
            let vy = cy0 - sy;
            hud.circle(cx0 + vx * 0.28, cy0 + vy * 0.28, 22.0 * s, 16, [0.72, 0.88, 1.0, 0.10 * a]);
            hud.circle(cx0 + vx * 0.62, cy0 + vy * 0.62, 14.0 * s, 14, [1.0, 0.78, 0.48, 0.12 * a]);
        }
    }

    // Crisp metallic border around the live rearview mirror PIP when drawn.
    if let Some((mx, my, mw, mh)) = extras.mirror_rect {
        let (fx, fy, fw_m, fh_m) = (mx as f32, my as f32, mw as f32, mh as f32);
        hud.rect_outline(fx - 2.0, fy - 2.0, fw_m + 4.0, fh_m + 4.0, 2.0, [0.12, 0.16, 0.24, 0.95]);
        hud.rect_outline(fx - 0.5, fy - 0.5, fw_m + 1.0, fh_m + 1.0, 1.0, [0.58, 0.70, 0.86, 0.78]);
    }

    if extras.hide_hud && race.phase == RacePhase::Racing {
        return;
    }

    // === Authentic Disc Race HUD (`race_display/gt4/*/display.gpb`) when available ===
    let auth_hud = extras.race_hud.filter(|a| a.is_loaded());
    let tl_x = 18.0 * s;
    let tl_y = 14.0 * s;
    let tl_w = 248.0 * s;
    let mut left_sub_y = if let Some(rh) = auth_hud {
        draw_authentic_top_headers(hud, fw, fh, race, rh, zh, muted, bgm_label)
    } else {
        hud.rect(tl_x, tl_y, tl_w, 78.0 * s, [0.03, 0.05, 0.10, 0.72]);
        hud.rect(tl_x, tl_y, 4.5 * s, 78.0 * s, [0.92, 0.18, 0.18, 0.98]);
        if race.mode == RaceMode::ArcadeRace {
            hud.text_shadow(tr(zh, "POS", "名次"), tl_x + 12.0 * s, tl_y + 8.0 * s, 1.3 * s, [0.70, 0.78, 0.90, 0.95]);
            let pos_num = format!("{}", p.rank);
            let pos_den = format!("/{}", race.racers.len());
            hud.race_num(1, &pos_num, tl_x + 12.0 * s, tl_y + 24.0 * s, 28.0 * s, [1.0, 0.88, 0.28, 1.0]);
            let pw = hud.race_num_width(1, &pos_num, 28.0 * s);
            hud.race_num(0, &pos_den, tl_x + 14.0 * s + pw, tl_y + 34.0 * s, 16.0 * s, [0.80, 0.86, 0.94, 0.92]);

            hud.text_shadow(tr(zh, "LAP", "圈数"), tl_x + 126.0 * s, tl_y + 8.0 * s, 1.3 * s, [0.70, 0.78, 0.90, 0.95]);
            let lap_disp = p.lap.min(race.total_laps);
            let lap_num = format!("{lap_disp}");
            let lap_den = format!("/{}", race.total_laps);
            hud.race_num(1, &lap_num, tl_x + 126.0 * s, tl_y + 24.0 * s, 28.0 * s, [0.98, 0.99, 1.0, 1.0]);
            let lw = hud.race_num_width(1, &lap_num, 28.0 * s);
            hud.race_num(0, &lap_den, tl_x + 128.0 * s + lw, tl_y + 34.0 * s, 16.0 * s, [0.80, 0.86, 0.94, 0.92]);
        } else {
            hud.text_shadow(mode_label(race.mode, zh), tl_x + 12.0 * s, tl_y + 10.0 * s, 1.35 * s, [0.64, 0.82, 1.0, 1.0]);
            let lap_s = format!("LAP {}", p.lap);
            hud.race_num(1, &lap_s, tl_x + 12.0 * s, tl_y + 26.0 * s, 24.0 * s, [0.98, 0.99, 1.0, 1.0]);
        }
        let crs_raw = format!("{} ({:.2} KM)", race.course_name, race.runway.track_length / 1000.0);
        let crs_line = hud.truncate_text(&crs_raw, 1.25 * s, tl_w - 20.0 * s);
        hud.text_shadow(&crs_line, tl_x + 12.0 * s, tl_y + 57.0 * s, 1.25 * s, [0.76, 0.84, 0.94, 0.92]);
        tl_y + 84.0 * s
    };
    if race.mode == RaceMode::ArcadeRace {
        if let Some((ref_rank, gap)) = race.gap_to_ahead_seconds(race.player_idx) {
            let (gap_s, gap_col) = if gap < 0.0 {
                (format!("P{ref_rank} {:.2}s", gap), [0.36, 0.96, 0.54, 0.96])
            } else {
                (format!("P{ref_rank} +{:.2}s", gap), [1.0, 0.78, 0.30, 0.96])
            };
            hud.rect(tl_x, left_sub_y, 126.0 * s, 22.0 * s, [0.03, 0.05, 0.10, 0.68]);
            hud.text_shadow(&gap_s, tl_x + 8.0 * s, left_sub_y + 5.0 * s, 1.3 * s, gap_col);
            left_sub_y += 26.0 * s;
        }
    }
    if race.lap_delta_timer > 0.0 && race.phase != RacePhase::Paused {
        if let Some(delta) = race.last_lap_delta {
            let faster = delta <= 0.0;
            let (txt, col, bg) = if race.last_lap_was_record {
                (
                    format!("{} {:+.3}s", tr(zh, "NEW RECORD!", "新纪录!"), delta),
                    [0.32, 0.98, 0.54, 1.0],
                    [0.05, 0.24, 0.12, 0.88],
                )
            } else if faster {
                (format!("{:+.3}s", delta), [0.36, 0.96, 0.54, 1.0], [0.05, 0.20, 0.11, 0.84])
            } else {
                (format!("{:+.3}s", delta), [1.0, 0.42, 0.36, 1.0], [0.24, 0.07, 0.07, 0.84])
            };
            let ts = 1.45 * s;
            let bw = (hud.text_width(&txt, ts) + 18.0 * s).min(tl_w);
            hud.rect(tl_x, left_sub_y, bw, 24.0 * s, bg);
            hud.rect(tl_x, left_sub_y, 4.0 * s, 24.0 * s, col);
            hud.text_shadow(&txt, tl_x + 10.0 * s, left_sub_y + 6.0 * s, ts, col);
            left_sub_y += 28.0 * s;
        } else if race.last_lap_was_record {
            let txt = tr(zh, "NEW RECORD!", "新纪录!");
            let bw = (hud.text_width(txt, 1.45 * s) + 18.0 * s).min(tl_w);
            hud.rect(tl_x, left_sub_y, bw, 24.0 * s, [0.05, 0.24, 0.12, 0.88]);
            hud.rect(tl_x, left_sub_y, 4.0 * s, 24.0 * s, [1.0, 0.86, 0.26, 1.0]);
            hud.text_shadow(txt, tl_x + 10.0 * s, left_sub_y + 6.0 * s, 1.45 * s, [1.0, 0.90, 0.32, 1.0]);
            left_sub_y += 28.0 * s;
        }
    }
    if race.sector_delta_timer > 0.0 && race.phase != RacePhase::Paused {
        if let Some(sd) = race.last_sector_delta {
            let s_num = race.current_sector.max(1);
            let faster = sd <= 0.0;
            let (col, bg) = if faster {
                ([0.36, 0.96, 0.54, 1.0], [0.05, 0.20, 0.11, 0.84])
            } else {
                ([1.0, 0.44, 0.36, 1.0], [0.24, 0.07, 0.07, 0.84])
            };
            let txt = format!("S{s_num} {:+.3}s", sd);
            let bw = (hud.text_width(&txt, 1.4 * s) + 18.0 * s).min(tl_w);
            hud.rect(tl_x, left_sub_y, bw, 22.0 * s, bg);
            hud.rect(tl_x, left_sub_y, 3.5 * s, 22.0 * s, col);
            hud.text_shadow(&txt, tl_x + 10.0 * s, left_sub_y + 5.0 * s, 1.4 * s, col);
        }
    }

    // Top-right: fallback timer card when `display.gpb` is absent + Top-right track minimap.
    let tr_w = 248.0 * s;
    let tr_x = fw - tr_w - 18.0 * s;
    let tr_y = 14.0 * s;
    if auth_hud.is_none() {
        hud.rect(tr_x, tr_y, tr_w, 68.0 * s, [0.03, 0.05, 0.10, 0.72]);
        hud.rect(tr_x + tr_w - 4.5 * s, tr_y, 4.5 * s, 68.0 * s, [0.18, 0.62, 0.98, 1.0]);
        hud.text_shadow(tr(zh, "TIME", "本圈"), tr_x + 10.0 * s, tr_y + 10.0 * s, 1.28 * s, [0.66, 0.76, 0.88, 0.95]);
        hud.race_num_right(
            0,
            &format_lap_time(p.lap_time),
            tr_x + tr_w - 12.0 * s,
            tr_y + 6.0 * s,
            19.0 * s,
            [1.0, 1.0, 1.0, 1.0],
        );
        hud.text_shadow(tr(zh, "BEST", "最快"), tr_x + 10.0 * s, tr_y + 33.0 * s, 1.28 * s, [0.66, 0.76, 0.88, 0.95]);
        let best_s = p
            .best_lap
            .map(format_lap_time)
            .unwrap_or_else(|| "-:--.---".to_string());
        hud.race_num_right(
            0,
            &best_s,
            tr_x + tr_w - 12.0 * s,
            tr_y + 30.0 * s,
            16.5 * s,
            [0.42, 0.94, 0.58, 1.0],
        );
        let meta = format!(
            "{} | {} | {}",
            cam_label(race, zh),
            if st.auto_transmission { "AT" } else { "MT" },
            if muted { tr(zh, "MUTE", "静音") } else { "SFX" }
        );
        hud.text_right(&meta, tr_x + tr_w - 12.0 * s, tr_y + 51.0 * s, 1.15 * s, [0.74, 0.82, 0.92, 0.9]);
    }

    // Top-Right Track Minimap directly beneath the timer cluster.
    let map_sz = 144.0 * s;
    let map_y = if auth_hud.is_some() { tr_y + 68.0 * s } else { tr_y + 76.0 * s };
    draw_minimap(hud, fw - map_sz - 16.0 * s, map_y, map_sz, race, auth_hud);
    if let Some(track) = bgm_label {
        if !muted {
            hud.text_right(track, fw - 20.0 * s, map_y + map_sz + 4.0 * s, 1.1 * s, [0.80, 0.86, 0.94, 0.72]);
        }
    }

    // Active penalty, pit-service & pit-request status pills top-center.
    if race.pit_menu.service_timer > 0.0 && race.phase == RacePhase::Racing {
        let py = if extras.mirror_rect.is_some() { 94.0 * s } else { 18.0 * s };
        let pw = 216.0 * s;
        let px = (fw - pw) * 0.5;
        let prog = (1.0 - race.pit_menu.service_timer / 2.4).clamp(0.0, 1.0);
        hud.rect(px, py, pw, 28.0 * s, [0.06, 0.24, 0.44, 0.92]);
        hud.rect(px + 2.0, py + 23.0 * s, (pw - 4.0) * prog, 3.0 * s, [0.36, 0.96, 0.56, 0.98]);
        hud.rect_outline(px, py, pw, 28.0 * s, 1.4, [0.46, 0.84, 1.0, 0.95]);
        let txt = format!(
            "{} {:.1}s",
            tr(zh, "PIT SERVICE", "进站维修中"),
            race.pit_menu.service_timer
        );
        hud.text_center(&txt, fw * 0.5, py + 6.0 * s, 1.45 * s, [0.94, 0.98, 1.0, 1.0]);
    } else if st.penalty_timer > 0.0 && race.phase == RacePhase::Racing {
        let py = if extras.mirror_rect.is_some() { 94.0 * s } else { 18.0 * s };
        let pw = 176.0 * s;
        let px = (fw - pw) * 0.5;
        hud.rect(px, py, pw, 28.0 * s, [0.62, 0.10, 0.08, 0.90]);
        hud.rect_outline(px, py, pw, 28.0 * s, 1.4, [1.0, 0.42, 0.28, 0.95]);
        let txt = format!("{} {:.1}s", tr(zh, "PENALTY", "罚时"), st.penalty_timer);
        hud.text_center(&txt, fw * 0.5, py + 7.0 * s, 1.55 * s, [1.0, 0.94, 0.88, 1.0]);
    } else if race.pit_requested && race.phase == RacePhase::Racing {
        let py = if extras.mirror_rect.is_some() { 94.0 * s } else { 18.0 * s };
        let pw = 128.0 * s;
        let px = (fw - pw) * 0.5;
        hud.rect(px, py, pw, 24.0 * s, [0.06, 0.26, 0.50, 0.88]);
        hud.text_center(tr(zh, "PIT IN", "准备进站"), fw * 0.5, py + 6.0 * s, 1.4 * s, [0.76, 0.94, 1.0, 1.0]);
    }

    // === Bottom-Center Instrument Cluster (authentic disc twin-pod gauges when loaded) ===
    let cl_y = if let Some(rh) = auth_hud {
        draw_authentic_gauge_cluster(hud, fw, fh, race, rh, zh)
    } else {
        let cluster_w = if fw <= 700.0 { 472.0 * s } else { 520.0 * s };
        let cluster_h = 98.0 * s;
        let cl_x = (fw - cluster_w) * 0.5;
        let cy_box = fh - cluster_h - 22.0 * s;
        hud.rect(cl_x, cy_box, cluster_w, cluster_h, [0.02, 0.04, 0.08, 0.78]);
        hud.rect(cl_x, cy_box, cluster_w, 2.5 * s, [0.88, 0.20, 0.20, 0.92]);
        hud.rect_outline(cl_x, cy_box, cluster_w, cluster_h, 1.2, [0.34, 0.46, 0.64, 0.55]);

        let tire_x = cl_x + 12.0 * s;
        let tire_y = cy_box + 10.0 * s;
        let offsets = [(0.0, 0.0), (16.0, 0.0), (0.0, 22.0), (16.0, 22.0)];
        for (c, &(ox, oy)) in offsets.iter().enumerate() {
            let tc = st.tire_temp_c[c];
            let col = if tc < 55.0 {
                [0.34, 0.72, 1.0, 0.95]
            } else if tc < 98.0 {
                [0.32, 0.92, 0.48, 0.95]
            } else if tc < 116.0 {
                [1.0, 0.74, 0.18, 0.95]
            } else {
                [1.0, 0.24, 0.20, 0.98]
            };
            let tw = 11.0 * s;
            let th = 16.0 * s;
            let fill = if race.wear_fuel_enabled {
                th * st.tire_wear[c].clamp(0.0, 1.0)
            } else {
                th
            };
            hud.rect(tire_x + ox * s, tire_y + oy * s, tw, th, [0.12, 0.16, 0.22, 0.92]);
            hud.rect(tire_x + ox * s, tire_y + oy * s + (th - fill), tw, fill, col);
        }
        if race.wear_fuel_enabled {
            let fx = tire_x + 34.0 * s;
            let fh_b = 38.0 * s;
            let ffill = fh_b * st.fuel.clamp(0.0, 1.0);
            let fcol = if st.fuel < 0.18 { [1.0, 0.26, 0.20, 0.98] } else { [1.0, 0.78, 0.22, 0.95] };
            hud.rect(fx, tire_y, 7.0 * s, fh_b, [0.12, 0.16, 0.22, 0.92]);
            hud.rect(fx, tire_y + (fh_b - ffill), 7.0 * s, ffill, fcol);
        }
        let (surf_txt, surf_col) = match st.surface {
            SurfaceKind::Asphalt => (tr(zh, "ASPHALT", "柏油"), [0.35, 0.84, 0.54, 0.95]),
            SurfaceKind::Curb => (tr(zh, "CURB", "路肩"), [0.98, 0.74, 0.22, 0.95]),
            SurfaceKind::Wet => (tr(zh, "WET", "湿地"), [0.36, 0.76, 0.98, 0.95]),
            SurfaceKind::Dirt => (tr(zh, "DIRT", "砂石"), [0.84, 0.62, 0.36, 0.95]),
            SurfaceKind::Snow => (tr(zh, "SNOW", "冰雪"), [0.82, 0.92, 1.00, 0.95]),
            SurfaceKind::OffTrack => (tr(zh, "OFF", "草地"), [0.96, 0.38, 0.26, 0.95]),
        };
        hud.text_shadow(surf_txt, tire_x, cy_box + 56.0 * s, 1.15 * s, surf_col);
        draw_assist_pill(hud, tire_x, cy_box + 73.0 * s, 36.0 * s, 17.0 * s, s * 0.85, "TCS", st.tcs_enabled, st.tcs_active);
        draw_assist_pill(hud, tire_x + 40.0 * s, cy_box + 73.0 * s, 36.0 * s, 17.0 * s, s * 0.85, "ABS", st.abs_enabled, st.abs_active);

        let spd_rx = cl_x + cluster_w * 0.41;
        let kmh = st.speed_kmh().round() as i32;
        let kmh_s = format!("{kmh}");
        hud.race_num_right(1, &kmh_s, spd_rx, cy_box + 16.0 * s, 40.0 * s, [1.0, 1.0, 1.0, 1.0]);
        hud.text_right("KM/H", spd_rx, cy_box + 60.0 * s, 1.2 * s, [0.66, 0.76, 0.88, 0.95]);
        let sbar_w = 104.0 * s;
        let sbar_x = spd_rx - sbar_w;
        let sbar_y = cy_box + 78.0 * s;
        let spd_frac = (kmh as f32 / 320.0).clamp(0.0, 1.0);
        hud.rect(sbar_x, sbar_y, sbar_w, 7.0 * s, [0.12, 0.16, 0.24, 0.95]);
        hud.rect(sbar_x, sbar_y, sbar_w * spd_frac, 7.0 * s, [0.24, 0.80, 1.0, 0.98]);

        let gbox_w = 64.0 * s;
        let gbox_h = 68.0 * s;
        let gbox_x = cl_x + (cluster_w - gbox_w) * 0.5;
        let gbox_y = cy_box + 10.0 * s;
        let near_redline = st.rpm >= p.specs.redline_rpm * 0.96
            && st.gear >= 1
            && st.gear < p.specs.max_gear() as i8
            && race.phase == RacePhase::Racing;
        let shift_flash = near_redline && ((race.race_clock * 10.0) as u32) % 2 == 0;
        hud.rect(
            gbox_x,
            gbox_y,
            gbox_w,
            gbox_h,
            if shift_flash { [0.68, 0.12, 0.10, 0.96] } else { [0.08, 0.04, 0.06, 0.94] },
        );
        hud.rect_outline(
            gbox_x,
            gbox_y,
            gbox_w,
            gbox_h,
            1.8,
            if shift_flash { [1.0, 0.92, 0.32, 1.0] } else { [0.92, 0.22, 0.20, 0.92] },
        );
        hud.race_num_center(
            5,
            st.gear_label(),
            gbox_x + gbox_w * 0.5,
            gbox_y + 8.0 * s,
            46.0 * s,
            if shift_flash { [1.0, 0.98, 0.88, 1.0] } else { [1.0, 0.26, 0.22, 1.0] },
        );
        let gear_sub = if near_redline {
            tr(zh, "SHIFT!", "升挡!")
        } else if st.auto_transmission {
            "AT"
        } else {
            "MT"
        };
        hud.text_center(
            gear_sub,
            gbox_x + gbox_w * 0.5,
            gbox_y + gbox_h + 4.0 * s,
            1.15 * s,
            if near_redline { [1.0, 0.36, 0.24, 1.0] } else { [0.76, 0.84, 0.94, 0.9] },
        );

        let dial_r = 40.0 * s;
        let cx = cl_x + cluster_w * 0.72;
        let cy = cy_box + cluster_h * 0.54;
        let a0 = std::f32::consts::PI * 0.75;
        let span = std::f32::consts::PI * 1.50;
        let max_rpm = p.specs.rev_limit_rpm.max(p.specs.redline_rpm).max(3000.0);
        let red_t = (p.specs.redline_rpm / max_rpm).clamp(0.70, 0.96);
        let rpm_t = (st.rpm / max_rpm).clamp(0.0, 1.0);
        hud.circle(cx, cy, dial_r + 3.0 * s, 32, [0.03, 0.05, 0.09, 0.92]);
        hud.arc_ring(cx, cy, dial_r - 9.0 * s, dial_r + 1.0 * s, a0, a0 + span, 28, [0.16, 0.20, 0.28, 0.95]);
        hud.arc_ring(cx, cy, dial_r - 9.0 * s, dial_r + 1.0 * s, a0 + span * red_t, a0 + span, 10, [0.80, 0.14, 0.14, 0.92]);
        let rpm_col = if st.rpm >= p.specs.redline_rpm * 0.96 {
            [1.0, 0.22, 0.18, 1.0]
        } else if rpm_t > 0.72 {
            [1.0, 0.78, 0.20, 1.0]
        } else {
            [0.92, 0.96, 1.0, 0.98]
        };
        hud.arc_ring(cx, cy, dial_r - 8.5 * s, dial_r, a0, a0 + span * rpm_t, 24, rpm_col);
        let na = a0 + span * rpm_t;
        hud.line(cx, cy, cx + na.cos() * (dial_r - 4.0 * s), cy + na.sin() * (dial_r - 4.0 * s), 2.2 * s, [1.0, 0.26, 0.18, 1.0]);
        hud.circle(cx, cy, 4.5 * s, 12, [0.85, 0.88, 0.92, 0.95]);
        hud.text_center(&format!("{:.0}", st.rpm), cx, cy + 16.0 * s, 1.1 * s, [0.88, 0.94, 1.0, 0.92]);

        let bar_h = 74.0 * s;
        let bar_w = 10.0 * s;
        let bar_y = cy_box + 12.0 * s;
        let brk_x = cx + dial_r + 14.0 * s;
        let thr_x = brk_x + 14.0 * s;
        hud.rect(brk_x, bar_y, bar_w, bar_h, [0.10, 0.14, 0.20, 0.92]);
        let bh = if st.braking { bar_h * 0.92 } else { 0.0 };
        hud.rect(brk_x + 1.0, bar_y + bar_h - bh, bar_w - 2.0, bh, [0.98, 0.22, 0.18, 0.98]);
        hud.rect(thr_x, bar_y, bar_w, bar_h, [0.10, 0.14, 0.20, 0.92]);
        let th = bar_h * st.throttle_applied.clamp(0.0, 1.0);
        hud.rect(thr_x + 1.0, bar_y + bar_h - th, bar_w - 2.0, th, [0.36, 0.92, 0.54, 0.98]);
        if p.specs.nos_boost_n > 1.0 {
            let nx = thr_x + 14.0 * s;
            hud.rect(nx, bar_y, 8.0 * s, bar_h, [0.10, 0.14, 0.20, 0.92]);
            let nh = bar_h * st.nos_remaining.clamp(0.0, 1.0);
            let nc = if st.nos_active { [0.54, 0.98, 1.0, 1.0] } else { [0.18, 0.64, 0.98, 0.94] };
            hud.rect(nx + 1.0, bar_y + bar_h - nh, 6.0 * s, nh, nc);
        }
        let gr = 17.0 * s;
        let gx = cl_x + cluster_w - gr - 10.0 * s;
        let gy = cy_box + cluster_h * 0.5;
        if gx - gr > thr_x + 14.0 * s {
            hud.circle(gx, gy, gr, 18, [0.05, 0.08, 0.14, 0.85]);
            hud.arc_ring(gx, gy, gr - 1.0, gr, 0.0, std::f32::consts::TAU, 18, [0.36, 0.50, 0.68, 0.60]);
            let gdx = (st.g_lat / 1.5).clamp(-1.0, 1.0) * (gr - 3.0 * s);
            let gdy = (-st.g_long / 1.5).clamp(-1.0, 1.0) * (gr - 3.0 * s);
            hud.circle(gx + gdx, gy + gdy, 3.2 * s, 10, [1.0, 0.78, 0.22, 0.96]);
        }
        cy_box
    };

    if auth_hud.is_none() {
        let hint_raw = tr(
            zh,
            "WASD: DRIVE  SPACE: DRIFT  C: CAM  V: REAR  F: PIT  ESC: PAUSE",
            "A/R2: 油门  X/L2: 刹车  Y: 视角  SELECT: 后视  START: 暂停",
        );
        let hint_fit = hud.truncate_text(hint_raw, 1.12 * s, fw - 24.0 * s);
        hud.text_center(&hint_fit, fw * 0.5, fh - 16.0 * s, 1.12 * s, [0.80, 0.86, 0.94, 0.80]);
    }

    // Center: countdown lights / GO! / lap banner / wrong way.
    if race.phase == RacePhase::Countdown {
        let ci = race.countdown.ceil() as i32;
        let lx = fw * 0.5;
        let ly = fh * 0.26;
        hud.rect(lx - 96.0 * s, ly - 32.0 * s, 192.0 * s, 64.0 * s, [0.05, 0.05, 0.07, 0.84]);
        hud.rect_outline(lx - 96.0 * s, ly - 32.0 * s, 192.0 * s, 64.0 * s, 1.6 * s, [0.74, 0.76, 0.80, 0.72]);
        for i in 0..3 {
            let lcx = lx + (i as f32 - 1.0) * 56.0 * s;
            let lit = (3 - i) >= ci;
            if lit {
                hud.circle(lcx, ly, 26.0 * s, 24, [1.0, 0.14, 0.10, 0.30]);
                hud.circle(lcx, ly, 18.0 * s, 24, [1.0, 0.20, 0.16, 1.0]);
                hud.circle(lcx - 4.0 * s, ly - 5.0 * s, 5.5 * s, 12, [1.0, 0.76, 0.68, 0.72]);
            } else {
                hud.circle(lcx, ly, 18.0 * s, 24, [0.16, 0.10, 0.10, 0.92]);
            }
        }
        if (1..=3).contains(&ci) {
            hud.race_num_center(5, &ci.to_string(), lx, ly + 42.0 * s, 68.0 * s, [1.0, 0.96, 0.86, 1.0]);
        }
        // Broadcast Starting Grid card during the pre-race grid flyover.
        if race.countdown > 0.55 {
            let gw = (290.0 * s).min(fw * 0.48);
            let gh = 68.0 * s;
            let gx = 18.0 * s;
            let gy = (cl_y - gh - 14.0 * s).max(110.0 * s);
            hud.rect(gx, gy, gw, gh, [0.05, 0.05, 0.07, 0.78]);
            hud.rect(gx, gy, 4.0 * s, gh, [0.92, 0.68, 0.14, 1.0]);
            hud.rect_outline(gx, gy, gw, gh, 1.1, [0.74, 0.76, 0.80, 0.58]);
            let hdr = if zh {
                format!("发车格  P{}/{}  ·  {} 圈", p.rank, race.racers.len().max(1), race.total_laps)
            } else {
                format!("STARTING GRID  P{}/{}  ·  {} LAPS", p.rank, race.racers.len().max(1), race.total_laps)
            };
            hud.text_shadow(&hud.truncate_text(&hdr, 1.24 * s, gw - 18.0 * s), gx + 12.0 * s, gy + 8.0 * s, 1.24 * s, [1.0, 0.86, 0.34, 1.0]);
            hud.text_shadow(&hud.truncate_text(&race.course_name, 1.48 * s, gw - 18.0 * s), gx + 12.0 * s, gy + 26.0 * s, 1.48 * s, [1.0, 1.0, 1.0, 1.0]);
            hud.text_shadow(&hud.truncate_text(&p.display_name, 1.18 * s, gw - 18.0 * s), gx + 12.0 * s, gy + 47.0 * s, 1.18 * s, [0.74, 0.86, 0.98, 0.95]);
        }
    } else if race.banner_timer > 0.0 && !race.banner_text.is_empty() && race.phase == RacePhase::Racing {
        let (banner, col) = match race.banner_text.as_str() {
            "GO!" => (tr(zh, "GO!", "出发!").to_string(), [0.30, 0.98, 0.48, 1.0]),
            "FINAL LAP!" => (tr(zh, "FINAL LAP!", "最后一圈!").to_string(), [1.0, 0.88, 0.28, 1.0]),
            "FINISH!" => (tr(zh, "FINISH!", "完赛!").to_string(), [1.0, 0.88, 0.28, 1.0]),
            other => {
                if zh {
                    if let Some(n) = other.strip_prefix("LAP ") {
                        (format!("第 {n} 圈"), [1.0, 0.90, 0.28, 1.0])
                    } else {
                        (other.to_string(), [1.0, 0.90, 0.28, 1.0])
                    }
                } else {
                    (other.to_string(), [1.0, 0.90, 0.28, 1.0])
                }
            }
        };
        hud.text_center(&banner, fw * 0.5, fh * 0.28, 6.0 * s, col);
    }

    if race.camera.look_back && matches!(race.phase, RacePhase::Countdown | RacePhase::Racing) {
        let rw = 138.0 * s;
        let rx = (fw - rw) * 0.5;
        let ry = 42.0 * s;
        hud.rect(rx, ry, rw, 26.0 * s, [0.04, 0.06, 0.11, 0.80]);
        hud.rect_outline(rx, ry, rw, 26.0 * s, 1.2, [0.36, 0.72, 1.0, 0.85]);
        hud.text_center(
            tr(zh, "REAR VIEW", "后视"),
            fw * 0.5,
            ry + 7.0 * s,
            1.4 * s,
            [0.86, 0.94, 1.0, 0.96],
        );
    }

    if p.wrong_way && race.phase == RacePhase::Racing {
        if let Some(ww) = auth_hud.and_then(|a| a.wrongway) {
            let sz = 58.0 * s;
            let pulse = 0.65 + 0.35 * (race.race_clock * 9.0).sin().abs();
            hud.sprite(ww.tex, fw * 0.5 - sz * 0.5, fh * 0.14, sz, sz, 0.0, 0.0, 1.0, 1.0, [1.0, 1.0, 1.0, pulse]);
            hud.text_center(tr(zh, "WRONG WAY!", "逆行!"), fw * 0.5, fh * 0.14 + sz + 4.0 * s, 2.2 * s, [1.0, 0.32, 0.24, pulse]);
        } else {
            hud.rect(fw * 0.5 - 150.0 * s, fh * 0.16, 300.0 * s, 44.0 * s, [0.76, 0.10, 0.10, 0.88]);
            hud.text_center(tr(zh, "WRONG WAY!", "逆行!"), fw * 0.5, fh * 0.16 + 11.0 * s, 3.0 * s, [1.0, 1.0, 1.0, 1.0]);
        }
    }

    // Interactive GT4 Pit Stop Strategy Popup (tire compound + fuel top-up).
    if race.pit_menu.open {
        draw_pit_menu_overlay(hud, fw, fh, s, race, zh);
    }

    // Pause menu overlay.
    if race.phase == RacePhase::Paused {
        let on = tr(zh, "ON", "开");
        let off = tr(zh, "OFF", "关");
        let scale_pct = (render_scale.clamp(0.5, 1.0) * 100.0).round() as u32;
        let items: [(String, bool); PAUSE_ITEM_COUNT] = [
            (tr(zh, "RESUME", "继续比赛").to_string(), false),
            (tr(zh, "RESTART RACE", "重新开始").to_string(), false),
            (
                format!(
                    "{}: {}",
                    tr(zh, "GEARBOX", "变速箱"),
                    if st.auto_transmission { tr(zh, "AUTO (AT)", "自动") } else { tr(zh, "MANUAL (MT)", "手动") }
                ),
                true,
            ),
            (format!("{}: {}", tr(zh, "TCS", "牵引力 TCS"), if st.tcs_enabled { on } else { off }), true),
            (format!("{}: {}", tr(zh, "ABS", "防抱死 ABS"), if st.abs_enabled { on } else { off }), true),
            (format!("{}: {}%", tr(zh, "RENDER SCALE", "渲染精度"), scale_pct), true),
            (
                format!(
                    "{}: {}",
                    tr(zh, "QUALITY", "画质预设"),
                    if extras.quality_label.is_empty() { "AUTO" } else { extras.quality_label }
                ),
                true,
            ),
            (
                format!("{}: {}", tr(zh, "MIRROR", "后视镜"), if extras.mirror_on { on } else { off }),
                true,
            ),
            (format!("{}: {}", tr(zh, "LANGUAGE", "界面语言"), if zh { "中文" } else { "EN" }), true),
            (format!("{}: {}", tr(zh, "AUDIO", "音频"), if muted { tr(zh, "MUTE", "静音") } else { on }), true),
            (tr(zh, "NEXT BGM TRACK", "下一首配乐").to_string(), false),
            (tr(zh, "BACK TO SHOWROOM", "返回展厅").to_string(), false),
            (tr(zh, "QUIT", "退出").to_string(), false),
        ];
        hud.rect(0.0, 0.0, fw, fh, [0.02, 0.03, 0.06, 0.62]);
        let mw = 392.0 * s;
        let row_h = 31.5 * s;
        let mh = 64.0 * s + PAUSE_ITEM_COUNT as f32 * row_h;
        let mx = (fw - mw) * 0.5;
        let my = (fh - mh) * 0.5;
        hud.rect(mx, my, mw, mh, [0.05, 0.08, 0.14, 0.94]);
        hud.rect_outline(mx, my, mw, mh, 2.0, [0.22, 0.60, 0.98, 0.9]);
        hud.text_center(tr(zh, "PAUSED", "已暂停"), fw * 0.5, my + 16.0 * s, 3.0 * s, [1.0, 1.0, 1.0, 1.0]);
        for (i, (item, toggle)) in items.iter().enumerate() {
            let ry = my + 54.0 * s + i as f32 * row_h;
            let sel = i == pause_sel;
            if sel {
                hud.rect(mx + 14.0 * s, ry, mw - 28.0 * s, row_h - 5.0 * s, [0.16, 0.52, 0.92, 0.92]);
            }
            let disp = if sel && *toggle {
                format!("< {item} >")
            } else {
                item.clone()
            };
            hud.text_center(
                &disp,
                fw * 0.5,
                ry + 9.0 * s,
                1.65 * s,
                if sel { [1.0, 1.0, 1.0, 1.0] } else { [0.80, 0.86, 0.94, 0.92] },
            );
        }
    }

    // Finish standings overlay.
    if race.phase == RacePhase::Finished {
        hud.rect(0.0, 0.0, fw, fh, [0.02, 0.03, 0.06, 0.58]);
        let mw = (560.0 * s).min(fw - 36.0 * s);
        let mh = 150.0 * s + race.racers.len() as f32 * 34.0 * s;
        let mx = (fw - mw) * 0.5;
        let my = (fh - mh) * 0.5;
        hud.rect(mx, my, mw, mh, [0.05, 0.08, 0.14, 0.94]);
        hud.rect_outline(mx, my, mw, mh, 2.0, [1.0, 0.84, 0.22, 0.95]);
        let headline = if zh {
            format!("完赛 - 第 {} 名", p.rank)
        } else {
            format!("FINISH - {}", ordinal(p.rank))
        };
        hud.text_center(&headline, fw * 0.5, my + 20.0 * s, 3.6 * s, [1.0, 0.90, 0.28, 1.0]);
        if race.new_record_this_race {
            hud.text_center(
                tr(zh, "NEW COURSE RECORD!", "刷新赛道纪录!"),
                fw * 0.5,
                my + 52.0 * s,
                1.55 * s,
                [0.36, 0.98, 0.54, 1.0],
            );
        } else if race.mode == RaceMode::ArcadeRace && p.rank == 1 {
            let pts = race.compute_aspec_points();
            hud.text_center(
                &format!("+{pts} A-SPEC PTS"),
                fw * 0.5,
                my + 52.0 * s,
                1.55 * s,
                [0.48, 0.86, 1.0, 1.0],
            );
        }
        let mut sorted: Vec<usize> = (0..race.racers.len()).collect();
        sorted.sort_by_key(|&i| race.racers[i].rank);
        for (row, idx) in sorted.into_iter().enumerate() {
            let r = &race.racers[idx];
            let ry = my + 78.0 * s + row as f32 * 34.0 * s;
            if r.is_player {
                hud.rect(mx + 14.0 * s, ry - 4.0 * s, mw - 28.0 * s, 28.0 * s, [0.16, 0.44, 0.78, 0.65]);
            }
            let col = if r.is_player { [1.0, 1.0, 1.0, 1.0] } else { [0.80, 0.86, 0.92, 0.9] };
            let tag = if r.is_player { tr(zh, "YOU", "你") } else { "AI" };
            let rank_s = if zh { format!("{}.", r.rank) } else { ordinal(r.rank) };
            let left_raw = format!("{rank_s}  {} ({tag})", r.display_name);
            let left = hud.truncate_text(&left_raw, 1.65 * s, mw - 165.0 * s);
            let right = if r.finished {
                format_lap_time(r.finish_time)
            } else if zh {
                format!("第 {} 圈", r.lap)
            } else {
                format!("LAP {}", r.lap)
            };
            hud.text_shadow(&left, mx + 24.0 * s, ry + 2.0 * s, 1.65 * s, col);
            hud.text_right(&right, mx + mw - 24.0 * s, ry + 2.0 * s, 1.65 * s, col);
        }
        hud.text_center(
            tr(
                zh,
                "ENTER/A: RESTART   R/Y: REPLAY   ESC/B: SHOWROOM",
                "A: 重赛   Y: 回放   B: 展厅",
            ),
            fw * 0.5,
            my + mh - 36.0 * s,
            1.55 * s,
            [0.86, 0.92, 1.0, 0.95],
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_assist_pill(
    hud: &mut Hud2D,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    s: f32,
    label: &str,
    enabled: bool,
    active: bool,
) {
    let (bg, fg, border) = if active {
        (
            [0.34, 0.18, 0.02, 0.92],
            [1.0, 0.78, 0.16, 1.0],
            [1.0, 0.68, 0.12, 0.95],
        )
    } else if enabled {
        (
            [0.04, 0.06, 0.11, 0.70],
            [0.54, 0.80, 0.94, 0.82],
            [0.24, 0.44, 0.66, 0.55],
        )
    } else {
        (
            [0.03, 0.04, 0.07, 0.45],
            [0.44, 0.48, 0.54, 0.46],
            [0.20, 0.22, 0.26, 0.35],
        )
    };
    hud.rect(x, y, w, h, bg);
    hud.rect_outline(x, y, w, h, 1.0, border);
    hud.text_center(label, x + w * 0.5, y + 8.0 * s, 1.3 * s, fg);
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

fn draw_minimap(
    hud: &mut Hud2D,
    x: f32,
    y: f32,
    size: f32,
    race: &RaceSession,
    art: Option<&RaceHudArt>,
) {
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

    if art.is_none() {
        hud.rect(x, y, size, size, [0.03, 0.05, 0.09, 0.56]);
        hud.rect_outline(x, y, size, size, 1.0, [0.30, 0.44, 0.64, 0.45]);
    }

    let n = ribbon.len();
    let segs = if race.runway.is_circuit { n } else { n - 1 };
    for i in 0..segs {
        let a = map_pt(ribbon[i].center[0], ribbon[i].center[2]);
        let b = map_pt(ribbon[(i + 1) % n].center[0], ribbon[(i + 1) % n].center[2]);
        hud.line(a.0, a.1, b.0, b.1, 5.2, [0.0, 0.0, 0.0, 0.52]);
        hud.line(a.0, a.1, b.0, b.1, 2.8, [0.92, 0.94, 0.98, 0.88]);
    }
    let ms = (size / 145.0).clamp(0.72, 1.15);
    // Perpendicular start/finish line tick at ribbon[0].
    let sf = map_pt(ribbon[0].center[0], ribbon[0].center[2]);
    let st = ribbon[0].tangent;
    let stl = (st[0] * st[0] + st[2] * st[2]).sqrt().max(1e-4);
    let pnx = -st[2] / stl;
    let pnz = st[0] / stl;
    hud.line(sf.0 - pnx * 6.5 * ms, sf.1 - pnz * 6.5 * ms, sf.0 + pnx * 6.5 * ms, sf.1 + pnz * 6.5 * ms, 4.2 * ms, [0.0, 0.0, 0.0, 0.85]);
    hud.line(sf.0 - pnx * 5.8 * ms, sf.1 - pnz * 5.8 * ms, sf.0 + pnx * 5.8 * ms, sf.1 + pnz * 5.8 * ms, 2.2 * ms, [1.0, 1.0, 1.0, 1.0]);

    for r in &race.racers {
        if r.is_player {
            continue;
        }
        let pt = map_pt(r.state.pos[0], r.state.pos[2]);
        if let Some(rv) = art.and_then(|a| a.point_rival) {
            let rw = rv.w as f32 * 0.72 * ms;
            let rh = rv.h as f32 * 0.72 * ms;
            hud.sprite(rv.tex, pt.0 - rw * 0.5, pt.1 - rh * 0.5, rw, rh, 0.0, 0.0, 1.0, 1.0, [1.0; 4]);
        } else {
            hud.circle(pt.0, pt.1, 3.6 * ms, 12, [0.22, 0.78, 1.0, 0.96]);
        }
    }
    let p = race.player();
    let pp = map_pt(p.state.pos[0], p.state.pos[2]);
    if let Some(pl) = art.and_then(|a| a.point_player) {
        let pw = pl.w as f32 * 0.75 * ms;
        let ph = pl.h as f32 * 0.75 * ms;
        hud.sprite(pl.tex, pp.0 - pw * 0.5, pp.1 - ph * 0.5, pw, ph, 0.0, 0.0, 1.0, 1.0, [1.0; 4]);
    } else {
        let pf = p.state.forward();
        let pfl = (pf[0] * pf[0] + pf[2] * pf[2]).sqrt().max(1e-4);
        let fx = pf[0] / pfl;
        let fz = pf[2] / pfl;
        let rx = -fz;
        let rz = fx;
        hud.tri(
            pp.0 + fx * 8.6 * ms,
            pp.1 + fz * 8.6 * ms,
            pp.0 - fx * 5.0 * ms + rx * 5.6 * ms,
            pp.1 - fz * 5.0 * ms + rz * 5.6 * ms,
            pp.0 - fx * 5.0 * ms - rx * 5.6 * ms,
            pp.1 - fz * 5.0 * ms - rz * 5.6 * ms,
            [1.0, 1.0, 1.0, 1.0],
        );
        hud.tri(
            pp.0 + fx * 6.0 * ms,
            pp.1 + fz * 6.0 * ms,
            pp.0 - fx * 3.4 * ms + rx * 3.6 * ms,
            pp.1 - fz * 3.4 * ms + rz * 3.6 * ms,
            pp.0 - fx * 3.4 * ms - rx * 3.6 * ms,
            pp.1 - fz * 3.4 * ms - rz * 3.6 * ms,
            [1.0, 0.22, 0.18, 1.0],
        );
    }
}

/// Interactive GT4-style Pit Strategy Popup overlay (tire compound & fuel top-up selector).
fn draw_pit_menu_overlay(
    hud: &mut Hud2D,
    fw: f32,
    fh: f32,
    s: f32,
    race: &RaceSession,
    zh: bool,
) {
    hud.rect(0.0, 0.0, fw, fh, [0.02, 0.04, 0.08, 0.56]);
    let mw = (430.0 * s).min(fw - 28.0 * s);
    let mh = 258.0 * s;
    let mx = (fw - mw) * 0.5;
    let my = (fh - mh) * 0.5;

    hud.rect(mx, my, mw, mh, [0.04, 0.07, 0.14, 0.96]);
    hud.rect(mx, my, mw, 4.0 * s, [0.18, 0.68, 1.0, 1.0]);
    hud.rect_outline(mx, my, mw, mh, 1.6, [0.36, 0.66, 0.98, 0.88]);

    let title = tr(zh, "PIT STRATEGY", "进站维修策略");
    hud.text_shadow(title, mx + 18.0 * s, my + 14.0 * s, 2.05 * s, [1.0, 0.96, 0.84, 1.0]);

    let p = race.player();
    let avg_wear = p.state.tire_wear.iter().sum::<f32>() * 25.0;
    let cur_fuel = (p.state.fuel * 100.0).round() as u32;
    let status = if zh {
        format!("当前胎耗 {:.0}%  |  油量 {}%", avg_wear, cur_fuel)
    } else {
        format!("TIRES {:.0}%  |  FUEL {}%", avg_wear, cur_fuel)
    };
    hud.text_right(&status, mx + mw - 18.0 * s, my + 18.0 * s, 1.24 * s, [0.76, 0.88, 1.0, 0.94]);

    let sel_tire = TireCompound::from_index(race.pit_menu.tire_idx);
    let grip_ratio = (sel_tire.grip_mul(p.state.surface) / 1.48).clamp(0.25, 1.0);
    let dur_ratio = (1.0 - (sel_tire.wear_rate() - 0.55) / 1.50).clamp(0.20, 1.0);
    let fuel_idx = (race.pit_menu.fuel_idx as usize).min(3);
    let fuel_add = PIT_FUEL_FRACS[fuel_idx];
    let target_fuel = (p.state.fuel + fuel_add).clamp(p.state.fuel, 1.0);
    let fuel_label = match (fuel_idx, zh) {
        (0, false) => "NO FUEL (+0%)",
        (0, true) => "不加油 (+0%)",
        (1, false) => "SPLASH (+25%)",
        (1, true) => "少量加油 (+25%)",
        (2, false) => "HALF TANK (+50%)",
        (2, true) => "半箱加油 (+50%)",
        (_, false) => "FULL TANK (100%)",
        (_, true) => "加满油箱 (100%)",
    };

    let row_y0 = my + 56.0 * s;
    let row_h = 54.0 * s;
    let row_gap = 10.0 * s;

    // Row 0: Tire compound
    for row in 0..3usize {
        let ry = row_y0 + row as f32 * (row_h + row_gap);
        let rh = if row == 2 { 40.0 * s } else { row_h };
        let sel = race.pit_menu.row == row;
        let bg = if row == 2 {
            if sel { [0.14, 0.56, 0.30, 0.96] } else { [0.08, 0.24, 0.16, 0.88] }
        } else if sel {
            [0.14, 0.34, 0.62, 0.95]
        } else {
            [0.06, 0.10, 0.18, 0.86]
        };
        hud.rect(mx + 14.0 * s, ry, mw - 28.0 * s, rh, bg);
        hud.rect_outline(
            mx + 14.0 * s,
            ry,
            mw - 28.0 * s,
            rh,
            if sel { 2.0 } else { 1.1 },
            if sel { [1.0, 0.90, 0.36, 1.0] } else { [0.28, 0.44, 0.68, 0.65] },
        );
        match row {
            0 => {
                hud.text_shadow(tr(zh, "TIRE COMPOUND", "更换轮胎配方"), mx + 24.0 * s, ry + 8.0 * s, 1.24 * s, [0.78, 0.88, 1.0, 0.94]);
                let val = format!("< {} >", sel_tire.label(zh));
                hud.text_right(&val, mx + mw - 24.0 * s, ry + 8.0 * s, 1.48 * s, [1.0, 0.96, 0.78, 1.0]);
                // Grip & Durability mini-bars.
                let bx = mx + 24.0 * s;
                let bw = (mw - 68.0 * s) * 0.44;
                let lbl_w = 46.0 * s;
                hud.text_shadow(tr(zh, "GRIP", "抓地"), bx, ry + 32.0 * s, 1.05 * s, [0.76, 0.92, 0.82, 0.92]);
                hud.rect(bx + lbl_w, ry + 34.0 * s, bw - lbl_w, 8.0 * s, [0.10, 0.14, 0.22, 0.92]);
                hud.rect(bx + lbl_w, ry + 34.0 * s, (bw - lbl_w) * grip_ratio, 8.0 * s, [0.28, 0.92, 0.56, 0.96]);
                let dx = bx + bw + 14.0 * s;
                hud.text_shadow(tr(zh, "LIFE", "耐久"), dx, ry + 32.0 * s, 1.05 * s, [0.80, 0.88, 1.0, 0.92]);
                hud.rect(dx + lbl_w, ry + 34.0 * s, bw - lbl_w, 8.0 * s, [0.10, 0.14, 0.22, 0.92]);
                hud.rect(dx + lbl_w, ry + 34.0 * s, (bw - lbl_w) * dur_ratio, 8.0 * s, [0.26, 0.72, 1.0, 0.96]);
            }
            1 => {
                hud.text_shadow(tr(zh, "FUEL TOP-UP", "进站加油量"), mx + 24.0 * s, ry + 8.0 * s, 1.24 * s, [0.78, 0.88, 1.0, 0.94]);
                let val = format!("< {fuel_label} >");
                hud.text_right(&val, mx + mw - 24.0 * s, ry + 8.0 * s, 1.42 * s, [1.0, 0.88, 0.34, 1.0]);
                let fx = mx + 24.0 * s;
                let fw_bar = mw - 48.0 * s;
                hud.rect(fx, ry + 34.0 * s, fw_bar, 9.0 * s, [0.10, 0.14, 0.22, 0.92]);
                hud.rect(fx, ry + 34.0 * s, fw_bar * target_fuel, 9.0 * s, [1.0, 0.76, 0.20, 0.95]);
                hud.rect(fx, ry + 34.0 * s, fw_bar * p.state.fuel.clamp(0.0, 1.0), 9.0 * s, [0.34, 0.84, 0.98, 0.95]);
            }
            _ => {
                let lbl = tr(zh, "CONFIRM PIT SERVICE  (2.4s)", "确认开始进站作业 (2.4秒)");
                hud.text_center(lbl, mx + mw * 0.5, ry + 11.0 * s, 1.52 * s, [1.0, 1.0, 1.0, 1.0]);
            }
        }
    }

    let hint = tr(
        zh,
        "UP/DN: ROW   L/R: SET   A/ENTER: OK   B/ESC: CANCEL",
        "上下: 切换   左右: 调整   A/回车: 确认   B/ESC: 取消",
    );
    hud.text_center(
        &hud.truncate_text(hint, 1.06 * s, mw - 18.0 * s),
        mx + mw * 0.5,
        my + mh - 20.0 * s,
        1.06 * s,
        [0.74, 0.84, 0.96, 0.90],
    );
}

/// Minimal broadcast-style replay playback transport overlay with authentic disc watermarks.
#[allow(clippy::too_many_arguments)]
pub fn draw_replay_hud(
    hud: &mut Hud2D,
    w: i32,
    h: i32,
    course_name: &str,
    car_name: &str,
    car_idx: usize,
    car_count: usize,
    cam_label: &str,
    cursor_t: f32,
    duration: f32,
    speed: f32,
    paused: bool,
    status: Option<&str>,
    zh: bool,
    art: Option<&RaceHudArt>,
) {
    let fw = w as f32;
    let fh = h as f32;
    let s = (fh / 720.0).clamp(0.60, 1.5);
    let ui_s = (fh / 480.0).clamp(0.85, 2.2);

    if let Some(rp) = art.and_then(|a| a.replay_badge) {
        hud.sprite(rp.tex, 16.0 * ui_s, 14.0 * ui_s, rp.w as f32 * 0.78 * ui_s, rp.h as f32 * 0.78 * ui_s, 0.0, 0.0, 1.0, 1.0, [1.0, 1.0, 1.0, 0.94]);
        let sub = hud.truncate_text(
            &format!("[{}/{}] {}  ·  {} ({cam_label})", car_idx + 1, car_count.max(1), car_name, course_name),
            1.22 * s,
            fw * 0.56,
        );
        hud.text_shadow(&sub, 18.0 * ui_s, 42.0 * ui_s, 1.22 * s, [0.92, 0.95, 1.0, 0.94]);
    } else {
        hud.rect(20.0 * s, 18.0 * s, 290.0 * s, 54.0 * s, [0.04, 0.06, 0.11, 0.78]);
        hud.rect(20.0 * s, 18.0 * s, 5.0 * s, 54.0 * s, [0.96, 0.24, 0.22, 0.96]);
        let tag = format!("{}  |  {cam_label}", tr(zh, "REPLAY", "回放"));
        hud.text_shadow(&tag, 34.0 * s, 25.0 * s, 1.55 * s, [1.0, 0.88, 0.34, 1.0]);
        let sub = hud.truncate_text(
            &format!("[{}/{}] {} — {}", car_idx + 1, car_count.max(1), car_name, course_name),
            1.3 * s,
            266.0 * s,
        );
        hud.text_shadow(&sub, 34.0 * s, 48.0 * s, 1.3 * s, [0.88, 0.92, 0.98, 0.95]);
    }
    if let Some(lg) = art.and_then(|a| a.logo_mini) {
        let lw = lg.w as f32 * 0.62 * ui_s;
        let lh = lg.h as f32 * 0.62 * ui_s;
        hud.sprite(lg.tex, fw - lw - 16.0 * ui_s, 12.0 * ui_s, lw, lh, 0.0, 0.0, 1.0, 1.0, [1.0, 1.0, 1.0, 0.85]);
    }

    if let Some(msg) = status {
        hud.text_center(msg, fw * 0.5, 28.0 * s, 1.6 * s, [0.38, 0.96, 0.58, 1.0]);
    }

    let bw = (fw - 44.0 * s).max(200.0);
    let bh = 58.0 * s;
    let bx = 22.0 * s;
    let by = fh - bh - 16.0 * s;
    hud.rect(bx, by, bw, bh, [0.04, 0.06, 0.11, 0.82]);
    hud.rect_outline(bx, by, bw, bh, 1.2, [0.24, 0.56, 0.92, 0.70]);

    let state_s = if paused { tr(zh, "PAUSED", "暂停") } else { tr(zh, "PLAY", "播放") };
    let spd_s = format!("{speed:.2}x");
    let time_s = format!("{} / {}", format_lap_time(cursor_t), format_lap_time(duration));
    hud.text_shadow(&format!("{state_s}  {spd_s}"), bx + 14.0 * s, by + 10.0 * s, 1.5 * s, [1.0, 1.0, 1.0, 1.0]);
    hud.text_right(&time_s, bx + bw - 14.0 * s, by + 10.0 * s, 1.45 * s, [0.82, 0.90, 0.98, 0.95]);

    let px = bx + 14.0 * s;
    let py = by + 32.0 * s;
    let pw = bw - 28.0 * s;
    let frac = if duration > 0.01 { (cursor_t / duration).clamp(0.0, 1.0) } else { 0.0 };
    hud.rect(px, py, pw, 6.0 * s, [0.16, 0.22, 0.30, 0.92]);
    hud.rect(px, py, pw * frac, 6.0 * s, [0.24, 0.74, 1.0, 0.98]);

    let hint = hud.truncate_text(
        tr(
            zh,
            "ENTER/A: PLAY  L/R: SPEED  U/D: CAR  C/Y: CAM  F: SAVE  H: HUD  ESC/B: EXIT",
            "A: 播放/暂停  左右: 倍速  上下: 切车  Y: 视角  B: 退出",
        ),
        1.15 * s,
        pw,
    );
    hud.text_center(&hint, fw * 0.5, by + 42.0 * s, 1.15 * s, [0.76, 0.84, 0.92, 0.88]);
}

/// Compact B-Spec race director command bar (pace 1..=5, overtake toggle, 1x..3x speed).
pub fn draw_bspec_hud(
    hud: &mut Hud2D,
    w: i32,
    h: i32,
    pace: u8,
    overtake: bool,
    sim_speed: u8,
    zh: bool,
) {
    let fw = w as f32;
    let fh = h as f32;
    let s = (fh / 720.0).clamp(0.60, 1.5);
    let bw = (380.0 * s).min(fw - 28.0 * s);
    let bh = 50.0 * s;
    let bx = (fw - bw) * 0.5;
    let by = fh - bh - 126.0 * s;
    hud.rect(bx, by, bw, bh, [0.04, 0.08, 0.16, 0.86]);
    hud.rect_outline(bx, by, bw, bh, 1.4, [0.98, 0.78, 0.24, 0.90]);
    hud.rect(bx, by, 5.0 * s, bh, [0.98, 0.72, 0.18, 1.0]);
    let pace_lbl = match (pace.clamp(1, 5), zh) {
        (1, false) => "1 SLOW",
        (1, true) => "1 慢速",
        (2, false) => "2 CRUISE",
        (2, true) => "2 巡航",
        (3, false) => "3 STEADY",
        (3, true) => "3 稳定",
        (4, false) => "4 FAST",
        (4, true) => "4 提速",
        (_, false) => "5 PUSH",
        (_, true) => "5 全力",
    };
    let ot_lbl = if overtake { tr(zh, "OVERTAKE: ON", "超车: 开") } else { tr(zh, "OVERTAKE: OFF", "超车: 关") };
    hud.text_shadow("B-SPEC", bx + 14.0 * s, by + 9.0 * s, 1.55 * s, [0.98, 0.82, 0.34, 1.0]);
    hud.text_center(&format!("{pace_lbl}   |   {ot_lbl}"), bx + bw * 0.52, by + 9.0 * s, 1.4 * s, if overtake { [0.42, 0.96, 0.58, 1.0] } else { [0.92, 0.96, 1.0, 1.0] });
    hud.text_right(&format!("{sim_speed}x"), bx + bw - 14.0 * s, by + 9.0 * s, 1.55 * s, [0.42, 0.84, 1.0, 1.0]);
    let hint = hud.truncate_text(
        tr(zh, "L/R: PACE  ENTER/A: OVERTAKE  C/Y: CAM  R1/TAB: SPEED", "左右: 节奏  A: 超车  Y: 视角  R1: 倍速"),
        1.12 * s,
        bw - 24.0 * s,
    );
    hud.text_center(&hint, bx + bw * 0.5, by + 34.0 * s, 1.12 * s, [0.76, 0.84, 0.92, 0.90]);
}

// ---------------------------------------------------------------------------
// Phase 3: Disc `gpb2` UI artwork, Intro video / splash, Title Hub, Prize Reveal
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct UiSprite {
    pub tex: TextureId,
    pub w: u32,
    pub h: u32,
}

#[derive(Default)]
pub struct UiArt {
    pub title_logo: Option<UiSprite>,
    pub boot_logo: Option<UiSprite>,
    pub boot_bg: Option<UiSprite>,
    pub world_map: Option<UiSprite>,
    pub home_garage: Option<UiSprite>,
    pub home_status: Option<UiSprite>,
    pub home_option: Option<UiSprite>,
    pub prize_bar: Option<UiSprite>,
    pub license_badges: [Option<UiSprite>; 5],
    // M10: Authentic PS2 cursor, header/template chrome, paint chips, country flags.
    pub cursor_arrow: Option<UiSprite>,
    pub cursor_wait: Option<UiSprite>,
    pub cr_coin: Option<UiSprite>,
    pub header_bg: Option<UiSprite>,
    pub chip_metallic: Option<UiSprite>,
    pub chip_solid: Option<UiSprite>,
    pub map_ex: Option<UiSprite>,
    pub flags: HashMap<String, UiSprite>,
}

/// Frame-rate-independent PS2 60 Hz exponential damping (`interpolate_ratio` in `.mproject`).
#[inline]
pub fn damp_60hz(cur: f32, target: f32, ratio_60hz: f32, dt: f32) -> f32 {
    let r = ratio_60hz.clamp(0.001, 0.999);
    let alpha = 1.0 - (1.0 - r).powf((dt.clamp(0.0, 0.25)) * 60.0);
    cur + (target - cur) * alpha
}

/// Smoothly gliding PS2 menu arrow cursor (`CursorRoot.gpb` `cursor.png`).
#[derive(Debug, Clone, Copy)]
pub struct Ps2Cursor {
    pub x: f32,
    pub y: f32,
    pub target_x: f32,
    pub target_y: f32,
    pub phase_t: f32,
    pub initialized: bool,
}

impl Default for Ps2Cursor {
    fn default() -> Self {
        Self {
            x: 320.0,
            y: 240.0,
            target_x: 320.0,
            target_y: 240.0,
            phase_t: 0.0,
            initialized: false,
        }
    }
}

impl Ps2Cursor {
    pub fn snap(&mut self, x: f32, y: f32) {
        self.x = x;
        self.y = y;
        self.target_x = x;
        self.target_y = y;
        self.initialized = true;
    }

    pub fn set_target(&mut self, x: f32, y: f32) {
        if !self.initialized {
            self.snap(x, y);
        } else {
            self.target_x = x;
            self.target_y = y;
        }
    }

    pub fn update(&mut self, dt: f32) {
        self.phase_t += dt;
        self.x = damp_60hz(self.x, self.target_x, 0.22, dt);
        self.y = damp_60hz(self.y, self.target_y, 0.22, dt);
    }

    /// Draw the authentic `CursorRoot.gpb` yellow arrow cursor (or vector fallback)
    /// with its tip anchored at `(self.x, self.y)`.
    pub fn draw(&self, hud: &mut Hud2D, art: &UiArt, ui_scale: f32) {
        let bob = (self.phase_t * 5.0).sin() * 1.4 * ui_scale;
        let cx = self.x;
        let cy = self.y + bob;
        if let Some(sp) = art.cursor_arrow {
            let dw = sp.w as f32 * ui_scale;
            let dh = sp.h as f32 * ui_scale;
            // `cursor.png` (32x32) points slightly upper-left with tip around (14, 3).
            hud.sprite(
                sp.tex,
                cx - dw * 0.44,
                cy - dh * 0.12,
                dw,
                dh,
                0.0,
                0.0,
                1.0,
                1.0,
                [1.0, 1.0, 1.0, 1.0],
            );
        } else {
            // Crisp fallback yellow pointer when running on synthetic test packs.
            let sz = 18.0 * ui_scale;
            hud.tri(
                cx + 2.0,
                cy + 2.0,
                cx + sz * 0.65 + 2.0,
                cy + sz * 1.15 + 2.0,
                cx - sz * 0.35 + 2.0,
                cy + sz * 1.05 + 2.0,
                [0.0, 0.0, 0.0, 0.45],
            );
            hud.tri(
                cx,
                cy,
                cx + sz * 0.65,
                cy + sz * 1.15,
                cx - sz * 0.35,
                cy + sz * 1.05,
                [0.98, 0.78, 0.12, 1.0],
            );
        }
    }
}

/// Smooth PS2-style black crossfade between menu screens (`~0.22 s`).
#[derive(Debug, Clone, Copy, Default)]
pub struct ScreenFade {
    pub alpha: f32,
}

impl ScreenFade {
    pub fn trigger(&mut self) {
        self.alpha = 1.0;
    }

    pub fn update(&mut self, dt: f32) {
        if self.alpha > 0.0 {
            self.alpha = (self.alpha - dt * 4.6).max(0.0);
        }
    }

    pub fn draw(&self, hud: &mut Hud2D, w: i32, h: i32) {
        if self.alpha > 0.005 {
            let ease = self.alpha * self.alpha;
            hud.rect(0.0, 0.0, w as f32, h as f32, [0.0, 0.0, 0.0, ease]);
        }
    }
}

fn find_first_gpb(source: &AssetSource, prefix: &str, suffix: &str) -> Option<Gpb2Archive> {
    let path = source
        .list_paths()
        .iter()
        .find(|p| p.starts_with(prefix) && p.ends_with(suffix))?;
    let bytes = source.read_file(path).ok()?;
    Gpb2Archive::parse(bytes).ok()
}

fn upload_gpb_img(renderer: &mut Renderer, img: Option<GpbImage>, label: &str) -> Option<UiSprite> {
    let img = img?;
    let tex = renderer.create_ui_texture(img.width, img.height, &img.rgba, label).ok()?;
    Some(UiSprite {
        tex,
        w: img.width,
        h: img.height,
    })
}

impl UiArt {
    pub fn load_from_source(source: &AssetSource, renderer: &mut Renderer, map_w: u32, map_h: u32) -> Self {
        let mut art = Self::default();
        if let Some(arc) = find_first_gpb(source, "projects/arcade/", "/TopRoot.gpb") {
            let logo = arc
                .decode_image("top/JP/gt.png")
                .or_else(|| arc.decode_image("top/US/gt.png"))
                .or_else(|| arc.decode_image("top/EU/gt.png"))
                .or_else(|| arc.decode_image("/gt.png"))
                .or_else(|| arc.decode_image("GT4_logo.png"));
            art.title_logo = upload_gpb_img(renderer, logo, "ui_title_logo");
        }
        if let Some(arc) = find_first_gpb(source, "projects/boot/", "/ExplainRoot.gpb") {
            art.boot_logo = upload_gpb_img(renderer, arc.decode_image("GT4logo.png"), "ui_boot_logo");
            art.boot_bg = upload_gpb_img(renderer, arc.decode_image("opt_bg_4.png"), "ui_boot_bg");
        }
        if let Some(arc) = find_first_gpb(source, "projects/gtmode/", "/TopRoot.gpb") {
            let map_img = arc.decode_world_map(map_w, map_h);
            art.world_map = upload_gpb_img(renderer, map_img, "ui_world_map");
            art.map_ex = upload_gpb_img(renderer, arc.decode_image("map/ex.png"), "ui_map_ex");
        }
        if let Some(arc) = find_first_gpb(source, "projects/cursor/", "/CursorRoot.gpb") {
            art.cursor_arrow = upload_gpb_img(renderer, arc.decode_image("cursor/cursor.png"), "ui_cursor");
            art.cursor_wait = upload_gpb_img(renderer, arc.decode_image("cursor/wait.png"), "ui_cursor_wait");
        }
        if let Some(arc) = find_first_gpb(source, "projects/gtmode/", "/Template.gpb") {
            art.cr_coin = upload_gpb_img(renderer, arc.decode_image("common/Cr2.png"), "ui_cr_coin");
            art.header_bg = upload_gpb_img(renderer, arc.decode_image("common/headerbg2.png"), "ui_header_bg");
            art.chip_metallic = upload_gpb_img(renderer, arc.decode_image("car/chip_metalic.png"), "ui_chip_met");
            art.chip_solid = upload_gpb_img(renderer, arc.decode_image("car/chip_solid.png"), "ui_chip_sol");
            for code in ["AU", "BE", "DE", "ES", "FR", "GB", "IT", "JP", "KR", "NL", "SE", "US"] {
                let suffix = format!("common/{code}.png");
                if let Some(sp) = upload_gpb_img(renderer, arc.decode_image(&suffix), "ui_flag") {
                    art.flags.insert(code.to_string(), sp);
                }
            }
        }
        if let Some(arc) = find_first_gpb(source, "projects/gtmode/", "/HomeRoot.gpb") {
            art.home_garage = upload_gpb_img(renderer, arc.decode_image("home/garage.png"), "ui_home_garage");
            art.home_status = upload_gpb_img(renderer, arc.decode_image("home/status.png"), "ui_home_status");
            art.home_option = upload_gpb_img(renderer, arc.decode_image("home/option.png"), "ui_home_option");
            let lics = [
                "common/license_0b.png",
                "common/license_0a.png",
                "common/license_ib.png",
                "common/license_ia.png",
                "common/license_0s.png",
            ];
            for (i, suffix) in lics.iter().enumerate() {
                art.license_badges[i] = upload_gpb_img(renderer, arc.decode_image(suffix), "ui_lic");
            }
        }
        if let Some(arc) = find_first_gpb(source, "projects/gtmode/", "/GetCarRoot.gpb") {
            art.prize_bar = upload_gpb_img(renderer, arc.decode_image("save_top_bar_1.png"), "ui_prize_bar");
        }
        art
    }

    pub fn has_any(&self) -> bool {
        self.title_logo.is_some() || self.world_map.is_some() || self.boot_bg.is_some()
    }

    pub fn destroy(&mut self, renderer: &mut Renderer) {
        let mut kill = |slot: &mut Option<UiSprite>| {
            if let Some(sp) = slot.take() {
                renderer.destroy_ui_texture(sp.tex);
            }
        };
        kill(&mut self.title_logo);
        kill(&mut self.boot_logo);
        kill(&mut self.boot_bg);
        kill(&mut self.world_map);
        kill(&mut self.home_garage);
        kill(&mut self.home_status);
        kill(&mut self.home_option);
        kill(&mut self.prize_bar);
        kill(&mut self.cursor_arrow);
        kill(&mut self.cursor_wait);
        kill(&mut self.cr_coin);
        kill(&mut self.header_bg);
        kill(&mut self.chip_metallic);
        kill(&mut self.chip_solid);
        kill(&mut self.map_ex);
        for slot in &mut self.license_badges {
            kill(slot);
        }
        drop(kill);
        for (_, sp) in self.flags.drain() {
            renderer.destroy_ui_texture(sp.tex);
        }
    }
}

pub const TITLE_ITEM_COUNT: usize = 4;

pub struct TitleUiState<'a> {
    pub zh: bool,
    pub selected: usize,
    pub pulse_t: f32,
    pub disc_serial: &'a str,
    pub car_count: usize,
    pub course_count: usize,
    pub muted: bool,
    pub auto_tx: bool,
    pub options_open: bool,
    pub options_sel: usize,
}

/// Draw the boot / `.pss` intro video screen (or disc-art boot splash on lite packs).
pub fn draw_intro_screen(
    hud: &mut Hud2D,
    w: i32,
    h: i32,
    video_frame: Option<UiSprite>,
    art: &UiArt,
    elapsed_s: f32,
    zh: bool,
) {
    let fw = w as f32;
    let fh = h as f32;
    let s = (fh / 720.0).clamp(0.62, 1.5);
    hud.rect(0.0, 0.0, fw, fh, [0.02, 0.03, 0.05, 1.0]);

    if let Some(vf) = video_frame {
        // Aspect-fit decoded `.pss` video frame (PS2 field-packed 640x224 displays as 4:3).
        let disp_aspect = if vf.w == 640 && vf.h == 224 {
            4.0 / 3.0
        } else {
            vf.w as f32 / vf.h.max(1) as f32
        };
        let (dw, dh) = if fw / fh > disp_aspect {
            (fh * disp_aspect, fh)
        } else {
            (fw, fw / disp_aspect)
        };
        let dx = (fw - dw) * 0.5;
        let dy = (fh - dh) * 0.5;
        let fade = (elapsed_s / 0.45).clamp(0.0, 1.0);
        hud.sprite(vf.tex, dx, dy, dw, dh, 0.0, 0.0, 1.0, 1.0, [fade, fade, fade, 1.0]);
        // Subtle cinema bars & corner skip hint.
        hud.rect(0.0, 0.0, fw, 26.0 * s, [0.0, 0.0, 0.0, 0.55]);
        hud.rect(0.0, fh - 34.0 * s, fw, 34.0 * s, [0.0, 0.0, 0.0, 0.65]);
    } else {
        // Lite pack boot splash using official disc silver backdrop & title emblem.
        let fade = (elapsed_s / 0.65).clamp(0.0, 1.0);
        if let Some(bg) = art.boot_bg {
            hud.sprite(bg.tex, 0.0, 0.0, fw, fh, 0.0, 0.0, 1.0, 1.0, [0.22 * fade, 0.26 * fade, 0.34 * fade, 1.0]);
        }
        if let Some(logo) = art.title_logo {
            let lw = (fw * 0.58).min(logo.w as f32 * s * 1.45);
            let lh = lw * (logo.h as f32 / logo.w.max(1) as f32);
            hud.sprite(
                logo.tex,
                (fw - lw) * 0.5,
                fh * 0.44 - lh * 0.5,
                lw,
                lh,
                0.0,
                0.0,
                1.0,
                1.0,
                [1.0, 1.0, 1.0, fade],
            );
        } else {
            hud.text_center("OPENGT4", fw * 0.5, fh * 0.40, 5.2 * s, [1.0, 1.0, 1.0, fade]);
        }
        hud.text_center(
            tr(zh, "CLEAN-ROOM PURE-RUST ENGINE", "纯 RUST 洁净室竞速引擎"),
            fw * 0.5,
            fh * 0.72,
            1.45 * s,
            [0.72, 0.84, 0.98, 0.85 * fade],
        );
    }

    let blink = 0.55 + 0.45 * (elapsed_s * 3.8).sin().abs();
    hud.text_right(
        tr(zh, "PRESS ANY BUTTON TO SKIP", "按任意键跳过"),
        fw - 18.0 * s,
        fh - 24.0 * s,
        1.25 * s,
        [0.92, 0.95, 1.0, blink],
    );
}

/// Draw the classic GT4-style Title Hub over the orbiting 3D showroom car using disc `gpb2` logos.
pub fn draw_title_screen(hud: &mut Hud2D, w: i32, h: i32, art: &UiArt, st: &TitleUiState<'_>) {
    let fw = w as f32;
    let fh = h as f32;
    let s = (fh / 720.0).clamp(0.62, 1.5);
    let zh = st.zh;

    // Soft top & bottom gradients so the 3D hero car remains vivid in the center while UI pops.
    hud.rect_vgrad(0.0, 0.0, fw, fh * 0.46, [0.02, 0.04, 0.09, 0.88], [0.02, 0.04, 0.09, 0.0]);
    hud.rect_vgrad(0.0, fh * 0.58, fw, fh * 0.42, [0.02, 0.04, 0.09, 0.0], [0.02, 0.04, 0.09, 0.94]);

    // Official disc title emblem centered in the upper third.
    if let Some(logo) = art.title_logo {
        let lw = (fw * 0.46).min(logo.w as f32 * s * 1.15);
        let lh = lw * (logo.h as f32 / logo.w.max(1) as f32);
        hud.sprite(
            logo.tex,
            (fw - lw) * 0.5,
            24.0 * s,
            lw,
            lh,
            0.0,
            0.0,
            1.0,
            1.0,
            [1.0, 1.0, 1.0, 0.98],
        );
    } else {
        hud.text_center("OPENGT4", fw * 0.5, 42.0 * s, 4.6 * s, [0.98, 0.99, 1.0, 1.0]);
    }

    // Subtle crimson/blue racing accent stripe + dataset metadata.
    let bar_w = fw * 0.62;
    let bar_x = (fw - bar_w) * 0.5;
    let bar_y = fh * 0.61;
    hud.rect(bar_x, bar_y, bar_w * 0.5, 2.5 * s, [0.16, 0.46, 0.92, 0.95]);
    hud.rect(bar_x + bar_w * 0.5, bar_y, bar_w * 0.5, 2.5 * s, [0.90, 0.16, 0.16, 0.95]);

    if st.options_open {
        // Inline compact options drawer.
        let pw = (420.0 * s).min(fw - 36.0 * s);
        let ph = 186.0 * s;
        let px = (fw - pw) * 0.5;
        let py = fh * 0.64;
        hud.rect(px, py, pw, ph, [0.04, 0.07, 0.14, 0.94]);
        hud.rect_outline(px, py, pw, ph, 1.6, [0.36, 0.68, 1.0, 0.90]);
        hud.text_center(tr(zh, "OPTIONS", "系统选项"), fw * 0.5, py + 12.0 * s, 1.85 * s, [1.0, 0.92, 0.42, 1.0]);
        let rows = [
            (tr(zh, "LANGUAGE", "界面语言"), if zh { "简体/繁体中文" } else { "ENGLISH" }),
            (tr(zh, "TRANSMISSION", "默认变速箱"), if st.auto_tx { tr(zh, "AUTOMATIC (AT)", "自动挡 (AT)") } else { tr(zh, "MANUAL (MT)", "手动挡 (MT)") }),
            (tr(zh, "AUDIO", "声音开关"), if st.muted { tr(zh, "MUTED", "静音") } else { tr(zh, "ON", "开启") }),
            (tr(zh, "BACK", "返回主菜单"), ""),
        ];
        for (i, (lbl, val)) in rows.iter().enumerate() {
            let ry = py + 46.0 * s + i as f32 * 32.0 * s;
            let sel = i == st.options_sel;
            if sel {
                hud.rect(px + 14.0 * s, ry - 4.0 * s, pw - 28.0 * s, 28.0 * s, [0.16, 0.46, 0.86, 0.92]);
            }
            hud.text_shadow(lbl, px + 26.0 * s, ry + 2.0 * s, 1.45 * s, [1.0, 1.0, 1.0, 1.0]);
            if !val.is_empty() {
                hud.text_right(val, px + pw - 26.0 * s, ry + 2.0 * s, 1.45 * s, [1.0, 0.86, 0.34, 1.0]);
            }
        }
        return;
    }

    // Horizontal 4-card GT4 main hub (ARCADE / GT MODE / OPTIONS / EXIT).
    let cards: [(&str, &str, &str, &str, [f32; 4]); TITLE_ITEM_COUNT] = [
        ("GT MODE", "GT 生涯模式", "World Map & Career", "世界地图与生涯", [0.96, 0.72, 0.18, 1.0]),
        ("ARCADE MODE", "街机模式", "Quick Race & Time Trial", "自由展厅与快速比赛", [0.20, 0.62, 1.0, 1.0]),
        ("OPTIONS", "选项设置", "Language, AT/MT, Audio", "语言 / 变速箱 / 音频", [0.42, 0.86, 0.64, 1.0]),
        ("EXIT", "退出游戏", "Close Engine", "退出程序", [0.88, 0.32, 0.28, 1.0]),
    ];
    let margin = 20.0 * s;
    let gap = 10.0 * s;
    let cw = ((fw - margin * 2.0 - gap * (TITLE_ITEM_COUNT as f32 - 1.0)) / TITLE_ITEM_COUNT as f32).max(100.0 * s);
    let ch = 106.0 * s;
    let cy = fh * 0.66;
    let pulse = 0.65 + 0.35 * (st.pulse_t * 4.2).sin().abs();

    for (i, (te, tz, se, sz, accent)) in cards.iter().enumerate() {
        let cx = margin + i as f32 * (cw + gap);
        let sel = i == st.selected;
        let lift = if sel { -6.0 * s } else { 0.0 };
        let bg = if sel {
            [0.10, 0.22, 0.42, 0.94]
        } else {
            [0.04, 0.07, 0.13, 0.82]
        };
        hud.rect(cx, cy + lift, cw, ch, bg);
        hud.rect(cx, cy + lift, cw, 4.5 * s, *accent);
        hud.rect_outline(
            cx,
            cy + lift,
            cw,
            ch,
            if sel { 2.2 } else { 1.0 },
            if sel { [1.0, 0.90, 0.42, pulse] } else { [0.24, 0.38, 0.60, 0.55] },
        );
        let title_fit = hud.truncate_text(tr(zh, te, tz), 1.85 * s, cw - 16.0 * s);
        let sub_fit = hud.truncate_text(tr(zh, se, sz), 1.12 * s, cw - 16.0 * s);
        hud.text_center(&title_fit, cx + cw * 0.5, cy + lift + 26.0 * s, 1.85 * s, [1.0, 1.0, 1.0, 1.0]);
        hud.text_center(&sub_fit, cx + cw * 0.5, cy + lift + 64.0 * s, 1.12 * s, [0.76, 0.85, 0.95, 0.92]);
    }

    // Footer status & controls.
    let info = format!("{}  |  {} CARS  |  {} COURSES", st.disc_serial, st.car_count, st.course_count);
    hud.text_shadow(&info, margin, fh - 26.0 * s, 1.10 * s, [0.64, 0.74, 0.86, 0.85]);
    hud.text_right(
        tr(zh, "L/R: SELECT   ENTER/A: START", "左右: 选择   A/回车: 进入"),
        fw - margin,
        fh - 26.0 * s,
        1.18 * s,
        [0.92, 0.95, 1.0, 0.90],
    );
}

pub struct PrizeRevealUiState<'a> {
    pub zh: bool,
    pub car_name: &'a str,
    pub event_name: &'a str,
    pub specs: CarSpecs,
    pub pulse_t: f32,
}

/// Dramatic GT4-style Prize Car Spotlight Reveal overlay (`GetCarRoot.gpb`).
pub fn draw_prize_reveal_screen(hud: &mut Hud2D, w: i32, h: i32, art: &UiArt, st: &PrizeRevealUiState<'_>) {
    let fw = w as f32;
    let fh = h as f32;
    let s = (fh / 720.0).clamp(0.62, 1.5);
    let zh = st.zh;

    hud.rect_vgrad(0.0, 0.0, fw, 128.0 * s, [0.02, 0.03, 0.07, 0.94], [0.02, 0.03, 0.07, 0.0]);
    hud.rect_vgrad(0.0, fh - 156.0 * s, fw, 156.0 * s, [0.02, 0.03, 0.07, 0.0], [0.02, 0.03, 0.07, 0.95]);

    if let Some(bar) = art.prize_bar {
        let bw = fw * 0.86;
        let bh = 28.0 * s;
        hud.sprite(bar.tex, (fw - bw) * 0.5, 14.0 * s, bw, bh, 0.0, 0.0, 1.0, 1.0, [1.0, 0.90, 0.54, 0.90]);
    } else {
        hud.rect(fw * 0.12, 18.0 * s, fw * 0.76, 3.0 * s, [1.0, 0.82, 0.24, 0.95]);
    }

    hud.text_center(
        tr(zh, "CONGRATULATIONS! PRIZE CAR AWARDED", "恭喜获得赛事奖品车！"),
        fw * 0.5,
        24.0 * s,
        2.35 * s,
        [1.0, 0.88, 0.30, 1.0],
    );
    let ev_fit = hud.truncate_text(st.event_name, 1.35 * s, fw - 48.0 * s);
    hud.text_center(&ev_fit, fw * 0.5, 62.0 * s, 1.35 * s, [0.78, 0.88, 1.0, 0.92]);

    // Bottom hero nameplate + specs card.
    let card_w = (540.0 * s).min(fw - 32.0 * s);
    let card_h = 88.0 * s;
    let card_x = (fw - card_w) * 0.5;
    let card_y = fh - card_h - 40.0 * s;
    hud.rect(card_x, card_y, card_w, card_h, [0.04, 0.07, 0.13, 0.88]);
    hud.rect(card_x, card_y, card_w, 3.0 * s, [1.0, 0.80, 0.24, 1.0]);
    hud.rect_outline(card_x, card_y, card_w, card_h, 1.4, [0.96, 0.78, 0.30, 0.85]);

    let name_fit = hud.truncate_text(st.car_name, 2.25 * s, card_w - 28.0 * s);
    hud.text_center(&name_fit, fw * 0.5, card_y + 14.0 * s, 2.25 * s, [1.0, 1.0, 1.0, 1.0]);
    let spec_line = format!(
        "{} PS  |  {:.0} Nm  |  {:.0} kg  |  {}  |  {}-SPD",
        st.specs.horsepower_ps(),
        st.specs.peak_torque_nm,
        st.specs.mass_kg,
        st.specs.drivetrain.label(),
        st.specs.max_gear()
    );
    hud.text_center(&spec_line, fw * 0.5, card_y + 52.0 * s, 1.35 * s, [0.76, 0.88, 1.0, 0.95]);

    let blink = 0.55 + 0.45 * (st.pulse_t * 4.0).sin().abs();
    hud.text_center(
        tr(zh, "PRESS A / ENTER TO ADD TO GARAGE", "按 A / 回车 收入车库"),
        fw * 0.5,
        fh - 24.0 * s,
        1.25 * s,
        [1.0, 0.94, 0.64, blink],
    );
}
