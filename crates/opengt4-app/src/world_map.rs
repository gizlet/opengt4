//! Authentic `.mproject`-driven panning GT World Map (`projects/gtmode/gtmode.mproject`
//! `TopRoot` + `TopRoot.gpb` 16-tile `1440×1080` map + baked 3D `ModelFace` building
//! icons + `Template` header + `rtext.rt2` localized labels & `ToolTipFace` ticker).

use std::collections::HashMap;

use opengt4_formats::gpb::Gpb2Archive;
use opengt4_formats::mproject::{MProject, MRect};
use opengt4_formats::specdb::{EventHallKind, RTextTable};
use opengt4_formats::AssetSource;
use opengt4_gfx::{bake_model_face, Hud2D, Renderer};
use opengt4_sim::career::format_credits;

use crate::gtmode_ui::GtSubPage;
use crate::ui::{damp_60hz, Ps2Cursor, UiArt, UiSprite};

/// Native PS2 `TopRoot` scrolling map canvas dimensions (`4×4` tiles of `360×270`).
pub const MAP_CANVAS_W: f32 = 1440.0;
pub const MAP_CANVAS_H: f32 = 1080.0;
/// Logical PS2 viewport dimensions (`640×440` map window + `40 px` bottom `ToolTipFace` bar).
pub const LOGICAL_W: f32 = 640.0;
pub const LOGICAL_H: f32 = 480.0;
pub const TOOLTIP_H: f32 = 40.0;
pub const MAP_VIEW_H: f32 = LOGICAL_H - TOOLTIP_H;

/// Action triggered when confirming a building on the GT World Map.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MapNodeAction {
    SubPage {
        page: GtSubPage,
        tab: Option<usize>,
        /// Optional country/maker hint for Dealership filtering (e.g. `"JP"`, `"DE"`).
        country_hint: Option<u8>,
    },
    Showroom,
}

/// One interactive building / facility on the `1440×1080` GT World Map.
pub struct WorldMapNode {
    pub id: String,
    pub rect: MRect,
    pub bg_rect: MRect,
    pub icon: Option<UiSprite>,
    pub label_en: String,
    pub label_en_rect: MRect,
    pub label_en_color: [f32; 4],
    pub label_en_scale: f32,
    pub label_zh: String,
    pub label_zh_rect: MRect,
    pub label_zh_color: [f32; 4],
    pub has_ex: bool,
    pub ex_rect: MRect,
    pub ex_color: [f32; 4],
    pub tooltip_en: String,
    pub tooltip_zh: String,
    pub action: MapNodeAction,
}

impl WorldMapNode {
    /// Center point of the 3D icon in `1440×1080` map space.
    pub fn icon_center(&self) -> (f32, f32) {
        (
            self.rect.x + self.bg_rect.x + self.bg_rect.w * 0.5,
            self.rect.y + self.bg_rect.y + self.bg_rect.h * 0.5,
        )
    }

    /// Anchor point for the yellow arrow cursor resting on the lower-right rim of the icon.
    pub fn cursor_anchor(&self) -> (f32, f32) {
        (
            self.rect.x + self.bg_rect.x + self.bg_rect.w * 0.64,
            self.rect.y + self.bg_rect.y + self.bg_rect.h * 0.62,
        )
    }
}

/// Loaded GPU assets & parsed `.mproject` layout for the GT World Map.
pub struct WorldMapData {
    /// Full-resolution `4×4` map tiles (`map1.png..map16.png`, `360×270` each = `1440×1080`).
    pub tiles: [Option<UiSprite>; 16],
    /// Exact `ScrollWindow` `interpolate_ratio` read from `gtmode.mproject` (default `0.07`).
    pub interpolate_ratio: f32,
    pub nodes: Vec<WorldMapNode>,
    /// Deduplicated GPU textures owned by `nodes` (destroyed cleanly on teardown).
    owned_icon_textures: Vec<UiSprite>,
    pub is_authentic: bool,
}

/// Live panning & cursor state for the GT World Map.
#[derive(Debug, Clone)]
pub struct WorldMapState {
    pub selected: usize,
    pub scroll_x: f32,
    pub scroll_y: f32,
    pub target_x: f32,
    pub target_y: f32,
    pub cursor: Ps2Cursor,
    pub tooltip_t: f32,
    /// Elapsed hover animation timer on the currently selected 2.5D building.
    pub hover_t: f32,
    /// Optional free-roaming analog cursor position in `1440×1080` map space.
    pub free_cursor_map: Option<(f32, f32)>,
    pub initialized: bool,
}

impl Default for WorldMapState {
    fn default() -> Self {
        Self {
            selected: 0,
            scroll_x: 320.0,
            scroll_y: 340.0,
            target_x: 320.0,
            target_y: 340.0,
            cursor: Ps2Cursor::default(),
            tooltip_t: 0.0,
            hover_t: 0.0,
            free_cursor_map: None,
            initialized: false,
        }
    }
}

impl WorldMapState {
    pub fn focus_node(&mut self, data: &WorldMapData, idx: usize, snap: bool, view_w: f32) {
        if data.nodes.is_empty() {
            return;
        }
        let i = idx.min(data.nodes.len() - 1);
        if i != self.selected {
            self.tooltip_t = 0.0;
            self.hover_t = 0.0;
        }
        self.selected = i;
        self.free_cursor_map = None;
        let (cx, cy) = data.nodes[i].icon_center();
        let max_sx = (MAP_CANVAS_W - view_w).max(0.0);
        let max_sy = (MAP_CANVAS_H - MAP_VIEW_H).max(0.0);
        self.target_x = (cx - view_w * 0.5).clamp(0.0, max_sx);
        self.target_y = (cy - MAP_VIEW_H * 0.5).clamp(0.0, max_sy);
        let (ax, ay) = data.nodes[i].cursor_anchor();
        if snap || !self.initialized {
            self.scroll_x = self.target_x;
            self.scroll_y = self.target_y;
            self.cursor.snap(ax - self.scroll_x, ay - self.scroll_y);
            self.initialized = true;
        } else {
            self.cursor.set_target(ax - self.target_x, ay - self.target_y);
        }
    }

    pub fn focus_by_id(&mut self, data: &WorldMapData, id: &str, snap: bool, view_w: f32) -> bool {
        if let Some(i) = data.find_node_index(id) {
            self.focus_node(data, i, snap, view_w);
            true
        } else {
            false
        }
    }

