//! Zero-dependency JSON persistence for user preferences and per-course best laps.
//!
//! Stored at `$GIZLET_SAVE_DIR/save.json` on Gizlet OS (or `$XDG_CONFIG_HOME/opengt4/save.json`
//! / `$HOME/.config/opengt4/save.json` on desktop). Missing or malformed files fall back
//! cleanly to defaults so launching is never blocked.

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use opengt4_sim::career::{CareerState, OwnedCar, PART_COUNT};

pub const SAVE_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq)]
pub struct BestLapRecord {
    pub seconds: f32,
    pub car_id: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SaveData {
    pub version: u32,
    pub render_scale: Option<f32>,
    pub lang: Option<String>,
    pub auto_tx: Option<bool>,
    pub difficulty: Option<String>,
    pub abs_enabled: Option<bool>,
    pub tcs_enabled: Option<bool>,
    pub muted: Option<bool>,
    pub camera_mode: Option<String>,
    pub quality: Option<String>,
    pub mirror: Option<bool>,
    pub best_laps: BTreeMap<String, BestLapRecord>,
    pub keybinds: BTreeMap<String, String>,
    pub career: Option<CareerState>,
}

impl Default for SaveData {
    fn default() -> Self {
        Self {
            version: SAVE_VERSION,
            render_scale: None,
            lang: None,
            auto_tx: None,
            difficulty: None,
            abs_enabled: None,
            tcs_enabled: None,
            muted: None,
            camera_mode: None,
            quality: None,
            mirror: None,
            best_laps: BTreeMap::new(),
            keybinds: BTreeMap::new(),
            career: None,
        }
    }
}

pub fn default_save_path() -> Option<PathBuf> {
    if let Ok(dir) = env::var("GIZLET_SAVE_DIR") {
        let trimmed = dir.trim();
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed).join("save.json"));
        }
    }
    if let Ok(dir) = env::var("XDG_CONFIG_HOME") {
        let trimmed = dir.trim();
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed).join("opengt4").join("save.json"));
        }
    }
    if let Ok(home) = env::var("HOME") {
        let trimmed = home.trim();
        if !trimmed.is_empty() {
            return Some(
                PathBuf::from(trimmed)
                    .join(".config")
                    .join("opengt4")
                    .join("save.json"),
            );
        }
    }
    None
}

