//! Interactive GT Mode controller, filters, rebindable keyboard controls,
//! and view-model builders wired into `gtmode_ui`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use opengt4_formats::specdb::{
    CarSpecRecord, EventHallKind, LicenseTestRecord, MissionRecord, RaceEventRecord, SpecDatabase,
};
use opengt4_gfx::sdl::*;
use opengt4_sim::career::{
    classify_course_category, dealership_price_cr, format_credits, license_archetype_for,
    license_test_parameters_for, license_loaner_car, resolve_part_offer, tire_price_cr,
    used_car_lot, CareerState, CourseCategory, LicenseArchetype, PartSlot, UsedCarOffer,
    CHASSIS_PRICE_CR, OIL_PRICE_CR, REPAINT_PRICE_CR, WASH_PRICE_CR, WING_PRICE_CR,
};
use opengt4_sim::physics::{CarSpecs, TireCompound, TuningSetup};
use opengt4_sim::race::{format_lap_time, AiDifficulty, RaceMode};
use opengt4_sim::replay::{list_saved_replays, ReplaySummary};

use crate::gtmode_ui::{GtListItem, GtModeFrame, GtSubPage, GtTabBar};
use crate::world_map::MapNodeAction;

pub const SC_PAGEUP: usize = 75;
pub const SC_PAGEDOWN: usize = 78;
const SC_RSHIFT: usize = 229;
const SC_LCTRL: usize = 224;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CarFilter {
    #[default]
    All,
    Ff,
    Fr,
    Awd,
    Mr,
    Rr,
    Owned,
}

impl CarFilter {
    pub fn next(self) -> Self {
        match self {
            Self::All => Self::Ff,
            Self::Ff => Self::Fr,
            Self::Fr => Self::Awd,
            Self::Awd => Self::Mr,
            Self::Mr => Self::Rr,
            Self::Rr => Self::Owned,
            Self::Owned => Self::All,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "ALL",
            Self::Ff => "FF",
            Self::Fr => "FR",
            Self::Awd => "AWD",
            Self::Mr => "MR",
            Self::Rr => "RR",
            Self::Owned => "OWNED",
        }
    }

    pub fn matches(self, car_id: &str, db: Option<&SpecDatabase>, career: Option<&CareerState>) -> bool {
        match self {
            Self::All => true,
            Self::Owned => career.is_some_and(|c| c.garage.iter().any(|g| g.car_id == car_id)),
            other => {
                let want = match other {
                    Self::Fr => 0,
                    Self::Ff => 1,
                    Self::Awd => 2,
                    Self::Mr => 3,
                    Self::Rr => 4,
                    _ => 255,
                };
                db.and_then(|d| d.car(car_id))
                    .is_some_and(|r| r.drivetrain_code == want)
            }
        }
    }
}

pub const BIND_COUNT: usize = 8;
pub const BIND_KEYS: [&str; BIND_COUNT] = [
    "throttle",
    "brake",
    "left",
    "right",
    "handbrake",
    "shift_up",
    "shift_down",
    "nos",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyBindings {
    pub codes: [usize; BIND_COUNT],
}

impl Default for KeyBindings {
    fn default() -> Self {
        Self {
            codes: [
                SCANCODE_W,
                SCANCODE_S,
                SCANCODE_A,
                SCANCODE_D,
                SCANCODE_SPACE,
                SCANCODE_E,
                SCANCODE_Q,
                SCANCODE_LSHIFT,
            ],
        }
    }
}

impl KeyBindings {
    pub fn from_map(map: &BTreeMap<String, String>) -> Self {
        let mut kb = Self::default();
        for (i, &k) in BIND_KEYS.iter().enumerate() {
            if let Some(name) = map.get(k) {
                if let Some(sc) = parse_scancode_name(name) {
                    kb.codes[i] = sc;
                }
            }
        }
        kb
    }

    pub fn to_map(&self) -> BTreeMap<String, String> {
        let def = Self::default();
        let mut out = BTreeMap::new();
        for (i, &k) in BIND_KEYS.iter().enumerate() {
            if self.codes[i] != def.codes[i] {
                out.insert(k.to_string(), scancode_name(self.codes[i]).to_string());
            }
        }
        out
    }

    pub fn label(idx: usize, zh: bool) -> &'static str {
        match (idx, zh) {
            (0, false) => "THROTTLE",
            (0, true) => "油门",
            (1, false) => "BRAKE / REV",
            (1, true) => "刹车 / 倒车",
            (2, false) => "STEER LEFT",
            (2, true) => "左转",
            (3, false) => "STEER RIGHT",
            (3, true) => "右转",
            (4, false) => "HANDBRAKE",
            (4, true) => "手刹 / 漂移",
            (5, false) => "SHIFT UP",
            (5, true) => "升挡",
            (6, false) => "SHIFT DOWN",
            (6, true) => "降挡",
            (_, false) => "NITROUS (NOS)",
            (_, true) => "氮气加速",
        }
    }
}

pub fn scancode_name(sc: usize) -> &'static str {
    match sc {
        SCANCODE_A => "A",
        SCANCODE_B => "B",
        SCANCODE_C => "C",
        SCANCODE_D => "D",
        SCANCODE_E => "E",
        SCANCODE_F => "F",
        SCANCODE_G => "G",
        SCANCODE_H => "H",
        SCANCODE_I => "I",
        SCANCODE_J => "J",
        SCANCODE_K => "K",
        SCANCODE_L => "L",
        SCANCODE_M => "M",
        SCANCODE_N => "N",
        SCANCODE_O => "O",
        SCANCODE_P => "P",
        SCANCODE_Q => "Q",
        SCANCODE_R => "R",
        SCANCODE_S => "S",
        SCANCODE_T => "T",
        SCANCODE_U => "U",
        SCANCODE_V => "V",
        SCANCODE_W => "W",
        SCANCODE_X => "X",
        SCANCODE_Y => "Y",
        SCANCODE_Z => "Z",
        SCANCODE_SPACE => "SPACE",
        SCANCODE_LSHIFT => "LSHIFT",
        SC_RSHIFT => "RSHIFT",
        SC_LCTRL => "LCTRL",
        SCANCODE_UP => "UP",
        SCANCODE_DOWN => "DOWN",
        SCANCODE_LEFT => "LEFT",
        SCANCODE_RIGHT => "RIGHT",
        SCANCODE_TAB => "TAB",
        _ => "KEY",
    }
}

pub fn parse_scancode_name(name: &str) -> Option<usize> {
    Some(match name.to_ascii_uppercase().as_str() {
        "A" => SCANCODE_A,
        "B" => SCANCODE_B,
        "C" => SCANCODE_C,
        "D" => SCANCODE_D,
        "E" => SCANCODE_E,
        "F" => SCANCODE_F,
        "G" => SCANCODE_G,
        "H" => SCANCODE_H,
        "I" => SCANCODE_I,
        "J" => SCANCODE_J,
        "K" => SCANCODE_K,
        "L" => SCANCODE_L,
        "M" => SCANCODE_M,
        "N" => SCANCODE_N,
        "O" => SCANCODE_O,
        "P" => SCANCODE_P,
        "Q" => SCANCODE_Q,
        "R" => SCANCODE_R,
        "S" => SCANCODE_S,
        "T" => SCANCODE_T,
        "U" => SCANCODE_U,
        "V" => SCANCODE_V,
        "W" => SCANCODE_W,
        "X" => SCANCODE_X,
        "Y" => SCANCODE_Y,
        "Z" => SCANCODE_Z,
        "SPACE" => SCANCODE_SPACE,
        "LSHIFT" => SCANCODE_LSHIFT,
        "RSHIFT" => SC_RSHIFT,
        "LCTRL" => SC_LCTRL,
        "UP" => SCANCODE_UP,
        "DOWN" => SCANCODE_DOWN,
        "LEFT" => SCANCODE_LEFT,
        "RIGHT" => SCANCODE_RIGHT,
        "TAB" => SCANCODE_TAB,
        _ => return None,
    })
}

#[derive(Debug, Clone)]
pub enum CareerRaceKind {
    Event { event: RaceEventRecord, bspec: bool },
    License { test: LicenseTestRecord },
    Mission { mission: MissionRecord },
    TrackDay,
}

#[derive(Debug, Clone)]
pub struct GtLaunchRequest {
    pub car_id: String,
    pub paint_idx: usize,
    pub course_id: String,
    pub laps: u32,
    pub mode: RaceMode,
    pub difficulty: AiDifficulty,
    pub bspec: bool,
    pub tuning: TuningSetup,
    pub kind: CareerRaceKind,
}

#[derive(Debug, Clone, Default)]
pub struct GtInput {
    pub up: bool,
    pub down: bool,
    pub left: bool,
    pub right: bool,
    pub tab_prev: bool,
    pub tab_next: bool,
    pub confirm: bool,
    pub back: bool,
    pub aux_x: bool,
    pub aux_y: bool,
    pub fast: bool,
    pub raw_key: Option<usize>,
}

pub enum GtAction {
    None,
    ExitToShowroom,
    PreviewCar(String, usize),
    Launch(GtLaunchRequest),
    PlayReplay(PathBuf),
}

pub struct GtModeController {
    pub page: GtSubPage,
    pub sel: usize,
    pub home_sel: usize,
    pub tab: usize,
    pub event_bspec: bool,
    pub event_exact_only: bool,
    pub listening_bind: Option<usize>,
    pub toast: Option<(String, bool, f32)>,
    used_week: u32,
    used_lot_tab: usize,
    used_cache: Vec<UsedCarOffer>,
    makers: Vec<String>,
    pub replays_cache: Vec<ReplaySummary>,
    pub cursor_row_smooth: f32,
}