    /// Free-roaming analog stick cursor movement across the `1440×1080` GT World Map
    /// with magnetic focus snap whenever the cursor glides over a facility building.
    pub fn move_cursor_analog(
        &mut self,
        data: &WorldMapData,
        ax: f32,
        ay: f32,
        dt: f32,
        view_w: f32,
    ) -> bool {
        if data.nodes.is_empty() || (ax.abs() < 0.14 && ay.abs() < 0.14) {
            return false;
        }
        let (mut mx, mut my) = self.free_cursor_map.unwrap_or_else(|| {
            let i = self.selected.min(data.nodes.len() - 1);
            data.nodes[i].cursor_anchor()
        });
        let speed = 380.0f32;
        mx = (mx + ax * speed * dt).clamp(24.0, MAP_CANVAS_W - 24.0);
        my = (my + ay * speed * dt).clamp(48.0, MAP_CANVAS_H - 36.0);
        self.free_cursor_map = Some((mx, my));

        let max_sx = (MAP_CANVAS_W - view_w).max(0.0);
        let max_sy = (MAP_CANVAS_H - MAP_VIEW_H).max(0.0);
        self.target_x = (mx - view_w * 0.5).clamp(0.0, max_sx);
        self.target_y = (my - MAP_VIEW_H * 0.5).clamp(0.0, max_sy);

        // Magnetically select the closest facility within hover radius.
        let mut best: Option<(usize, f32)> = None;
        for (i, node) in data.nodes.iter().enumerate() {
            let (nx, ny) = node.icon_center();
            let d = ((nx - mx).powi(2) + (ny - my).powi(2)).sqrt();
            if d < 76.0 && best.is_none_or(|(_, bd)| d < bd) {
                best = Some((i, d));
            }
        }
        if let Some((ni, _)) = best {
            if ni != self.selected {
                self.selected = ni;
                self.tooltip_t = 0.0;
                self.hover_t = 0.0;
                return true;
            }
        }
        false
    }

    pub fn update(&mut self, data: &WorldMapData, dt: f32, view_w: f32) {
        if data.nodes.is_empty() {
            return;
        }
        if !self.initialized {
            self.focus_node(data, self.selected, true, view_w);
            return;
        }
        let max_sx = (MAP_CANVAS_W - view_w).max(0.0);
        let max_sy = (MAP_CANVAS_H - MAP_VIEW_H).max(0.0);
        let i = self.selected.min(data.nodes.len() - 1);
        if let Some((mx, my)) = self.free_cursor_map {
            self.target_x = (mx - view_w * 0.5).clamp(0.0, max_sx);
            self.target_y = (my - MAP_VIEW_H * 0.5).clamp(0.0, max_sy);
            self.scroll_x = damp_60hz(self.scroll_x, self.target_x, data.interpolate_ratio, dt);
            self.scroll_y = damp_60hz(self.scroll_y, self.target_y, data.interpolate_ratio, dt);
            self.cursor.set_target(mx - self.scroll_x, my - self.scroll_y);
        } else {
            let (cx, cy) = data.nodes[i].icon_center();
            self.target_x = (cx - view_w * 0.5).clamp(0.0, max_sx);
            self.target_y = (cy - MAP_VIEW_H * 0.5).clamp(0.0, max_sy);
            self.scroll_x = damp_60hz(self.scroll_x, self.target_x, data.interpolate_ratio, dt);
            self.scroll_y = damp_60hz(self.scroll_y, self.target_y, data.interpolate_ratio, dt);
            let (ax, ay) = data.nodes[i].cursor_anchor();
            self.cursor.set_target(ax - self.scroll_x, ay - self.scroll_y);
        }
        self.cursor.update(dt);
        self.tooltip_t += dt;
        self.hover_t += dt;
    }

    /// Spatial 2D D-pad navigation in `1440×1080` map space: selects the closest
    /// building within the directional cone `(dx, dy)`.
    pub fn navigate_dir(&mut self, data: &WorldMapData, dx: f32, dy: f32, view_w: f32) -> bool {
        if data.nodes.len() <= 1 {
            return false;
        }
        let cur_idx = self.selected.min(data.nodes.len() - 1);
        let (cx, cy) = data.nodes[cur_idx].icon_center();
        let dlen = (dx * dx + dy * dy).sqrt().max(1e-5);
        let ndx = dx / dlen;
        let ndy = dy / dlen;

        // First pass: tight ~62° cone (cos > 0.45); fallback pass: wide hemisphere (cos > 0.12).
        for min_cos in [0.45f32, 0.12f32] {
            let mut best: Option<(usize, f32)> = None;
            for (i, node) in data.nodes.iter().enumerate() {
                if i == cur_idx {
                    continue;
                }
                let (nx, ny) = node.icon_center();
                let vx = nx - cx;
                let vy = ny - cy;
                let dist = (vx * vx + vy * vy).sqrt();
                if dist < 4.0 {
                    continue;
                }
                let cos_a = (vx * ndx + vy * ndy) / dist;
                if cos_a < min_cos {
                    continue;
                }
                // Favor nearby buildings aligned with the requested direction.
                let score = dist * (1.0 + 1.45 * (1.0 - cos_a));
                if best.is_none_or(|(_, bs)| score < bs) {
                    best = Some((i, score));
                }
            }
            if let Some((next_idx, _)) = best {
                self.focus_node(data, next_idx, false, view_w);
                return true;
            }
        }
        false
    }
}

impl WorldMapData {
    pub fn find_node_index(&self, id: &str) -> Option<usize> {
        self.nodes.iter().position(|n| n.id == id)
    }

