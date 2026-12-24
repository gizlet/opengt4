//! Authentic GT4 Career Mode sub-page UI (`Template/Common/Header` + `ToolTipFace`
//! + frosted charcoal-silver glass chrome + bright pearl-white focus bar + `CursorRoot.gpb`
//! yellow pointer + `TuningRoot.gpb` / `HomeRoot.gpb` disc icons).

use opengt4_gfx::Hud2D;
use opengt4_sim::career::format_credits;

use crate::ui::{draw_gt4_dark_pill, draw_gt4_glass_panel, draw_gt4_metallic_pill, UiArt};
use crate::world_map::career_calendar_date;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GtSubPage {
    Home,
    Garage,
    Dealership,
    UsedCars,
    GtAuto,
    Tuning,
    Setup,
    EventHall,
    Licenses,
    TrackDay,
    ReplayTheater,
    Controls,
}

#[derive(Debug, Clone)]
pub struct GtListItem {
    pub title: String,
    pub subtitle: String,
    pub right: String,
    pub right_color: [f32; 4],
    pub badge: Option<(String, [f32; 4])>,
    pub enabled: bool,
}

impl GtListItem {
    pub fn simple(title: impl Into<String>, subtitle: impl Into<String>, right: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            subtitle: subtitle.into(),
            right: right.into(),
            right_color: [0.88, 0.90, 0.94, 0.96],
            badge: None,
            enabled: true,
        }
    }
}

#[derive(Debug, Clone)]
pub struct GtTabBar {
    pub labels: Vec<String>,
    pub active: usize,
}

pub struct GtModeFrame<'a> {
    pub zh: bool,
    pub credits: u64,
    pub day: u32,
    pub aspec: u32,
    pub bspec: u32,
    pub license_lvl: u8,
    pub active_car_label: &'a str,
    pub active_car_ps: Option<u32>,
    pub active_car_kg: Option<u32>,
    pub page: GtSubPage,
    pub title: &'a str,
    pub tabs: Option<GtTabBar>,
    pub items: Vec<GtListItem>,
    pub selected: usize,
    /// Smoothly damped floating-point row index for gliding `Ps2Cursor` animation.
    pub cursor_row_smooth: f32,
    pub detail_title: String,
    pub detail_lines: Vec<(String, String, [f32; 4])>,
    pub detail_note: String,
    pub course_contour: Option<&'a [[f32; 2]]>,
    pub toast: Option<(&'a str, bool)>,
    pub hint: &'a str,
}

/// Draw a normalized 2D track contour preview inside `(x, y, w, h)` using clean GT4 silver-glass styling.
pub fn draw_course_contour(
    hud: &mut Hud2D,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    pts: &[[f32; 2]],
    accent: [f32; 4],
) {
    if pts.len() < 4 || w < 24.0 || h < 20.0 {
        return;
    }
    hud.rect_vgrad(x, y, w, h, [0.07, 0.074, 0.084, 0.84], [0.03, 0.034, 0.042, 0.90]);
    hud.rect_outline(x, y, w, h, 1.0, [0.68, 0.70, 0.75, 0.48]);
    let (mut min_x, mut max_x, mut min_z, mut max_z) =
        (f32::INFINITY, f32::NEG_INFINITY, f32::INFINITY, f32::NEG_INFINITY);
    for &[px, pz] in pts {
        min_x = min_x.min(px);
        max_x = max_x.max(px);
        min_z = min_z.min(pz);
        max_z = max_z.max(pz);
    }
    let span_x = (max_x - min_x).max(1.0);
    let span_z = (max_z - min_z).max(1.0);
    let pad = 8.0;
    let sc = ((w - pad * 2.0) / span_x).min((h - pad * 2.0) / span_z);
    let ox = x + (w - span_x * sc) * 0.5 - min_x * sc;
    let oy = y + (h - span_z * sc) * 0.5 - min_z * sc;
    let step = (pts.len() / 120).max(1);
    let mut prev = [ox + pts[0][0] * sc, oy + pts[0][1] * sc];
    for p in pts.iter().step_by(step).skip(1) {
        let cur = [ox + p[0] * sc, oy + p[1] * sc];
        hud.line(prev[0], prev[1], cur[0], cur[1], 2.2, accent);
        prev = cur;
    }
    let first = [ox + pts[0][0] * sc, oy + pts[0][1] * sc];
    hud.line(prev[0], prev[1], first[0], first[1], 2.2, accent);
    hud.circle(first[0], first[1], 3.0, 10, [0.96, 0.24, 0.20, 1.0]);
}