impl GtModeController {
    pub fn new(cars: &[String], db: Option<&SpecDatabase>, career: &CareerState) -> Self {
        let mut maker_set = BTreeSet::new();
        for cid in cars {
            if let Some(r) = db.and_then(|d| d.car(cid)) {
                if !r.maker_name.is_empty() {
                    maker_set.insert(r.maker_name.clone());
                }
            }
        }
        let mut makers = vec!["ALL".to_string()];
        makers.extend(maker_set);
        let used_week = career.day / 7;
        let used_cache = used_car_lot(career.day, db, cars);
        let home_sel = if career.garage.is_empty() { 2 } else { 0 };
        let mut ctrl = Self {
            page: GtSubPage::Home,
            sel: home_sel,
            home_sel,
            tab: 0,
            event_bspec: false,
            event_exact_only: false,
            listening_bind: None,
            toast: None,
            used_week,
            used_lot_tab: 0,
            used_cache,
            makers,
            replays_cache: Vec::new(),
            cursor_row_smooth: 0.0,
        };
        if career.garage.is_empty() {
            ctrl.set_toast("Buy your first car at Used Cars (10,000 Cr)!", false);
        }
        ctrl
    }

    pub fn set_toast(&mut self, msg: impl Into<String>, is_err: bool) {
        self.toast = Some((msg.into(), is_err, 4.2));
    }

    pub fn tick_toast(&mut self, dt: f32) {
        if let Some((_, _, ref mut t)) = self.toast {
            *t -= dt;
            if *t <= 0.0 {
                self.toast = None;
            }
        }
        let target = self.sel as f32;
        if (self.cursor_row_smooth - target).abs() > 14.0 {
            self.cursor_row_smooth = target;
        } else {
            let a = (1.0 - (-dt * 22.0).exp()).clamp(0.0, 1.0);
            self.cursor_row_smooth += (target - self.cursor_row_smooth) * a;
        }
    }

    pub fn refresh_used(&mut self, day: u32, db: Option<&SpecDatabase>, cars: &[String]) {
        let w = day / 7;
        let lot = if self.page == GtSubPage::UsedCars { self.tab % 3 } else { self.used_lot_tab };
        if w != self.used_week || lot != self.used_lot_tab || self.used_cache.is_empty() {
            self.used_week = w;
            self.used_lot_tab = lot;
            self.used_cache = used_car_lot(day.saturating_add((lot as u32) * 49), db, cars);
        }
    }

    fn trackday_courses(&self, courses: &[String]) -> Vec<String> {
        let cat = match self.tab % 6 {
            1 => CourseCategory::Real,
            2 => CourseCategory::City,
            3 => CourseCategory::DirtSnow,
            4 => CourseCategory::Wet,
            5 => CourseCategory::Special,
            _ => CourseCategory::All,
        };
        let mut list: Vec<String> = courses.iter().filter(|c| cat.matches(c)).cloned().collect();
        // List forward circuits ahead of `r_*` reverse layouts so iconic tracks come first.
        list.sort_by(|a, b| a.starts_with("r_").cmp(&b.starts_with("r_")).then_with(|| a.cmp(b)));
        list
    }

    pub fn refresh_replays(&mut self, dir: Option<&Path>) {
        self.replays_cache = dir.map(list_saved_replays).unwrap_or_default();
        if !self.replays_cache.is_empty() {
            self.sel = self.sel.min(self.replays_cache.len() - 1);
        } else {
            self.sel = 0;
        }
    }

    /// Execute the action bound to a real `.mproject` GT World Map facility building.
    pub fn enter_map_action(
        &mut self,
        action: &MapNodeAction,
        career: &CareerState,
        cars: &[String],
        db: Option<&SpecDatabase>,
    ) -> GtAction {
        self.refresh_used(career.day, db, cars);
        match action {
            MapNodeAction::Showroom => GtAction::ExitToShowroom,
            MapNodeAction::SubPage {
                page,
                tab,
                country_hint,
            } => {
                self.page = *page;
                self.tab = tab.unwrap_or(0);
                self.sel = 0;
                self.cursor_row_smooth = 0.0;
                match page {
                    GtSubPage::Garage => {
                        self.sel = career.active_car.min(career.garage.len().saturating_sub(1));
                        self.cursor_row_smooth = self.sel as f32;
                        if let Some(g) = career.garage.get(self.sel) {
                            return GtAction::PreviewCar(g.car_id.clone(), g.paint_idx as usize);
                        }
                    }
                    GtSubPage::Dealership => {
                        if let Some(cc) = *country_hint {
                            if let Some(idx) = self.makers.iter().enumerate().skip(1).find_map(|(i, mk)| {
                                cars.iter()
                                    .any(|cid| {
                                        db.and_then(|d| d.car(cid))
                                            .is_some_and(|r| r.maker_name == *mk && r.country_code == cc)
                                    })
                                    .then_some(i)
                            }) {
                                self.tab = idx;
                            }
                        }
                        if let Some(cid) = self.dealer_list(cars, db).first() {
                            return GtAction::PreviewCar((*cid).clone(), 0);
                        }
                    }
                    GtSubPage::UsedCars => {
                        self.used_lot_tab = self.tab % 3;
                        self.used_cache = used_car_lot(career.day.saturating_add((self.used_lot_tab as u32) * 49), db, cars);
                        if let Some(o) = self.used_cache.first() {
                            return GtAction::PreviewCar(o.car_id.clone(), o.paint_idx as usize);
                        }
                    }
                    _ => {}
                }
                GtAction::None
            }
        }
    }