    pub fn load_from_source(source: &AssetSource, renderer: &mut Renderer) -> Self {
        let mproj = source
            .read_file("projects/gtmode/gtmode.mproject")
            .ok()
            .and_then(|b| MProject::parse_bytes(&b).ok());

        let rtext = source
            .list_paths()
            .iter()
            .find(|p| p.starts_with("projects/gtmode/") && p.ends_with("/rtext.rt2"))
            .and_then(|p| source.read_file(p).ok())
            .and_then(|b| RTextTable::parse(&b).ok());

        let top_gpb = source
            .list_paths()
            .iter()
            .find(|p| p.starts_with("projects/gtmode/") && p.ends_with("/TopRoot.gpb"))
            .and_then(|p| source.read_file(p).ok())
            .and_then(|b| Gpb2Archive::parse(b).ok());

        let mut tiles: [Option<UiSprite>; 16] = [None; 16];
        let mut tile_ok = 0usize;
        if let Some(ref arc) = top_gpb {
            for idx in 1..=16usize {
                let suffix = format!("/map{idx}.png");
                if let Some(img) = arc.decode_image(&suffix) {
                    if let Ok(tex) = renderer.create_ui_texture(
                        img.width,
                        img.height,
                        &img.rgba,
                        &format!("wm_tile_{idx}"),
                    ) {
                        tiles[idx - 1] = Some(UiSprite {
                            tex,
                            w: img.width,
                            h: img.height,
                        });
                        tile_ok += 1;
                    }
                }
            }
        }

        let mut interpolate_ratio = 0.07f32;
        let mut nodes = Vec::new();
        let mut owned_icon_textures = Vec::new();
        let mut icon_cache: HashMap<String, UiSprite> = HashMap::new();

        if let Some(ref mp) = mproj {
            if let Some(top_root) = mp.find_root("TopRoot") {
                if let Some(sw) = top_root.find_descendant("ScrollWindow") {
                    if let Some(r) = sw.interpolate_ratio() {
                        interpolate_ratio = r.clamp(0.02, 0.35);
                    }
                }
                if let Some(space) = top_root.find_descendant("space") {
                    for ch in &space.children {
                        let Some(bg_w) = ch.find_child("bg") else {
                            continue;
                        };
                        let Some(mut spec) = bg_w.model_face() else {
                            continue;
                        };
                        let rect = ch.rect().unwrap_or_default();
                        let bg_rect = bg_w.rect().unwrap_or(MRect {
                            x: 0.0,
                            y: 0.0,
                            w: rect.w.max(64.0),
                            h: rect.h.max(52.0),
                        });
                        spec.geometry = bg_rect;

                        let bw = bg_rect.w.round().clamp(64.0, 140.0) as u32;
                        let bh = bg_rect.h.round().clamp(52.0, 120.0) as u32;
                        let cache_key = format!(
                            "{}|{}|{}|{:.0},{:.0},{:.0}|{:.2},{:.2},{:.2}",
                            spec.model_set_path,
                            bw,
                            bh,
                            spec.model_rotate[0],
                            spec.model_rotate[1],
                            spec.model_rotate[2],
                            spec.l0_amb[0],
                            spec.l0_amb[1],
                            spec.l0_amb[2],
                        );
                        let icon = if let Some(&cached) = icon_cache.get(&cache_key) {
                            Some(cached)
                        } else if let Some(ref arc) = top_gpb {
                            arc.decode_mdls(&spec.model_set_path).and_then(|ms| {
                                let baked = bake_model_face(&ms, &spec, bw, bh);
                                let tex = renderer
                                    .create_ui_texture(
                                        baked.width,
                                        baked.height,
                                        &baked.rgba,
                                        "wm_mdl_icon",
                                    )
                                    .ok()?;
                                let sp = UiSprite {
                                    tex,
                                    w: baked.width,
                                    h: baked.height,
                                };
                                icon_cache.insert(cache_key, sp);
                                owned_icon_textures.push(sp);
                                Some(sp)
                            })
                        } else {
                            None
                        };

                        let id = ch.name().to_string();
                        let l1_w = ch.find_child("label");
                        let l2_w = ch.find_child("label2");
                        let ex_w = ch.find_child("ex");

                        let l1_key = l1_w.and_then(|w| w.text_key()).unwrap_or("");
                        let l2_key = l2_w.and_then(|w| w.text_key()).unwrap_or("");
                        let mut label_en = if !l1_key.is_empty() {
                            rtext
                                .as_ref()
                                .and_then(|rt| rt.get("TopRoot", l1_key))
                                .unwrap_or(l1_key)
                                .to_string()
                        } else {
                            default_en_label(&id).to_string()
                        };
                        if label_en.is_empty() {
                            label_en = default_en_label(&id).to_string();
                        }
                        let label_zh = if !l2_key.is_empty() {
                            rtext
                                .as_ref()
                                .and_then(|rt| rt.get("TopRoot", l2_key))
                                .unwrap_or("")
                                .replace('\u{3000}', " ")
                        } else {
                            String::new()
                        };

                        let tk = ch.tooltip_key().unwrap_or(&id);
                        let tooltip_zh = rtext
                            .as_ref()
                            .and_then(|rt| {
                                rt.get("TopRoot", &format!("TOOLTIP|{tk}"))
                                    .or_else(|| rt.get("TopRoot", &format!("TOOLTIP|{id}")))
                            })
                            .map(|s| s.replace(['\r', '\n'], " "))
                            .unwrap_or_else(|| default_zh_tooltip(&id, &label_zh).to_string());
                        let tooltip_en = default_en_tooltip(&id, &label_en);

                        let (sx, _) = l1_w.map(|w| w.scale_xy()).unwrap_or((0.75, 0.70));
                        nodes.push(WorldMapNode {
                            action: map_node_action(&id),
                            id,
                            rect,
                            bg_rect,
                            icon,
                            label_en,
                            label_en_rect: l1_w.and_then(|w| w.rect()).unwrap_or(MRect {
                                x: -16.0,
                                y: bg_rect.h + 2.0,
                                w: rect.w + 32.0,
                                h: 24.0,
                            }),
                            label_en_color: l1_w
                                .and_then(|w| w.text_color())
                                .unwrap_or([0.22, 0.22, 0.24, 1.0]),
                            label_en_scale: sx.clamp(0.55, 1.0),
                            label_zh,
                            label_zh_rect: l2_w.and_then(|w| w.rect()).unwrap_or(MRect {
                                x: -16.0,
                                y: bg_rect.h + 22.0,
                                w: rect.w + 32.0,
                                h: 24.0,
                            }),
                            label_zh_color: l2_w
                                .and_then(|w| w.text_color())
                                .unwrap_or([0.05, 0.05, 0.07, 1.0]),
                            has_ex: ex_w.is_some(),
                            ex_rect: ex_w.and_then(|w| w.rect()).unwrap_or(MRect {
                                x: 84.0,
                                y: 12.0,
                                w: 38.0,
                                h: 20.0,
                            }),
                            ex_color: ex_w
                                .and_then(|w| w.color_rgba())
                                .unwrap_or([0.90, 0.53, 0.0, 1.0]),
                            tooltip_en,
                            tooltip_zh,
                        });
                    }
                }
            }
        }

        let is_authentic = tile_ok >= 12 && !nodes.is_empty();
        if nodes.is_empty() {
            nodes = build_fallback_nodes();
        }

        Self {
            tiles,
            interpolate_ratio,
            nodes,
            owned_icon_textures,
            is_authentic,
        }
    }