/// Map a tuning list row title to a `TuningRoot.gpb` part category icon key.
fn tuning_icon_key(title: &str) -> &'static str {
    let lc = title.to_ascii_lowercase();
    if lc.contains("turbo") || lc.contains("super") || lc.contains("intercooler") || title.contains("涡轮") || title.contains("增压") || title.contains("中冷") {
        "turbo"
    } else if lc.contains("muffler") || lc.contains("exhaust") || title.contains("排气") {
        "muffler"
    } else if lc.contains("brake") || title.contains("刹车") || title.contains("制动") {
        "brake"
    } else if lc.contains("susp") || title.contains("悬挂") {
        "suspension"
    } else if lc.contains("lsd") || lc.contains("gear") || title.contains("差速") || title.contains("变速") {
        "drivetrain"
    } else if lc.contains("tire") || title.contains("轮胎") {
        "tire"
    } else if lc.contains("na") || lc.contains("ecu") || lc.contains("port") || lc.contains("balance") || lc.contains("disp") || title.contains("引擎") || title.contains("自然吸气") || title.contains("电脑") || title.contains("扩缸") {
        "engine"
    } else {
        "others"
    }
}

/// Draw GT Mode career sub-pages (`Garage`, `Dealership`, `UsedCars`, `Tuning`, `GtAuto`,
/// `Setup`, `EventHall`, `Licenses`, `Controls`) using authentic `Template/Common/Header`
/// + frosted charcoal-silver GT4 glass chrome + bright pearl-white selection + pure-black `ToolTipFace`.
pub fn draw_gtmode_ui_with_art(
    hud: &mut Hud2D,
    w: i32,
    h: i32,
    f: &GtModeFrame<'_>,
    art: Option<&UiArt>,
    _garage_empty: bool,
    _pulse_t: f32,
) {
    let zh = f.zh;
    let fw = w as f32;
    let fh = h as f32;
    let ui_s = fh / 480.0;
    let s = (fh / 720.0).clamp(0.62, 1.5);
    let narrow = fw <= 700.0;
    let pad = if narrow { 12.0 * ui_s } else { 18.0 * ui_s };
    let top_h = 54.0 * ui_s;
    let bot_h = 36.0 * ui_s;

    // 1. Authentic `Template/Common/Header` top fading ribbon (`headerbg2.png`).
    if let Some(bg) = art.and_then(|a| a.header_bg) {
        hud.sprite(bg.tex, 0.0, 0.0, fw, top_h, 0.0, 0.0, 1.0, 1.0, [0.0, 0.0, 0.0, 0.84]);
    } else {
        hud.rect_vgrad(0.0, 0.0, fw, top_h, [0.04, 0.04, 0.05, 0.90], [0.04, 0.04, 0.05, 0.0]);
    }

    // Left page emblem + crisp GT4 header title.
    let mut hx = pad;
    let page_icon = match f.page {
        GtSubPage::Garage => art.and_then(|a| a.home_garage),
        GtSubPage::Controls => art.and_then(|a| a.home_option),
        GtSubPage::Setup => art.and_then(|a| a.home_status),
        _ => None,
    };
    if let Some(ic) = page_icon {
        let isz = 26.0 * ui_s;
        hud.sprite(ic.tex, hx, 12.0 * ui_s, isz, isz, 0.0, 0.0, 1.0, 1.0, [1.0; 4]);
        hx += isz + 8.0 * ui_s;
    } else if let Some(mini) = art.and_then(|a| a.title_mini_logo.or(a.boot_logo)) {
        let mh = 18.0 * ui_s;
        let mw = mh * (mini.w as f32 / mini.h.max(1) as f32);
        hud.sprite(mini.tex, hx, 16.0 * ui_s, mw, mh, 0.0, 0.0, 1.0, 1.0, [0.95, 0.96, 0.98, 0.95]);
        hx += mw + 8.0 * ui_s;
    }
    let heading = hud.truncate_text(f.title, 1.55 * ui_s, (fw * 0.34).max(110.0 * ui_s));
    hud.text_shadow(&heading, hx, 15.0 * ui_s, 1.55 * ui_s, [0.96, 0.97, 0.99, 1.0]);

    // Right authentic `Template/Common/Header` cluster: License badge + golden `Cr2.png` + `DateJP`.
    let right_margin = pad;
    let date_w = 74.0 * ui_s;
    let date_h = 21.0 * ui_s;
    let date_x = fw - right_margin - date_w;
    let date_y = 14.0 * ui_s;
    let (month, dom) = career_calendar_date(f.day);
    let half_w = 36.0 * ui_s;
    hud.rect(date_x + 1.5 * ui_s, date_y + 1.5 * ui_s, date_w, date_h, [0.0, 0.0, 0.0, 0.45]);
    hud.rect(date_x, date_y, half_w, date_h - 1.0 * ui_s, [0.86, 0.66, 0.16, 1.0]);
    hud.rect(date_x + half_w, date_y, date_w - half_w, date_h - 1.0 * ui_s, [0.74, 0.75, 0.77, 1.0]);
    let (m_str, d_str) = if zh {
        (format!("{month}月"), format!("{dom}日"))
    } else {
        const MON_EN: [&str; 12] = ["JAN", "FEB", "MAR", "APR", "MAY", "JUN", "JUL", "AUG", "SEP", "OCT", "NOV", "DEC"];
        (MON_EN[(month.saturating_sub(1) as usize) % 12].to_string(), format!("{dom}"))
    };
    hud.text_center_plain_ttf(&m_str, date_x + half_w * 0.5, date_y + 4.0 * ui_s, 1.02 * ui_s, [0.08, 0.08, 0.10, 1.0]);
    hud.text_center_plain_ttf(&d_str, date_x + half_w + (date_w - half_w) * 0.5, date_y + 4.0 * ui_s, 1.02 * ui_s, [0.08, 0.08, 0.10, 1.0]);

    let cr_txt = format_credits(f.credits);
    let cr_sc = 1.42 * ui_s;
    let cr_right = date_x - 10.0 * ui_s;
    let cr_w = hud.text_width(&cr_txt, cr_sc);
    hud.text_right(&cr_txt, cr_right, 16.0 * ui_s, cr_sc, [0.96, 0.96, 0.98, 1.0]);
    let coin_sz = 20.0 * ui_s;
    let coin_x = cr_right - cr_w - coin_sz - 4.0 * ui_s;
    if let Some(coin) = art.and_then(|a| a.cr_coin) {
        hud.sprite(coin.tex, coin_x, 14.0 * ui_s, coin_sz, coin_sz, 0.0, 0.0, 1.0, 1.0, [1.0, 0.78, 0.04, 1.0]);
    }
    if f.license_lvl > 0 {
        if let Some(lic_sp) = art.and_then(|a| a.license_badges[(f.license_lvl.saturating_sub(1) as usize).min(4)]) {
            let lh = 20.0 * ui_s;
            let lw = lh * (lic_sp.w as f32 / lic_sp.h.max(1) as f32);
            hud.sprite(lic_sp.tex, coin_x - lw - 8.0 * ui_s, 14.0 * ui_s, lw, lh, 0.0, 0.0, 1.0, 1.0, [1.0; 4]);
        }
    }

    // Compact active car + A-Spec/B-Spec subtitle tucked cleanly along top-left under page title.
    let sub_car = match (f.active_car_ps, f.active_car_kg) {
        (Some(ps), Some(kg)) => format!(
            "{}  ({ps} PS / {kg} KG)   A:{} B:{}",
            f.active_car_label, f.aspec, f.bspec
        ),
        _ => format!("{}   A:{} B:{}", f.active_car_label, f.aspec, f.bspec),
    };
    let sub_fit = hud.truncate_text(&sub_car, 0.96 * ui_s, (coin_x - pad - 18.0 * ui_s).max(80.0 * ui_s));
    hud.text_shadow(&sub_fit, pad, 36.0 * ui_s, 0.96 * ui_s, [0.80, 0.82, 0.86, 0.94]);

    // 2. Authentic PS2 GT4 rounded metallic capsule category tabs (champagne-gold active,
    //    brushed-silver inactive — matching real PS2 GT4 Car Selection / Facility tab bars).
    let mut body_y = top_h + 6.0 * ui_s;
    if let Some(ref tabs) = f.tabs {
        if !tabs.labels.is_empty() {
            let th = 22.0 * ui_s;
            let total_w = fw - pad * 2.0;
            let gap = 5.0 * ui_s;
            let n = tabs.labels.len();
            let tw = ((total_w - gap * (n.saturating_sub(1)) as f32) / n as f32).max(32.0 * ui_s);
            for (i, lbl) in tabs.labels.iter().enumerate() {
                let tx = pad + i as f32 * (tw + gap);
                let act = i == tabs.active;
                draw_gt4_metallic_pill(hud, tx, body_y, tw, th, act);
                let fit = hud.truncate_text(lbl, 0.94 * ui_s, (tw - 14.0 * ui_s).max(16.0 * ui_s));
                hud.text_center_plain_ttf(
                    &fit,
                    tx + tw * 0.5,
                    body_y + 4.5 * ui_s,
                    0.94 * ui_s,
                    if act { [0.06, 0.04, 0.02, 1.0] } else { [0.10, 0.11, 0.13, 1.0] },
                );
            }
            body_y += th + 8.0 * ui_s;
        }
    }

    let body_h = (fh - body_y - bot_h - 10.0 * ui_s).max(120.0 * ui_s);
    let left_w = if narrow { fw * 0.57 } else { fw * 0.53 };
    let right_w = fw - pad * 2.0 - left_w - 10.0 * ui_s;
    let right_x = pad + left_w + 10.0 * ui_s;

    // 3. Left authentic PS2 GT4 brushed-silver header + dark charcoal zebra table (matching Garage).
    draw_gt4_glass_panel(hud, pad, body_y, left_w, body_h, ui_s, None);
    let tbl_hdr_h = 20.0 * ui_s;
    hud.rect_vgrad(
        pad + 1.0,
        body_y + 2.0 * ui_s,
        left_w - 2.0,
        tbl_hdr_h,
        [0.64, 0.66, 0.70, 0.92],
        [0.42, 0.44, 0.48, 0.94],
    );
    let list_hdr_lbl = hud.truncate_text(f.title, 0.92 * ui_s, left_w * 0.62);
    hud.text_plain_ttf(&list_hdr_lbl, pad + 10.0 * ui_s, body_y + 5.5 * ui_s, 0.92 * ui_s, [0.08, 0.09, 0.11, 1.0]);
    let count_txt = if f.items.is_empty() {
        "0 / 0".to_string()
    } else {
        format!("{} / {}", f.selected.min(f.items.len() - 1) + 1, f.items.len())
    };
    hud.text_right_plain_ttf(&count_txt, pad + left_w - 10.0 * ui_s, body_y + 5.5 * ui_s, 0.90 * ui_s, [0.12, 0.13, 0.16, 1.0]);

    let list_y0 = body_y + tbl_hdr_h + 5.0 * ui_s;
    let list_h = (body_h - tbl_hdr_h - 10.0 * ui_s).max(40.0 * ui_s);

    if f.items.is_empty() {
        let empty_msg = if zh { "暂无条目" } else { "NO ENTRIES" };
        hud.text_center(empty_msg, pad + left_w * 0.5, list_y0 + list_h * 0.44, 1.32 * ui_s, [0.74, 0.76, 0.80, 0.9]);
    } else {
        let row_h = if narrow { 38.0 * ui_s } else { 36.0 * ui_s };
        let visible = ((list_h / row_h).floor() as usize).clamp(1, 12);
        let sel = f.selected.min(f.items.len() - 1);
        let max_scroll = f.items.len().saturating_sub(visible);
        let scroll = sel.saturating_sub(visible / 2).min(max_scroll);
        for (vi, idx) in (scroll..(scroll + visible).min(f.items.len())).enumerate() {
            let it = &f.items[idx];
            let ry = list_y0 + vi as f32 * row_h;
            let is_sel = idx == sel;
            let row_x = pad + 7.0 * ui_s;
            let row_w = left_w - 16.0 * ui_s;
            if is_sel {
                // Iconic PS2 GT4 glossy champagne-gold rounded metallic capsule focus row!
                draw_gt4_metallic_pill(hud, row_x, ry + 1.5, row_w, row_h - 3.5, true);
            } else {
                let zebra = if vi % 2 == 1 {
                    [0.145, 0.15, 0.17, 0.74]
                } else {
                    [0.095, 0.10, 0.115, 0.68]
                };
                hud.rect(row_x + 4.0 * ui_s, ry + 1.0, row_w - 8.0 * ui_s, row_h - 2.5, zebra);
            }
            let right_reserve = if it.right.is_empty() { 24.0 * ui_s } else { 98.0 * ui_s };
            let mut tx = pad + 18.0 * ui_s;
            // On Tuning Shop, show real `TuningRoot.gpb` category icons beside each part!
            if f.page == GtSubPage::Tuning {
                let ik = tuning_icon_key(&it.title);
                if let Some(sp) = art.and_then(|a| a.tune_icons.get(ik).copied()) {
                    let ih = row_h - 10.0 * ui_s;
                    let iw = ih * (sp.w as f32 / sp.h.max(1) as f32);
                    hud.sprite(sp.tex, tx, ry + 4.5 * ui_s, iw, ih, 0.0, 0.0, 1.0, 1.0, [1.0; 4]);
                    tx += iw + 6.0 * ui_s;
                }
            }
            if let Some((ref btxt, bcol)) = it.badge {
                let bw = (hud.text_width_ttf(btxt, 0.84 * ui_s) + 10.0 * ui_s).max(22.0 * ui_s);
                draw_gt4_dark_pill(hud, tx, ry + 5.5 * ui_s, bw, 14.0 * ui_s, Some(bcol));
                hud.text_center_plain_ttf(btxt, tx + bw * 0.5, ry + 7.2 * ui_s, 0.84 * ui_s, bcol);
                tx += bw + 6.0 * ui_s;
            }
            let max_tw = (pad + left_w - tx - right_reserve).max(40.0 * ui_s);
            let t_fit = hud.truncate_text(&it.title, 1.12 * ui_s, max_tw);
            if is_sel {
                let tc = if it.enabled { [0.06, 0.04, 0.02, 1.0] } else { [0.36, 0.28, 0.18, 1.0] };
                hud.text_plain_ttf(&t_fit, tx, ry + 5.0 * ui_s, 1.12 * ui_s, tc);
                if !it.subtitle.is_empty() {
                    let s_fit = hud.truncate_text(&it.subtitle, 0.86 * ui_s, max_tw);
                    hud.text_plain_ttf(&s_fit, tx, ry + 20.5 * ui_s, 0.86 * ui_s, [0.24, 0.16, 0.06, 1.0]);
                }
                if !it.right.is_empty() {
                    let r_fit = hud.truncate_text(&it.right, 1.00 * ui_s, 84.0 * ui_s);
                    let rc = if it.right_color[0] > 0.8 && it.right_color[1] < 0.5 {
                        [0.58, 0.08, 0.06, 1.0]
                    } else if it.right_color[1] > 0.8 && it.right_color[0] < 0.5 {
                        [0.06, 0.34, 0.14, 1.0]
                    } else {
                        [0.10, 0.06, 0.02, 1.0]
                    };
                    hud.text_right_plain_ttf(&r_fit, pad + left_w - 30.0 * ui_s, ry + 11.0 * ui_s, 1.00 * ui_s, rc);
                }
                // Authentic yellow `cursor.png` arrow smoothly gliding between rows!
                let smooth_rel = (f.cursor_row_smooth - scroll as f32).clamp(0.0, (visible.saturating_sub(1)) as f32);
                let cur_ry = list_y0 + smooth_rel * row_h;
                if let Some(cur) = art.and_then(|a| a.cursor_arrow) {
                    hud.sprite(cur.tex, pad + left_w - 27.0 * ui_s, cur_ry + 8.5 * ui_s, 20.0 * ui_s, 20.0 * ui_s, 0.0, 0.0, 1.0, 1.0, [1.0; 4]);
                }
            } else {
                let tc = if it.enabled { [0.90, 0.91, 0.94, 0.96] } else { [0.54, 0.56, 0.60, 0.84] };
                hud.text_shadow(&t_fit, tx, ry + 5.0 * ui_s, 1.12 * ui_s, tc);
                if !it.subtitle.is_empty() {
                    let s_fit = hud.truncate_text(&it.subtitle, 0.86 * ui_s, max_tw);
                    hud.text_shadow(&s_fit, tx, ry + 20.5 * ui_s, 0.86 * ui_s, [0.68, 0.70, 0.74, 0.90]);
                }
                if !it.right.is_empty() {
                    let r_fit = hud.truncate_text(&it.right, 1.00 * ui_s, 84.0 * ui_s);
                    hud.text_right(&r_fit, pad + left_w - 15.0 * ui_s, ry + 11.0 * ui_s, 1.00 * ui_s, it.right_color);
                }
            }
        }
        // Sleek brushed-silver scrollbar thumb.
        if f.items.len() > visible {
            let track_x = pad + left_w - 5.5 * ui_s;
            let track_y = list_y0 + 2.0 * ui_s;
            let track_h = list_h - 4.0 * ui_s;
            hud.rect(track_x, track_y, 2.5 * ui_s, track_h, [0.22, 0.23, 0.26, 0.78]);
            let thumb_h = (track_h * visible as f32 / f.items.len() as f32).max(14.0 * ui_s);
            let frac = scroll as f32 / max_scroll.max(1) as f32;
            hud.rect(track_x, track_y + (track_h - thumb_h) * frac, 2.5 * ui_s, thumb_h, [0.88, 0.74, 0.36, 0.95]);
        }
    }

    // 4. Right smoked-glass detail card (compact height so rotating 3D `CarFace` stays vivid below!).
    if right_w >= 110.0 * ui_s {
        let has_contour = f.course_contour.is_some_and(|p| p.len() >= 4);
        let contour_h = if has_contour { 76.0 * ui_s } else { 0.0 };
        let note_h = if f.detail_note.is_empty() { 0.0 } else { 38.0 * ui_s };
        let line_h = 18.0 * ui_s;
        let max_lines = f.detail_lines.len().min(8);
        let card_h = (34.0 * ui_s + max_lines as f32 * line_h + contour_h + note_h + 10.0 * ui_s).min(body_h);
        draw_gt4_glass_panel(hud, right_x, body_y, right_w, card_h, ui_s, Some([0.88, 0.70, 0.26, 0.88]));

        let dt_fit = hud.truncate_text(&f.detail_title, 1.16 * ui_s, right_w - 18.0 * ui_s);
        hud.text_shadow(&dt_fit, right_x + 10.0 * ui_s, body_y + 8.0 * ui_s, 1.16 * ui_s, [0.96, 0.86, 0.46, 1.0]);
        hud.rect(right_x + 10.0 * ui_s, body_y + 25.0 * ui_s, right_w - 20.0 * ui_s, 1.0, [0.70, 0.72, 0.78, 0.42]);

        let mut cy = body_y + 31.0 * ui_s;
        for (k, v, col) in f.detail_lines.iter().take(max_lines) {
            let kf = hud.truncate_text(k, 0.96 * ui_s, right_w * 0.46);
            hud.text_shadow(&kf, right_x + 10.0 * ui_s, cy, 0.96 * ui_s, [0.72, 0.74, 0.78, 0.94]);
            let vf = hud.truncate_text(v, 0.98 * ui_s, right_w * 0.50);
            hud.text_right(&vf, right_x + right_w - 10.0 * ui_s, cy, 0.98 * ui_s, *col);
            cy += line_h;
        }
        if let Some(pts) = f.course_contour {
            if pts.len() >= 4 && cy + 68.0 * ui_s <= body_y + card_h {
                draw_course_contour(hud, right_x + 10.0 * ui_s, cy + 3.0 * ui_s, right_w - 20.0 * ui_s, 66.0 * ui_s, pts, [0.92, 0.94, 0.98, 0.95]);
                cy += contour_h;
            }
        }
        if !f.detail_note.is_empty() && cy + 16.0 * ui_s <= body_y + card_h {
            let max_w = right_w - 20.0 * ui_s;
            let chars: Vec<char> = f.detail_note.chars().collect();
            let mut split = chars.len();
            while split > 0 {
                let cand: String = chars[..split].iter().collect();
                if hud.text_width(&cand, 0.90 * ui_s) <= max_w {
                    break;
                }
                split -= 1;
            }
            let l1: String = chars[..split].iter().collect();
            hud.text_shadow(&l1, right_x + 10.0 * ui_s, cy + 3.0 * ui_s, 0.90 * ui_s, [0.84, 0.86, 0.90, 0.94]);
            if split < chars.len() {
                let rest: String = chars[split..].iter().collect();
                let l2 = hud.truncate_text(rest.trim_start(), 0.90 * ui_s, max_w);
                hud.text_shadow(&l2, right_x + 10.0 * ui_s, cy + 18.0 * ui_s, 0.90 * ui_s, [0.84, 0.86, 0.90, 0.94]);
            }
        }
    }

    // 5. Optional transient capsule toast banner.
    if let Some((msg, is_err)) = f.toast {
        let tw = (hud.text_width(msg, 1.12 * ui_s) + 32.0 * ui_s).clamp(180.0 * ui_s, fw - 32.0 * ui_s);
        let ty = fh - bot_h - 32.0 * ui_s;
        let accent = if is_err { [0.92, 0.28, 0.24, 0.96] } else { [0.32, 0.88, 0.54, 0.96] };
        draw_gt4_dark_pill(hud, (fw - tw) * 0.5, ty, tw, 24.0 * ui_s, Some(accent));
        let fit = hud.truncate_text(msg, 1.10 * ui_s, tw - 20.0 * ui_s);
        hud.text_center(&fit, fw * 0.5, ty + 5.0 * ui_s, 1.10 * ui_s, [0.98, 0.99, 1.0, 1.0]);
    }

    // 6. Authentic pure-black `Template/Common/ToolTip` bottom bar (`y = 444..480` logical).
    hud.rect(0.0, fh - bot_h, fw, bot_h, [0.0, 0.0, 0.0, 1.0]);
    hud.rect(0.0, fh - bot_h, fw, 1.0 * ui_s, [0.24, 0.24, 0.26, 1.0]);
    let tip = format!("■ {}", f.hint);
    let h_fit = hud.truncate_text(&tip, 1.14 * ui_s, fw - 28.0 * ui_s);
    hud.text_plain_ttf(&h_fit, 16.0 * ui_s, fh - bot_h + 10.0 * ui_s, 1.14 * ui_s, [0.88, 0.88, 0.90, 1.0]);
    let _ = s;
}
