//! Gamepad-first native Rust GT Mode frontend rendered over the live 3D showroom
//! turntable via `Hud2D`. Designed for crisp readability from `640x480` handhelds
//! up to desktop HD in both English and CJK locales.

use opengt4_formats::specdb::LicenseTestRecord;
use opengt4_gfx::Hud2D;
use opengt4_sim::career::format_credits;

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
            right_color: [0.88, 0.94, 1.0, 0.96],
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
    pub detail_title: String,
    pub detail_lines: Vec<(String, String, [f32; 4])>,
    pub detail_note: String,
    pub course_contour: Option<&'a [[f32; 2]]>,
    pub toast: Option<(&'a str, bool)>,
    pub hint: &'a str,
}

/// Draw a normalized 2D track contour preview inside `(x, y, w, h)`.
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
    hud.rect(x, y, w, h, [0.03, 0.05, 0.10, 0.80]);
    hud.rect_outline(x, y, w, h, 1.0, [0.24, 0.48, 0.78, 0.65]);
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
    hud.circle(first[0], first[1], 3.0, 10, [1.0, 0.30, 0.24, 1.0]);
}

pub fn draw_gtmode_ui(hud: &mut Hud2D, w: i32, h: i32, f: &GtModeFrame<'_>) {
    let zh = f.zh;
    let fw = w as f32;
    let fh = h as f32;
    let s = (fh / 720.0).clamp(0.62, 1.5);
    let narrow = fw <= 700.0;
    let pad = if narrow { 14.0 * s } else { 22.0 * s };

    // Top translucent status ribbon.
    let top_h = 68.0 * s;
    hud.rect_vgrad(0.0, 0.0, fw, top_h + 10.0 * s, [0.02, 0.05, 0.11, 0.94], [0.02, 0.05, 0.11, 0.0]);
    hud.rect(pad, 14.0 * s, 5.0 * s, 34.0 * s, [0.98, 0.72, 0.18, 1.0]);
    let heading = hud.truncate_text(f.title, 2.75 * s, fw * 0.42);
    hud.text_shadow(&heading, pad + 14.0 * s, 12.0 * s, 2.75 * s, [0.98, 0.99, 1.0, 1.0]);

    let sub_car = match (f.active_car_ps, f.active_car_kg) {
        (Some(ps), Some(kg)) => format!("{}  ({ps} PS / {kg} KG)", f.active_car_label),
        _ => f.active_car_label.to_string(),
    };
    let sub_fit = hud.truncate_text(&sub_car, 1.28 * s, fw * 0.46);
    hud.text_shadow(&sub_fit, pad + 14.0 * s, 44.0 * s, 1.28 * s, [0.68, 0.84, 1.0, 0.95]);

    // Right credits / day / license / points cluster.
    let cr_str = format!("CR {}", format_credits(f.credits));
    hud.text_right(&cr_str, fw - pad, 12.0 * s, 2.35 * s, [1.0, 0.84, 0.28, 1.0]);
    let lic_str = if f.license_lvl == 0 {
        "-"
    } else {
        LicenseTestRecord::tier_label(f.license_lvl - 1)
    };
    let meta = if zh {
        format!("第{}天  |  驾照:{}  |  A:{}  B:{}", f.day, lic_str, f.aspec, f.bspec)
    } else {
        format!("DAY {}  |  LIC {}  |  A:{}  B:{}", f.day, lic_str, f.aspec, f.bspec)
    };
    let meta_fit = hud.truncate_text(&meta, 1.25 * s, fw * 0.50);
    hud.text_right(&meta_fit, fw - pad, 42.0 * s, 1.25 * s, [0.80, 0.88, 0.96, 0.92]);

    // Optional category tab bar.
    let mut body_y = top_h + 14.0 * s;
    if let Some(ref tabs) = f.tabs {
        if !tabs.labels.is_empty() {
            let th = 30.0 * s;
            let total_w = fw - pad * 2.0;
            let gap = 5.0 * s;
            let n = tabs.labels.len();
            let tw = ((total_w - gap * (n.saturating_sub(1)) as f32) / n as f32).max(40.0 * s);
            for (i, lbl) in tabs.labels.iter().enumerate() {
                let tx = pad + i as f32 * (tw + gap);
                let act = i == tabs.active;
                let bg = if act { [0.18, 0.54, 0.94, 0.95] } else { [0.06, 0.10, 0.18, 0.78] };
                hud.rect(tx, body_y, tw, th, bg);
                hud.rect_outline(tx, body_y, tw, th, 1.0, if act { [0.88, 0.96, 1.0, 1.0] } else { [0.22, 0.38, 0.62, 0.55] });
                let fit = hud.truncate_text(lbl, 1.22 * s, tw - 8.0 * s);
                hud.text_center(&fit, tx + tw * 0.5, body_y + 8.0 * s, 1.22 * s, if act { [1.0, 1.0, 1.0, 1.0] } else { [0.76, 0.84, 0.92, 0.90] });
            }
            body_y += th + 10.0 * s;
        }
    }

    let bot_h = 34.0 * s;
    let body_h = (fh - body_y - bot_h - 14.0 * s).max(160.0 * s);
    let left_w = if f.page == GtSubPage::Home {
        if narrow { fw * 0.52 } else { fw * 0.44 }
    } else if narrow {
        fw * 0.59
    } else {
        fw * 0.55
    };
    let right_w = fw - pad * 2.0 - left_w - 12.0 * s;
    let right_x = pad + left_w + 12.0 * s;

    // Left list card (scrollable).
    hud.rect(pad, body_y, left_w, body_h, [0.04, 0.07, 0.13, 0.84]);
    hud.rect_outline(pad, body_y, left_w, body_h, 1.4, [0.24, 0.46, 0.76, 0.65]);
    hud.rect(pad, body_y, left_w, 3.5 * s, if f.page == GtSubPage::Home { [0.98, 0.72, 0.18, 1.0] } else { [0.20, 0.62, 1.0, 1.0] });

    if f.items.is_empty() {
        let empty_msg = if zh { "暂无条目" } else { "NO ENTRIES" };
        hud.text_center(empty_msg, pad + left_w * 0.5, body_y + body_h * 0.45, 1.65 * s, [0.68, 0.74, 0.84, 0.9]);
    } else if f.page == GtSubPage::Home {
        // 2-column compact tile grid on Home so all 9-10 destinations stay visible at once.
        let cols = 2usize;
        let rows = f.items.len().div_ceil(cols).max(1);
        let gap = 8.0 * s;
        let inner_x = pad + 10.0 * s;
        let inner_y = body_y + 12.0 * s;
        let cw = (left_w - 20.0 * s - gap * (cols - 1) as f32) / cols as f32;
        let ch = ((body_h - 24.0 * s - gap * (rows - 1) as f32) / rows as f32).min(96.0 * s);
        for (i, it) in f.items.iter().enumerate() {
            let col = i % cols;
            let row = i / cols;
            let cx = inner_x + col as f32 * (cw + gap);
            let cy = inner_y + row as f32 * (ch + gap);
            let sel = i == f.selected;
            let bg = if sel {
                [0.16, 0.40, 0.72, 0.94]
            } else {
                [0.07, 0.11, 0.20, 0.80]
            };
            hud.rect(cx, cy, cw, ch, bg);
            hud.rect_outline(
                cx,
                cy,
                cw,
                ch,
                if sel { 2.0 } else { 1.0 },
                if sel { [0.98, 0.82, 0.34, 1.0] } else { [0.22, 0.36, 0.58, 0.55] },
            );
            if sel {
                hud.rect(cx, cy, 4.0 * s, ch, [0.98, 0.78, 0.24, 1.0]);
            }
            let t_fit = hud.truncate_text(&it.title, 1.62 * s, cw - 18.0 * s);
            hud.text_shadow(&t_fit, cx + 11.0 * s, cy + 12.0 * s, 1.62 * s, if sel { [1.0, 1.0, 1.0, 1.0] } else { [0.88, 0.93, 1.0, 0.95] });
            let s_fit = hud.truncate_text(&it.subtitle, 1.15 * s, cw - 18.0 * s);
            hud.text_shadow(&s_fit, cx + 11.0 * s, cy + 38.0 * s, 1.15 * s, [0.68, 0.78, 0.90, 0.90]);
            if !it.right.is_empty() {
                let r_fit = hud.truncate_text(&it.right, 1.12 * s, cw - 18.0 * s);
                hud.text_right(&r_fit, cx + cw - 8.0 * s, cy + ch - 19.0 * s, 1.12 * s, it.right_color);
            }
        }
    } else {
        let row_h = if narrow { 54.0 * s } else { 52.0 * s };
        let inner_h = (body_h - 18.0 * s).max(row_h);
        let visible = ((inner_h / row_h).floor() as usize).clamp(1, 12);
        let sel = f.selected.min(f.items.len() - 1);
        let max_scroll = f.items.len().saturating_sub(visible);
        let scroll = sel.saturating_sub(visible / 2).min(max_scroll);
        for (vi, idx) in (scroll..(scroll + visible).min(f.items.len())).enumerate() {
            let it = &f.items[idx];
            let ry = body_y + 9.0 * s + vi as f32 * row_h;
            let is_sel = idx == sel;
            if is_sel {
                hud.rect(pad + 6.0 * s, ry + 1.5, left_w - 14.0 * s, row_h - 3.0, [0.15, 0.36, 0.64, 0.86]);
                hud.rect(pad + 6.0 * s, ry + 1.5, 4.0 * s, row_h - 3.0, [0.98, 0.78, 0.24, 1.0]);
            } else if vi % 2 == 1 {
                hud.rect(pad + 6.0 * s, ry + 1.5, left_w - 14.0 * s, row_h - 3.0, [0.06, 0.09, 0.16, 0.42]);
            }
            let right_reserve = if it.right.is_empty() { 14.0 * s } else { 118.0 * s };
            let mut tx = pad + 16.0 * s;
            if let Some((ref btxt, bcol)) = it.badge {
                let bw = (hud.text_width(btxt, 1.05 * s) + 10.0 * s).max(24.0 * s);
                hud.rect(tx, ry + 9.0 * s, bw, 17.0 * s, bcol);
                hud.text_center(btxt, tx + bw * 0.5, ry + 11.5 * s, 1.05 * s, [0.04, 0.06, 0.10, 1.0]);
                tx += bw + 7.0 * s;
            }
            let max_tw = (pad + left_w - tx - right_reserve).max(48.0 * s);
            let t_col = if !it.enabled {
                [0.54, 0.58, 0.64, 0.85]
            } else if is_sel {
                [1.0, 1.0, 1.0, 1.0]
            } else {
                [0.88, 0.92, 0.98, 0.94]
            };
            let t_fit = hud.truncate_text(&it.title, 1.48 * s, max_tw);
            hud.text_shadow(&t_fit, tx, ry + 8.0 * s, 1.48 * s, t_col);
            if !it.subtitle.is_empty() {
                let s_fit = hud.truncate_text(&it.subtitle, 1.14 * s, (pad + left_w - (pad + 16.0 * s) - right_reserve).max(48.0 * s));
                hud.text_shadow(&s_fit, pad + 16.0 * s, ry + 30.0 * s, 1.14 * s, [0.64, 0.74, 0.86, 0.90]);
            }
            if !it.right.is_empty() {
                let r_fit = hud.truncate_text(&it.right, 1.32 * s, 108.0 * s);
                hud.text_right(&r_fit, pad + left_w - 14.0 * s, ry + 16.0 * s, 1.32 * s, it.right_color);
            }
        }
        // Compact scrollbar thumb when list overflows.
        if f.items.len() > visible {
            let track_x = pad + left_w - 5.5 * s;
            let track_y = body_y + 10.0 * s;
            let track_h = body_h - 20.0 * s;
            hud.rect(track_x, track_y, 3.0 * s, track_h, [0.16, 0.22, 0.34, 0.75]);
            let thumb_h = (track_h * visible as f32 / f.items.len() as f32).max(16.0 * s);
            let frac = scroll as f32 / max_scroll.max(1) as f32;
            hud.rect(track_x, track_y + (track_h - thumb_h) * frac, 3.0 * s, thumb_h, [0.42, 0.78, 1.0, 0.95]);
        }
    }

    // Right detail panel (compact height so 3D spinning car stays visible underneath!).
    if right_w >= 140.0 * s {
        let has_contour = f.course_contour.is_some_and(|p| p.len() >= 4);
        let contour_h = if has_contour { 104.0 * s } else { 0.0 };
        let note_h = if f.detail_note.is_empty() { 0.0 } else { 52.0 * s };
        let line_h = 24.0 * s;
        let max_lines = f.detail_lines.len().min(8);
        let card_h = (44.0 * s + max_lines as f32 * line_h + contour_h + note_h + 12.0 * s).min(body_h);
        hud.rect(right_x, body_y, right_w, card_h, [0.04, 0.07, 0.13, 0.80]);
        hud.rect_outline(right_x, body_y, right_w, card_h, 1.3, [0.24, 0.46, 0.76, 0.60]);
        let dt_fit = hud.truncate_text(&f.detail_title, 1.55 * s, right_w - 22.0 * s);
        hud.text_shadow(&dt_fit, right_x + 11.0 * s, body_y + 10.0 * s, 1.55 * s, [0.98, 0.82, 0.34, 1.0]);
        hud.rect(right_x + 11.0 * s, body_y + 32.0 * s, right_w - 22.0 * s, 1.2, [0.24, 0.46, 0.76, 0.55]);

        let mut cy = body_y + 40.0 * s;
        for (k, v, col) in f.detail_lines.iter().take(max_lines) {
            let kf = hud.truncate_text(k, 1.24 * s, right_w * 0.46);
            hud.text_shadow(&kf, right_x + 11.0 * s, cy, 1.24 * s, [0.64, 0.74, 0.86, 0.94]);
            let vf = hud.truncate_text(v, 1.28 * s, right_w * 0.50);
            hud.text_right(&vf, right_x + right_w - 11.0 * s, cy, 1.28 * s, *col);
            cy += line_h;
        }
        if let Some(pts) = f.course_contour {
            if pts.len() >= 4 && cy + 92.0 * s <= body_y + card_h {
                draw_course_contour(hud, right_x + 11.0 * s, cy + 4.0 * s, right_w - 22.0 * s, 90.0 * s, pts, [0.36, 0.84, 1.0, 0.95]);
                cy += contour_h;
            }
        }
        if !f.detail_note.is_empty() && cy + 20.0 * s <= body_y + card_h {
            // Simple 2-line wrap by character count.
            let max_w = right_w - 22.0 * s;
            let chars: Vec<char> = f.detail_note.chars().collect();
            let mut split = chars.len();
            while split > 0 {
                let cand: String = chars[..split].iter().collect();
                if hud.text_width(&cand, 1.15 * s) <= max_w {
                    break;
                }
                split -= 1;
            }
            let l1: String = chars[..split].iter().collect();
            hud.text_shadow(&l1, right_x + 11.0 * s, cy + 4.0 * s, 1.15 * s, [0.80, 0.88, 0.96, 0.92]);
            if split < chars.len() {
                let rest: String = chars[split..].iter().collect();
                let l2 = hud.truncate_text(rest.trim_start(), 1.15 * s, max_w);
                hud.text_shadow(&l2, right_x + 11.0 * s, cy + 24.0 * s, 1.15 * s, [0.80, 0.88, 0.96, 0.92]);
            }
        }
    }

    // Toast notification banner.
    if let Some((msg, is_err)) = f.toast {
        let tw = (hud.text_width(msg, 1.48 * s) + 34.0 * s).clamp(220.0 * s, fw - 36.0 * s);
        let ty = fh - bot_h - 42.0 * s;
        let bg = if is_err { [0.56, 0.14, 0.14, 0.94] } else { [0.10, 0.42, 0.24, 0.94] };
        hud.rect((fw - tw) * 0.5, ty, tw, 30.0 * s, bg);
        hud.rect_outline((fw - tw) * 0.5, ty, tw, 30.0 * s, 1.2, [0.95, 0.98, 1.0, 0.85]);
        let fit = hud.truncate_text(msg, 1.42 * s, tw - 16.0 * s);
        hud.text_center(&fit, fw * 0.5, ty + 8.0 * s, 1.42 * s, [1.0, 1.0, 1.0, 1.0]);
    }

    // Bottom hint strip.
    hud.rect(0.0, fh - bot_h, fw, bot_h, [0.02, 0.04, 0.08, 0.88]);
    let h_fit = hud.truncate_text(f.hint, 1.28 * s, fw - 20.0 * s);
    hud.text_center(&h_fit, fw * 0.5, fh - bot_h + 9.0 * s, 1.28 * s, [0.76, 0.84, 0.92, 0.94]);
}