    pub fn destroy(&mut self, renderer: &mut Renderer) {
        for slot in &mut self.tiles {
            if let Some(sp) = slot.take() {
                renderer.destroy_ui_texture(sp.tex);
            }
        }
        for sp in self.owned_icon_textures.drain(..) {
            renderer.destroy_ui_texture(sp.tex);
        }
    }
}

/// Header status values rendered using `Template/Common/Header` styling.
pub struct WorldMapHeader<'a> {
    pub zh: bool,
    pub credits: u64,
    pub day: u32,
    pub active_car_label: &'a str,
    pub active_car_rgb: [f32; 3],
    pub has_active_car: bool,
    pub garage_empty: bool,
    pub toast: Option<(&'a str, bool)>,
}

/// Convert 1-based career `day` into GT4's `(month, day_of_month)` calendar starting April 1.
pub fn career_calendar_date(day: u32) -> (u32, u32) {
    const MONTH_DAYS: [u32; 12] = [30, 31, 30, 31, 31, 30, 31, 30, 31, 31, 28, 31];
    // Starts April (month 4), Day 1 -> (4, 1), Day 2 -> (4, 2)...
    let mut rem = day.saturating_sub(1) % 365;
    for (idx, &md) in MONTH_DAYS.iter().enumerate() {
        if rem < md {
            let month = ((3 + idx) % 12) + 1;
            return (month as u32, rem + 1);
        }
        rem -= md;
    }
    (4, 1)
}

/// Compute the logical viewport width in `1440×1080` canvas units (`640.0` at 4:3, wider on 16:9).
#[inline]
pub fn logical_view_width(w: i32, h: i32) -> f32 {
    let ui_s = (h.max(1) as f32) / LOGICAL_H;
    (w.max(1) as f32 / ui_s).clamp(LOGICAL_W, MAP_CANVAS_W)
}

