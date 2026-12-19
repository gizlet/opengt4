//! Gamepad-first native Rust GT Mode frontend rendered over the live 3D showroom
//! turntable via `Hud2D`. Designed for crisp readability from `640x480` handhelds
//! up to desktop HD in both English and CJK locales.

use opengt4_formats::specdb::LicenseTestRecord;
use opengt4_gfx::Hud2D;
use opengt4_sim::career::format_credits;

use crate::ui::UiArt;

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

/// Draw GT Mode UI, rendering the authentic disc World Map (`map1..map16`) and facility pins on `Home`.
pub fn draw_gtmode_ui_with_art(
    hud: &mut Hud2D,
    w: i32,
    h: i32,
    f: &GtModeFrame<'_>,
    art: Option<&UiArt>,
    garage_empty: bool,
    pulse_t: f32,
) {
    let zh = f.zh;
    let fw = w as f32;
    let fh = h as f32;
    let s = (fh / 720.0).clamp(0.62, 1.5);
    let narrow = fw <= 700.0;
    let pad = if narrow { 14.0 * s } else { 22.0 * s };
    let top_h = 68.0 * s;
    let bot_h = 34.0 * s;

    // On Home, render the authentic stitched GT World Map full-bleed behind top/bottom bars!
    if f.page == GtSubPage::Home {
        if let Some(map_sp) = art.and_then(|a| a.world_map) {
            hud.sprite(map_sp.tex, 0.0, 0.0, fw, fh, 0.0, 0.0, 1.0, 1.0, [0.92, 0.94, 0.98, 1.0]);
            hud.rect(0.0, 0.0, fw, fh, [0.02, 0.05, 0.10, 0.24]);
        } else {
            hud.rect(0.0, 0.0, fw, fh, [0.07, 0.11, 0.18, 0.90]);
        }
    }

    // Top translucent status ribbon.
    hud.rect_vgrad(0.0, 0.0, fw, top_h + 10.0 * s, [0.02, 0.05, 0.11, 0.94], [0.02, 0.05, 0.11, 0.0]);
    if let Some(bl) = art.and_then(|a| a.boot_logo) {
        let bh = 24.0 * s;
        let bw = bh * (bl.w as f32 / bl.h.max(1) as f32);
        hud.sprite(bl.tex, pad, 12.0 * s, bw, bh, 0.0, 0.0, 1.0, 1.0, [1.0, 1.0, 1.0, 0.95]);
        let heading = hud.truncate_text(f.title, 2.10 * s, (fw * 0.34).max(80.0 * s));
        hud.text_shadow(&heading, pad + bw + 10.0 * s, 14.0 * s, 2.10 * s, [0.98, 0.99, 1.0, 1.0]);
    } else {
        hud.rect(pad, 14.0 * s, 5.0 * s, 34.0 * s, [0.98, 0.72, 0.18, 1.0]);
        let heading = hud.truncate_text(f.title, 2.75 * s, fw * 0.42);
        hud.text_shadow(&heading, pad + 14.0 * s, 12.0 * s, 2.75 * s, [0.98, 0.99, 1.0, 1.0]);
    }

    let sub_car = match (f.active_car_ps, f.active_car_kg) {
        (Some(ps), Some(kg)) => format!("{}  ({ps} PS / {kg} KG)", f.active_car_label),
        _ => f.active_car_label.to_string(),
    };
    let sub_fit = hud.truncate_text(&sub_car, 1.24 * s, fw * 0.48);
    hud.text_shadow(&sub_fit, pad + 4.0 * s, 44.0 * s, 1.24 * s, [0.76, 0.88, 1.0, 0.96]);

    // Right credits / day / license badges / points cluster.
    let cr_str = format!("CR {}", format_credits(f.credits));
    hud.text_right(&cr_str, fw - pad, 11.0 * s, 2.25 * s, [1.0, 0.84, 0.28, 1.0]);
    if f.license_lvl > 0 {
        if let Some(lic_sp) = art.and_then(|a| a.license_badges[(f.license_lvl.saturating_sub(1) as usize).min(4)]) {
            let lh = 22.0 * s;
            let lw = lh * (lic_sp.w as f32 / lic_sp.h.max(1) as f32);
            let cr_w = hud.text_width(&cr_str, 2.25 * s);
            hud.sprite(lic_sp.tex, fw - pad - cr_w - lw - 10.0 * s, 12.0 * s, lw, lh, 0.0, 0.0, 1.0, 1.0, [1.0; 4]);
        }
    }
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
    let meta_fit = hud.truncate_text(&meta, 1.22 * s, fw * 0.50);
    hud.text_right(&meta_fit, fw - pad, 42.0 * s, 1.22 * s, [0.84, 0.90, 0.98, 0.94]);

    if f.page == GtSubPage::Home {
        draw_gt_world_map_nodes(hud, fw, fh, s, top_h, bot_h, f, art, garage_empty, pulse_t);
        // Toast notification banner & bottom hint strip.
        if let Some((msg, is_err)) = f.toast {
            let tw = (hud.text_width(msg, 1.40 * s) + 32.0 * s).clamp(220.0 * s, fw - 36.0 * s);
            let ty = top_h + 10.0 * s;
            let bg = if is_err { [0.56, 0.14, 0.14, 0.94] } else { [0.10, 0.42, 0.24, 0.94] };
            hud.rect((fw - tw) * 0.5, ty, tw, 28.0 * s, bg);
            hud.rect_outline((fw - tw) * 0.5, ty, tw, 28.0 * s, 1.2, [0.95, 0.98, 1.0, 0.88]);
            let fit = hud.truncate_text(msg, 1.35 * s, tw - 16.0 * s);
            hud.text_center(&fit, fw * 0.5, ty + 7.0 * s, 1.35 * s, [1.0, 1.0, 1.0, 1.0]);
        }
        hud.rect(0.0, fh - bot_h, fw, bot_h, [0.02, 0.04, 0.08, 0.90]);
        let h_fit = hud.truncate_text(f.hint, 1.24 * s, fw - 20.0 * s);
        hud.text_center(&h_fit, fw * 0.5, fh - bot_h + 9.0 * s, 1.24 * s, [0.80, 0.88, 0.96, 0.95]);
        return;
    }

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

/// Interactive GT World Map facility pins overlaid onto the authentic stitched `map1..map16` artwork.
#[allow(clippy::too_many_arguments)]
fn draw_gt_world_map_nodes(
    hud: &mut Hud2D,
    fw: f32,
    fh: f32,
    s: f32,
    top_h: f32,
    bot_h: f32,
    f: &GtModeFrame<'_>,
    art: Option<&UiArt>,
    garage_empty: bool,
    pulse_t: f32,
) {
    let info_h = 62.0 * s;
    let map_top = top_h + 8.0 * s;
    let map_bot = fh - bot_h - info_h - 8.0 * s;
    let map_h = (map_bot - map_top).max(160.0 * s);

    // Spatial coordinates (normalized X in [0..1], Y in [0..1] inside map band) + accent color
    // aligned to the actual highways & regions of `projects/gtmode/*/TopRoot.gpb` `map1..map16`.
    const NODES: [(f32, f32, [f32; 4]); 10] = [
        (0.50, 0.48, [0.98, 0.24, 0.22, 1.0]), // 0: My Home / Garage (center hub)
        (0.26, 0.22, [0.22, 0.62, 1.00, 1.0]), // 1: New Dealerships (European Street)
        (0.15, 0.50, [0.98, 0.72, 0.16, 1.0]), // 2: Used Cars (Real Circuit chicane)
        (0.17, 0.78, [0.26, 0.84, 0.62, 1.0]), // 3: GT Auto (Dirt & Snow service bay)
        (0.40, 0.80, [0.92, 0.44, 0.22, 1.0]), // 4: Tuning Shop (Challenge Plaza)
        (0.62, 0.80, [0.58, 0.52, 0.96, 1.0]), // 5: Chassis Setup
        (0.76, 0.22, [0.98, 0.80, 0.24, 1.0]), // 6: Event Hall (City Courses)
        (0.84, 0.50, [0.26, 0.78, 0.98, 1.0]), // 7: Licenses & Missions (Driving Park)
        (0.51, 0.20, [0.72, 0.80, 0.90, 1.0]), // 8: Controls / Options
        (0.84, 0.78, [0.84, 0.34, 0.34, 1.0]), // 9: Arcade Mode (Original Courses)
    ];

    let node_xy = |idx: usize| -> (f32, f32) {
        let (nx, ny, _) = NODES[idx.min(NODES.len() - 1)];
        (fw * nx, map_top + map_h * ny)
    };

    // Subtle glowing route connectors radiating from My Home (node 0) to every map zone.
    let (hx, hy) = node_xy(0);
    for i in 1..f.items.len().min(NODES.len()) {
        let (nx, ny) = node_xy(i);
        let active_link = i == f.selected || f.selected == 0;
        let lc = if active_link {
            [1.0, 0.86, 0.36, 0.55]
        } else {
            [0.14, 0.22, 0.34, 0.32]
        };
        hud.line(hx, hy, nx, ny, if active_link { 2.4 * s } else { 1.4 * s }, lc);
    }

    let pulse = 0.65 + 0.35 * (pulse_t * 4.5).sin().abs();
    let pin_w = (146.0 * s).min(fw * 0.24);
    let pin_h = 46.0 * s;

    // Draw non-selected nodes first, selected node on top so the active pin never gets overlapped.
    for pass in 0..2 {
        for (i, it) in f.items.iter().enumerate().take(NODES.len()) {
            let sel = i == f.selected;
            if (pass == 0 && sel) || (pass == 1 && !sel) {
                continue;
            }
            let (cx, cy) = node_xy(i);
            let accent = NODES[i].2;
            let bw = if sel { pin_w * 1.12 } else { pin_w };
            let bh = if sel { pin_h * 1.12 } else { pin_h };
            let x = (cx - bw * 0.5).clamp(8.0 * s, fw - bw - 8.0 * s);
            let y = (cy - bh * 0.5).clamp(map_top, map_bot - bh);

            // Soft drop shadow + glowing focus ring for selected destination.
            hud.rect(x + 3.0 * s, y + 4.0 * s, bw, bh, [0.0, 0.0, 0.0, 0.45]);
            if sel {
                hud.rect_outline(
                    x - 3.0 * s,
                    y - 3.0 * s,
                    bw + 6.0 * s,
                    bh + 6.0 * s,
                    2.6 * s,
                    [1.0, 0.88, 0.28, pulse],
                );
            }
            let bg = if sel {
                [0.08, 0.22, 0.44, 0.95]
            } else {
                [0.04, 0.08, 0.15, 0.86]
            };
            hud.rect(x, y, bw, bh, bg);
            hud.rect(x, y, 5.0 * s, bh, accent);
            hud.rect_outline(
                x,
                y,
                bw,
                bh,
                if sel { 2.0 } else { 1.1 },
                if sel { [1.0, 0.94, 0.54, 1.0] } else { [0.34, 0.50, 0.72, 0.75] },
            );

            // Optional official disc icon badge on Home / Options / Status.
            let icon = match i {
                0 => art.and_then(|a| a.home_garage),
                8 => art.and_then(|a| a.home_option),
                _ => None,
            };
            let mut tx = x + 10.0 * s;
            if let Some(sp) = icon {
                let isz = bh - 12.0 * s;
                hud.sprite(sp.tex, tx, y + 6.0 * s, isz, isz, 0.0, 0.0, 1.0, 1.0, [1.0; 4]);
                tx += isz + 6.0 * s;
            }
            let max_tw = (x + bw - tx - 6.0 * s).max(32.0 * s);
            let t_fit = hud.truncate_text(&it.title, if sel { 1.46 * s } else { 1.32 * s }, max_tw);
            hud.text_shadow(
                &t_fit,
                tx,
                y + 7.0 * s,
                if sel { 1.46 * s } else { 1.32 * s },
                if sel { [1.0, 1.0, 1.0, 1.0] } else { [0.90, 0.94, 1.0, 0.96] },
            );
            let r_txt = if !it.right.is_empty() { &it.right } else { &it.subtitle };
            let r_fit = hud.truncate_text(r_txt, 1.06 * s, max_tw);
            hud.text_shadow(&r_fit, tx, y + bh - 17.0 * s, 1.06 * s, [0.76, 0.88, 1.0, 0.92]);

            // First-time player 10,000 Cr guided callout pointing directly to Used Cars (node 2)!
            if garage_empty && i == 2 {
                let guide = if f.zh {
                    "★ 先用 10,000 Cr 买第一辆车"
                } else {
                    "★ START: BUY 1ST CAR (10,000 Cr)"
                };
                let gscale = 1.14 * s;
                let gw = (hud.text_width(guide, gscale) + 22.0 * s).clamp(180.0 * s, fw * 0.48);
                let gh = 32.0 * s;
                let gx = (x).clamp(8.0 * s, fw - gw - 8.0 * s);
                let gy = (y - gh - 12.0 * s).max(map_top + 2.0 * s);
                hud.rect(gx, gy, gw, gh, [0.96, 0.68, 0.10, 0.96]);
                hud.rect_outline(gx, gy, gw, gh, 1.8, [1.0, 0.98, 0.80, 1.0]);
                // Downward pointer triangle into Used Cars card.
                let px = (x + bw * 0.45).clamp(gx + 16.0 * s, gx + gw - 16.0 * s);
                hud.tri(px - 8.0 * s, gy + gh, px + 8.0 * s, gy + gh, px, gy + gh + 9.0 * s, [0.96, 0.68, 0.10, 0.96]);
                let gfit = hud.truncate_text(guide, gscale, gw - 12.0 * s);
                hud.text_center(&gfit, gx + gw * 0.5, gy + 8.0 * s, gscale, [0.06, 0.06, 0.08, 1.0]);
            }
        }
    }

    // Bottom info & career overview banner above hint bar.
    let iy = fh - bot_h - info_h - 4.0 * s;
    let ix = 14.0 * s;
    let iw = fw - 28.0 * s;
    hud.rect(ix, iy, iw, info_h, [0.03, 0.06, 0.12, 0.90]);
    hud.rect_outline(ix, iy, iw, info_h, 1.3, [0.30, 0.56, 0.88, 0.72]);
    if let Some(sel_it) = f.items.get(f.selected) {
        let accent = NODES[f.selected.min(NODES.len() - 1)].2;
        hud.rect(ix, iy, 5.0 * s, info_h, accent);
        let head = format!("{}  —  {}", sel_it.title, sel_it.subtitle);
        let hfit = hud.truncate_text(&head, 1.50 * s, iw * 0.62);
        hud.text_shadow(&hfit, ix + 14.0 * s, iy + 9.0 * s, 1.50 * s, [1.0, 0.96, 0.80, 1.0]);
        let note = if !f.detail_note.is_empty() {
            f.detail_note.as_str()
        } else if f.zh {
            "选择地图设施按 A / 回车 进入"
        } else {
            "Select a destination on the World Map and press A / Enter"
        };
        let nfit = hud.truncate_text(note, 1.18 * s, iw * 0.64);
        hud.text_shadow(&nfit, ix + 14.0 * s, iy + 34.0 * s, 1.18 * s, [0.76, 0.86, 0.96, 0.94]);
    }
    // Compact right-side career counters (cars / gold / licenses).
    let mut rx = ix + iw - 12.0 * s;
    for (k, v, col) in f.detail_lines.iter().take(3).rev() {
        let txt = format!("{k}: {v}");
        let tw = hud.text_width(&txt, 1.18 * s);
        if rx - tw > ix + iw * 0.64 {
            hud.text_right(&txt, rx, iy + 22.0 * s, 1.18 * s, *col);
            rx -= tw + 16.0 * s;
        }
    }
}