impl SaveData {
    pub fn load(path: &Path) -> Self {
        let Ok(text) = fs::read_to_string(path) else {
            return Self::default();
        };
        Self::from_json(&text).unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("create save dir {}: {e}", parent.display()))?;
            }
        }
        let json = self.to_json();
        let mut tmp = path.as_os_str().to_os_string();
        tmp.push(".tmp");
        let tmp_path = PathBuf::from(tmp);
        fs::write(&tmp_path, json.as_bytes())
            .map_err(|e| format!("write {}: {e}", tmp_path.display()))?;
        fs::rename(&tmp_path, path)
            .map_err(|e| format!("rename {} -> {}: {e}", tmp_path.display(), path.display()))
    }

    /// Record a completed lap time for `course_id`. Returns `true` if it is a new best.
    pub fn record_best_lap(&mut self, course_id: &str, seconds: f32, car_id: &str) -> bool {
        if course_id.is_empty() || !seconds.is_finite() || seconds <= 1.0 || seconds > 86_400.0 {
            return false;
        }
        let is_better = self
            .best_laps
            .get(course_id)
            .is_none_or(|prev| seconds < prev.seconds);
        if is_better {
            self.best_laps.insert(
                course_id.to_string(),
                BestLapRecord {
                    seconds,
                    car_id: car_id.to_string(),
                },
            );
        }
        is_better
    }

    pub fn to_json(&self) -> String {
        let mut out = String::with_capacity(512);
        out.push_str("{\n");
        let _ = writeln!(out, "  \"version\": {},", self.version.max(SAVE_VERSION));
        if let Some(sc) = self.render_scale.filter(|v| v.is_finite()) {
            let _ = writeln!(out, "  \"render_scale\": {:.2},", sc.clamp(0.5, 1.0));
        }
        if let Some(ref s) = self.lang {
            let _ = writeln!(out, "  \"lang\": \"{}\",", escape_str(s));
        }
        if let Some(b) = self.auto_tx {
            let _ = writeln!(out, "  \"auto_tx\": {b},");
        }
        if let Some(ref s) = self.difficulty {
            let _ = writeln!(out, "  \"difficulty\": \"{}\",", escape_str(s));
        }
        if let Some(b) = self.abs_enabled {
            let _ = writeln!(out, "  \"abs_enabled\": {b},");
        }
        if let Some(b) = self.tcs_enabled {
            let _ = writeln!(out, "  \"tcs_enabled\": {b},");
        }
        if let Some(b) = self.muted {
            let _ = writeln!(out, "  \"muted\": {b},");
        }
        if let Some(ref s) = self.camera_mode {
            let _ = writeln!(out, "  \"camera_mode\": \"{}\",", escape_str(s));
        }
        if let Some(ref s) = self.quality {
            let _ = writeln!(out, "  \"quality\": \"{}\",", escape_str(s));
        }
        if let Some(b) = self.mirror {
            let _ = writeln!(out, "  \"mirror\": {b},");
        }
        out.push_str("  \"best_laps\": {");
        let finite_laps: Vec<(&String, &BestLapRecord)> = self
            .best_laps
            .iter()
            .filter(|(_, r)| r.seconds.is_finite())
            .collect();
        if !finite_laps.is_empty() {
            out.push('\n');
            let len = finite_laps.len();
            for (idx, (course_id, rec)) in finite_laps.into_iter().enumerate() {
                let comma = if idx + 1 < len { "," } else { "" };
                let _ = writeln!(
                    out,
                    "    \"{}\": {{ \"seconds\": {:.4}, \"car_id\": \"{}\" }}{comma}",
                    escape_str(course_id),
                    rec.seconds,
                    escape_str(&rec.car_id)
                );
            }
            out.push_str("  }");
        } else {
            out.push('}');
        }
        if !self.keybinds.is_empty() {
            out.push_str(",\n  \"keybinds\": {");
            for (i, (k, v)) in self.keybinds.iter().enumerate() {
                if i > 0 { out.push_str(", "); }
                let _ = write!(out, "\"{}\": \"{}\"", escape_str(k), escape_str(v));
            }
            out.push('}');
        }
        if let Some(ref c) = self.career {
            out.push_str(",\n  \"career\": ");
            write_career_json(&mut out, c);
        }
        out.push_str("\n}\n");
        out
    }

    pub fn from_json(src: &str) -> Option<Self> {
        let mut parser = Parser::new(src);
        let root = parser.parse_value()?;
        let JsonVal::Obj(map) = root else {
            return None;
        };
        let mut data = Self::default();
        if let Some(JsonVal::Num(n)) = map.get("version") {
            if n.is_finite() && *n >= 1.0 && *n <= 1000.0 {
                data.version = *n as u32;
            }
        }
        if let Some(JsonVal::Num(n)) = map.get("render_scale") {
            if n.is_finite() {
                data.render_scale = Some((*n as f32).clamp(0.5, 1.0));
            }
        }
        if let Some(JsonVal::Str(s)) = map.get("lang") {
            data.lang = Some(s.clone());
        }
        if let Some(JsonVal::Bool(b)) = map.get("auto_tx") {
            data.auto_tx = Some(*b);
        }
        if let Some(JsonVal::Str(s)) = map.get("difficulty") {
            data.difficulty = Some(s.clone());
        }
        if let Some(JsonVal::Bool(b)) = map.get("abs_enabled") {
            data.abs_enabled = Some(*b);
        }
        if let Some(JsonVal::Bool(b)) = map.get("tcs_enabled") {
            data.tcs_enabled = Some(*b);
        }
        if let Some(JsonVal::Bool(b)) = map.get("muted") {
            data.muted = Some(*b);
        }
        if let Some(JsonVal::Str(s)) = map.get("camera_mode") {
            data.camera_mode = Some(s.clone());
        }
        if let Some(JsonVal::Str(s)) = map.get("quality") {
            data.quality = Some(s.clone());
        }
        if let Some(JsonVal::Bool(b)) = map.get("mirror") {
            data.mirror = Some(*b);
        }
        if let Some(JsonVal::Obj(laps)) = map.get("best_laps") {
            for (cid, val) in laps {
                if let JsonVal::Obj(entry) = val {
                    if let Some(JsonVal::Num(sec)) = entry.get("seconds") {
                        let car_id = match entry.get("car_id") {
                            Some(JsonVal::Str(s)) => s.clone(),
                            _ => String::new(),
                        };
                        let sec_f = *sec as f32;
                        if sec_f.is_finite() && sec_f > 1.0 && sec_f <= 86_400.0 && !cid.is_empty()
                        {
                            data.best_laps.insert(
                                cid.clone(),
                                BestLapRecord {
                                    seconds: sec_f,
                                    car_id,
                                },
                            );
                        }
                    }
                }
            }
        }
        if let Some(JsonVal::Obj(kb)) = map.get("keybinds") {
            for (k, v) in kb {
                if let JsonVal::Str(s) = v {
                    if !k.is_empty() && !s.is_empty() {
                        data.keybinds.insert(k.clone(), s.clone());
                    }
                }
            }
        }
        if let Some(JsonVal::Obj(co)) = map.get("career") {
            data.career = Some(parse_career_json(co));
        }
        Some(data)
    }
}