/// Render the 1:1 authentic panning GT World Map (`TopRoot` + `Template/Common`).
#[allow(clippy::too_many_arguments)]
pub fn draw_authentic_world_map(
    hud: &mut Hud2D,
    w: i32,
    h: i32,
    data: &WorldMapData,
    state: &WorldMapState,
    art: &UiArt,
    hdr: &WorldMapHeader<'_>,
) {
    let fw = w as f32;
    let fh = h as f32;
    let ui_s = fh / LOGICAL_H;
    let view_w = logical_view_width(w, h);
    let view_h_px = MAP_VIEW_H * ui_s;

    // 1. Bright light-grey map backdrop (exact PS2 canvas tone #C8C8C8 — NO dark scrim!).
    hud.rect(0.0, 0.0, fw, view_h_px, [0.78, 0.78, 0.79, 1.0]);

    // 2. Draw visible `4×4` high-resolution map tiles (`360×270` each = `1440×1080`).
    const TILE_W: f32 = 360.0;
    const TILE_H: f32 = 270.0;
    let mut drew_tiles = 0usize;
    for idx in 0..16usize {
        let Some(sp) = data.tiles[idx] else { continue };
        let tx = (idx % 4) as f32 * TILE_W;
        let ty = (idx / 4) as f32 * TILE_H;
        // Cull tiles completely outside the `ScrollWindow` viewport.
        if tx + TILE_W < state.scroll_x
            || tx > state.scroll_x + view_w
            || ty + TILE_H < state.scroll_y
            || ty > state.scroll_y + MAP_VIEW_H
        {
            continue;
        }
        let dx = (tx - state.scroll_x) * ui_s;
        let dy = (ty - state.scroll_y) * ui_s;
        // Overlap by 0.6 px to eliminate subpixel seams on non-integer scaling.
        hud.sprite(
            sp.tex,
            dx,
            dy,
            TILE_W * ui_s + 0.6,
            TILE_H * ui_s + 0.6,
            0.0,
            0.0,
            1.0,
            1.0,
            [1.0, 1.0, 1.0, 1.0],
        );
        drew_tiles += 1;
    }
    if drew_tiles == 0 {
        // Fallback clean vector road arcs for synthetic unit-test packs lacking TopRoot.gpb.
        draw_fallback_map_roads(hud, state.scroll_x, state.scroll_y, ui_s);
    }

    // 3. Draw all 3D `ModelFace` buildings, `ex.png` amber tags, and crisp bilingual labels.
    let sel_idx = state.selected.min(data.nodes.len().saturating_sub(1));
    // Draw non-selected nodes first, selected node on top so its pop/labels stay clean.
    for pass in 0..2 {
        for (i, node) in data.nodes.iter().enumerate() {
            let is_sel = i == sel_idx;
            if (pass == 0 && is_sel) || (pass == 1 && !is_sel) {
                continue;
            }
            let nx = node.rect.x - state.scroll_x;
            let ny = node.rect.y - state.scroll_y;
            // Generous cull margin around visible `ScrollWindow`.
            if nx < -180.0 || nx > view_w + 180.0 || ny < -160.0 || ny > MAP_VIEW_H + 160.0 {
                continue;
            }

            // 3a. 3D baked `ModelFace` building icon with smooth animated 2.5D hover lift,
            //     breathing bob, and warm golden ground pedestal ring when focused.
            let ease = (state.hover_t * 7.5).clamp(0.0, 1.0);
            let ease_out = 1.0 - (1.0 - ease) * (1.0 - ease);
            let bob = if is_sel { (state.hover_t * 3.4).sin() * 1.4 * ease_out } else { 0.0 };
            let pop = if is_sel { 1.0 + 0.095 * ease_out + 0.012 * (state.hover_t * 3.4).sin() } else { 1.0 };
            let lift_y = if is_sel { -3.2 * ease_out + bob } else { 0.0 };
            let bx = nx + node.bg_rect.x;
            let by = ny + node.bg_rect.y;
            let bw = node.bg_rect.w * pop;
            let bh = node.bg_rect.h * pop;
            let bdx = (bx - (bw - node.bg_rect.w) * 0.5) * ui_s;
            let bdy = (by - (bh - node.bg_rect.h) * 0.5 + lift_y) * ui_s;

            if is_sel {
                let pcx = (bx + node.bg_rect.w * 0.5) * ui_s;
                let pcy = (by + node.bg_rect.h * 0.72) * ui_s;
                let pr = (node.bg_rect.w.max(node.bg_rect.h) * 0.42).clamp(22.0, 48.0) * ui_s;
                let pulse = 0.24 + 0.10 * (state.hover_t * 3.4).sin();
                hud.circle(pcx, pcy, pr * 1.18, 22, [1.0, 0.78, 0.20, pulse * ease_out]);
                hud.arc_ring(pcx, pcy, pr * 0.86, pr * 1.02, 0.0, std::f32::consts::TAU, 24, [1.0, 0.86, 0.34, 0.68 * ease_out]);
            }

            if let Some(sp) = node.icon {
                hud.sprite(
                    sp.tex,
                    bdx,
                    bdy,
                    bw * ui_s,
                    bh * ui_s,
                    0.0,
                    0.0,
                    1.0,
                    1.0,
                    [1.0, 1.0, 1.0, 1.0],
                );
            } else {
                // Clean architectural token fallback when TopRoot.gpb is absent.
                let cx = bdx + bw * ui_s * 0.5;
                let cy = bdy + bh * ui_s * 0.5;
                hud.circle(cx + 3.0 * ui_s, cy + 5.0 * ui_s, 20.0 * ui_s, 18, [0.0, 0.0, 0.0, 0.22]);
                hud.circle(cx, cy, 19.0 * ui_s, 18, if is_sel { [0.92, 0.36, 0.18, 1.0] } else { [0.88, 0.88, 0.90, 1.0] });
            }

            // 3b. Authentic `ex.png` amber "..." callout badge — on PS2 the script shows
            //     it selectively on featured/sub-menu highlights (Licence Centre, Used Car
            //     showrooms) rather than cluttering every building simultaneously.
            let show_ex = node.has_ex
                && matches!(
                    node.id.as_str(),
                    "License" | "UsedCarUSA" | "UsedCarEU"
                );
            if show_ex {
                if let Some(ex_sp) = art.map_ex {
                    let ex = (nx + node.ex_rect.x) * ui_s;
                    let ey = (ny + node.ex_rect.y) * ui_s;
                    hud.sprite(
                        ex_sp.tex,
                        ex,
                        ey,
                        node.ex_rect.w * ui_s,
                        node.ex_rect.h * ui_s,
                        0.0,
                        0.0,
                        1.0,
                        1.0,
                        node.ex_color,
                    );
                }
            }

            // 3c. Crisp dark-ink bilingual labels positioned by `.mproject` `label` / `label2`.
            if !node.label_en.is_empty() {
                let lx = (nx + node.label_en_rect.x + node.label_en_rect.w * 0.5) * ui_s;
                let ly = (ny + node.label_en_rect.y) * ui_s;
                let en_sc = (1.55 * node.label_en_scale).clamp(1.05, 1.55) * ui_s;
                hud.text_center_plain_ttf(&node.label_en, lx, ly, en_sc, node.label_en_color);
            }
            if hdr.zh && !node.label_zh.is_empty() {
                let lx = (nx + node.label_zh_rect.x + node.label_zh_rect.w * 0.5) * ui_s;
                let ly = (ny + node.label_zh_rect.y) * ui_s;
                let zh_sc = 1.18 * ui_s;
                hud.text_center_plain_ttf(&node.label_zh, lx, ly, zh_sc, node.label_zh_color);
            }

            // 3d. Clean GT4 amber callout pill for brand-new 10,000 Cr players on Used Car 90's B.
            if hdr.garage_empty && node.id == "UsedCarUSA" {
                let tip = if hdr.zh {
                    "★ 10,000 Cr 先买第一辆车"
                } else {
                    "★ BUY 1ST CAR (10,000 Cr)"
                };
                let sc = 1.05 * ui_s;
                let tw = (hud.text_width_ttf(tip, sc) + 18.0 * ui_s).clamp(130.0 * ui_s, 240.0 * ui_s);
                let th = 22.0 * ui_s;
                let gx = (bdx + bw * ui_s * 0.5 - tw * 0.5).clamp(8.0 * ui_s, fw - tw - 8.0 * ui_s);
                let gy = (bdy - 58.0 * ui_s).max(56.0 * ui_s);
                hud.rect(gx + 2.0 * ui_s, gy + 2.0 * ui_s, tw, th, [0.0, 0.0, 0.0, 0.28]);
                hud.rect(gx, gy, tw, th, [0.93, 0.58, 0.04, 0.96]);
                hud.rect_outline(gx, gy, tw, th, 1.2 * ui_s, [1.0, 0.96, 0.78, 0.95]);
                hud.text_center_plain_ttf(tip, gx + tw * 0.5, gy + 4.0 * ui_s, sc, [0.08, 0.06, 0.04, 1.0]);
            }
        }
    }

    // 4. Real PS2 yellow 3D arrow cursor (`CursorRoot.gpb` `cursor.png`) gliding smoothly!
    let mut screen_cursor = state.cursor;
    screen_cursor.x *= ui_s;
    screen_cursor.y *= ui_s;
    screen_cursor.draw(hud, art, ui_s);

    // 5. Authentic `Template/Common/Header` top ribbon (translucent fading top strip,
    //    car paint chip + name, golden `Cr2.png` coin + credits, two-tone `DateJP` badge).
    draw_template_header(hud, fw, ui_s, art, hdr);

    // 6. Optional transient toast banner (positioned unobtrusively below header).
    if let Some((msg, is_err)) = hdr.toast {
        let sc = 1.15 * ui_s;
        let tw = (hud.text_width(msg, sc) + 28.0 * ui_s).clamp(180.0 * ui_s, fw - 32.0 * ui_s);
        let th = 24.0 * ui_s;
        let tx = (fw - tw) * 0.5;
        let ty = 56.0 * ui_s;
        let bg = if is_err { [0.60, 0.14, 0.14, 0.92] } else { [0.10, 0.36, 0.20, 0.92] };
        hud.rect(tx, ty, tw, th, bg);
        hud.rect_outline(tx, ty, tw, th, 1.0 * ui_s, [1.0, 1.0, 1.0, 0.80]);
        let fit = hud.truncate_text(msg, sc, tw - 14.0 * ui_s);
        hud.text_center(&fit, fw * 0.5, ty + 5.0 * ui_s, sc, [1.0, 1.0, 1.0, 1.0]);
    }

    // 7. Authentic `Template/Common/ToolTip` solid black bottom bar (`y = 440..480` logical).
    let tip_y = view_h_px;
    let tip_h = (fh - tip_y).max(TOOLTIP_H * ui_s);
    hud.rect(0.0, tip_y, fw, tip_h, [0.0, 0.0, 0.0, 1.0]);
    hud.rect(0.0, tip_y, fw, 1.0 * ui_s, [0.24, 0.24, 0.26, 1.0]);
    if let Some(node) = data.nodes.get(sel_idx) {
        let tip_txt = if hdr.zh && !node.tooltip_zh.is_empty() {
            node.tooltip_zh.as_str()
        } else {
            node.tooltip_en.as_str()
        };
        let sc = 1.24 * ui_s;
        let pad_x = 18.0 * ui_s;
        let max_w = (fw - pad_x * 2.0).max(120.0 * ui_s);
        let full_w = hud.text_width_ttf(tip_txt, sc);
        let text_y = tip_y + (tip_h - 15.0 * ui_s) * 0.5;
        if full_w <= max_w || state.tooltip_t < 1.6 {
            let fit = hud.truncate_text(tip_txt, sc, max_w);
            hud.text_plain_ttf(&fit, pad_x, text_y, sc, [0.88, 0.88, 0.90, 1.0]);
        } else {
            // Smooth PS2 marquee scroll after 1.6 s pause.
            let scroll_span = full_w - max_w + 48.0 * ui_s;
            let speed = 38.0 * ui_s;
            let cycle = scroll_span / speed + 2.4;
            let phase = (state.tooltip_t - 1.6).rem_euclid(cycle);
            let off = (phase * speed).min(scroll_span);
            hud.text_plain_ttf(tip_txt, pad_x - off, text_y, sc, [0.88, 0.88, 0.90, 1.0]);
            // Clean black side-edge masks so scrolled glyphs never bleed over padding.
            hud.rect(0.0, tip_y + 1.0 * ui_s, pad_x - 2.0 * ui_s, tip_h - 1.0 * ui_s, [0.0, 0.0, 0.0, 1.0]);
            hud.rect(fw - pad_x + 2.0 * ui_s, tip_y + 1.0 * ui_s, pad_x, tip_h - 1.0 * ui_s, [0.0, 0.0, 0.0, 1.0]);
        }
    }
}