    fn dealer_list<'a>(&self, cars: &'a [String], db: Option<&SpecDatabase>) -> Vec<&'a String> {
        let want_maker = self.makers.get(self.tab).map(String::as_str).unwrap_or("ALL");
        let mut out: Vec<&String> = cars
            .iter()
            .filter(|cid| {
                want_maker == "ALL"
                    || db
                        .and_then(|d| d.car(cid))
                        .is_some_and(|r| r.maker_name == want_maker)
            })
            .collect();
        out.sort_by_key(|cid| dealership_price_cr(db.and_then(|d| d.car(cid))));
        out
    }

    fn event_list<'a>(
        &self,
        db: Option<&'a SpecDatabase>,
        courses: &[String],
    ) -> Vec<&'a RaceEventRecord> {
        let Some(db) = db else { return Vec::new() };
        let hall = EventHallKind::ALL[self.tab.min(EventHallKind::ALL.len() - 1)];
        let cset: BTreeSet<&str> = courses.iter().map(String::as_str).collect();
        let mut exact = Vec::new();
        let mut all = Vec::new();
        for ev in &db.events {
            if ev.hall != hall {
                continue;
            }
            all.push(ev);
            let base = ev.course_code.strip_prefix("r_").unwrap_or(&ev.course_code);
            if cset.contains(ev.course_code.as_str()) || cset.contains(base) {
                exact.push(ev);
            }
        }
        if self.event_exact_only && !exact.is_empty() {
            exact
        } else if !exact.is_empty() && courses.len() >= 30 {
            exact
        } else if !exact.is_empty() {
            // Put native-course events first so players on lite packs immediately see real tracks.
            let mut merged = exact;
            for ev in all {
                let base = ev.course_code.strip_prefix("r_").unwrap_or(&ev.course_code);
                if !cset.contains(ev.course_code.as_str()) && !cset.contains(base) {
                    merged.push(ev);
                }
            }
            merged
        } else {
            all
        }
    }

    fn tuning_offers(&self, rec: Option<&CarSpecRecord>, db: Option<&SpecDatabase>) -> Vec<(PartSlot, u8)> {
        let db_parts = rec.and_then(|r| db.and_then(|d| d.part_catalogs.get(&r.label).map(Vec::as_slice)));
        let mut out = Vec::new();
        for slot in PartSlot::ALL {
            for st in 1..=slot.max_stage() {
                // Keep stages present in SpecDB or all fallback stages when SpecDB is absent.
                let keep = match db_parts {
                    Some(list) if !list.is_empty() => {
                        let any_for_slot = list.iter().any(|p| p.slot == slot as u8);
                        if any_for_slot {
                            list.iter().any(|p| p.slot == slot as u8 && p.stage == st)
                        } else {
                            st <= 2 && matches!(slot, PartSlot::Muffler | PartSlot::Computer | PartSlot::Lightweight | PartSlot::Brake | PartSlot::Suspension | PartSlot::Nos)
                        }
                    }
                    _ => st <= 3,
                };
                if keep {
                    out.push((slot, st));
                }
            }
        }
        out
    }

    pub fn highlighted_course(&self, db: Option<&SpecDatabase>, courses: &[String]) -> Option<String> {
        match self.page {
            GtSubPage::EventHall => {
                let evs = self.event_list(db, courses);
                let ev = evs.get(self.sel.min(evs.len().saturating_sub(1)))?;
                Some(resolve_playable_course(&ev.course_code, courses).0)
            }
            GtSubPage::Licenses => {
                let db = db?;
                let tab_idx = self.tab % 7;
                if tab_idx < 6 {
                    let list: Vec<&LicenseTestRecord> =
                        db.licenses.iter().filter(|l| l.tier == tab_idx as u8).collect();
                    let l = list.get(self.sel.min(list.len().saturating_sub(1)))?;
                    Some(resolve_playable_course(&l.course_code, courses).0)
                } else {
                    let m = db.missions.get(self.sel.min(db.missions.len().saturating_sub(1)))?;
                    courses.get((m.number as usize).saturating_sub(1) % courses.len().max(1)).cloned()
                }
            }
            GtSubPage::TrackDay => {
                let list = self.trackday_courses(courses);
                list.get(self.sel).cloned()
            }
            _ => None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn handle_input(
        &mut self,
        inp: &GtInput,
        career: &mut CareerState,
        keybinds: &mut KeyBindings,
        cars: &[String],
        courses: &[String],
        db: Option<&SpecDatabase>,
        zh: bool,
        dirty_save: &mut bool,
    ) -> GtAction {
        self.refresh_used(career.day, db, cars);

        // Capture a single key press when rebinding a control.
        if let Some(slot) = self.listening_bind {
            if inp.back {
                self.listening_bind = None;
                return GtAction::None;
            }
            if let Some(sc) = inp.raw_key {
                if scancode_name(sc) != "KEY" {
                    keybinds.codes[slot] = sc;
                    self.listening_bind = None;
                    *dirty_save = true;
                    self.set_toast(
                        format!("{}: {}", KeyBindings::label(slot, zh), scancode_name(sc)),
                        false,
                    );
                }
            }
            return GtAction::None;
        }

        if self.page == GtSubPage::Home {
            let n = 10usize; // 9 pages + Exit
            if inp.up {
                self.sel = (self.sel + n - 2) % n;
            } else if inp.down {
                self.sel = (self.sel + 2) % n;
            } else if inp.left {
                self.sel = if self.sel % 2 == 1 { self.sel - 1 } else { (self.sel + 1).min(n - 1) };
            } else if inp.right {
                self.sel = if self.sel % 2 == 0 { (self.sel + 1).min(n - 1) } else { self.sel - 1 };
            } else if inp.back {
                return GtAction::ExitToShowroom;
            } else if inp.confirm {
                self.home_sel = self.sel;
                self.tab = 0;
                self.sel = 0;
                match self.home_sel {
                    0 => {
                        self.page = GtSubPage::Garage;
                        self.sel = career.active_car.min(career.garage.len().saturating_sub(1));
                    }
                    1 => {
                        self.page = GtSubPage::Dealership;
                        if let Some(cid) = self.dealer_list(cars, db).first() {
                            return GtAction::PreviewCar((*cid).clone(), 0);
                        }
                    }
                    2 => {
                        self.page = GtSubPage::UsedCars;
                        if let Some(o) = self.used_cache.first() {
                            return GtAction::PreviewCar(o.car_id.clone(), o.paint_idx as usize);
                        }
                    }
                    3 => self.page = GtSubPage::GtAuto,
                    4 => self.page = GtSubPage::Tuning,
                    5 => self.page = GtSubPage::Setup,
                    6 => self.page = GtSubPage::EventHall,
                    7 => self.page = GtSubPage::Licenses,
                    8 => self.page = GtSubPage::Controls,
                    _ => return GtAction::ExitToShowroom,
                }
            }
            return GtAction::None;
        }

        if inp.back {
            self.page = GtSubPage::Home;
            self.sel = self.home_sel;
            self.tab = 0;
            if let Some(c) = career.active() {
                return GtAction::PreviewCar(c.car_id.clone(), c.paint_idx as usize);
            }
            return GtAction::None;
        }

        let step = if inp.fast { 8usize } else { 1usize };
        let tab_delta: isize = if inp.tab_next { 1 } else if inp.tab_prev { -1 } else { 0 };
        match self.page {
            GtSubPage::Garage => {
                let n = career.garage.len();
                let prev = self.sel;
                nav_list(&mut self.sel, n, inp.up, inp.down, step);
                if n > 0 && self.sel != prev {
                    let g = &career.garage[self.sel];
                    return GtAction::PreviewCar(g.car_id.clone(), g.paint_idx as usize);
                }
                if n > 0 {
                    if inp.confirm {
                        career.active_car = self.sel;
                        *dirty_save = true;
                        let g = &career.garage[self.sel];
                        self.set_toast(if zh { "已切换当前驾驶车辆" } else { "ACTIVE CAR UPDATED" }, false);
                        return GtAction::PreviewCar(g.car_id.clone(), g.paint_idx as usize);
                    } else if inp.aux_x {
                        let cid = career.garage[self.sel].car_id.clone();
                        let base = dealership_price_cr(db.and_then(|d| d.car(&cid)));
                        match career.sell_car(self.sel, base) {
                            Ok(ref_cr) => {
                                self.sel = career.active_car.min(career.garage.len().saturating_sub(1));
                                *dirty_save = true;
                                self.set_toast(format!("SOLD +{} CR", format_credits(ref_cr)), false);
                                if let Some(g) = career.active() {
                                    return GtAction::PreviewCar(g.car_id.clone(), g.paint_idx as usize);
                                }
                            }
                            Err(e) => self.set_toast(e, true),
                        }
                    } else if inp.aux_y {
                        career.active_car = self.sel;
                        let np = career.garage[self.sel].paint_idx.wrapping_add(1);
                        match career.repaint_active(np) {
                            Ok(()) => {
                                *dirty_save = true;
                                self.set_toast(format!("REPAINTED -{} CR", REPAINT_PRICE_CR), false);
                                let g = &career.garage[self.sel];
                                return GtAction::PreviewCar(g.car_id.clone(), g.paint_idx as usize);
                            }
                            Err(e) => self.set_toast(e, true),
                        }
                    }
                }
            }
            GtSubPage::Dealership => {
                let td = tab_delta + if inp.right { 1 } else if inp.left { -1 } else { 0 };
                if td != 0 && !self.makers.is_empty() {
                    self.tab = ((self.tab as isize + td).rem_euclid(self.makers.len() as isize)) as usize;
                    self.sel = 0;
                    if let Some(cid) = self.dealer_list(cars, db).first() {
                        return GtAction::PreviewCar((*cid).clone(), 0);
                    }
                }
                let list = self.dealer_list(cars, db);
                let prev = self.sel;
                nav_list(&mut self.sel, list.len(), inp.up, inp.down, step);
                if let Some(&cid) = list.get(self.sel) {
                    if self.sel != prev {
                        return GtAction::PreviewCar(cid.clone(), 0);
                    }
                    if inp.confirm {
                        let price = dealership_price_cr(db.and_then(|d| d.car(cid)));
                        match career.buy_car(cid, price, 0) {
                            Ok(_) => {
                                *dirty_save = true;
                                let nm = car_name_short(db, cid, zh);
                                self.set_toast(format!("BOUGHT {nm} (-{} CR)", format_credits(price)), false);
                            }
                            Err(e) => self.set_toast(e, true),
                        }
                    }
                }
            }
            GtSubPage::UsedCars => {
                if inp.left || inp.tab_prev {
                    self.tab = (self.tab + 2) % 3;
                    self.sel = 0;
                    self.refresh_used(career.day, db, cars);
                    if let Some(o) = self.used_cache.first() {
                        return GtAction::PreviewCar(o.car_id.clone(), o.paint_idx as usize);
                    }
                } else if inp.right || inp.tab_next {
                    self.tab = (self.tab + 1) % 3;
                    self.sel = 0;
                    self.refresh_used(career.day, db, cars);
                    if let Some(o) = self.used_cache.first() {
                        return GtAction::PreviewCar(o.car_id.clone(), o.paint_idx as usize);
                    }
                }
                let n = self.used_cache.len();
                let prev = self.sel;
                nav_list(&mut self.sel, n, inp.up, inp.down, step);
                if let Some(o) = self.used_cache.get(self.sel).cloned() {
                    if self.sel != prev {
                        return GtAction::PreviewCar(o.car_id, o.paint_idx as usize);
                    }
                    if inp.confirm {
                        match career.buy_used_car(&o) {
                            Ok(_) => {
                                *dirty_save = true;
                                let nm = car_name_short(db, &o.car_id, zh);
                                self.set_toast(format!("BOUGHT {nm} (-{} CR)", format_credits(o.price_cr)), false);
                            }
                            Err(e) => self.set_toast(e, true),
                        }
                    }
                }
                if inp.aux_x {
                    // Advance 7 days to inspect the next used-car lot rotation.
                    career.day = career.day.saturating_add(7);
                    self.refresh_used(career.day, db, cars);
                    self.sel = 0;
                    *dirty_save = true;
                    self.set_toast(if zh { "已推进 7 天，二手车库存已刷新" } else { "+7 DAYS: USED LOT REFRESHED" }, false);
                }
            }
            GtSubPage::GtAuto => {
                nav_list(&mut self.sel, 4, inp.up, inp.down, 1);
                if inp.confirm {
                    let res = match self.sel {
                        0 => career.gt_auto_wash().map(|()| if zh { "洗车完成 -50 CR" } else { "CAR WASHED (-50 CR)" }),
                        1 => career.gt_auto_oil().map(|()| if zh { "换油完成 (+5% 马力) -50 CR" } else { "OIL CHANGED +5% PS (-50 CR)" }),
                        2 => career.gt_auto_chassis().map(|()| if zh { "车身刚性翻新完成" } else { "CHASSIS REFRESHED" }),
                        _ => career.gt_auto_wing().map(|()| if zh { "竞技尾翼已安装" } else { "REAR WING INSTALLED" }),
                    };
                    match res {
                        Ok(msg) => {
                            *dirty_save = true;
                            self.set_toast(msg, false);
                        }
                        Err(e) => self.set_toast(e, true),
                    }
                }
            }
            GtSubPage::Tuning => {
                let td = tab_delta + if inp.right { 1 } else if inp.left { -1 } else { 0 };
                if td != 0 {
                    self.tab = 1 - self.tab.min(1);
                    self.sel = 0;
                }
                if self.tab == 0 {
                    let rec = career.active().and_then(|c| db.and_then(|d| d.car(&c.car_id)));
                    let offers = self.tuning_offers(rec, db);
                    nav_list(&mut self.sel, offers.len(), inp.up, inp.down, step);
                    if inp.confirm {
                        if let Some(&(slot, stage)) = offers.get(self.sel) {
                            let db_parts = rec.and_then(|r| db.and_then(|d| d.part_catalogs.get(&r.label).map(Vec::as_slice)));
                            let offer = resolve_part_offer(slot, stage, db_parts);
                            match career.buy_part(offer) {
                                Ok(()) => {
                                    *dirty_save = true;
                                    self.set_toast(format!("{} STG {stage} INSTALLED", slot.label(zh)), false);
                                }
                                Err(e) => self.set_toast(e, true),
                            }
                        }
                    }
                } else {
                    nav_list(&mut self.sel, 9, inp.up, inp.down, 1);
                    if inp.confirm {
                        let comp = TireCompound::from_index(self.sel as u8);
                        match career.buy_or_equip_tire(comp) {
                            Ok(bought) => {
                                *dirty_save = true;
                                self.set_toast(
                                    format!(
                                        "{} {}",
                                        comp.label(zh),
                                        if bought { "PURCHASED" } else { "EQUIPPED" }
                                    ),
                                    false,
                                );
                            }
                            Err(e) => self.set_toast(e, true),
                        }
                    }
                }
            }
            GtSubPage::Setup => {
                nav_list(&mut self.sel, 6, inp.up, inp.down, 1);
                let delta: i32 = if inp.right { 1 } else if inp.left { -1 } else { 0 };
                if delta != 0 {
                    if let Some(c) = career.active_mut() {
                        match self.sel {
                            0 => {
                                let cur = if c.final_drive_x100 == 0 { 380 } else { c.final_drive_x100 as i32 };
                                c.final_drive_x100 = (cur + delta * 10).clamp(240, 580) as u16;
                            }
                            1 => c.df_front = (c.df_front as i32 + delta * 2).clamp(0, 30) as u8,
                            2 => c.df_rear = (c.df_rear as i32 + delta * 2).clamp(0, 30) as u8,
                            3 => c.spring_x10 = (c.spring_x10 as i32 + delta).clamp(7, 17) as u8,
                            4 => c.lsd_pct = (c.lsd_pct as i32 + delta * 5).clamp(5, 100) as u8,
                            _ => {
                                let owned: Vec<u8> = (0..9u8).filter(|&i| (c.tire_owned & (1 << i)) != 0).collect();
                                if let Some(pos) = owned.iter().position(|&i| i == c.tire_equipped) {
                                    let next = ((pos as i32 + delta).rem_euclid(owned.len() as i32)) as usize;
                                    c.tire_equipped = owned[next];
                                }
                            }
                        }
                        *dirty_save = true;
                    }
                }
                if inp.aux_x {
                    if let Some(c) = career.active_mut() {
                        c.final_drive_x100 = 0;
                        c.df_front = 0;
                        c.df_rear = if c.rear_wing { 12 } else { 0 };
                        c.spring_x10 = 10;
                        c.lsd_pct = 25;
                        *dirty_save = true;
                        self.set_toast(if zh { "已恢复默认调校" } else { "SETUP RESET" }, false);
                    }
                }
            }
            GtSubPage::EventHall => {
                let td = tab_delta + if inp.right { 1 } else if inp.left { -1 } else { 0 };
                if td != 0 {
                    let n = EventHallKind::ALL.len() as isize;
                    self.tab = ((self.tab as isize + td).rem_euclid(n)) as usize;
                    self.sel = 0;
                }
                if inp.aux_x {
                    self.event_bspec = !self.event_bspec;
                }
                if inp.aux_y {
                    self.event_exact_only = !self.event_exact_only;
                    self.sel = 0;
                }
                let evs = self.event_list(db, courses);
                nav_list(&mut self.sel, evs.len(), inp.up, inp.down, step);
                if inp.confirm {
                    if let Some(&ev) = evs.get(self.sel) {
                        let Some(active) = career.active().cloned() else {
                            self.set_toast(if zh { "车库为空，请先购车" } else { "BUY A CAR FIRST" }, true);
                            return GtAction::None;
                        };
                        let rec = db.and_then(|d| d.car(&active.car_id));
                        if let Err(reason) = career.check_event_entry(ev, rec, db) {
                            self.set_toast(reason, true);
                            return GtAction::None;
                        }
                        if courses.is_empty() {
                            self.set_toast("NO COURSES AVAILABLE", true);
                            return GtAction::None;
                        }
                        let (course_id, _) = resolve_playable_course(&ev.course_code, courses);
                        let mut tuning = active.to_tuning_setup(rec, db);
                        tuning.wear_fuel_enabled = ev.laps >= 4 || ev.hall == EventHallKind::Endurance;
                        let diff = if ev.ai_level <= 87 {
                            AiDifficulty::Easy
                        } else if ev.ai_level <= 96 {
                            AiDifficulty::Normal
                        } else {
                            AiDifficulty::Hard
                        };
                        return GtAction::Launch(GtLaunchRequest {
                            car_id: active.car_id,
                            paint_idx: active.paint_idx as usize,
                            course_id,
                            laps: u32::from(ev.laps.min(20)),
                            mode: RaceMode::ArcadeRace,
                            difficulty: diff,
                            bspec: self.event_bspec,
                            tuning,
                            kind: CareerRaceKind::Event {
                                event: ev.clone(),
                                bspec: self.event_bspec,
                            },
                        });
                    }
                }
            }
            GtSubPage::Licenses => {
                let td = tab_delta + if inp.right { 1 } else if inp.left { -1 } else { 0 };
                if td != 0 {
                    self.tab = ((self.tab as isize + td).rem_euclid(7)) as usize;
                    self.sel = 0;
                }
                let Some(db) = db else { return GtAction::None };
                let tab_idx = self.tab % 7;
                if tab_idx < 6 {
                    let tier = tab_idx as u8;
                    let list: Vec<&LicenseTestRecord> =
                        db.licenses.iter().filter(|l| l.tier == tier).collect();
                    nav_list(&mut self.sel, list.len(), inp.up, inp.down, step);
                    if inp.confirm {
                        if let Some(&test) = list.get(self.sel) {
                            let test = test.clone();
                            if courses.is_empty() { return GtAction::None; }
                            let (course_id, _) = resolve_playable_course(&test.course_code, courses);
                            let cid = license_loaner_car(&test, cars, Some(db))
                                .or_else(|| career.active().map(|c| c.car_id.clone()))
                                .or_else(|| cars.first().cloned())
                                .unwrap_or_default();
                            if cid.is_empty() { return GtAction::None; }
                            let arch = license_archetype_for(&test);
                            return GtAction::Launch(GtLaunchRequest {
                                car_id: cid,
                                paint_idx: 0,
                                course_id,
                                laps: if arch == LicenseArchetype::PaceCar { 2 } else { 1 },
                                mode: RaceMode::LicenseTest,
                                difficulty: AiDifficulty::Normal,
                                bspec: false,
                                tuning: TuningSetup::default(),
                                kind: CareerRaceKind::License { test },
                            });
                        }
                    }
                } else {
                    nav_list(&mut self.sel, db.missions.len(), inp.up, inp.down, step);
                    if inp.confirm {
                        if let Some(m) = db.missions.get(self.sel).cloned() {
                            if courses.is_empty() { return GtAction::None; }
                            let course_id = courses[(m.number as usize).saturating_sub(1) % courses.len()].clone();
                            let (cid, p_idx) = career.active().map_or_else(
                                || (cars.first().cloned().unwrap_or_default(), 0),
                                |c| (c.car_id.clone(), c.paint_idx as usize),
                            );
                            if cid.is_empty() { return GtAction::None; }
                            return GtAction::Launch(GtLaunchRequest {
                                car_id: cid,
                                paint_idx: p_idx,
                                course_id,
                                laps: 1,
                                mode: RaceMode::ArcadeRace,
                                difficulty: AiDifficulty::Normal,
                                bspec: false,
                                tuning: TuningSetup::default(),
                                kind: CareerRaceKind::Mission { mission: m },
                            });
                        }
                    }
                }
            }
            GtSubPage::TrackDay => {
                if inp.left || inp.tab_prev {
                    self.tab = (self.tab + 5) % 6;
                    self.sel = 0;
                } else if inp.right || inp.tab_next {
                    self.tab = (self.tab + 1) % 6;
                    self.sel = 0;
                }
                let list = self.trackday_courses(courses);
                nav_list(&mut self.sel, list.len(), inp.up, inp.down, step);
                if inp.confirm {
                    if let Some(cid) = list.get(self.sel).cloned() {
                        let (car_id, paint_idx, tuning) = match career.active() {
                            Some(c) => {
                                let rec = db.and_then(|d| d.car(&c.car_id));
                                (c.car_id.clone(), c.paint_idx as usize, c.to_tuning_setup(rec, db))
                            }
                            None => (cars.first().cloned().unwrap_or_default(), 0, TuningSetup::default()),
                        };
                        if !car_id.is_empty() {
                            return GtAction::Launch(GtLaunchRequest {
                                car_id,
                                paint_idx,
                                course_id: cid,
                                laps: 3,
                                mode: RaceMode::FreeRun,
                                difficulty: AiDifficulty::Normal,
                                bspec: false,
                                tuning,
                                kind: CareerRaceKind::TrackDay,
                            });
                        }
                    }
                }
            }
            GtSubPage::ReplayTheater => {
                nav_list(&mut self.sel, self.replays_cache.len(), inp.up, inp.down, step);
                if inp.confirm {
                    if let Some(rp) = self.replays_cache.get(self.sel) {
                        return GtAction::PlayReplay(rp.path.clone());
                    } else {
                        self.set_toast(
                            if zh { "暂无回放，完成或暂停比赛即可录制回放" } else { "NO REPLAYS YET — FINISH OR PAUSE A RACE TO RECORD" },
                            false,
                        );
                    }
                } else if inp.aux_x {
                    if let Some(rp) = self.replays_cache.get(self.sel) {
                        let _ = std::fs::remove_file(&rp.path);
                        self.replays_cache.remove(self.sel);
                        self.sel = self.sel.min(self.replays_cache.len().saturating_sub(1));
                        self.set_toast(if zh { "已删除回放" } else { "REPLAY DELETED" }, false);
                    }
                }
            }
            GtSubPage::Controls => {
                nav_list(&mut self.sel, BIND_COUNT, inp.up, inp.down, 1);
                if inp.confirm {
                    self.listening_bind = Some(self.sel);
                    self.set_toast(if zh { "请按下新的键盘按键..." } else { "PRESS NEW KEY..." }, false);
                } else if inp.aux_x {
                    *keybinds = KeyBindings::default();
                    *dirty_save = true;
                    self.set_toast(if zh { "按键已恢复默认" } else { "KEYBINDS RESET" }, false);
                }
            }
            GtSubPage::Home => {}
        }
        GtAction::None
    }

    #[allow(clippy::too_many_arguments)]
    pub fn build_frame<'a>(
        &'a mut self,
        career: &CareerState,
        keybinds: &KeyBindings,
        cars: &[String],
        courses: &[String],
        db: Option<&SpecDatabase>,
        active_base_specs: Option<CarSpecs>,
        contour: Option<&'a [[f32; 2]]>,
        zh: bool,
        active_label_buf: &'a mut String,
    ) -> GtModeFrame<'a> {
        self.refresh_used(career.day, db, cars);
        let active_car = career.active();
        let active_rec = active_car.and_then(|c| db.and_then(|d| d.car(&c.car_id)));
        let active_tuned = active_car.zip(active_base_specs).map(|(c, sp)| {
            sp.with_tuning(&c.to_tuning_setup(active_rec, db))
        });
        *active_label_buf = match active_car {
            Some(c) => car_name_short(db, &c.car_id, zh),
            None => if zh { "未拥有车辆 — 请先购车" } else { "NO CAR — VISIT USED CARS" }.to_string(),
        };

        let mut tabs = None;
        let mut items = Vec::new();
        let mut detail_title = String::new();
        let mut detail_lines: Vec<(String, String, [f32; 4])> = Vec::new();
        let mut detail_note = String::new();
        let mut show_contour = None;
        let wht = [0.95, 0.98, 1.0, 1.0];
        let grn = [0.40, 0.94, 0.58, 1.0];
        let gld = [1.0, 0.84, 0.30, 1.0];
        let cyn = [0.40, 0.84, 1.0, 1.0];
        let red = [1.0, 0.44, 0.40, 1.0];

        let (title, hint) = match self.page {
            GtSubPage::Home => {
                let gold_ev = career.event_trophies.values().filter(|&&m| m == 1).count();
                let lic_cnt = career.license_medals.len();
                let entries: [(&str, &str, &str, &str, String); 10] = [
                    ("GARAGE", "我的车库", "Switch & sell cars", "换车 / 喷漆 / 出售", format!("{} CARS", career.garage.len())),
                    ("DEALERSHIP", "新车展厅", "Factory showroom", "全新原厂车型", format!("{}", cars.len())),
                    ("USED CARS", "二手车行", "Weekly bargains", "每周轮换低价车", format!("W{}", career.day / 7 + 1)),
                    ("GT AUTO", "汽车养护", "Wash, oil & wing", "洗车 / 换油 / 尾翼", "50 CR+".to_string()),
                    ("TUNING SHOP", "改装商店", "Turbo, exhaust, tires", "动力 / 轻量化 / 轮胎", "SPECDB".to_string()),
                    ("CAR SETUP", "底盘调校", "Gears, aero, LSD", "终传比 / 下压力 / 悬挂", "TUNING".to_string()),
                    ("EVENT HALL", "赛事大厅", "A-Spec & B-Spec", "多级杯赛 / 指挥模式", format!("{gold_ev} GOLD")),
                    ("LICENSES", "驾照与任务", "Tests & missions", "考照挑战 / 超车任务", format!("{lic_cnt}")),
                    ("CONTROLS", "按键设置", "Remap keyboard", "自定义驾驶键位", "8 KEYS".to_string()),
                    ("ARCADE", "返回街机", "Exit to showroom", "回到自由展厅", "ESC".to_string()),
                ];
                for (te, tz, se, sz, r) in entries {
                    items.push(GtListItem::simple(if zh { tz } else { te }, if zh { sz } else { se }, r));
                }
                detail_title = if zh { "生涯概览" } else { "CAREER STATUS" }.to_string();
                detail_lines.push((if zh { "车库车辆" } else { "GARAGE" }.into(), format!("{}", career.garage.len()), wht));
                detail_lines.push((if zh { "金牌赛事" } else { "GOLD TROPHIES" }.into(), format!("{gold_ev} / {}", db.map_or(0, |d| d.events.len())), gld));
                detail_lines.push((if zh { "驾照奖牌" } else { "LICENSES" }.into(), format!("{lic_cnt} / {}", db.map_or(0, |d| d.licenses.len())), cyn));
                detail_lines.push((if zh { "驾驶任务" } else { "MISSIONS" }.into(), format!("{} / {}", career.mission_cleared.len(), db.map_or(0, |d| d.missions.len())), grn));
                if let Some(c) = active_car {
                    detail_lines.push((if zh { "里程" } else { "MILEAGE" }.into(), format!("{:.0} km", c.mileage_km), wht));
                    detail_lines.push((if zh { "机油状态" } else { "OIL HEALTH" }.into(), format!("{}%", (c.oil_health * 100.0) as u32), if c.oil_health >= 0.7 { grn } else { gld }));
                }
                if career.garage.is_empty() {
                    detail_note = if zh { "提示：先去【二手车行】用 10,000 Cr 买下第一辆爱车！" } else { "Tip: Visit USED CARS to buy your first car with 10,000 Cr!" }.to_string();
                }
                (if zh { "GT 生涯主页" } else { "GT MODE" }, if zh { "方向: 移动   A/回车: 进入   B/ESC: 返回街机" } else { "ARROWS: MOVE  ENTER/A: OPEN  ESC/B: EXIT" })
            }
            GtSubPage::Garage => {
                for (i, g) in career.garage.iter().enumerate() {
                    let nm = car_name_short(db, &g.car_id, zh);
                    let mut it = GtListItem::simple(
                        nm,
                        format!("{:.0} km | OIL {}% | WASH {}%", g.mileage_km, (g.oil_health * 100.0) as u32, (g.cleanliness * 100.0) as u32),
                        if i == career.active_car { if zh { "当前驾驶" } else { "ACTIVE" } } else { "" },
                    );
                    if i == career.active_car {
                        it.right_color = grn;
                        it.badge = Some(("★".into(), gld));
                    }
                    items.push(it);
                }
                detail_title = if zh { "车辆详情" } else { "GARAGE CAR" }.to_string();
                let g_idx = self.sel.min(career.garage.len().saturating_sub(1));
                if let Some(g) = career.garage.get(g_idx) {
                    let rec = db.and_then(|d| d.car(&g.car_id));
                    detail_lines.push((if zh { "车型" } else { "MODEL" }.into(), car_name_short(db, &g.car_id, zh), wht));
                    if let Some(r) = rec {
                        detail_lines.push((if zh { "原厂马力" } else { "STOCK PS" }.into(), format!("{} PS", r.peak_ps), wht));
                        detail_lines.push((if zh { "年份" } else { "YEAR" }.into(), format!("{}", r.year), cyn));
                    }
                    if let Some(ts) = active_tuned.filter(|_| g_idx == career.active_car) {
                        detail_lines.push((if zh { "当前马力" } else { "TUNED PS" }.into(), format!("{} PS", ts.horsepower_ps()), grn));
                        detail_lines.push((if zh { "当前车重" } else { "WEIGHT" }.into(), format!("{} KG", ts.mass_kg.round() as u32), wht));
                    }
                    let mods: usize = g.parts.iter().filter(|&&s| s > 0).count() + usize::from(g.rear_wing);
                    detail_lines.push((if zh { "已装改装" } else { "PARTS" }.into(), format!("{mods}"), gld));
                    let sell_v = (dealership_price_cr(rec) * 35 / 100).max(500);
                    detail_lines.push((if zh { "出售估价" } else { "SELL VALUE" }.into(), format!("{} CR", format_credits(sell_v)), gld));
                }
                (if zh { "我的车库" } else { "GARAGE" }, if zh { "A: 驾驶  F/X: 出售  Y/C: 换漆(500Cr)  B: 返回" } else { "ENTER/A: DRIVE  F/X: SELL  C/Y: REPAINT(500)  ESC: BACK" })
            }
            GtSubPage::Dealership => {
                // Show sliding window of up to 7 maker tabs.
                let total_m = self.makers.len().max(1);
                let win = total_m.min(7);
                let start = self.tab.saturating_sub(win / 2).min(total_m - win);
                tabs = Some(GtTabBar {
                    labels: self.makers[start..start + win].to_vec(),
                    active: self.tab - start,
                });
                let list = self.dealer_list(cars, db);
                for cid in &list {
                    let rec = db.and_then(|d| d.car(cid));
                    let price = dealership_price_cr(rec);
                    let ps = rec.map_or(0, |r| r.peak_ps);
                    let dt = drivetrain_str(rec.map_or(0, |r| r.drivetrain_code));
                    let mut it = GtListItem::simple(
                        car_name_short(db, cid, zh),
                        format!("{} | {ps} PS | {dt}", rec.map_or("", |r| r.maker_name.as_str())),
                        format!("{} CR", format_credits(price)),
                    );
                    it.right_color = if career.credits >= price { gld } else { red };
                    items.push(it);
                }
                detail_title = if zh { "新车信息" } else { "SHOWROOM SPEC" }.to_string();
                if let Some(&cid) = list.get(self.sel) {
                    if let Some(r) = db.and_then(|d| d.car(cid)) {
                        detail_lines.push((if zh { "品牌" } else { "MAKER" }.into(), r.maker_name.clone(), cyn));
                        detail_lines.push((if zh { "马力" } else { "POWER" }.into(), format!("{} PS", r.peak_ps), wht));
                        detail_lines.push((if zh { "车重" } else { "WEIGHT" }.into(), format!("{} KG", r.mass_kg), wht));
                        detail_lines.push((if zh { "驱动" } else { "DRIVE" }.into(), drivetrain_str(r.drivetrain_code).into(), wht));
                        detail_lines.push((if zh { "年份" } else { "YEAR" }.into(), format!("{}", r.year), wht));
                    }
                    let price = dealership_price_cr(db.and_then(|d| d.car(cid)));
                    detail_lines.push((if zh { "售价" } else { "PRICE" }.into(), format!("{} CR", format_credits(price)), if career.credits >= price { grn } else { red }));
                }
                (if zh { "新车展厅" } else { "DEALERSHIP" }, if zh { "上下: 选车  左右/L1R1: 切换品牌  A: 购买  B: 返回" } else { "U/D: CAR  L/R: MAKER  SHIFT: FAST  ENTER/A: BUY  ESC: BACK" })
            }
            GtSubPage::UsedCars => {
                let lot_tabs = if zh {
                    vec!["80s 经典车行".into(), "90s 展厅 I".into(), "90s 展厅 II".into()]
                } else {
                    vec!["HISTORIC 80s".into(), "LATE 90s I".into(), "LATE 90s II".into()]
                };
                tabs = Some(GtTabBar { labels: lot_tabs, active: self.tab % 3 });
                for o in &self.used_cache {
                    let rec = db.and_then(|d| d.car(&o.car_id));
                    let ps = rec.map_or(0, |r| r.peak_ps);
                    let dt = drivetrain_str(rec.map_or(0, |r| r.drivetrain_code));
                    let mut it = GtListItem::simple(
                        car_name_short(db, &o.car_id, zh),
                        format!("{} km | {ps} PS | {dt}", o.mileage_km),
                        format!("{} CR", format_credits(o.price_cr)),
                    );
                    it.right_color = if career.credits >= o.price_cr { grn } else { red };
                    it.badge = Some((format!("-{}%", o.discount_pct), [0.22, 0.78, 0.44, 1.0]));
                    items.push(it);
                }
                detail_title = if zh { format!("第 {} 周库存", career.day / 7 + 1) } else { format!("WEEK {} LOT", career.day / 7 + 1) };
                if let Some(o) = self.used_cache.get(self.sel) {
                    let rec = db.and_then(|d| d.car(&o.car_id));
                    let base = dealership_price_cr(rec);
                    detail_lines.push((if zh { "新车原价" } else { "NEW PRICE" }.into(), format!("{} CR", format_credits(base)), wht));
                    detail_lines.push((if zh { "二手价" } else { "USED PRICE" }.into(), format!("{} CR", format_credits(o.price_cr)), grn));
                    detail_lines.push((if zh { "折扣" } else { "SAVINGS" }.into(), format!("-{}%", o.discount_pct), gld));
                    detail_lines.push((if zh { "里程" } else { "MILEAGE" }.into(), format!("{} km", o.mileage_km), wht));
                    if let Some(r) = rec {
                        detail_lines.push((if zh { "马力" } else { "POWER" }.into(), format!("{} PS", r.peak_ps), cyn));
                    }
                    detail_note = if zh { "提示：购入二手车后建议去 GT Auto 换机油 (+5% 马力)！" } else { "Tip: Change the oil at GT Auto after buying (+5% PS)!" }.to_string();
                }
                (if zh { "二手车行" } else { "USED CAR LOT" }, if zh { "A: 购买  F/X: +7天刷新  B: 返回" } else { "U/D: CAR  ENTER/A: BUY  F/X: +7 DAYS  ESC: BACK" })
            }
            GtSubPage::GtAuto => {
                let svc = [
                    (if zh { "精致洗车" } else { "CAR WASH" }, if zh { "恢复车身光泽至 100%" } else { "Restore cleanliness to 100%" }, WASH_PRICE_CR),
                    (if zh { "更换机油" } else { "OIL CHANGE" }, if zh { "恢复机油状态，获得 +5% 马力加成" } else { "Fresh oil (+5% power boost)" }, OIL_PRICE_CR),
                    (if zh { "车身刚性翻新" } else { "CHASSIS REFRESH" }, if zh { "清除长里程造成的车架疲劳" } else { "Restore full chassis rigidity" }, CHASSIS_PRICE_CR),
                    (if zh { "安装竞技尾翼" } else { "REAR WING (GT)" }, if zh { "增加可调后轮下压力" } else { "Add adjustable rear downforce" }, WING_PRICE_CR),
                ];
                for (t, s_txt, p) in svc {
                    let mut it = GtListItem::simple(t, s_txt, format!("{} CR", format_credits(p)));
                    it.right_color = if career.credits >= p { gld } else { red };
                    items.push(it);
                }
                detail_title = if zh { "当前车况" } else { "CONDITION" }.to_string();
                if let Some(c) = active_car {
                    detail_lines.push((if zh { "清洁度" } else { "CLEAN" }.into(), format!("{}%", (c.cleanliness * 100.0) as u32), if c.cleanliness >= 0.8 { grn } else { gld }));
                    detail_lines.push((if zh { "机油" } else { "OIL" }.into(), format!("{}%", (c.oil_health * 100.0) as u32), if c.oil_health >= 0.7 { grn } else { red }));
                    detail_lines.push((if zh { "车架疲劳" } else { "CHASSIS WEAR" }.into(), format!("{}%", (c.chassis_wear * 100.0) as u32), if c.chassis_wear < 0.2 { grn } else { gld }));
                    detail_lines.push((if zh { "后尾翼" } else { "REAR WING" }.into(), if c.rear_wing { "ON" } else { "NONE" }.into(), if c.rear_wing { cyn } else { wht }));
                }
                ("GT AUTO", if zh { "A/回车: 执行养护  B/ESC: 返回" } else { "U/D: SERVICE  ENTER/A: APPLY  ESC/B: BACK" })
            }
            GtSubPage::Tuning => {
                tabs = Some(GtTabBar {
                    labels: vec![
                        if zh { "动力与底盘件" } else { "PARTS (SPECDB)" }.into(),
                        if zh { "轮胎配方" } else { "TIRES" }.into(),
                    ],
                    active: self.tab.min(1),
                });
                let db_parts = active_rec.and_then(|r| db.and_then(|d| d.part_catalogs.get(&r.label).map(Vec::as_slice)));
                if self.tab == 0 {
                    let offers = self.tuning_offers(active_rec, db);
                    for &(slot, st) in &offers {
                        let off = resolve_part_offer(slot, st, db_parts);
                        let owned = active_car.is_some_and(|c| c.parts[slot as usize] >= st);
                        let eff = if off.power_mul > 100 {
                            format!("+{}% PS", off.power_mul - 100)
                        } else if off.mass_pct < 100 {
                            format!("-{}% KG", 100 - off.mass_pct)
                        } else {
                            if off.from_db { "SPECDB" } else { "UPGRADE" }.to_string()
                        };
                        let mut it = GtListItem::simple(
                            format!("{} — STG {st}", slot.label(zh)),
                            eff,
                            if owned { if zh { "已安装" } else { "INSTALLED" }.into() } else { format!("{} CR", format_credits(off.price_cr)) },
                        );
                        it.right_color = if owned { grn } else if career.credits >= off.price_cr { gld } else { red };
                        if owned { it.badge = Some(("OK".into(), grn)); }
                        items.push(it);
                    }
                    detail_title = if zh { "改装预览" } else { "DYNO PREVIEW" }.to_string();
                    if let (Some(c), Some(base), Some(&(slot, st))) = (active_car, active_base_specs, offers.get(self.sel)) {
                        let cur_sp = base.with_tuning(&c.to_tuning_setup(active_rec, db));
                        let mut sim_c = c.clone();
                        match slot {
                            PartSlot::Turbo => { sim_c.parts[1] = 0; sim_c.parts[2] = 0; }
                            PartSlot::Supercharger => { sim_c.parts[0] = 0; sim_c.parts[2] = 0; }
                            PartSlot::NaTune => { sim_c.parts[0] = 0; sim_c.parts[1] = 0; }
                            _ => {}
                        }
                        sim_c.parts[slot as usize] = st;
                        let nxt_sp = base.with_tuning(&sim_c.to_tuning_setup(active_rec, db));
                        detail_lines.push((if zh { "马力" } else { "POWER" }.into(), format!("{} -> {} PS", cur_sp.horsepower_ps(), nxt_sp.horsepower_ps()), if nxt_sp.horsepower_ps() > cur_sp.horsepower_ps() { grn } else { wht }));
                        detail_lines.push((if zh { "扭矩" } else { "TORQUE" }.into(), format!("{} -> {} NM", cur_sp.peak_torque_nm.round() as u32, nxt_sp.peak_torque_nm.round() as u32), wht));
                        detail_lines.push((if zh { "车重" } else { "WEIGHT" }.into(), format!("{} -> {} KG", cur_sp.mass_kg.round() as u32, nxt_sp.mass_kg.round() as u32), if nxt_sp.mass_kg < cur_sp.mass_kg { grn } else { wht }));
                        let off = resolve_part_offer(slot, st, db_parts);
                        detail_lines.push((if zh { "数据来源" } else { "SOURCE" }.into(), if off.from_db { "SpecDB" } else { "Default" }.into(), cyn));
                    }
                } else {
                    for i in 0..9u8 {
                        let comp = TireCompound::from_index(i);
                        let owned = active_car.is_some_and(|c| c.owns_tire(comp));
                        let eq = active_car.is_some_and(|c| c.tire_equipped == i);
                        let price = tire_price_cr(comp);
                        let mut it = GtListItem::simple(
                            comp.label(zh),
                            format!("DRY {:.2}x | WEAR {:.2}x", comp.grip_mul(opengt4_formats::runway::SurfaceKind::Asphalt), comp.wear_rate()),
                            if eq { "EQUIPPED".into() } else if owned { "OWNED".into() } else { format!("{} CR", format_credits(price)) },
                        );
                        it.right_color = if eq { grn } else if owned { cyn } else if career.credits >= price { gld } else { red };
                        items.push(it);
                    }
                    detail_title = if zh { "轮胎参数" } else { "TIRE SPEC" }.to_string();
                }
                (if zh { "改装商店" } else { "TUNING SHOP" }, if zh { "左右: 零件/轮胎  A: 购买安装  B: 返回" } else { "L/R: TAB  U/D: PART  ENTER/A: BUY  ESC: BACK" })
            }
            GtSubPage::Setup => {
                if let Some(c) = active_car {
                    let fd = if c.final_drive_x100 == 0 {
                        active_base_specs.map_or(3.80, |s| s.final_drive)
                    } else {
                        f32::from(c.final_drive_x100) * 0.01
                    };
                    let rows = [
                        (if zh { "终传比 (Final Drive)" } else { "FINAL DRIVE" }, format!("< {fd:.2} >")),
                        (if zh { "前部下压力" } else { "DOWNFORCE FRONT" }, format!("< {} >", c.df_front)),
                        (if zh { "后部下压力" } else { "DOWNFORCE REAR" }, format!("< {} >", c.df_rear)),
                        (if zh { "弹簧硬度" } else { "SPRING STIFFNESS" }, format!("< {:.1}x >", f32::from(c.spring_x10) * 0.1)),
                        (if zh { "LSD 锁止率" } else { "LSD LOCK" }, format!("< {}% >", c.lsd_pct)),
                        (if zh { "当前轮胎" } else { "TIRE COMPOUND" }, format!("< {} >", TireCompound::from_index(c.tire_equipped).label(zh))),
                    ];
                    for (k, v) in rows {
                        let mut it = GtListItem::simple(k, "", v);
                        it.right_color = cyn;
                        items.push(it);
                    }
                }
                detail_title = if zh { "调校说明" } else { "SETUP SUMMARY" }.to_string();
                detail_note = if zh { "左右调整数值，自动保存并立即生效于 GT 模式赛事。按 F/X 重置。" } else { "Adjust with Left/Right; applied immediately in GT Mode races. Press F/X to reset." }.to_string();
                (if zh { "底盘调校" } else { "CAR SETUP" }, if zh { "左右: 调整  F/X: 重置  B: 返回" } else { "U/D: PARAM  L/R: ADJUST  F/X: RESET  ESC: BACK" })
            }
            GtSubPage::EventHall => {
                tabs = Some(GtTabBar {
                    labels: EventHallKind::ALL.iter().map(|h| h.label(zh).to_string()).collect(),
                    active: self.tab.min(EventHallKind::ALL.len() - 1),
                });
                let evs = self.event_list(db, courses);
                for ev in &evs {
                    let (play_crs, exact) = resolve_playable_course(&ev.course_code, courses);
                    let crs_nm = db.map_or_else(|| play_crs.clone(), |d| d.course_name(&play_crs, zh));
                    let tag = if exact { "" } else { " *" };
                    let mut it = GtListItem::simple(
                        ev.display_name(zh),
                        format!("{crs_nm}{tag} | {} LAPS | AI {}", ev.laps, ev.ai_level),
                        format!("{} CR", format_credits(u64::from(ev.prize_cr[0]))),
                    );
                    it.right_color = gld;
                    if let Some(&m) = career.event_trophies.get(&ev.code) {
                        let (txt, col) = medal_badge(m);
                        it.badge = Some((txt.into(), col));
                    }
                    items.push(it);
                }
                detail_title = if self.event_bspec {
                    if zh { "赛事详情 [B-SPEC 指挥]" } else { "EVENT [B-SPEC]" }
                } else if zh {
                    "赛事详情 [A-SPEC 亲驾]"
                } else {
                    "EVENT [A-SPEC]"
                }.to_string();
                if let Some(&ev) = evs.get(self.sel.min(evs.len().saturating_sub(1))) {
                    let (play_crs, exact) = resolve_playable_course(&ev.course_code, courses);
                    let crs_nm = db.map_or_else(|| play_crs.clone(), |d| d.course_name(&play_crs, zh));
                    detail_lines.push((if zh { "赛道" } else { "COURSE" }.into(), if exact { crs_nm } else { format!("{crs_nm} (*)") }, cyn));
                    detail_lines.push((if zh { "圈数" } else { "LAPS" }.into(), format!("{}", ev.laps.min(20)), wht));
                    detail_lines.push((if zh { "1st 奖金" } else { "1ST PRIZE" }.into(), format!("{} CR", format_credits(u64::from(ev.prize_cr[0]))), gld));
                    detail_lines.push((if zh { "2nd / 3rd" } else { "2ND / 3RD" }.into(), format!("{} / {}", format_credits(u64::from(ev.prize_cr[1])), format_credits(u64::from(ev.prize_cr[2]))), wht));
                    detail_lines.push((if zh { "驱动限制" } else { "DRIVE REQ" }.into(), ev.drivetrain_req.label().into(), wht));
                    detail_lines.push((if zh { "驾驶模式" } else { "MODE" }.into(), if self.event_bspec { "B-SPEC" } else { "A-SPEC" }.into(), if self.event_bspec { gld } else { grn }));
                    let ok = career.check_event_entry(ev, active_rec, db);
                    if let Err(ref e) = ok {
                        detail_lines.push((if zh { "资格" } else { "ENTRY" }.into(), e.clone(), red));
                    }
                    detail_note = ev.info_zh.clone();
                    show_contour = contour;
                }
                (if zh { "赛事大厅" } else { "EVENT HALL" }, if zh { "左右: 组别  A: 开赛  F/X: 切A/B-Spec  Y: 仅本包赛道" } else { "L/R: HALL  ENTER/A: RACE  F/X: A/B-SPEC  C/Y: EXACT  ESC: BACK" })
            }
            GtSubPage::Licenses => {
                let tab_idx = self.tab % 7;
                tabs = Some(GtTabBar {
                    labels: vec![
                        "B".into(),
                        "A".into(),
                        "IB".into(),
                        "IA".into(),
                        "S".into(),
                        "C".into(),
                        if zh { "任务 (34)" } else { "MISSIONS" }.into(),
                    ],
                    active: tab_idx,
                });
                if let Some(db) = db {
                    if tab_idx < 6 {
                        let tier = tab_idx as u8;
                        let list: Vec<&LicenseTestRecord> =
                            db.licenses.iter().filter(|l| l.tier == tier).collect();
                        for l in &list {
                            let (play_crs, exact) = resolve_playable_course(&l.course_code, courses);
                            let crs_nm = db.course_name(&play_crs, zh);
                            let arch = license_archetype_for(l);
                            let tag = arch.label(zh).to_string();
                            let mut it = GtListItem::simple(
                                l.display_name(zh),
                                format!("{crs_nm}{}", if exact { "" } else { " *" }),
                                tag,
                            );
                            if let Some(&m) = career.license_medals.get(&l.code) {
                                let (txt, col) = medal_badge(m);
                                it.badge = Some((txt.into(), col));
                            }
                            items.push(it);
                        }
                        let tlabel = LicenseTestRecord::tier_label(tier);
                        let (brz, _slv, gld_c, tot) = career.license_tier_progress(tier, Some(db));
                        detail_title = if zh {
                            format!("{tlabel} 级驾照中心 ({brz}/{tot}  金:{gld_c})")
                        } else {
                            format!("LICENSE {tlabel} ({brz}/{tot}  GOLD:{gld_c})")
                        };
                        if let Some(&l) = list.get(self.sel.min(list.len().saturating_sub(1))) {
                            let arch = license_archetype_for(l);
                            let (_, rolling, [tg, ts, tb]) =
                                license_test_parameters_for(l, 25_000.0);
                            let loaner = license_loaner_car(l, cars, Some(db))
                                .map(|id| car_name_short(Some(db), &id, zh))
                                .unwrap_or_else(|| "—".into());
                            detail_lines.push((
                                if zh { "考试类型" } else { "TEST TYPE" }.into(),
                                arch.label(zh).into(),
                                gld,
                            ));
                            let bronze = if tb > 0.0 {
                                format_lap_time(tb)
                            } else {
                                (if zh { "完成即可" } else { "Finish" }).into()
                            };
                            for (label, time) in [
                                (if zh { "金牌" } else { "GOLD" }, format_lap_time(tg)),
                                (if zh { "银牌" } else { "SILVER" }, format_lap_time(ts)),
                                (if zh { "铜牌" } else { "BRONZE" }, bronze),
                            ] {
                                detail_lines.push((label.into(), time, wht));
                            }
                            detail_lines.push((
                                if zh { "考车" } else { "LOANER" }.into(),
                                loaner,
                                cyn,
                            ));
                            let start = match l.settings.map(|s| s.start_speed_kmh) {
                                Some(speed) if speed > 0 => format!("{speed} km/h"),
                                _ if rolling => (if zh { "动态" } else { "Rolling" }).into(),
                                _ => (if zh { "静止" } else { "Standing" }).into(),
                            };
                            detail_lines.push((
                                if zh { "发车" } else { "START" }.into(),
                                start,
                                wht,
                            ));
                            detail_note = match (arch, zh) {
                                (LicenseArchetype::KnockDown(_), true) => "撞倒场内全部目标锥桶，按完成时间评定成绩。",
                                (LicenseArchetype::KnockDown(_), false) => "Knock down every target cone as quickly as possible.",
                                (LicenseArchetype::ConeStop, true) => "绕开锥桶，驶入红框并完全停车。",
                                (LicenseArchetype::ConeStop, false) => "Avoid all cones and stop inside the red box.",
                                (LicenseArchetype::BrakingZone, true) => "加速冲刺后精准制动，必须在红色刹停框内完全停稳！冲出红框直接判负。",
                                (LicenseArchetype::BrakingZone, false) => "Accelerate hard and come to a full stop inside the red braking box. Overshooting = instant DQ!",
                                (LicenseArchetype::ConeSlalom, true) => "高速蛇形绕过赛道全部橙白雪糕筒冲线！碰倒任意雪糕筒立即判负。",
                                (LicenseArchetype::ConeSlalom, false) => "Weave cleanly around every alternating orange-white traffic cone. Hitting any cone = instant DQ!",
                                (LicenseArchetype::PaceCar, true) => "紧跟前方闪灯领航车跑完引导赛段！超越或碰撞领航车立即判负。",
                                (LicenseArchetype::PaceCar, false) => "Shadow the strobe-lit Pace Car through the sector. Passing or hitting the Pace Car = instant DQ!",
                                (_, true) => "内置金牌幽灵车领跑！重撞护栏或驶出赛道超 1.2s 将直接判不合格。全通本级铜/银/金可获赠奖品战车！",
                                (_, false) => "Includes live Gold-pace Ghost! Hard wall hits or cutting off-track >1.2s = instant DQ. Clear all tests for Tier Prize Cars!",
                            }
                            .to_string();
                        }
                        show_contour = contour;
                    } else {
                        for m in &db.missions {
                            let cleared = career.mission_cleared.contains(&m.code);
                            let mut it = GtListItem::simple(
                                format!("M{:02}  {}", m.number, m.title),
                                if zh { "6 车 1 圈超车冲刺" } else { "6-car 1-lap overtake" },
                                if cleared { "CLEARED" } else { "5,000 CR" },
                            );
                            it.right_color = if cleared { grn } else { gld };
                            if cleared { it.badge = Some(("★".into(), grn)); }
                            items.push(it);
                        }
                        detail_title = if zh { "任务简报" } else { "MISSION BRIEF" }.to_string();
                        if let Some(m) = db.missions.get(self.sel.min(db.missions.len().saturating_sub(1))) {
                            detail_note = m.brief.clone();
                        }
                        show_contour = contour;
                    }
                }
                (if zh { "驾照与任务" } else { "LICENSES & MISSIONS" }, if zh { "左右: 切换 B/A/IB/IA/S/任务  A: 开始考试  B: 返回" } else { "L/R: B/A/IB/IA/S/MISSIONS  ENTER/A: START  ESC: BACK" })
            }
            GtSubPage::TrackDay => {
                let cat_tabs = if zh {
                    vec!["全部".into(), "真实赛道".into(), "街道赛".into(), "沙雪拉力".into(), "雨战".into(), "特训".into()]
                } else {
                    vec!["ALL".into(), "CIRCUITS".into(), "CITY".into(), "DIRT/SNOW".into(), "WET".into(), "SPECIAL".into()]
                };
                tabs = Some(GtTabBar { labels: cat_tabs, active: self.tab % 6 });
                let list = self.trackday_courses(courses);
                if list.is_empty() {
                    let mut it = GtListItem::simple(
                        if zh { "当前分类暂无已打包赛道" } else { "No packed courses in this category" },
                        if zh { "请按左右切换分类，或使用 opengt4 pack 打包更多赛道" } else { "Switch category tab or pack more courses via opengt4 pack" },
                        "—",
                    );
                    it.enabled = false;
                    items.push(it);
                } else {
                    for cid in &list {
                        let cname = db.map_or_else(|| cid.clone(), |d| d.course_name(cid, zh).to_string());
                        let cat = classify_course_category(cid);
                        let mut it = GtListItem::simple(
                            cname,
                            cid.clone(),
                            cat.label(zh),
                        );
                        it.right_color = match cat {
                            CourseCategory::Wet => cyn,
                            CourseCategory::DirtSnow => gld,
                            CourseCategory::City => [0.84, 0.72, 1.0, 1.0],
                            _ => grn,
                        };
                        items.push(it);
                    }
                }
                detail_title = if zh { "自由练习 / 赛道日" } else { "TRACK DAY / FREE RUN" }.to_string();
                if let Some(cid) = list.get(self.sel.min(list.len().saturating_sub(1))) {
                    detail_lines.push((
                        if zh { "赛道" } else { "CIRCUIT" }.into(),
                        db.map_or_else(|| cid.clone(), |d| d.course_name(cid, zh).to_string()),
                        wht,
                    ));
                    detail_lines.push((
                        if zh { "类型" } else { "TYPE" }.into(),
                        classify_course_category(cid).label(zh).into(),
                        cyn,
                    ));
                    detail_note = if zh {
                        "使用当前生涯主力战车与调校进入无限制自由练车与计时测试。"
                    } else {
                        "Drive your active career car with full tuning setup in open Free Run track sessions."
                    }
                    .to_string();
                }
                show_contour = contour;
                (
                    if zh { "赛道巡礼 · 自由练车" } else { "WORLD CIRCUITS · FREE RUN" },
                    if zh { "左右: 切换分类  A: 上赛道练车  B: 返回地图" } else { "L/R: CATEGORY  ENTER/A: DRIVE  ESC: BACK" },
                )
            }
            GtSubPage::ReplayTheater => {
                if self.replays_cache.is_empty() {
                    let mut it = GtListItem::simple(
                        if zh { "暂无保存的比赛回放" } else { "No saved race replays yet" },
                        if zh { "在比赛中按暂停 -> 即时回放，或完赛后自动保存在这里" } else { "Use Pause -> Instant Replay or finish any race to auto-save here" },
                        "—",
                    );
                    it.enabled = false;
                    items.push(it);
                } else {
                    for rp in &self.replays_cache {
                        let cname = db.map_or_else(
                            || rp.course_id.clone(),
                            |d| d.course_name(&rp.course_id, zh).to_string(),
                        );
                        let title = if rp.label == "_latest" {
                            if zh { format!("最新比赛 · {cname}") } else { format!("LATEST RACE · {cname}") }
                        } else {
                            format!("{} · {cname}", rp.label)
                        };
                        let m = (rp.duration_sec / 60.0).floor() as u32;
                        let s = rp.duration_sec - m as f32 * 60.0;
                        let dur_s = format!("{m}:{s:04.1}");
                        let sub = if zh {
                            format!("{} 台车 · {} 圈 · {} KB", rp.car_ids.len(), rp.lap_count.max(1), (rp.file_bytes / 1024).max(1))
                        } else {
                            format!("{} cars · {} lap(s) · {} KB", rp.car_ids.len(), rp.lap_count.max(1), (rp.file_bytes / 1024).max(1))
                        };
                        let mut it = GtListItem::simple(title, sub, dur_s);
                        it.right_color = cyn;
                        if rp.label == "_latest" {
                            it.badge = Some((if zh { "新" } else { "NEW" }.into(), gld));
                        }
                        items.push(it);
                    }
                }
                detail_title = if zh { "重播剧院 · TV 转播机位" } else { "REPLAY THEATRE · TV BROADCAST" }.to_string();
                if let Some(rp) = self.replays_cache.get(self.sel.min(self.replays_cache.len().saturating_sub(1))) {
                    detail_lines.push((
                        if zh { "赛道" } else { "COURSE" }.into(),
                        db.map_or_else(|| rp.course_id.clone(), |d| d.course_name(&rp.course_id, zh).to_string()),
                        wht,
                    ));
                    if let Some(first_car) = rp.car_ids.first() {
                        detail_lines.push((
                            if zh { "主视角车" } else { "LEAD CAR" }.into(),
                            car_name_short(db, first_car, zh),
                            cyn,
                        ));
                    }
                    detail_lines.push((
                        if zh { "时长" } else { "DURATION" }.into(),
                        format!("{:.1} s", rp.duration_sec),
                        gld,
                    ));
                    detail_note = if zh {
                        "支持 REP4 原盘电视转播机位、慢放/快进、时间轴拖动、按圈跳转与多车声浪切换。"
                    } else {
                        "Supports disc REP4 broadcast TV cameras, slow-mo/FF, scrubbing, lap jump & per-car engine audio."
                    }
                    .to_string();
                } else {
                    detail_note = if zh {
                        "完成任意比赛或暂停选择「即时回放」后，回放会自动保存在这里供随时观看。"
                    } else {
                        "Complete any race or select Instant Replay from the pause menu to record into Replay Theatre."
                    }
                    .to_string();
                }
                (
                    if zh { "重播剧院" } else { "REPLAY THEATRE" },
                    if zh { "A/回车: 观看回放  X/F: 删除  B: 返回地图" } else { "ENTER/A: WATCH REPLAY  F/X: DELETE  ESC: BACK" },
                )
            }
            GtSubPage::Controls => {
                for i in 0..BIND_COUNT {
                    let listening = self.listening_bind == Some(i);
                    let mut it = GtListItem::simple(
                        KeyBindings::label(i, zh),
                        "",
                        if listening { "[ ... ]".into() } else { format!("[ {} ]", scancode_name(keybinds.codes[i])) },
                    );
                    it.right_color = if listening { gld } else { cyn };
                    items.push(it);
                }
                detail_title = if zh { "手柄说明" } else { "CONTROLS" }.to_string();
                detail_note = if zh { "手柄默认支持（A/R2 油门、X/L2 刹车、B 手刹、Y 视角、Start 暂停）。" } else { "Gamepad works automatically (A/R2 gas, X/L2 brake, B handbrake, Y cam, Start pause)." }.to_string();
                (if zh { "按键设置" } else { "CONTROLS" }, if zh { "A/回车: 修改按键  F/X: 恢复默认  B: 返回" } else { "ENTER: REBIND  F: RESET DEFAULTS  ESC: BACK" })
            }
        };

        let clamped_sel = self.sel.min(items.len().saturating_sub(1));
        GtModeFrame {
            zh,
            credits: career.credits,
            day: career.day,
            aspec: career.aspec_points,
            bspec: career.bspec_skill.round() as u32,
            license_lvl: career.license_level(db),
            active_car_label: active_label_buf.as_str(),
            active_car_ps: active_tuned.map(|s| s.horsepower_ps()),
            active_car_kg: active_tuned.map(|s| s.mass_kg.round() as u32),
            page: self.page,
            title,
            tabs,
            items,
            selected: clamped_sel,
            cursor_row_smooth: self.cursor_row_smooth,
            detail_title,
            detail_lines,
            detail_note,
            course_contour: show_contour,
            toast: self.toast.as_ref().map(|(m, e, _)| (m.as_str(), *e)),
            hint,
        }
    }
}