fn write_u8_map(out: &mut String, m: &BTreeMap<String, u8>) {
    out.push('{');
    for (i, (k, v)) in m.iter().enumerate() {
        if i > 0 { out.push(','); }
        let _ = write!(out, "\"{}\":{v}", escape_str(k));
    }
    out.push('}');
}

fn write_str_set(out: &mut String, s: &BTreeSet<String>) {
    out.push('[');
    for (i, k) in s.iter().enumerate() {
        if i > 0 { out.push(','); }
        let _ = write!(out, "\"{}\"", escape_str(k));
    }
    out.push(']');
}

fn write_career_json(out: &mut String, c: &CareerState) {
    let _ = write!(
        out,
        "{{\"credits\":{},\"day\":{},\"next_uid\":{},\"aspec_points\":{},\"bspec_skill\":{},\"active_car\":{},\"garage\":[",
        c.credits, c.day, c.next_uid, c.aspec_points, c.bspec_skill, c.active_car
    );
    for (i, g) in c.garage.iter().enumerate() {
        if i > 0 { out.push(','); }
        let _ = write!(
            out,
            "{{\"uid\":{},\"car_id\":\"{}\",\"paint_idx\":{},\"mileage_km\":{},\"oil_health\":{},\"cleanliness\":{},\"chassis_wear\":{},\"rear_wing\":{},\"parts\":[",
            g.uid, escape_str(&g.car_id), g.paint_idx, g.mileage_km, g.oil_health, g.cleanliness, g.chassis_wear, g.rear_wing
        );
        for (pi, &pv) in g.parts.iter().enumerate() {
            if pi > 0 { out.push(','); }
            let _ = write!(out, "{pv}");
        }
        let _ = write!(
            out,
            "],\"tire_owned\":{},\"tire_equipped\":{},\"final_drive_x100\":{},\"df_front\":{},\"df_rear\":{},\"spring_x10\":{},\"lsd_pct\":{}}}",
            g.tire_owned, g.tire_equipped, g.final_drive_x100, g.df_front, g.df_rear, g.spring_x10, g.lsd_pct
        );
    }
    out.push_str("],\"event_trophies\":");
    write_u8_map(out, &c.event_trophies);
    out.push_str(",\"series_cleared\":");
    write_str_set(out, &c.series_cleared);
    out.push_str(",\"license_medals\":");
    write_u8_map(out, &c.license_medals);
    out.push_str(",\"mission_cleared\":");
    write_str_set(out, &c.mission_cleared);
    out.push('}');
}