/// Render `Template/Common/Header` (subtle fading top ribbon + car chip + gold `Cr.` + `DateJP`).
pub fn draw_template_header(
    hud: &mut Hud2D,
    fw: f32,
    ui_s: f32,
    art: &UiArt,
    hdr: &WorldMapHeader<'_>,
) {
    let hdr_h = 54.0 * ui_s;
    if let Some(bg) = art.header_bg {
        hud.sprite(bg.tex, 0.0, 0.0, fw, hdr_h, 0.0, 0.0, 1.0, 1.0, [0.0, 0.0, 0.0, 0.72]);
    } else {
        hud.rect_vgrad(0.0, 0.0, fw, hdr_h, [0.0, 0.0, 0.0, 0.58], [0.0, 0.0, 0.0, 0.0]);
    }

    // Right-anchored layout following `Template/Common/Header` (`DateJP` -> `Money` -> `Car`).
    let right_margin = 20.0 * ui_s;

    // 1. Date badge (`DateJP`: amber-gold month box + light-silver day box, 76×22).
    let date_w = 76.0 * ui_s;
    let date_h = 22.0 * ui_s;
    let date_x = fw - right_margin - date_w;
    let date_y = 16.0 * ui_s;
    let (month, dom) = career_calendar_date(hdr.day);
    let half_w = 37.0 * ui_s;
    // Soft drop shadow behind date plate.
    hud.rect(date_x + 1.5 * ui_s, date_y + 1.5 * ui_s, date_w, date_h, [0.0, 0.0, 0.0, 0.48]);
    // Left amber-gold month half (authentic GT4 warm ochre-gold).
    hud.rect(date_x, date_y, half_w, date_h - 1.0 * ui_s, [0.86, 0.66, 0.16, 1.0]);
    // Right light-silver day half.
    hud.rect(date_x + half_w, date_y, date_w - half_w, date_h - 1.0 * ui_s, [0.74, 0.75, 0.77, 1.0]);
    let (m_str, d_str) = if hdr.zh {
        (format!("{month}月"), format!("{dom}日"))
    } else {
        const MON_EN: [&str; 12] = ["JAN", "FEB", "MAR", "APR", "MAY", "JUN", "JUL", "AUG", "SEP", "OCT", "NOV", "DEC"];
        (MON_EN[(month.saturating_sub(1) as usize) % 12].to_string(), format!("{dom}"))
    };
    hud.text_center_plain_ttf(&m_str, date_x + half_w * 0.5, date_y + 4.0 * ui_s, 1.06 * ui_s, [0.08, 0.08, 0.10, 1.0]);
    hud.text_center_plain_ttf(&d_str, date_x + half_w + (date_w - half_w) * 0.5, date_y + 4.0 * ui_s, 1.06 * ui_s, [0.08, 0.08, 0.10, 1.0]);

    // 2. Credits (`Money`: golden `Cr2.png` 22×22 + crisp white credits counter).
    let cr_txt = format_credits(hdr.credits);
    let cr_sc = 1.48 * ui_s;
    let cr_right = date_x - 12.0 * ui_s;
    let cr_w = hud.text_width(&cr_txt, cr_sc);
    hud.text_right(&cr_txt, cr_right, 18.0 * ui_s, cr_sc, [0.94, 0.94, 0.96, 1.0]);
    let coin_sz = 22.0 * ui_s;
    let coin_x = cr_right - cr_w - coin_sz - 5.0 * ui_s;
    let coin_y = 16.0 * ui_s;
    if let Some(coin) = art.cr_coin {
        hud.sprite(coin.tex, coin_x, coin_y, coin_sz, coin_sz, 0.0, 0.0, 1.0, 1.0, [1.0, 0.78, 0.04, 1.0]);
    } else {
        hud.circle(coin_x + coin_sz * 0.5, coin_y + coin_sz * 0.5, coin_sz * 0.45, 16, [0.95, 0.72, 0.10, 1.0]);
        hud.text_center_plain_ttf("Cr", coin_x + coin_sz * 0.5, coin_y + 4.5 * ui_s, 0.95 * ui_s, [0.10, 0.08, 0.04, 1.0]);
    }

    // 3. Active vehicle paint chip (`ColorChipFace` 10×20) + short car name.
    let car_right = coin_x - 14.0 * ui_s;
    let max_car_w = (car_right - 44.0 * ui_s).clamp(40.0 * ui_s, 190.0 * ui_s);
    let car_txt = if hdr.has_active_car {
        hud.truncate_text(hdr.active_car_label, 1.20 * ui_s, max_car_w)
    } else {
        "--".to_string()
    };
    let car_tw = hud.text_width(&car_txt, 1.20 * ui_s);
    hud.text_right(&car_txt, car_right, 20.0 * ui_s, 1.20 * ui_s, [0.88, 0.89, 0.92, 0.96]);
    let chip_w = 10.0 * ui_s;
    let chip_h = 20.0 * ui_s;
    let chip_x = car_right - car_tw - chip_w - 6.0 * ui_s;
    let chip_y = 17.0 * ui_s;
    hud.rect(chip_x + 1.0 * ui_s, chip_y + 1.0 * ui_s, chip_w, chip_h, [0.0, 0.0, 0.0, 0.60]);
    let chip_col = if hdr.has_active_car {
        [hdr.active_car_rgb[0], hdr.active_car_rgb[1], hdr.active_car_rgb[2], 1.0]
    } else {
        [0.14, 0.15, 0.17, 0.90]
    };
    if let Some(chip_sp) = art.chip_metallic {
        hud.sprite(chip_sp.tex, chip_x, chip_y, chip_w, chip_h, 0.0, 0.0, 1.0, 1.0, chip_col);
    } else {
        hud.rect(chip_x, chip_y, chip_w, chip_h, chip_col);
    }
}