pub fn resolve_playable_course(raw_code: &str, available: &[String]) -> (String, bool) {
    if available.iter().any(|c| c == raw_code) {
        return (raw_code.to_string(), true);
    }
    if let Some(base) = raw_code.strip_prefix("r_") {
        if available.iter().any(|c| c == base) {
            return (base.to_string(), true);
        }
    }
    if available.is_empty() {
        return (raw_code.to_string(), false);
    }
    let mut h = 0x811c_9dc5u32;
    for b in raw_code.bytes() {
        h ^= u32::from(b);
        h = h.wrapping_mul(0x0100_0193);
    }
    (available[(h as usize) % available.len()].clone(), false)
}

fn nav_list(sel: &mut usize, len: usize, up: bool, down: bool, step: usize) {
    if len == 0 {
        *sel = 0;
        return;
    }
    if up {
        *sel = (*sel + len - (step % len)) % len;
    } else if down {
        *sel = (*sel + step) % len;
    }
}

fn medal_badge(m: u8) -> (&'static str, [f32; 4]) {
    match m {
        1 => ("G", [1.0, 0.82, 0.22, 1.0]),
        2 => ("S", [0.80, 0.84, 0.90, 1.0]),
        _ => ("B", [0.84, 0.56, 0.34, 1.0]),
    }
}

fn drivetrain_str(code: u8) -> &'static str {
    match code {
        0 => "FR",
        1 => "FF",
        2 => "AWD",
        3 => "MR",
        4 => "RR",
        _ => "FR",
    }
}

fn car_name_short(db: Option<&SpecDatabase>, car_id: &str, zh: bool) -> String {
    db.map_or_else(|| car_id.to_string(), |d| d.car_name(car_id, zh, true).to_string())
}