fn j_u64(m: &BTreeMap<String, JsonVal>, k: &str, def: u64) -> u64 {
    match m.get(k) {
        Some(JsonVal::Num(n)) if n.is_finite() && *n >= 0.0 => *n as u64,
        _ => def,
    }
}

fn j_f32(m: &BTreeMap<String, JsonVal>, k: &str, def: f32) -> f32 {
    match m.get(k) {
        Some(JsonVal::Num(n)) if n.is_finite() => *n as f32,
        _ => def,
    }
}

fn j_bool(m: &BTreeMap<String, JsonVal>, k: &str, def: bool) -> bool {
    match m.get(k) {
        Some(JsonVal::Bool(b)) => *b,
        _ => def,
    }
}

fn parse_u8_map(val: Option<&JsonVal>) -> BTreeMap<String, u8> {
    let mut out = BTreeMap::new();
    if let Some(JsonVal::Obj(m)) = val {
        for (k, v) in m {
            if let JsonVal::Num(n) = v {
                if n.is_finite() && *n >= 0.0 && *n <= 255.0 {
                    out.insert(k.clone(), *n as u8);
                }
            }
        }
    }
    out
}

fn parse_str_set(val: Option<&JsonVal>) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    if let Some(JsonVal::Arr(arr)) = val {
        for v in arr {
            if let JsonVal::Str(s) = v {
                if !s.is_empty() {
                    out.insert(s.clone());
                }
            }
        }
    }
    out
}

fn parse_career_json(m: &BTreeMap<String, JsonVal>) -> CareerState {
    let def = CareerState::default();
    let mut garage = Vec::new();
    if let Some(JsonVal::Arr(arr)) = m.get("garage") {
        for item in arr {
            let JsonVal::Obj(gm) = item else { continue };
            let Some(JsonVal::Str(car_id)) = gm.get("car_id") else { continue };
            if car_id.is_empty() { continue; }
            let mut car = OwnedCar::new_car(
                j_u64(gm, "uid", garage.len() as u64 + 1) as u32,
                car_id.clone(),
                j_u64(gm, "paint_idx", 0) as u16,
            );
            car.mileage_km = j_f32(gm, "mileage_km", 0.0).clamp(0.0, 9_999_999.0);
            car.oil_health = j_f32(gm, "oil_health", 0.9).clamp(0.0, 1.0);
            car.cleanliness = j_f32(gm, "cleanliness", 1.0).clamp(0.0, 1.0);
            car.chassis_wear = j_f32(gm, "chassis_wear", 0.0).clamp(0.0, 1.0);
            car.rear_wing = j_bool(gm, "rear_wing", false);
            if let Some(JsonVal::Arr(pa)) = gm.get("parts") {
                for (i, pv) in pa.iter().take(PART_COUNT).enumerate() {
                    if let JsonVal::Num(n) = pv {
                        if n.is_finite() && *n >= 0.0 && *n <= 10.0 {
                            car.parts[i] = *n as u8;
                        }
                    }
                }
            }
            car.tire_owned = j_u64(gm, "tire_owned", u64::from(car.tire_owned)) as u16 | (1 << 2);
            car.tire_equipped = (j_u64(gm, "tire_equipped", 2) as u8).min(8);
            car.final_drive_x100 = j_u64(gm, "final_drive_x100", 0).min(650) as u16;
            car.df_front = j_u64(gm, "df_front", 0).min(30) as u8;
            car.df_rear = j_u64(gm, "df_rear", 0).min(30) as u8;
            car.spring_x10 = j_u64(gm, "spring_x10", 10).clamp(7, 17) as u8;
            car.lsd_pct = j_u64(gm, "lsd_pct", 25).min(100) as u8;
            garage.push(car);
        }
    }
    let active_car = if garage.is_empty() {
        0
    } else {
        (j_u64(m, "active_car", 0) as usize).min(garage.len() - 1)
    };
    CareerState {
        credits: j_u64(m, "credits", def.credits),
        day: (j_u64(m, "day", u64::from(def.day)) as u32).max(1),
        next_uid: (j_u64(m, "next_uid", garage.len() as u64 + 1) as u32).max(1),
        aspec_points: j_u64(m, "aspec_points", 0) as u32,
        bspec_skill: j_f32(m, "bspec_skill", 0.0).clamp(0.0, 10_000.0),
        active_car,
        garage,
        event_trophies: parse_u8_map(m.get("event_trophies")),
        series_cleared: parse_str_set(m.get("series_cleared")),
        license_medals: parse_u8_map(m.get("license_medals")),
        mission_cleared: parse_str_set(m.get("mission_cleared")),
    }
}