fn draw_fallback_map_roads(hud: &mut Hud2D, sx: f32, sy: f32, ui_s: f32) {
    // Clean light-grey highway lines matching the authentic map geometry when TopRoot.gpb is absent.
    let road_c = [0.92, 0.92, 0.93, 0.85];
    let pt = |x: f32, y: f32| ((x - sx) * ui_s, (y - sy) * ui_s);
    let (x0, y0) = pt(80.0, 620.0);
    let (x1, y1) = pt(1360.0, 460.0);
    hud.line(x0, y0, x1, y1, 8.0 * ui_s, road_c);
    let (x2, y2) = pt(640.0, 120.0);
    let (x3, y3) = pt(720.0, 980.0);
    hud.line(x2, y2, x3, y3, 6.0 * ui_s, road_c);
}

fn map_node_action(id: &str) -> MapNodeAction {
    let sub = |page, tab, country_hint| MapNodeAction::SubPage {
        page,
        tab,
        country_hint,
    };
    match id {
        "Home" => sub(GtSubPage::Garage, None, None),
        "License" => sub(GtSubPage::Licenses, Some(0), None),
        "Mission" => sub(GtSubPage::Licenses, Some(1), None),
        "BeginnerHall" => sub(GtSubPage::EventHall, Some(EventHallKind::Beginner as usize), None),
        "ProfessionalHall" => sub(GtSubPage::EventHall, Some(EventHallKind::Professional as usize), None),
        "ExtremeHall" => sub(GtSubPage::EventHall, Some(EventHallKind::Extreme as usize), None),
        "RaceJapanese" | "RaceAmerican" | "RaceEuropean" => {
            sub(GtSubPage::EventHall, Some(EventHallKind::Regional as usize), None)
        }
        "Rally" => sub(GtSubPage::EventHall, Some(EventHallKind::Rally as usize), None),
        "Endurance" => sub(GtSubPage::EventHall, Some(EventHallKind::Endurance as usize), None),
        "PowerAndSpeed" => sub(GtSubPage::EventHall, Some(EventHallKind::OneMake as usize), None),
        "UsedCarAsia" => sub(GtSubPage::UsedCars, Some(0), None),
        "UsedCarUSA" => sub(GtSubPage::UsedCars, Some(1), None),
        "UsedCarEU" => sub(GtSubPage::UsedCars, Some(2), None),
        "DealerJapan" => sub(GtSubPage::Dealership, None, Some(1)),
        "DealerUSA" => sub(GtSubPage::Dealership, None, Some(2)),
        "DealerGerman" => sub(GtSubPage::Dealership, None, Some(3)),
        "DealerUK" => sub(GtSubPage::Dealership, None, Some(4)),
        "DealerItaly" => sub(GtSubPage::Dealership, None, Some(5)),
        "DealerFrance" => sub(GtSubPage::Dealership, None, Some(6)),
        "DealerKorea" => sub(GtSubPage::Dealership, None, Some(7)),
        "DealerSweden" => sub(GtSubPage::Dealership, None, Some(8)),
        "DealerAustralia" => sub(GtSubPage::Dealership, None, Some(9)),
        "DealerSpain" => sub(GtSubPage::Dealership, None, Some(10)),
        "DealerNetherlands" => sub(GtSubPage::Dealership, None, Some(11)),
        "DealerBelgium" => sub(GtSubPage::Dealership, None, Some(12)),
        "TunerCar" => sub(GtSubPage::Tuning, None, None),
        "GTAuto" => sub(GtSubPage::GtAuto, None, None),
        "PhotoTravel" => sub(GtSubPage::Setup, None, None),
        "ReplayTheater" => sub(GtSubPage::ReplayTheater, None, None),
        "MusicTheater" => sub(GtSubPage::Controls, None, None),
        "RealCircuit" => sub(GtSubPage::TrackDay, Some(1), None),
        "RoadTrack" => sub(GtSubPage::TrackDay, Some(0), None),
        "CityCourse" => sub(GtSubPage::TrackDay, Some(2), None),
        "DirtAndSnow" => sub(GtSubPage::TrackDay, Some(3), None),
        "DrivingPark" => sub(GtSubPage::TrackDay, Some(4), None),
        "Arcade" => MapNodeAction::Showroom,
        _ => sub(GtSubPage::Garage, None, None),
    }
}