fn escape_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out
}

enum JsonVal {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<JsonVal>),
    Obj(BTreeMap<String, JsonVal>),
}

struct Parser<'a> {
    src: &'a [u8],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn new(s: &'a str) -> Self {
        Self {
            src: s.as_bytes(),
            pos: 0,
        }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.src.len()
            && matches!(self.src[self.pos], b' ' | b'\t' | b'\r' | b'\n')
        {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.src.get(self.pos).copied()
    }

    fn parse_value(&mut self) -> Option<JsonVal> {
        self.parse_value_depth(0)
    }

    fn parse_value_depth(&mut self, depth: usize) -> Option<JsonVal> {
        if depth > 16 {
            return None;
        }
        self.skip_ws();
        match self.peek()? {
            b'{' => self.parse_object(depth + 1),
            b'[' => self.parse_array(depth + 1),
            b'"' => self.parse_string().map(JsonVal::Str),
            b't' => self.expect_bytes(b"true").map(|()| JsonVal::Bool(true)),
            b'f' => self.expect_bytes(b"false").map(|()| JsonVal::Bool(false)),
            b'n' => self.expect_bytes(b"null").map(|()| JsonVal::Null),
            b'-' | b'0'..=b'9' => self.parse_number().map(JsonVal::Num),
            _ => None,
        }
    }

    fn expect_bytes(&mut self, lit: &[u8]) -> Option<()> {
        if self.src.get(self.pos..self.pos + lit.len()) == Some(lit) {
            self.pos += lit.len();
            Some(())
        } else {
            None
        }
    }

    fn parse_object(&mut self, depth: usize) -> Option<JsonVal> {
        self.pos += 1; // '{'
        let mut map = BTreeMap::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Some(JsonVal::Obj(map));
        }
        loop {
            self.skip_ws();
            let key = self.parse_string()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return None;
            }
            self.pos += 1;
            let val = self.parse_value_depth(depth)?;
            map.insert(key, val);
            self.skip_ws();
            match self.peek()? {
                b',' => self.pos += 1,
                b'}' => {
                    self.pos += 1;
                    return Some(JsonVal::Obj(map));
                }
                _ => return None,
            }
        }
    }

    fn parse_array(&mut self, depth: usize) -> Option<JsonVal> {
        self.pos += 1; // '['
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Some(JsonVal::Arr(items));
        }
        loop {
            items.push(self.parse_value_depth(depth)?);
            self.skip_ws();
            match self.peek()? {
                b',' => self.pos += 1,
                b']' => {
                    self.pos += 1;
                    return Some(JsonVal::Arr(items));
                }
                _ => return None,
            }
        }
    }

    fn parse_string(&mut self) -> Option<String> {
        if self.peek() != Some(b'"') {
            return None;
        }
        self.pos += 1;
        let mut out = String::new();
        while self.pos < self.src.len() {
            let b = self.src[self.pos];
            if b == b'"' {
                self.pos += 1;
                return Some(out);
            }
            if b == b'\\' {
                self.pos += 1;
                let esc = *self.src.get(self.pos)?;
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\u{0008}'),
                    b'f' => out.push('\u{000C}'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let hex = std::str::from_utf8(self.src.get(self.pos..self.pos + 4)?).ok()?;
                        let code = u16::from_str_radix(hex, 16).ok()?;
                        self.pos += 4;
                        if let Some(ch) = char::from_u32(code as u32) {
                            out.push(ch);
                        }
                    }
                    _ => return None,
                }
            } else {
                let rest = std::str::from_utf8(&self.src[self.pos..]).ok()?;
                let ch = rest.chars().next()?;
                out.push(ch);
                self.pos += ch.len_utf8();
            }
        }
        None
    }

    fn parse_number(&mut self) -> Option<f64> {
        let start = self.pos;
        while self.pos < self.src.len()
            && matches!(
                self.src[self.pos],
                b'0'..=b'9' | b'-' | b'+' | b'.' | b'e' | b'E'
            )
        {
            self.pos += 1;
        }
        let slice = std::str::from_utf8(&self.src[start..self.pos]).ok()?;
        slice.parse::<f64>().ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_data_json_round_trip_and_escapes() {
        let mut s = SaveData {
            version: SAVE_VERSION,
            render_scale: Some(0.60),
            lang: Some("zh".to_string()),
            auto_tx: Some(false),
            difficulty: Some("hard".to_string()),
            abs_enabled: Some(true),
            tcs_enabled: Some(false),
            muted: Some(true),
            camera_mode: Some("hood".to_string()),
            quality: Some("balanced".to_string()),
            mirror: Some(true),
            best_laps: BTreeMap::new(),
            ..Default::default()
        };
        assert!(s.record_best_lap("track_a", 64.2185, "car_01"));
        assert!(!s.record_best_lap("track_a", 65.0, "car_02"));
        assert!(s.record_best_lap("track_a", 62.5, "car\"03\\x"));
        assert!(s.record_best_lap("track_b", 101.75, "car_04"));
        assert!(!s.record_best_lap("track_bad", 0.0, "car_04"));

        let json = s.to_json();
        let parsed = SaveData::from_json(&json).expect("valid JSON");
        assert_eq!(parsed.version, SAVE_VERSION);
        assert_eq!(parsed.render_scale, Some(0.60));
        assert_eq!(parsed.lang.as_deref(), Some("zh"));
        assert_eq!(parsed.auto_tx, Some(false));
        assert_eq!(parsed.difficulty.as_deref(), Some("hard"));
        assert_eq!(parsed.abs_enabled, Some(true));
        assert_eq!(parsed.tcs_enabled, Some(false));
        assert_eq!(parsed.muted, Some(true));
        assert_eq!(parsed.camera_mode.as_deref(), Some("hood"));
        assert_eq!(parsed.best_laps.len(), 2);
        let a = &parsed.best_laps["track_a"];
        assert!((a.seconds - 62.5).abs() < 1e-3);
        assert_eq!(a.car_id, "car\"03\\x");
        assert!((parsed.best_laps["track_b"].seconds - 101.75).abs() < 1e-3);
    }

    #[test]
    fn corrupt_or_empty_json_returns_defaults() {
        assert!(SaveData::from_json("{not valid").is_none());
        assert!(SaveData::from_json("[]").is_none());
        let empty = SaveData::from_json("{}").unwrap();
        assert_eq!(empty, SaveData::default());
        let missing = SaveData::load(Path::new("/nonexistent/opengt4_missing_save.json"));
        assert_eq!(missing, SaveData::default());
    }

    #[test]
    fn career_and_keybinds_round_trip() {
        let mut c = CareerState::default();
        c.credits = 24_500;
        c.day = 9;
        c.aspec_points = 120;
        c.bspec_skill = 35.5;
        c.buy_car("demo_01", 8_000, 2).unwrap();
        c.garage[0].parts[0] = 2;
        c.garage[0].rear_wing = true;
        c.garage[0].final_drive_x100 = 415;
        c.event_trophies.insert("am_cup_0001".to_string(), 1);
        c.series_cleared.insert("am_cup".to_string());
        c.license_medals.insert("l0b0001".to_string(), 2);
        c.mission_cleared.insert("m01".to_string());
        let mut s = SaveData::default();
        s.keybinds.insert("nos".to_string(), "LSHIFT".to_string());
        s.career = Some(c.clone());
        let parsed = SaveData::from_json(&s.to_json()).expect("valid JSON");
        assert_eq!(parsed.keybinds.get("nos").map(String::as_str), Some("LSHIFT"));
        assert_eq!(parsed.career, Some(c));
    }
}