fn default_en_label(id: &str) -> &'static str {
    match id {
        "Home" => "My Home",
        "License" => "Licence Centre",
        "Mission" => "Mission Hall",
        "BeginnerHall" => "Beginner Hall",
        "ProfessionalHall" => "Professional Hall",
        "ExtremeHall" => "Extreme Hall",
        "RaceJapanese" => "Japanese Races",
        "RaceAmerican" => "American Hall",
        "RaceEuropean" => "European Races",
        "Rally" => "Special Condition Hall",
        "Endurance" => "Endurance Hall",
        "PowerAndSpeed" => "Power & Speed",
        "UsedCarUSA" => "Used Car 90's B",
        "UsedCarEU" => "Used Car 90's A",
        "UsedCarAsia" => "Old Timer",
        "TunerCar" => "Tuning Car Companies",
        "GTAuto" => "GT Auto",
        "PhotoTravel" => "Photo Travel",
        "ReplayTheater" => "Replay Theatre",
        "MusicTheater" => "Music Theater",
        "RealCircuit" => "Real Circuit",
        "RoadTrack" => "Original Course",
        "CityCourse" => "City Course",
        "DirtAndSnow" => "Dirt & Snow",
        "DrivingPark" => "Driving Park",
        _ => "",
    }
}

fn default_zh_tooltip(id: &str, label_zh: &str) -> &'static str {
    let _ = label_zh;
    match id {
        "Home" => "■我的家：管理車庫車輛、換車與檢視生涯進度。",
        "License" => "■執照中心：挑戰各級駕照測驗，解鎖高階賽事。",
        "UsedCarUSA" | "UsedCarEU" | "UsedCarAsia" => "■中古車行：每週更新的實惠二手車庫存。",
        "TunerCar" => "■改裝廠：購買渦輪、排氣與輕量化零件強化戰車。",
        "GTAuto" => "■GT保養廠：洗車、更換機油、車身剛性強化與尾翼。",
        _ => "■世界地圖：使用方向鍵選擇設施，按 A / 回車 進入。",
    }
}

fn default_en_tooltip(id: &str, label_en: &str) -> String {
    let desc = match id {
        "Home" => "Manage your garage, switch active cars, and review career progress.",
        "License" => "Earn domestic and international licences required for advanced events.",
        "Mission" => "Take on curated driving challenges and one-lap battles.",
        "BeginnerHall" => "Accessible short-lap cups ideal for starting your racing career.",
        "ProfessionalHall" => "Mid-tier championships for tuned NA, turbo, and GT machinery.",
        "ExtremeHall" => "High-speed championships for experienced drivers and race cars.",
        "Endurance" => "Long-distance races featuring tire wear, fuel strategy, and pit stops.",
        "Rally" => "Special tarmac, dirt, and snow head-to-head events.",
        "UsedCarUSA" | "UsedCarEU" | "UsedCarAsia" => {
            "Weekly rotating used car showroom — ideal for your 10,000 Cr starter car."
        }
        "TunerCar" => "Upgrade engine, turbo, weight reduction, brakes, suspension, and NOS.",
        "GTAuto" => "Car wash, oil change, chassis refresh, and aero upgrades.",
        "PhotoTravel" => "Fine-tune suspension, gearing, aero, and LSD setup.",
        "ReplayTheater" | "MusicTheater" => "Configure controls, bindings, and audio options.",
        "RealCircuit" | "RoadTrack" | "CityCourse" | "DirtAndSnow" | "DrivingPark" => {
            "Jump to free practice and arcade showroom on circuit tracks."
        }
        _ => "Explore manufacturers, purchase new cars, and customize your ride.",
    };
    format!("■ {label_en}: {desc}")
}

fn build_fallback_nodes() -> Vec<WorldMapNode> {
    let defs: &[(&str, f32, f32, &str, &str)] = &[
        ("Home", 594.0, 548.0, "My Home", "我的家"),
        ("License", 496.0, 665.0, "Licence Centre", "執照中心"),
        ("BeginnerHall", 712.0, 696.0, "Beginner Hall", "入門競賽"),
        ("ExtremeHall", 880.0, 272.0, "Extreme Hall", "上級競賽"),
        ("DealerJapan", 840.0, 603.0, "Japanese Cars", "日本"),
        ("UsedCarUSA", 1056.0, 603.0, "Used Car 90's B", "中古車 90年代後半"),
        ("TunerCar", 832.0, 948.0, "Tuning Car Companies", "改裝廠"),
        ("GTAuto", 309.0, 582.0, "GT Auto", "汽車維修保養"),
        ("ReplayTheater", 904.0, 816.0, "Replay Theatre", "重播劇院"),
    ];
    defs.iter()
        .map(|&(id, x, y, en, zh)| WorldMapNode {
            id: id.to_string(),
            rect: MRect { x, y, w: 88.0, h: 72.0 },
            bg_rect: MRect { x: 0.0, y: 0.0, w: 88.0, h: 72.0 },
            icon: None,
            label_en: en.to_string(),
            label_en_rect: MRect { x: -20.0, y: 72.0, w: 128.0, h: 24.0 },
            label_en_color: [0.20, 0.20, 0.22, 1.0],
            label_en_scale: 0.80,
            label_zh: zh.to_string(),
            label_zh_rect: MRect { x: -20.0, y: 92.0, w: 128.0, h: 24.0 },
            label_zh_color: [0.05, 0.05, 0.07, 1.0],
            has_ex: false,
            ex_rect: MRect::default(),
            ex_color: [0.90, 0.53, 0.0, 1.0],
            tooltip_en: default_en_tooltip(id, en),
            tooltip_zh: default_zh_tooltip(id, zh).to_string(),
            action: map_node_action(id),
        })
        .collect()
}
