//! `SpecDB` (`GTID` / `GTDB` / `SDB`) and `RText` (`RT03`) metadata readers.
//!
//! Discovers database directories dynamically from the mounted asset source so
//! regional and modded discs work without hardcoded region paths.

use std::collections::HashMap;

use crate::{AssetSource, Error, Result};

const GTID_MAGIC: &[u8; 4] = b"GTID";
const GTDB_MAGIC: &[u8; 4] = b"GTDB";
const RT03_MAGIC: &[u8; 4] = b"RT03";
const GTST_MAGIC: &[u8; 4] = b"GTST";

#[derive(Debug, Clone)]
pub struct IdIndexEntry {
    pub row_id: u32,
    pub label: String,
}

#[derive(Debug, Clone)]
pub struct DbTableHeader {
    pub flags: u16,
    pub header_type: u16,
    pub row_count: u32,
    pub row_size: u32,
}

#[derive(Debug, Clone, Default)]
pub struct SpecDbSummary {
    pub db_dir: String,
    pub generic_cars: Vec<IdIndexEntry>,
    pub courses: Vec<IdIndexEntry>,
    pub string_db_count: usize,
    pub rtext_files: Vec<String>,
}

/// Decoded `GTDB` table supporting LSB-first Huffman decoding, base-row
/// bitmask deltas, and duplicate `row_id`s (used by variation tables).
#[derive(Debug, Clone)]
pub struct GtdbTable {
    pub header: DbTableHeader,
    pub rows: Vec<(u32, Vec<u8>)>,
    by_id: HashMap<u32, Vec<usize>>,
}

impl GtdbTable {
    /// Parse and decompress all rows of a `GTDB` binary table.
    pub fn parse(data: &[u8]) -> Result<Self> {
        let header = parse_gtdb_header(data)?;
        if header.header_type != 8 {
            return Err(Error::Format(format!(
                "unsupported GTDB header_type {}",
                header.header_type
            )));
        }
        let rcnt = header.row_count as usize;
        let rsz = header.row_size as usize;
        if rsz == 0 || rsz > 65_536 {
            return Err(Error::Format(format!("invalid GTDB row_size {rsz}")));
        }

        let map_end = 16usize
            .checked_add(
                rcnt.checked_mul(8)
                    .ok_or_else(|| Error::Format("GTDB row count overflow".to_string()))?,
            )
            .ok_or_else(|| Error::Format("GTDB index overflow".to_string()))?;
        if map_end + 8 > data.len() {
            return Err(Error::Format("GTDB index truncated".to_string()));
        }

        let mut index = Vec::with_capacity(rcnt);
        for i in 0..rcnt {
            let off = 16 + i * 8;
            let rid = read_u32(data, off);
            let rel = read_u32(data, off + 4) as usize;
            index.push((rid, rel));
        }

        // Huffman dictionary section: [hsz: u32][hcnt: u32][lut: 256*(sym,len)][entries: hcnt*8].
        let hsz = read_u32(data, map_end) as usize;
        let hcnt = read_u32(data, map_end + 4) as usize;
        let base_pos = map_end
            .checked_add(hsz)
            .ok_or_else(|| Error::Format("GTDB Huffman size overflow".to_string()))?;
        if hsz < 8 + 512 || base_pos + 8 > data.len() {
            return Err(Error::Format("GTDB Huffman section truncated".to_string()));
        }
        let entries_start = map_end + 8 + 512;
        let entries_end = entries_start
            .checked_add(
                hcnt.checked_mul(8)
                    .ok_or_else(|| Error::Format("GTDB Huffman entry overflow".to_string()))?,
            )
            .ok_or_else(|| Error::Format("GTDB Huffman entry end overflow".to_string()))?;
        if entries_end > base_pos {
            return Err(Error::Format("GTDB Huffman entries exceed section".to_string()));
        }

        let mut lut = [(0u8, 0u8); 256];
        for (i, slot) in lut.iter_mut().enumerate() {
            *slot = (data[map_end + 8 + i * 2], data[map_end + 8 + i * 2 + 1]);
        }
        let mut long_codes: Vec<(u8, u8, u32)> = Vec::new();
        for i in 0..hcnt {
            let eo = entries_start + i * 8;
            let bit_len = data[eo];
            let sym = data[eo + 1];
            let code = read_u32(data, eo + 4);
            if bit_len > 8 && bit_len <= 32 {
                long_codes.push((bit_len, sym, code));
            }
        }

        // Base-row template section: [bsz: u32][bcnt: u32][bcnt * rsz bytes].
        let bsz = read_u32(data, base_pos) as usize;
        let bcnt = read_u32(data, base_pos + 4) as usize;
        let data_pos = base_pos
            .checked_add(bsz)
            .ok_or_else(|| Error::Format("GTDB base section overflow".to_string()))?;
        let base_data_end = (base_pos + 8)
            .checked_add(
                bcnt.checked_mul(rsz)
                    .ok_or_else(|| Error::Format("GTDB base rows overflow".to_string()))?,
            )
            .ok_or_else(|| Error::Format("GTDB base rows end overflow".to_string()))?;
        if bsz < 8 || base_data_end > data_pos || data_pos > data.len() {
            return Err(Error::Format("GTDB base section truncated".to_string()));
        }
        let base_slice = |bi: usize| -> Result<&[u8]> {
            if bi >= bcnt {
                return Err(Error::Format(format!(
                    "GTDB base row index {bi} out of range ({bcnt})"
                )));
            }
            let s = base_pos + 8 + bi * rsz;
            Ok(&data[s..s + rsz])
        };

        let mask_len = rsz.div_ceil(8);
        let mut rows = Vec::with_capacity(rcnt);
        let mut by_id: HashMap<u32, Vec<usize>> = HashMap::with_capacity(rcnt);
        let mut syms: Vec<u8> = Vec::with_capacity(rsz + mask_len + 2);

        for (rid, rel) in index {
            let mut p = data_pos
                .checked_add(rel)
                .ok_or_else(|| Error::Format("GTDB row offset overflow".to_string()))?;
            if p >= data.len() {
                return Err(Error::Format("GTDB row offset out of bounds".to_string()));
            }
            let mut ns = data[p] as usize;
            p += 1;
            if ns >= 0x80 {
                if p >= data.len() {
                    return Err(Error::Format("GTDB row varint truncated".to_string()));
                }
                ns = ((ns & 0x7f) << 8) | (data[p] as usize);
                p += 1;
            }
            if ns == 0 {
                let row_idx = rows.len();
                rows.push((rid, vec![0u8; rsz]));
                by_id.entry(rid).or_default().push(row_idx);
                continue;
            }

            syms.clear();
            let mut bitbuf: u64 = 0;
            let mut nbits: u32 = 0;
            for _ in 0..ns {
                while nbits < 32 && p < data.len() {
                    bitbuf |= (data[p] as u64) << nbits;
                    nbits += 8;
                    p += 1;
                }
                let (sym, bl) = lut[(bitbuf & 0xff) as usize];
                if bl != 0 {
                    let b = bl as u32;
                    if nbits < b {
                        return Err(Error::Format("GTDB Huffman bitstream truncated".to_string()));
                    }
                    bitbuf >>= b;
                    nbits -= b;
                    syms.push(sym);
                } else {
                    let mut matched = None;
                    for &(lbl, lsym, lcode) in &long_codes {
                        let b = lbl as u32;
                        if nbits >= b {
                            let mask = if b == 32 { u32::MAX as u64 } else { (1u64 << b) - 1 };
                            if (bitbuf & mask) == lcode as u64 {
                                bitbuf >>= b;
                                nbits -= b;
                                matched = Some(lsym);
                                break;
                            }
                        }
                    }
                    let Some(s) = matched else {
                        return Err(Error::Format("GTDB Huffman code not found".to_string()));
                    };
                    syms.push(s);
                }
            }

            let hdr = syms[0];
            let row = if hdr & 0x80 != 0 {
                let mut out = base_slice((hdr & 0x7f) as usize)?.to_vec();
                if syms.len() < 1 + mask_len {
                    return Err(Error::Format("GTDB diff mask truncated".to_string()));
                }
                let mask = &syms[1..1 + mask_len];
                let mut si = 1 + mask_len;
                for (bi, byte) in out.iter_mut().enumerate().take(rsz) {
                    if mask[bi >> 3] & (1 << (bi & 7)) != 0 {
                        if si >= syms.len() {
                            return Err(Error::Format("GTDB diff payload truncated".to_string()));
                        }
                        *byte = syms[si];
                        si += 1;
                    }
                }
                out
            } else if syms.len() >= 1 + rsz {
                syms[1..1 + rsz].to_vec()
            } else {
                base_slice(hdr as usize)?.to_vec()
            };

            let row_idx = rows.len();
            rows.push((rid, row));
            by_id.entry(rid).or_default().push(row_idx);
        }

        Ok(Self {
            header,
            rows,
            by_id,
        })
    }

    pub fn get(&self, row_id: u32) -> Option<&[u8]> {
        self.by_id
            .get(&row_id)
            .and_then(|v| v.first())
            .map(|&i| self.rows[i].1.as_slice())
    }

    pub fn get_all(&self, row_id: u32) -> Vec<&[u8]> {
        self.by_id
            .get(&row_id)
            .map(|v| v.iter().map(|&i| self.rows[i].1.as_slice()).collect())
            .unwrap_or_default()
    }
}

/// Decoded factory vehicle specification and localized names from `SpecDB`.
#[derive(Debug, Clone, Default)]
pub struct CarSpecRecord {
    pub model_code: String,
    pub label: String,
    pub name_en: String,
    pub short_en: String,
    pub name_zh: String,
    pub short_zh: String,
    pub paints_en: Vec<String>,
    pub paints_zh: Vec<String>,
    pub displacement: String,
    pub layout: String,
    pub valvetrain: String,
    pub aspiration: String,
    pub peak_ps_rpm: String,
    pub peak_tq_rpm: String,
    pub peak_ps: u16,
    /// Peak torque in `0.01 kg·m` (may be `0` on some vintage entries).
    pub peak_torque_kgm_x100: u16,
    pub redline_rpm: u16,
    pub rev_limit_rpm: u16,
    /// Factory dyno curve pairs `(rpm, torque_kgm_x100)`.
    pub torque_curve: Vec<(u16, u16)>,
    pub length_mm: u16,
    pub height_mm: u16,
    pub wheelbase_mm: u16,
    pub mass_kg: u16,
    /// Outer tire-sidewall width at front/rear axles from `CHASSIS.dbt` (mm).
    pub front_width_mm: u16,
    pub rear_width_mm: u16,
    /// Stock chassis ride height from `CHASSIS.dbt` (mm).
    pub ride_height_mm: u16,
    /// Stock tire outer diameter & section width decoded from `FRONTTIRE`/`REARTIRE` → `TIRESIZE.dbt` (mm).
    pub front_tire_diam_mm: u16,
    pub rear_tire_diam_mm: u16,
    pub front_tire_width_mm: u16,
    pub rear_tire_width_mm: u16,
    /// `0=FR, 1=FF, 2=AWD, 3=MR, 4=RR`.
    pub drivetrain_code: u8,
    pub gear_ratios_x1000: [u16; 7],
    pub gear_count: u8,
    pub reverse_ratio_x1000: u16,
    pub final_drive_x1000: u16,
    /// Five-digit `ENGN` bank ID from `ENGINE.dbt` (`sound/engine/{:05}`).
    pub sound_id: u16,
    /// Dealership price in credits from `GENERIC_CAR.dbt` (`0` = prize/unlisted).
    pub price_cr: u32,
    /// Model year from `GENERIC_CAR.dbt`.
    pub year: u16,
    /// Country code byte from `GENERIC_CAR.dbt`.
    pub country_code: u8,
    /// Manufacturer ID byte from `GENERIC_CAR.dbt`.
    pub maker_id: u8,
    /// Tuner ID from `GENERIC_CAR.dbt`.
    pub tuner_id: u16,
    /// Resolved manufacturer/tuner display label.
    pub maker_name: String,
}

#[derive(Debug, Clone)]
pub struct CourseSpecRecord {
    pub code: String,
    pub name_en: String,
    pub name_zh: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum EventHallKind {
    Beginner,
    Professional,
    Extreme,
    Regional,
    Rally,
    Endurance,
    OneMake,
}

impl EventHallKind {
    pub const ALL: [Self; 7] = [
        Self::Beginner,
        Self::Professional,
        Self::Extreme,
        Self::Regional,
        Self::Rally,
        Self::Endurance,
        Self::OneMake,
    ];

    pub fn label(self, zh: bool) -> &'static str {
        match (self, zh) {
            (Self::Beginner, false) => "BEGINNER",
            (Self::Beginner, true) => "新手赛事",
            (Self::Professional, false) => "PRO",
            (Self::Professional, true) => "专业赛事",
            (Self::Extreme, false) => "EXTREME",
            (Self::Extreme, true) => "极限赛事",
            (Self::Regional, false) => "REGIONAL",
            (Self::Regional, true) => "地区锦标",
            (Self::Rally, false) => "RALLY",
            (Self::Rally, true) => "拉力赛",
            (Self::Endurance, false) => "ENDURANCE",
            (Self::Endurance, true) => "耐力赛",
            (Self::OneMake, false) => "ONE-MAKE",
            (Self::OneMake, true) => "单一品牌",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DrivetrainReq {
    #[default]
    Any,
    Fr,
    Ff,
    Awd,
    Mr,
    Rr,
}

impl DrivetrainReq {
    pub fn matches(self, code: u8) -> bool {
        match self {
            Self::Any => true,
            Self::Fr => code == 0,
            Self::Ff => code == 1,
            Self::Awd => code == 2,
            Self::Mr => code == 3,
            Self::Rr => code == 4,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Any => "ANY",
            Self::Fr => "FR",
            Self::Ff => "FF",
            Self::Awd => "AWD",
            Self::Mr => "MR",
            Self::Rr => "RR",
        }
    }
}

#[derive(Debug, Clone)]
pub struct RaceEventRecord {
    pub code: String,
    pub series_code: String,
    pub round: u8,
    pub hall: EventHallKind,
    pub name_en: String,
    pub name_zh: String,
    pub info_zh: String,
    pub course_code: String,
    pub laps: u8,
    pub entry_count: u8,
    pub prize_cr: [u32; 3],
    pub license_req: u8,
    pub drivetrain_req: DrivetrainReq,
    /// `0=Any, 1=NA, 2=Turbo/SC`.
    pub aspiration_req: u8,
    /// AI strength percentage (`60..=110`).
    pub ai_level: u8,
}

impl RaceEventRecord {
    pub fn display_name(&self, zh: bool) -> String {
        let base = if zh && !self.name_zh.is_empty() {
            &self.name_zh
        } else {
            &self.name_en
        };
        if self.round > 0 {
            format!("{base} R{}", self.round)
        } else {
            base.to_string()
        }
    }
}

#[derive(Debug, Clone)]
pub struct LicenseTestRecord {
    pub code: String,
    /// `0=B, 1=A, 2=IB, 3=IA, 4=S, 5=C` (coffee-break cone challenges, outside license level).
    pub tier: u8,
    pub number: u8,
    pub name_en: String,
    pub name_zh: String,
    pub course_code: String,
    /// Validated race settings. Older packs may lack the section selector.
    pub settings: Option<LicenseSettings>,
    /// `[gold, silver, bronze]` in seconds. Zero bronze denotes an untimed completion.
    pub medal_times_sec: Option<[f32; 3]>,
    /// Disc loaner car (`GENERIC_CAR` label) from the test's parameter or parts entry.
    pub loaner_car_label: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LicenseFinish {
    KnockDown(u8),
    Stop,
    Sector,
    Lap,
    GuideLap,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LicenseSettings {
    pub finish: LicenseFinish,
    /// Zero for standing starts.
    pub start_speed_kmh: u8,
    /// Course-local section selector. Full laps use the grid instead.
    pub section: Option<u8>,
}

impl LicenseSettings {
    fn decode(row: &[u8]) -> Option<Self> {
        let finish = match *row.get(68)? {
            1 => LicenseFinish::Stop,
            2 => LicenseFinish::Sector,
            3 if row[67] == 0 && row.get(117).is_some_and(|&n| n > 0) => {
                LicenseFinish::KnockDown(row[117])
            }
            3 => LicenseFinish::Lap,
            6 if row[62] == 2 => LicenseFinish::GuideLap,
            _ => return None,
        };
        let start_speed_kmh = match (row[64], row[66]) {
            (1, 0) => 0,
            (3, speed @ 1..=254) => speed,
            _ => return None,
        };
        let section = row.get(137).copied().filter(|&id| id != u8::MAX);
        Some(Self {
            finish,
            start_speed_kmh,
            section,
        })
    }
}

/// `DEFAULT_PARAM` label prefix for the license test code.
pub fn license_param_key(code: &str) -> Option<String> {
    let (code, _, number) = parse_license_race_label(code)?;
    Some(format!("gt4lcnspr{}{:02}", code.get(1..3)?, number))
}

pub fn license_loaner_from_param_label<'a>(code: &str, label: &'a str) -> Option<&'a str> {
    let key = license_param_key(code)?;
    label
        .strip_prefix(&key)?
        .strip_prefix('_')
        .filter(|car| !car.is_empty())
}

/// Index both tables once, preferring the parameter record when both are present.
/// Split only the first underscore. Some car labels start with an underscore.
fn license_loaners(parts: &[IdIndexEntry], params: &[IdIndexEntry]) -> HashMap<String, String> {
    let mut cars = HashMap::new();
    for (entries, prefix) in [(parts, "gt4lcnspt"), (params, "gt4lcnspr")] {
        for row in entries {
            let Some((key, car)) = row
                .label
                .strip_prefix(prefix)
                .and_then(|s| s.split_once('_'))
            else {
                continue;
            };
            if key.len() == 4 && !car.is_empty() {
                cars.insert(format!("gt4lcnspr{key}"), car.to_owned());
            }
        }
    }
    cars
}

/// `RACE` stores minutes and seconds in three adjacent pairs, with the three
/// little-endian millisecond fields earlier in the row. Validate in integer ms.
pub fn decode_license_medal_times(row: &[u8]) -> Option<[f32; 3]> {
    let pairs = row.get(118..124)?;
    let mut times = [0u32; 3];
    for (i, pair) in pairs.chunks_exact(2).enumerate() {
        let ms = read_u16(row, 26 + 2 * i);
        if pair[1] >= 60 || ms >= 1000 {
            return None;
        }
        times[i] = (u32::from(pair[0]) * 60 + u32::from(pair[1])) * 1000 + u32::from(ms);
    }
    let [gold, silver, bronze] = times;
    if gold == 0 || silver < gold || (bronze != 0 && bronze < silver) {
        return None;
    }
    Some(times.map(|t| t as f32 / 1000.0))
}

impl LicenseTestRecord {
    pub fn tier_label(tier: u8) -> &'static str {
        match tier {
            0 => "B",
            1 => "A",
            2 => "IB",
            3 => "IA",
            5 => "C",
            _ => "S",
        }
    }

    pub fn display_name(&self, zh: bool) -> String {
        let nm = if zh && !self.name_zh.is_empty() {
            &self.name_zh
        } else {
            &self.name_en
        };
        format!("{}-{:02} {}", Self::tier_label(self.tier), self.number, nm)
    }
}

#[derive(Debug, Clone)]
pub struct MissionRecord {
    pub number: u8,
    pub code: String,
    pub title: String,
    pub brief: String,
}

/// Decoded per-car aftermarket tuning part from `SpecDB` `.dbt` tables.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpecPartInfo {
    /// `0=Turbo, 1=SC, 2=NA, 3=Muffler, 4=ECU, 5=IC, 6=Port, 7=Balance, 8=Disp, 9=Weight, 10=Brake, 11=Susp, 12=LSD, 13=NOS`.
    pub slot: u8,
    pub stage: u8,
    pub price_cr: u32,
    /// Power percentage (`100` = `1.00x`).
    pub power_pct: u16,
    /// Mass percentage (`100` = `1.00x`).
    pub mass_pct: u8,
}

/// Joined `SpecDB` catalog loaded dynamically from a user-supplied asset source.
#[derive(Debug, Clone, Default)]
pub struct SpecDatabase {
    pub db_dir: String,
    pub cars: HashMap<String, CarSpecRecord>,
    pub courses: HashMap<String, CourseSpecRecord>,
    pub tuners: HashMap<String, String>,
    pub events: Vec<RaceEventRecord>,
    pub licenses: Vec<LicenseTestRecord>,
    pub missions: Vec<MissionRecord>,
    pub part_catalogs: HashMap<String, Vec<SpecPartInfo>>,
}

impl SpecDatabase {
    /// Discover and load `SpecDB` tables if `specdb/<name>/GENERIC_CAR.idi` exists.
    pub fn load(source: &AssetSource) -> Result<Option<Self>> {
        let Some(marker) = source
            .list_paths()
            .iter()
            .find(|p| p.starts_with("specdb/") && p.ends_with("/GENERIC_CAR.idi"))
        else {
            return Ok(None);
        };
        let db_dir = marker.trim_end_matches("/GENERIC_CAR.idi").to_string();

        let read_gtid = |name: &str| -> Option<Vec<IdIndexEntry>> {
            let bytes = source.read_file(&format!("{db_dir}/{name}")).ok()?;
            parse_gtid(&bytes).ok()
        };
        let read_gtdb = |name: &str| -> Option<GtdbTable> {
            let bytes = source.read_file(&format!("{db_dir}/{name}")).ok()?;
            GtdbTable::parse(&bytes).ok()
        };
        let read_sdb = |name: &str| -> Vec<String> {
            source
                .read_file(&format!("{db_dir}/{name}"))
                .ok()
                .and_then(|b| parse_gtst(&b).ok())
                .unwrap_or_default()
        };

        let Some(generic_cars) = read_gtid("GENERIC_CAR.idi") else {
            return Ok(None);
        };
        let all_db_files: Vec<&str> = source
            .list_paths()
            .iter()
            .filter_map(|p| p.strip_prefix(&format!("{db_dir}/")))
            .collect();

        const EN_LANGS: &[&str] = &[
            "american", "british", "english", "french", "german", "italian", "spanish",
            "japanese", "big5", "korean",
        ];
        const CJK_LANGS: &[&str] = &["big5", "japanese", "korean", "chinese"];

        let en_lang = pick_specdb_region(&all_db_files, "_StrDB.sdb", EN_LANGS)
            .or_else(|| pick_specdb_region(&all_db_files, ".dbt", EN_LANGS))
            .unwrap_or("american");
        let zh_lang = pick_specdb_region(&all_db_files, "_StrDB.sdb", CJK_LANGS);

        let en_strings = read_sdb(&format!("{en_lang}_StrDB.sdb"));
        let zh_strings = zh_lang
            .map(|l| read_sdb(&format!("{l}_StrDB.sdb")))
            .unwrap_or_default();
        let uni_strings = read_sdb("UnistrDB.sdb");

        let car_name_en = read_gtdb(&format!("CAR_NAME_{en_lang}.dbt"))
            .or_else(|| find_any_gtdb(&all_db_files, "CAR_NAME_", ".dbt", &read_gtdb));
        let car_name_zh = zh_lang.and_then(|l| read_gtdb(&format!("CAR_NAME_{l}.dbt")));

        // Discover vehicle variation mapping across ANY regional disc (US/JP/PAL/Asia/KR).
        let var_lang = EN_LANGS
            .iter()
            .copied()
            .chain(CJK_LANGS.iter().copied())
            .find(|l| {
                all_db_files.contains(&format!("CAR_VARIATION_{l}.dbt").as_str())
                    && all_db_files.contains(&format!("VARIATION{l}.idi").as_str())
            })
            .unwrap_or(en_lang);
        let car_var = read_gtdb(&format!("CAR_VARIATION_{var_lang}.dbt"))
            .or_else(|| find_any_gtdb(&all_db_files, "CAR_VARIATION_", ".dbt", &read_gtdb));
        let var_en = read_gtdb(&format!("VARIATION{en_lang}.dbt"))
            .or_else(|| read_gtdb(&format!("VARIATION{var_lang}.dbt")));
        let var_zh = zh_lang.and_then(|l| read_gtdb(&format!("VARIATION{l}.dbt")));
        let var_idi: HashMap<u32, String> = read_gtid(&format!("VARIATION{var_lang}.idi"))
            .or_else(|| {
                all_db_files
                    .iter()
                    .find(|f| f.starts_with("VARIATION") && f.ends_with(".idi"))
                    .and_then(|f| read_gtid(f))
            })
            .unwrap_or_default()
            .into_iter()
            .map(|e| (e.row_id, e.label))
            .collect();

        let eng_idx = index_by_label(read_gtid("ENGINE.idi"));
        let ch_idx = index_by_label(read_gtid("CHASSIS.idi"));
        let dt_idx = index_by_label(read_gtid("DRIVETRAIN.idi"));
        let ge_idx = index_by_label(read_gtid("GEAR.idi"));
        let eng_tbl = read_gtdb("ENGINE.dbt");
        let ch_tbl = read_gtdb("CHASSIS.dbt");
        let dt_tbl = read_gtdb("DRIVETRAIN.dbt");
        let ge_tbl = read_gtdb("GEAR.dbt");
        let gc_tbl = read_gtdb("GENERIC_CAR.dbt");
        let ft_tbl = read_gtdb("FRONTTIRE.dbt");
        let rt_tbl = read_gtdb("REARTIRE.dbt");
        let ts_tbl = read_gtdb("TIRESIZE.dbt");
        let index_tire_by_car = |entries: Option<Vec<IdIndexEntry>>, prefix: &str| {
            let mut map: HashMap<String, u32> = HashMap::new();
            if let Some(es) = entries {
                for e in es {
                    if let Some(rest) = e.label.strip_prefix(prefix) {
                        if let Some((car_lbl, suffix)) = rest.rsplit_once('_') {
                            if suffix == "a" || !map.contains_key(car_lbl) {
                                map.insert(car_lbl.to_string(), e.row_id);
                            }
                        }
                    }
                }
            }
            map
        };
        let ft_by_car = index_tire_by_car(read_gtid("FRONTTIRE.idi"), "ft_");
        let rt_by_car = index_tire_by_car(read_gtid("REARTIRE.idi"), "rt_");
        let decode_tire_mm = |row_id: u32, tbl: Option<&GtdbTable>| -> Option<(u16, u16)> {
            let r = tbl?.get(row_id)?;
            if r.len() < 4 {
                return None;
            }
            let ts_id = read_u32(r, 0);
            let ts = ts_tbl.as_ref()?.get(ts_id)?;
            if ts.len() < 4 {
                return None;
            }
            let aspect_pct = ts[0] as f32 * 5.0;
            let rim_raw = ts[2] as f32;
            let width_mm = ts[3] as f32 * 5.0;
            if width_mm < 20.0 || rim_raw < 5.0 {
                return None;
            }
            let rim_in = if rim_raw >= 80.0 { rim_raw * 0.1 } else { rim_raw };
            let diam_mm = (rim_in * 25.4 + 2.0 * width_mm * (aspect_pct * 0.01)).round();
            if !(300.0..=1500.0).contains(&diam_mm) {
                return None;
            }
            Some((diam_mm as u16, width_mm.round() as u16))
        };

        // Load localized career UI text (`projects/gtmode/*/rtext.rt2`) if present.
        let mut tuners: HashMap<String, String> = HashMap::new();
        let mut event_names: HashMap<String, String> = HashMap::new();
        let mut event_infos: HashMap<String, String> = HashMap::new();
        let mut license_names: HashMap<String, String> = HashMap::new();
        let mut mission_names: HashMap<String, String> = HashMap::new();
        let mut gtmode_is_cjk = true;
        if let Some(gm_path) = source
            .list_paths()
            .iter()
            .find(|p| p.starts_with("projects/gtmode/") && p.ends_with("/rtext.rt2"))
            .cloned()
        {
            if let Ok(rt_bytes) = source.read_file(&gm_path) {
                let region = gm_path.split('/').nth(2).unwrap_or("").to_ascii_uppercase();
                gtmode_is_cjk = matches!(region.as_str(), "TW" | "CN" | "HK" | "JP" | "KR" | "SC" | "TC");
                for (k, v) in parse_rt03_category(&rt_bytes, "TunerName") {
                    let c = clean_spec_string(&v);
                    if !k.is_empty() && !c.is_empty() {
                        tuners.insert(k, c);
                    }
                }
                for (k, v) in parse_rt03_category(&rt_bytes, "EventName") {
                    let c = clean_spec_string(&v);
                    if !k.is_empty() && !c.is_empty() {
                        event_names.insert(k, c);
                    }
                }
                for (k, v) in parse_rt03_category(&rt_bytes, "EventInfo") {
                    let c = clean_spec_string(&v);
                    if !k.is_empty() && !c.is_empty() {
                        event_infos.insert(k, c);
                    }
                }
                for (k, v) in parse_rt03_category(&rt_bytes, "LicenseName") {
                    let c = clean_spec_string(&v);
                    if !k.is_empty() && !c.is_empty() {
                        license_names.insert(k, c);
                    }
                }
                for (k, v) in parse_rt03_category(&rt_bytes, "MissionName") {
                    let c = clean_spec_string(&v);
                    if !k.is_empty() && !c.is_empty() {
                        mission_names.insert(k, c);
                    }
                }
            }
        }
        let mut tuner_match_list: Vec<(String, String)> = tuners
            .iter()
            .map(|(k, v)| (k.to_ascii_lowercase(), v.clone()))
            .collect();
        tuner_match_list.sort_by(|a, b| b.0.len().cmp(&a.0.len()));

        let mut cars = HashMap::with_capacity(generic_cars.len());
        for gc in generic_cars {
            let rid = gc.row_id;
            let var_id = car_var
                .as_ref()
                .and_then(|t| t.get(rid))
                .filter(|r| r.len() >= 4)
                .map(|r| read_u32(r, 0));
            let Some(vid) = var_id else { continue };
            let Some(vlabel) = var_idi.get(&vid) else {
                continue;
            };
            let model_code = strip_trailing_index(vlabel).to_string();
            if model_code.is_empty() {
                continue;
            }

            let (name_en, short_en) = read_name_pair(car_name_en.as_ref(), rid, &en_strings);
            let (name_zh, short_zh) = read_name_pair(car_name_zh.as_ref(), rid, &zh_strings);
            let paints_en = read_variation_names(var_en.as_ref(), vid, &en_strings);
            let paints_zh = read_variation_names(var_zh.as_ref(), vid, &zh_strings);

            let mut rec = CarSpecRecord {
                model_code: model_code.clone(),
                label: gc.label.clone(),
                name_en: if name_en.is_empty() {
                    title_case_code(&gc.label)
                } else {
                    name_en
                },
                short_en,
                name_zh,
                short_zh,
                paints_en,
                paints_zh,
                displacement: String::new(),
                layout: String::new(),
                valvetrain: String::new(),
                aspiration: String::new(),
                peak_ps_rpm: String::new(),
                peak_tq_rpm: String::new(),
                peak_ps: 0,
                peak_torque_kgm_x100: 0,
                redline_rpm: 0,
                rev_limit_rpm: 0,
                torque_curve: Vec::new(),
                length_mm: 0,
                height_mm: 0,
                wheelbase_mm: 0,
                mass_kg: 0,
                front_width_mm: 0,
                rear_width_mm: 0,
                ride_height_mm: 0,
                front_tire_diam_mm: 0,
                rear_tire_diam_mm: 0,
                front_tire_width_mm: 0,
                rear_tire_width_mm: 0,
                drivetrain_code: 0,
                gear_ratios_x1000: [0; 7],
                gear_count: 0,
                reverse_ratio_x1000: 0,
                final_drive_x1000: 0,
                sound_id: 0,
                price_cr: 0,
                year: 0,
                country_code: 0,
                maker_id: 0,
                tuner_id: 0,
                maker_name: String::new(),
            };
            if let Some(r) = gc_tbl.as_ref().and_then(|t| t.get(rid)) {
                if r.len() >= 18 {
                    rec.price_cr = read_u32(r, 8);
                    rec.year = read_u16(r, 12);
                    rec.country_code = r[14];
                    rec.maker_id = r[15];
                    rec.tuner_id = read_u16(r, 16);
                }
            }
            rec.maker_name = infer_maker_name(&rec.name_en, &tuner_match_list);

            let eng_key = format!("en_{}_a", gc.label);
            if let (Some(&erid), Some(tbl)) = (eng_idx.get(&eng_key), eng_tbl.as_ref()) {
                if let Some(r) = tbl.get(erid) {
                    if r.len() >= 86 {
                        rec.displacement = str_at(&uni_strings, read_u32(r, 0));
                        rec.layout = str_at(&uni_strings, read_u32(r, 4));
                        rec.valvetrain = str_at(&uni_strings, read_u32(r, 8));
                        rec.aspiration = str_at(&uni_strings, read_u32(r, 12));
                        rec.peak_ps_rpm = str_at(&uni_strings, read_u32(r, 16));
                        rec.peak_tq_rpm = str_at(&uni_strings, read_u32(r, 20));
                        rec.sound_id = read_u16(r, 24);
                        rec.peak_ps = read_u16(r, 26);
                        rec.peak_torque_kgm_x100 = read_u16(r, 28);
                        rec.redline_rpm = (r[80] as u16) * 100;
                        rec.rev_limit_rpm = (r[81] as u16) * 100;
                        let cc = (r[84] as usize).min(25);
                        for i in 0..cc {
                            let tq_off = (15 + i) * 2;
                            let rpm_off = 85 + i;
                            if tq_off + 2 <= r.len() && rpm_off < r.len() {
                                let rpm = (r[rpm_off] as u16) * 100;
                                let tq = read_u16(r, tq_off);
                                if rpm > 0 && tq > 0 {
                                    rec.torque_curve.push((rpm, tq));
                                }
                            }
                        }
                    }
                }
            }

            let ch_key = format!("ch_{}_a", gc.label);
            if let (Some(&crid), Some(tbl)) = (ch_idx.get(&ch_key), ch_tbl.as_ref()) {
                if let Some(r) = tbl.get(crid) {
                    if r.len() >= 8 {
                        rec.length_mm = read_u16(r, 0);
                        rec.height_mm = read_u16(r, 2);
                        rec.wheelbase_mm = read_u16(r, 4);
                        rec.mass_kg = read_u16(r, 6);
                    }
                    if r.len() >= 32 {
                        rec.front_width_mm = read_u16(r, 18);
                        rec.rear_width_mm = read_u16(r, 20);
                        rec.ride_height_mm = read_u16(r, 30);
                    }
                }
            }
            if let Some(&frid) = ft_by_car.get(&gc.label) {
                if let Some((d, w)) = decode_tire_mm(frid, ft_tbl.as_ref()) {
                    rec.front_tire_diam_mm = d;
                    rec.front_tire_width_mm = w;
                }
            }
            if let Some(&rrid) = rt_by_car.get(&gc.label) {
                if let Some((d, w)) = decode_tire_mm(rrid, rt_tbl.as_ref()) {
                    rec.rear_tire_diam_mm = d;
                    rec.rear_tire_width_mm = w;
                }
            }

            let dt_key = format!("dt_{}_a", gc.label);
            if let (Some(&drid), Some(tbl)) = (dt_idx.get(&dt_key), dt_tbl.as_ref()) {
                if let Some(r) = tbl.get(drid) {
                    if r.len() >= 17 {
                        rec.drivetrain_code = r[16];
                    }
                }
            }

            let ge_key = format!("ge_{}_a", gc.label);
            if let (Some(&grid), Some(tbl)) = (ge_idx.get(&ge_key), ge_tbl.as_ref()) {
                if let Some(r) = tbl.get(grid) {
                    if r.len() >= 38 {
                        for k in 0..7 {
                            rec.gear_ratios_x1000[k] = read_u16(r, k * 2);
                        }
                        rec.reverse_ratio_x1000 = read_u16(r, 22);
                        rec.final_drive_x1000 = read_u16(r, 24);
                        rec.gear_count = read_u16(r, 36).min(7) as u8;
                    }
                }
            }

            cars.entry(model_code).or_insert(rec);
        }

        let mut courses = HashMap::new();
        if let Some(course_entries) = read_gtid("COURSE.idi") {
            let cn_en = read_gtdb(&format!("COURSE_NAME_{en_lang}.dbt"))
                .or_else(|| find_any_gtdb(&all_db_files, "COURSE_NAME_", ".dbt", &read_gtdb));
            let cn_zh = zh_lang.and_then(|l| read_gtdb(&format!("COURSE_NAME_{l}.dbt")));
            for ce in course_entries {
                let ne = cn_en
                    .as_ref()
                    .and_then(|t| t.get(ce.row_id))
                    .filter(|r| r.len() >= 4)
                    .map(|r| clean_spec_string(&str_at(&en_strings, read_u32(r, 0))))
                    .unwrap_or_default();
                let nz = cn_zh
                    .as_ref()
                    .and_then(|t| t.get(ce.row_id))
                    .filter(|r| r.len() >= 4)
                    .map(|r| clean_spec_string(&str_at(&zh_strings, read_u32(r, 0))))
                    .unwrap_or_default();
                if !ne.is_empty() || !nz.is_empty() {
                    courses.insert(
                        ce.label.clone(),
                        CourseSpecRecord {
                            code: ce.label,
                            name_en: ne,
                            name_zh: nz,
                        },
                    );
                }
            }
        }

        // Overlay full localized course names from `projects/arcade/*/rtext.rt2` (or `gtmode`)
        // `CourseName` RT03 category so all ~110 courses receive real names beyond the 23 legacy
        // `COURSE_NAME_*.dbt` rows.
        let rt_candidate = source
            .list_paths()
            .iter()
            .find(|p| p.starts_with("projects/arcade/") && p.ends_with("/rtext.rt2"))
            .or_else(|| {
                source
                    .list_paths()
                    .iter()
                    .find(|p| p.starts_with("projects/gtmode/") && p.ends_with("/rtext.rt2"))
            })
            .cloned();
        if let Some(rt_path) = rt_candidate {
            if let Ok(rt_bytes) = source.read_file(&rt_path) {
                let region = rt_path.split('/').nth(2).unwrap_or("").to_ascii_uppercase();
                let is_cjk = matches!(region.as_str(), "TW" | "CN" | "HK" | "JP" | "KR" | "SC" | "TC");
                for (key, val) in parse_rt03_category(&rt_bytes, "CourseName") {
                    let clean = clean_spec_string(&val);
                    if key.is_empty() || clean.is_empty() {
                        continue;
                    }
                    let entry = courses.entry(key.clone()).or_insert_with(|| CourseSpecRecord {
                        code: key,
                        name_en: String::new(),
                        name_zh: String::new(),
                    });
                    // Prefer authoritative RT03 UI strings over legacy COURSE_NAME_*.dbt rows.
                    if is_cjk {
                        entry.name_zh = clean;
                    } else {
                        entry.name_en = clean;
                    }
                }
            }
        }

        let mut events = Vec::new();
        let mut licenses = Vec::new();
        let mut missions = Vec::new();
        let crs_by_id: HashMap<u32, String> = read_gtid("COURSE.idi")
            .unwrap_or_default()
            .into_iter()
            .map(|e| (e.row_id, e.label))
            .collect();
        if let (Some(race_idi), Some(race_tbl)) = (read_gtid("RACE.idi"), read_gtdb("RACE.dbt")) {
            let mut series_rounds: HashMap<String, u8> = HashMap::new();
            let mut sorted_races = race_idi;
            sorted_races.sort_by(|a, b| a.label.cmp(&b.label));
            for re in sorted_races {
                let Some(row) = race_tbl.get(re.row_id) else {
                    continue;
                };
                if row.len() < 88 {
                    continue;
                }
                let crs_id = read_u32(row, 0);
                let course_code = crs_by_id.get(&crs_id).cloned().unwrap_or_default();
                if course_code.is_empty() {
                    continue;
                }
                // License tests across supported disc regions.
                if let Some((code, tier, num)) = parse_license_race_label(&re.label) {
                    let loc = license_names.get(code).cloned().unwrap_or_default();
                    let fallback_en =
                        format!("Test {}-{:02}", LicenseTestRecord::tier_label(tier), num);
                    licenses.push(LicenseTestRecord {
                        code: code.to_string(),
                        tier,
                        number: num,
                        name_en: if !gtmode_is_cjk && !loc.is_empty() {
                            loc.clone()
                        } else {
                            fallback_en
                        },
                        name_zh: if gtmode_is_cjk { loc } else { String::new() },
                        course_code,
                        settings: LicenseSettings::decode(row),
                        medal_times_sec: decode_license_medal_times(row)
                            .filter(|t| t[2] > 0.0 || tier == 5),
                        loaner_car_label: None,
                    });
                    continue;
                }
                let Some(hall) = classify_event_hall(&re.label) else {
                    continue;
                };
                let series_code = re
                    .label
                    .rsplit_once('_')
                    .map(|(a, _)| a.to_string())
                    .unwrap_or_else(|| re.label.clone());
                let round_cnt = series_rounds.entry(series_code.clone()).or_insert(0);
                *round_cnt = round_cnt.saturating_add(1);
                let p1 = u32::from(read_u16(row, 32)) * 100;
                let p2 = u32::from(read_u16(row, 34)) * 100;
                let p3 = u32::from(read_u16(row, 36)) * 100;
                let entry_count = row[62].clamp(2, 6);
                let laps = row[67].clamp(1, 200);
                let license_req = row[69].min(5);
                let drivetrain_req = infer_drivetrain_req(&series_code, row[70]);
                let aspiration_req = row[72].min(2);
                let ai_level = if row[87] >= 50 && row[87] <= 120 {
                    row[87]
                } else {
                    88
                };
                let loc_name = event_names.get(&series_code).cloned().unwrap_or_default();
                let loc_info = event_infos.get(&series_code).cloned().unwrap_or_default();
                let fallback_en = title_case_code(
                    series_code
                        .strip_prefix("am_")
                        .or_else(|| series_code.strip_prefix("pr_"))
                        .or_else(|| series_code.strip_prefix("ex_"))
                        .or_else(|| series_code.strip_prefix("en_"))
                        .or_else(|| series_code.strip_prefix("rh_"))
                        .unwrap_or(&series_code),
                );
                events.push(RaceEventRecord {
                    code: re.label,
                    series_code,
                    round: *round_cnt,
                    hall,
                    name_en: if !gtmode_is_cjk && !loc_name.is_empty() {
                        loc_name.clone()
                    } else {
                        fallback_en
                    },
                    name_zh: if gtmode_is_cjk { loc_name } else { String::new() },
                    info_zh: if gtmode_is_cjk { loc_info } else { String::new() },
                    course_code,
                    laps,
                    entry_count,
                    prize_cr: [p1.max(500), p2.max(250), p3.max(100)],
                    license_req,
                    drivetrain_req,
                    aspiration_req,
                    ai_level,
                });
            }
            licenses.sort_by_key(|l| (l.tier, l.number));
            let loaners = license_loaners(
                &read_gtid("DEFAULT_PARTS.idi").unwrap_or_default(),
                &read_gtid("DEFAULT_PARAM.idi").unwrap_or_default(),
            );
            for test in &mut licenses {
                test.loaner_car_label =
                    license_param_key(&test.code).and_then(|key| loaners.get(&key).cloned());
            }
            events.sort_by(|a, b| a.hall.cmp(&b.hall).then_with(|| a.code.cmp(&b.code)));
        }
        for n in 1..=34u8 {
            let ck = format!("COURSE_{n:02}");
            let dk = format!("DOCUMENT_{n:02}");
            if let Some(title) = mission_names.get(&ck) {
                missions.push(MissionRecord {
                    number: n,
                    code: format!("m{n:02}"),
                    title: title.clone(),
                    brief: mission_names.get(&dk).cloned().unwrap_or_default(),
                });
            }
        }

        // Decode per-car aftermarket tuning part prices & multipliers from SpecDB tables.
        let mut part_catalogs: HashMap<String, Vec<SpecPartInfo>> = HashMap::new();
        load_part_tables(&read_gtid, &read_gtdb, &mut part_catalogs);
        for v in part_catalogs.values_mut() {
            v.sort_by_key(|p| (p.slot, p.stage));
        }

        Ok(Some(Self {
            db_dir,
            cars,
            courses,
            tuners,
            events,
            licenses,
            missions,
            part_catalogs,
        }))
    }

    pub fn car(&self, model_code: &str) -> Option<&CarSpecRecord> {
        self.cars.get(model_code)
    }

    pub fn car_name<'a>(&'a self, model_code: &'a str, zh: bool, short: bool) -> &'a str {
        let Some(rec) = self.cars.get(model_code) else {
            return model_code;
        };
        if zh {
            if short && !rec.short_zh.is_empty() {
                return &rec.short_zh;
            }
            if !rec.name_zh.is_empty() {
                return &rec.name_zh;
            }
        }
        if short && !rec.short_en.is_empty() {
            return &rec.short_en;
        }
        if !rec.name_en.is_empty() {
            return &rec.name_en;
        }
        model_code
    }

    pub fn paint_name<'a>(&'a self, model_code: &str, idx: usize, zh: bool) -> Option<&'a str> {
        let rec = self.cars.get(model_code)?;
        let list = if zh && !rec.paints_zh.is_empty() {
            &rec.paints_zh
        } else {
            &rec.paints_en
        };
        list.get(idx)
            .map(String::as_str)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                rec.paints_en
                    .get(idx)
                    .map(String::as_str)
                    .filter(|s| !s.is_empty())
            })
    }

    pub fn course_name(&self, code: &str, zh: bool) -> String {
        if let Some(rec) = self.courses.get(code) {
            if zh && !rec.name_zh.is_empty() {
                return rec.name_zh.clone();
            }
            if !rec.name_en.is_empty() {
                return rec.name_en.clone();
            }
        }
        if let Some(base) = code.strip_prefix("r_") {
            if let Some(rec) = self.courses.get(base) {
                let label = if zh && !rec.name_zh.is_empty() {
                    Some(rec.name_zh.as_str())
                } else if !rec.name_en.is_empty() {
                    Some(rec.name_en.as_str())
                } else {
                    None
                };
                if let Some(l) = label {
                    return if zh {
                        format!("{l} (逆向)")
                    } else {
                        format!("{l} (Reverse)")
                    };
                }
            }
        }
        title_case_code(code)
    }

    pub fn format_engine_summary(&self, model_code: &str) -> Option<String> {
        let rec = self.cars.get(model_code)?;
        let mut parts: Vec<&str> = Vec::new();
        for s in [&rec.displacement, &rec.layout, &rec.aspiration] {
            let t = s.trim();
            if !t.is_empty() && t != "-" {
                parts.push(t);
            }
        }
        if parts.is_empty() {
            None
        } else {
            Some(parts.join(" "))
        }
    }
}

/// Normalize disc backticks, fullwidth ASCII, hyphenation dots, common Latin-1 diacritics
/// (for compact CJK/bitmap fonts without extended Latin glyphs), and repeated whitespace.
pub fn clean_spec_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_ws = true;
    for raw_ch in s.chars() {
        let ch = match raw_ch {
            '\u{3000}' => ' ',
            '`' | '\u{2019}' | '\u{2018}' => '\'',
            '\u{2027}' | '\u{30FB}' => '·',
            '\u{FF01}'..='\u{FF5E}' => char::from_u32(raw_ch as u32 - 0xFEE0).unwrap_or(raw_ch),
            'ä' | 'à' | 'á' | 'â' | 'ã' => 'a',
            'Ä' | 'À' | 'Á' | 'Â' | 'Ã' => 'A',
            'ë' | 'è' | 'é' | 'ê' => 'e',
            'Ë' | 'È' | 'É' | 'Ê' => 'E',
            'ï' | 'ì' | 'í' | 'î' => 'i',
            'Ï' | 'Ì' | 'Í' | 'Î' => 'I',
            'ö' | 'ò' | 'ó' | 'ô' | 'õ' => 'o',
            'Ö' | 'Ò' | 'Ó' | 'Ô' | 'Õ' => 'O',
            'ü' | 'ù' | 'ú' | 'û' => 'u',
            'Ü' | 'Ù' | 'Ú' | 'Û' => 'U',
            'ñ' => 'n',
            'Ñ' => 'N',
            'ç' => 'c',
            'Ç' => 'C',
            other => other,
        };
        if ch.is_whitespace() {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(ch);
            prev_ws = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

/// Convert a snake_case or lowercase asset code into readable Title Case.
pub fn title_case_code(code: &str) -> String {
    let mut out = String::with_capacity(code.len());
    let mut cap_next = true;
    for ch in code.chars() {
        if ch == '_' || ch == '-' || ch == ' ' {
            if !out.ends_with(' ') && !out.is_empty() {
                out.push(' ');
            }
            cap_next = true;
        } else if cap_next {
            for uc in ch.to_uppercase() {
                out.push(uc);
            }
            cap_next = false;
        } else {
            out.push(ch);
        }
    }
    out
}

fn infer_maker_name(name_en: &str, tuners: &[(String, String)]) -> String {
    let lc = name_en.to_ascii_lowercase();
    let compact: String = lc.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    for (k, v) in tuners {
        if k.len() >= 2 && compact.starts_with(k.as_str()) {
            return v.clone();
        }
    }
    name_en
        .split_whitespace()
        .next()
        .unwrap_or("OTHER")
        .to_string()
}

fn classify_event_hall(label: &str) -> Option<EventHallKind> {
    if label.starts_with("am_") {
        Some(EventHallKind::Beginner)
    } else if label.starts_with("pr_") {
        Some(EventHallKind::Professional)
    } else if label.starts_with("ex_") {
        Some(EventHallKind::Extreme)
    } else if label.starts_with("en_") {
        Some(EventHallKind::Endurance)
    } else if label.starts_with("rh_") {
        Some(EventHallKind::Rally)
    } else if label.starts_with("jpr") || label.starts_with("eur") || label.starts_with("usr") {
        Some(EventHallKind::Regional)
    } else if label.starts_with("de_")
        || label.starts_with("fr_")
        || label.starts_with("it_")
        || label.starts_with("jp_")
        || label.starts_with("kr_")
        || label.starts_with("uk_")
        || label.starts_with("us_")
    {
        Some(EventHallKind::OneMake)
    } else {
        None
    }
}

fn infer_drivetrain_req(series_code: &str, raw_byte: u8) -> DrivetrainReq {
    let lc = series_code.to_ascii_lowercase();
    if lc.ends_with("_ff") || lc.contains("_ff_") {
        return DrivetrainReq::Ff;
    }
    if lc.ends_with("_fr") || lc.contains("_fr_") {
        return DrivetrainReq::Fr;
    }
    if lc.ends_with("_4wd") || lc.contains("_4wd_") {
        return DrivetrainReq::Awd;
    }
    if lc.ends_with("_mr") || lc.contains("_mr_") {
        return DrivetrainReq::Mr;
    }
    if lc.ends_with("_rr") || lc.contains("_rr_") {
        return DrivetrainReq::Rr;
    }
    match raw_byte {
        1 => DrivetrainReq::Fr,
        2 => DrivetrainReq::Ff,
        3 => DrivetrainReq::Awd,
        4 => DrivetrainReq::Mr,
        5 => DrivetrainReq::Rr,
        _ => DrivetrainReq::Any,
    }
}

fn parse_part_label<'a>(label: &'a str, prefix: &str) -> Option<(&'a str, u8)> {
    let rest = label.strip_prefix(prefix)?;
    let (car_label, suf) = rest.rsplit_once('_')?;
    if car_label.is_empty() || suf.len() != 1 {
        return None;
    }
    let stage = match suf.as_bytes()[0] {
        b'b' => 1,
        b'c' => 2,
        b'd' => 3,
        b'e' => 4,
        b'f' => 5,
        _ => return None,
    };
    Some((car_label, stage))
}

fn load_part_tables<F, G>(
    read_gtid: &F,
    read_gtdb: &G,
    out: &mut HashMap<String, Vec<SpecPartInfo>>,
) where
    F: Fn(&str) -> Option<Vec<IdIndexEntry>>,
    G: Fn(&str) -> Option<GtdbTable>,
{
    // (table_stem, label_prefix, slot_idx, layout_kind)
    // layout_kind:
    //   0: TURBINEKIT/NATUNE (u32[0]=price, u16[2..4]=pct)
    //   1: MUFFLER/COMPUTER/INTERCOOLER/PORTPOLISH/ENGINEBALANCE/DISPLACEMENT (u16[0..2]=pct, u16[2]=price)
    //   2: SUPERCHARGER (u16[0]=pct, u16[2]=price)
    //   3: LIGHTWEIGHT (u16[1]=price, r[5]=mass_pct)
    //   4: BRAKE/LSD (u16[0]=price)
    //   5: SUSPENSION (u16[6]=price)
    //   6: NOS (u16[1]=price)
    const SPECS: &[(&str, &str, u8, u8)] = &[
        ("TURBINEKIT", "tk_", 0, 0),
        ("SUPERCHARGER", "sc_", 1, 2),
        ("NATUNE", "nt_", 2, 0),
        ("MUFFLER", "mu_", 3, 1),
        ("COMPUTER", "co_", 4, 1),
        ("INTERCOOLER", "ic_", 5, 1),
        ("PORTPOLISH", "pp_", 6, 1),
        ("ENGINEBALANCE", "eb_", 7, 1),
        ("DISPLACEMENT", "ds_", 8, 1),
        ("LIGHTWEIGHT", "lw_", 9, 3),
        ("BRAKE", "br_", 10, 4),
        ("SUSPENSION", "su_", 11, 5),
        ("LSD", "ls_", 12, 4),
        ("NOS", "no_", 13, 6),
    ];
    for &(stem, pref, slot, kind) in SPECS {
        let (Some(idi), Some(tbl)) = (
            read_gtid(&format!("{stem}.idi")),
            read_gtdb(&format!("{stem}.dbt")),
        ) else {
            continue;
        };
        for e in idi {
            let Some((car_label, stage)) = parse_part_label(&e.label, pref) else {
                continue;
            };
            let Some(r) = tbl.get(e.row_id) else { continue };
            let (price_cr, power_pct, mass_pct) = match kind {
                0 if r.len() >= 8 => {
                    let price = read_u32(r, 0);
                    let p_lo = read_u16(r, 4);
                    let p_hi = read_u16(r, 6);
                    let pct = if slot == 0 {
                        if p_hi > 100 && p_hi <= 260 { p_hi } else { p_lo }
                    } else {
                        p_lo
                    };
                    (price, pct.clamp(100, 260), 100)
                }
                1 if r.len() >= 6 => (u32::from(read_u16(r, 4)), read_u16(r, 2).clamp(100, 180), 100),
                2 if r.len() >= 6 => (u32::from(read_u16(r, 4)), read_u16(r, 0).clamp(100, 200), 100),
                3 if r.len() >= 6 => (u32::from(read_u16(r, 2)), 100, r[5].clamp(78, 99)),
                4 if r.len() >= 2 => (u32::from(read_u16(r, 0)), 100, 100),
                5 if r.len() >= 14 => (u32::from(read_u16(r, 12)), 100, 100),
                6 if r.len() >= 4 => (u32::from(read_u16(r, 2)), 100, 100),
                _ => continue,
            };
            out.entry(car_label.to_string()).or_default().push(SpecPartInfo {
                slot,
                stage,
                price_cr,
                power_pct,
                mass_pct,
            });
        }
    }
}

fn index_by_label(entries: Option<Vec<IdIndexEntry>>) -> HashMap<String, u32> {
    entries
        .unwrap_or_default()
        .into_iter()
        .map(|e| (e.label, e.row_id))
        .collect()
}

fn strip_trailing_index(label: &str) -> &str {
    match label.rsplit_once('_') {
        Some((prefix, suffix))
            if !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()) =>
        {
            prefix
        }
        _ => label,
    }
}

fn str_at(table: &[String], idx: u32) -> String {
    table
        .get(idx as usize)
        .map(|s| clean_spec_string(s))
        .unwrap_or_default()
}

fn read_name_pair(table: Option<&GtdbTable>, rid: u32, strings: &[String]) -> (String, String) {
    let Some(row) = table.and_then(|t| t.get(rid)).filter(|r| r.len() >= 8) else {
        return (String::new(), String::new());
    };
    let full = str_at(strings, read_u32(row, 0));
    let short = str_at(strings, read_u32(row, 4));
    (full, short)
}

fn read_variation_names(table: Option<&GtdbTable>, var_id: u32, strings: &[String]) -> Vec<String> {
    let Some(tbl) = table else {
        return Vec::new();
    };
    let mut rows = tbl.get_all(var_id);
    rows.sort_by_key(|r| if r.len() >= 8 { read_u32(r, 4) } else { u32::MAX });
    rows.into_iter()
        .filter(|r| r.len() >= 16)
        .map(|r| str_at(strings, read_u32(r, 12)))
        .collect()
}

#[inline]
fn read_u16(data: &[u8], off: usize) -> u16 {
    u16::from_le_bytes(data[off..off + 2].try_into().unwrap())
}

#[inline]
fn read_u32(data: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(data[off..off + 4].try_into().unwrap())
}

/// Parse a `GTID` label-to-row-ID index table.
pub fn parse_gtid(data: &[u8]) -> Result<Vec<IdIndexEntry>> {
    if data.len() < 16 || &data[0..4] != GTID_MAGIC {
        return Err(Error::Format("invalid GTID header".to_string()));
    }
    let count = u32::from_le_bytes(data[4..8].try_into().unwrap()) as usize;
    let table_end = 16usize
        .checked_add(
            count
                .checked_mul(8)
                .ok_or_else(|| Error::Format("GTID entry count overflow".to_string()))?,
        )
        .ok_or_else(|| Error::Format("GTID offset overflow".to_string()))?;
    if table_end > data.len() {
        return Err(Error::Format("GTID index table truncated".to_string()));
    }

    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let base = 16 + i * 8;
        let str_rel = u32::from_le_bytes(data[base..base + 4].try_into().unwrap()) as usize;
        let row_id = u32::from_le_bytes(data[base + 4..base + 8].try_into().unwrap());
        let pos = table_end.saturating_add(str_rel);
        if pos + 2 > data.len() {
            continue;
        }
        let slen = u16::from_le_bytes(data[pos..pos + 2].try_into().unwrap()) as usize;
        let end = (pos + 2 + slen).min(data.len());
        let raw = &data[pos + 2..end];
        let trimmed = raw.split(|&b| b == 0).next().unwrap_or(raw);
        let label = String::from_utf8_lossy(trimmed).to_string();
        out.push(IdIndexEntry { row_id, label });
    }
    Ok(out)
}

/// Parse the 16-byte header of a `GTDB` table file.
pub fn parse_gtdb_header(data: &[u8]) -> Result<DbTableHeader> {
    if data.len() < 16 || &data[0..4] != GTDB_MAGIC {
        return Err(Error::Format("invalid GTDB header".to_string()));
    }
    Ok(DbTableHeader {
        flags: u16::from_le_bytes(data[4..6].try_into().unwrap()),
        header_type: u16::from_le_bytes(data[6..8].try_into().unwrap()),
        row_count: u32::from_le_bytes(data[8..12].try_into().unwrap()),
        row_size: u32::from_le_bytes(data[12..16].try_into().unwrap()),
    })
}

/// Validate an `RT03` localized text bundle header and return its category count.
pub fn parse_rt03_category_count(data: &[u8]) -> Result<u32> {
    if data.len() < 16 || &data[0..4] != RT03_MAGIC {
        return Err(Error::Format("invalid RT03 header".to_string()));
    }
    Ok(u32::from_le_bytes(data[12..16].try_into().unwrap()))
}

/// Indexed view of all categories and `(key -> localized string)` pairs inside an `RT03` `.rt2` file.
#[derive(Debug, Clone, Default)]
pub struct RTextTable {
    pub categories: HashMap<String, HashMap<String, String>>,
}

impl RTextTable {
    /// Parse every category inside an `RT03` localized text bundle.
    pub fn parse(data: &[u8]) -> Result<Self> {
        let ncat = parse_rt03_category_count(data)? as usize;
        let read_cstr = |off: usize| -> String {
            if off >= data.len() {
                return String::new();
            }
            let end = data[off..].iter().position(|&b| b == 0).unwrap_or(0);
            String::from_utf8_lossy(&data[off..off + end]).into_owned()
        };
        let mut categories = HashMap::with_capacity(ncat.min(4096));
        for i in 0..ncat.min(4096) {
            let Some(o) = 16usize.checked_add(i * 16) else {
                break;
            };
            if o + 16 > data.len() {
                break;
            }
            let cname = read_cstr(read_u32(data, o) as usize);
            let count = read_u32(data, o + 4) as usize;
            let entries_off = read_u32(data, o + 8) as usize;
            let mut map = HashMap::with_capacity(count.min(8192));
            for k in 0..count.min(8192) {
                let Some(eo) = entries_off.checked_add(k * 8) else {
                    break;
                };
                if eo + 8 > data.len() {
                    break;
                }
                let key = read_cstr(read_u32(data, eo) as usize);
                let val = read_cstr(read_u32(data, eo + 4) as usize);
                if !key.is_empty() {
                    map.insert(key, val);
                }
            }
            if !cname.is_empty() {
                categories.insert(cname, map);
            }
        }
        Ok(Self { categories })
    }

    /// Look up `key` inside `category` (also accepting `Project::Category` suffix matches).
    pub fn get(&self, category: &str, key: &str) -> Option<&str> {
        if let Some(v) = self.categories.get(category).and_then(|m| m.get(key)) {
            return Some(v.as_str());
        }
        let suffix = format!("::{category}");
        for (cname, map) in &self.categories {
            if cname.ends_with(&suffix) {
                if let Some(v) = map.get(key) {
                    return Some(v.as_str());
                }
            }
        }
        None
    }

    /// Look up `key` in `category` first, falling back to any category containing `key`.
    pub fn get_or_any(&self, category: &str, key: &str) -> Option<&str> {
        if let Some(v) = self.get(category, key) {
            return Some(v);
        }
        for map in self.categories.values() {
            if let Some(v) = map.get(key) {
                return Some(v.as_str());
            }
        }
        None
    }
}

/// Extract `(key, value)` string pairs from a named category inside an `RT03` `.rt2` bundle.
pub fn parse_rt03_category(data: &[u8], category: &str) -> Vec<(String, String)> {
    let Ok(ncat) = parse_rt03_category_count(data) else {
        return Vec::new();
    };
    let read_cstr = |off: usize| -> String {
        if off >= data.len() {
            return String::new();
        }
        let end = data[off..].iter().position(|&b| b == 0).unwrap_or(0);
        String::from_utf8_lossy(&data[off..off + end]).into_owned()
    };
    let mut out = Vec::new();
    for i in 0..(ncat as usize).min(4096) {
        let Some(o) = 16usize.checked_add(i * 16) else {
            break;
        };
        if o + 16 > data.len() {
            break;
        }
        let name_off = read_u32(data, o) as usize;
        if read_cstr(name_off) != category {
            continue;
        }
        let count = read_u32(data, o + 4) as usize;
        let entries_off = read_u32(data, o + 8) as usize;
        for k in 0..count.min(8192) {
            let Some(eo) = entries_off.checked_add(k * 8) else {
                break;
            };
            if eo + 8 > data.len() {
                break;
            }
            let key = read_cstr(read_u32(data, eo) as usize);
            let val = read_cstr(read_u32(data, eo + 4) as usize);
            if !key.is_empty() {
                out.push((key, val));
            }
        }
        break;
    }
    out
}

/// Parse a `GTST` string table (`*_StrDB.sdb`) into lossy UTF-8 strings.
pub fn parse_gtst(data: &[u8]) -> Result<Vec<String>> {
    if data.len() < 16 || &data[0..4] != GTST_MAGIC {
        return Err(Error::Format("invalid GTST header".to_string()));
    }
    let count = u32::from_le_bytes(data[4..8].try_into().unwrap()) as usize;
    let base = 16usize
        .checked_add(
            count
                .checked_mul(4)
                .ok_or_else(|| Error::Format("GTST count overflow".to_string()))?,
        )
        .ok_or_else(|| Error::Format("GTST offset overflow".to_string()))?;
    if base > data.len() {
        return Err(Error::Format("GTST offset table truncated".to_string()));
    }
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let rel = u32::from_le_bytes(data[16 + i * 4..20 + i * 4].try_into().unwrap()) as usize;
        let pos = base.saturating_add(rel);
        if pos + 2 > data.len() {
            out.push(String::new());
            continue;
        }
        let slen = u16::from_le_bytes(data[pos..pos + 2].try_into().unwrap()) as usize;
        let end = (pos + 2 + slen).min(data.len());
        let raw = &data[pos + 2..end];
        let trimmed = raw.split(|&b| b == 0).next().unwrap_or(raw);
        out.push(String::from_utf8_lossy(trimmed).trim().to_string());
    }
    Ok(out)
}

/// Locate the first `specdb/<name>/GENERIC_CAR.idi` and summarize core indexes.
pub fn load_specdb_summary(source: &AssetSource) -> Result<Option<SpecDbSummary>> {
    let paths = source.list_paths();
    let Some(marker) = paths
        .iter()
        .find(|p| p.starts_with("specdb/") && p.ends_with("/GENERIC_CAR.idi"))
    else {
        return Ok(None);
    };
    let db_dir = marker.trim_end_matches("/GENERIC_CAR.idi").to_string();

    let generic_cars = parse_gtid(&source.read_file(marker)?)?;
    let course_idi = format!("{db_dir}/COURSE.idi");
    let courses = if let Ok(bytes) = source.read_file(&course_idi) {
        parse_gtid(&bytes)?
    } else {
        Vec::new()
    };

    let prefix = format!("{db_dir}/");
    let string_db_count = paths
        .iter()
        .filter(|p| p.starts_with(&prefix) && p.ends_with(".sdb"))
        .count();
    let rtext_files = paths
        .iter()
        .filter(|p| p.starts_with("rtext/") && p.ends_with(".rt2"))
        .cloned()
        .collect();

    Ok(Some(SpecDbSummary {
        db_dir,
        generic_cars,
        courses,
        string_db_count,
        rtext_files,
    }))
}

fn pick_specdb_region<'a>(
    files: &[&str],
    suffix: &str,
    preferred: &[&'a str],
) -> Option<&'a str> {
    for &lang in preferred {
        let target = format!("{lang}{suffix}");
        if files.iter().any(|f| f.eq_ignore_ascii_case(&target)) {
            return Some(lang);
        }
    }
    None
}

fn find_any_gtdb<F: Fn(&str) -> Option<GtdbTable>>(
    files: &[&str],
    prefix: &str,
    suffix: &str,
    reader: &F,
) -> Option<GtdbTable> {
    for &f in files {
        if f.starts_with(prefix) && f.ends_with(suffix) {
            if let Some(t) = reader(f) {
                return Some(t);
            }
        }
    }
    None
}

/// Regional or unprefixed license codes use a two-character class and four digits.
pub fn parse_license_race_label(label: &str) -> Option<(&str, u8, u8)> {
    let rest = match label.len() {
        7 => label,
        9 if matches!(
            label.get(..2)?,
            "jp" | "us" | "eu" | "kr" | "as" | "cn" | "tw"
        ) =>
        {
            &label[2..]
        }
        _ => return None,
    };
    if !rest.starts_with('l') || !rest.get(3..)?.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let tier = match rest.get(1..3)? {
        "0b" => 0,
        "0a" => 1,
        "ib" => 2,
        "ia" => 3,
        "0s" | "0e" => 4,
        "0c" => 5,
        _ => return None,
    };
    let num: u8 = rest[3..].parse().ok()?;
    if (1..=20).contains(&num) {
        Some((rest, tier, num))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_synthetic_gtid() {
        let mut buf = Vec::new();
        buf.extend_from_slice(b"GTID");
        buf.extend_from_slice(&2u32.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(&10u32.to_le_bytes());
        buf.extend_from_slice(&8u32.to_le_bytes());
        buf.extend_from_slice(&25u32.to_le_bytes());
        buf.extend_from_slice(&6u16.to_le_bytes());
        buf.extend_from_slice(b"car_a\0");
        buf.extend_from_slice(&6u16.to_le_bytes());
        buf.extend_from_slice(b"car_b\0");

        let entries = parse_gtid(&buf).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].row_id, 10);
        assert_eq!(entries[0].label, "car_a");
        assert_eq!(entries[1].row_id, 25);
        assert_eq!(entries[1].label, "car_b");
    }

    #[test]
    fn parse_synthetic_gtdb_with_dups_and_long_code() {
        // Prefix-free LSB-first codes:
        //   sym 0x00 -> 0b0        (len 1)
        //   sym 0x80 -> 0b01       (len 2)
        //   sym 0x05 -> 0b011      (len 3)
        //   sym 0xAB -> 0b1_0111_1111 (len 9)
        //   sym 0xCD -> 0b0_0111_1111 (len 9)
        let codes: &[(u8, u8, u32)] = &[
            (1, 0x00, 0b0),
            (2, 0x80, 0b01),
            (3, 0x05, 0b011),
            (9, 0xAB, 0x17F),
            (9, 0xCD, 0x07F),
        ];
        let encode = |syms: &[u8]| -> Vec<u8> {
            let mut out = vec![syms.len() as u8];
            let mut bb: u64 = 0;
            let mut nb: u32 = 0;
            for &s in syms {
                let &(bl, _, c) = codes.iter().find(|e| e.1 == s).unwrap();
                bb |= (c as u64) << nb;
                nb += bl as u32;
                while nb >= 8 {
                    out.push((bb & 0xff) as u8);
                    bb >>= 8;
                    nb -= 8;
                }
            }
            if nb > 0 {
                out.push(bb as u8);
            }
            out
        };

        let r0 = encode(&[0x00]); // exact copy of base[0]
        let r1 = encode(&[0x80, 0x05, 0xAB, 0xCD]); // base[0] with bytes 0 and 2 replaced
        let mut data_sec = Vec::new();
        let off0 = data_sec.len() as u32;
        data_sec.extend_from_slice(&r0);
        let off1 = data_sec.len() as u32;
        data_sec.extend_from_slice(&r1);

        let mut buf = Vec::new();
        buf.extend_from_slice(b"GTDB");
        buf.extend_from_slice(&1u16.to_le_bytes());
        buf.extend_from_slice(&8u16.to_le_bytes());
        buf.extend_from_slice(&2u32.to_le_bytes()); // row_count
        buf.extend_from_slice(&4u32.to_le_bytes()); // row_size
        // Duplicate row_id = 7
        buf.extend_from_slice(&7u32.to_le_bytes());
        buf.extend_from_slice(&off0.to_le_bytes());
        buf.extend_from_slice(&7u32.to_le_bytes());
        buf.extend_from_slice(&off1.to_le_bytes());

        // Huffman section
        let hsz = (8 + 512 + codes.len() * 8) as u32;
        buf.extend_from_slice(&hsz.to_le_bytes());
        buf.extend_from_slice(&(codes.len() as u32).to_le_bytes());
        for v in 0u32..256 {
            let mut found = (0u8, 0u8);
            for &(bl, sym, c) in codes {
                if bl <= 8 && (v & ((1u32 << bl) - 1)) == c {
                    found = (sym, bl);
                    break;
                }
            }
            buf.push(found.0);
            buf.push(found.1);
        }
        for &(bl, sym, c) in codes {
            buf.push(bl);
            buf.push(sym);
            buf.extend_from_slice(&0u16.to_le_bytes());
            buf.extend_from_slice(&c.to_le_bytes());
        }

        // Base rows section (1 base row: [1, 2, 3, 4])
        buf.extend_from_slice(&(8u32 + 4).to_le_bytes());
        buf.extend_from_slice(&1u32.to_le_bytes());
        buf.extend_from_slice(&[1, 2, 3, 4]);
        buf.extend_from_slice(&data_sec);

        let tbl = GtdbTable::parse(&buf).unwrap();
        let all = tbl.get_all(7);
        assert_eq!(all.len(), 2);
        assert_eq!(all[0], &[1, 2, 3, 4]);
        assert_eq!(all[1], &[0xAB, 2, 0xCD, 4]);
    }

    #[test]
    fn clean_and_title_case_helpers() {
        assert_eq!(clean_spec_string("Coupe   Type S  `02 "), "Coupe Type S '02");
        assert_eq!(clean_spec_string("東京Ｒ２４６"), "東京R246");
        assert_eq!(clean_spec_string("Nürburgring"), "Nurburgring");
        assert_eq!(clean_spec_string("A\u{2027}B"), "A·B");
        assert_eq!(title_case_code("coastal_highway_loop"), "Coastal Highway Loop");
        assert_eq!(strip_trailing_index("veh0042_0"), "veh0042");
    }

    #[test]
    fn parse_synthetic_rt03_category() {
        let mut buf = vec![0u8; 0x80];
        buf[0..4].copy_from_slice(b"RT03");
        buf[12..16].copy_from_slice(&1u32.to_le_bytes()); // 1 category
        buf[16..20].copy_from_slice(&0x30u32.to_le_bytes()); // name_off
        buf[20..24].copy_from_slice(&1u32.to_le_bytes()); // count
        buf[24..28].copy_from_slice(&0x20u32.to_le_bytes()); // entries_off
        buf[0x20..0x24].copy_from_slice(&0x40u32.to_le_bytes()); // key_off
        buf[0x24..0x28].copy_from_slice(&0x48u32.to_le_bytes()); // val_off
        buf[0x30..0x3B].copy_from_slice(b"CourseName\0");
        buf[0x40..0x46].copy_from_slice(b"trk_a\0");
        let val = "賽道甲\0".as_bytes();
        buf[0x48..0x48 + val.len()].copy_from_slice(val);
        let pairs = parse_rt03_category(&buf, "CourseName");
        assert_eq!(pairs, vec![("trk_a".to_string(), "賽道甲".to_string())]);
    }

    #[test]
    fn multi_region_license_and_table_resolution() {
        assert_eq!(parse_license_race_label("jpl0b0001"), Some(("l0b0001", 0, 1)));
        assert_eq!(parse_license_race_label("usl0a0004"), Some(("l0a0004", 1, 4)));
        assert_eq!(parse_license_race_label("eul0s0016"), Some(("l0s0016", 4, 16)));
        assert_eq!(parse_license_race_label("krl0c0005"), Some(("l0c0005", 5, 5)));
        assert_eq!(parse_license_race_label("jplib0016"), Some(("lib0016", 2, 16)));
        assert_eq!(parse_license_race_label("jplia0003"), Some(("lia0003", 3, 3)));
        assert_eq!(parse_license_race_label("jpl0m0001"), None);
        assert_eq!(parse_license_race_label("am_sunday_0001"), None);

        let pal_files = ["british_StrDB.sdb", "french_StrDB.sdb", "CAR_VARIATION_british.dbt"];
        assert_eq!(
            pick_specdb_region(&pal_files, "_StrDB.sdb", &["american", "british", "japanese"]),
            Some("british")
        );
        let jp_files = ["japanese_StrDB.sdb", "CAR_VARIATION_japanese.dbt"];
        assert_eq!(
            pick_specdb_region(&jp_files, "_StrDB.sdb", &["american", "british", "japanese"]),
            Some("japanese")
        );
    }

    #[test]
    fn license_loaner_car_comes_from_default_param_label() {
        assert_eq!(license_param_key("l0b0001").as_deref(), Some("gt4lcnspr0b01"));
        assert_eq!(license_param_key("lia0012").as_deref(), Some("gt4lcnspria12"));
        let code = "l0a0007";
        assert_eq!(license_loaner_from_param_label(code, "gt4lcnspr0a07_car_x_01"), Some("car_x_01"));
        assert_eq!(license_loaner_from_param_label(code, "gt4lcnspr0a17_car_x_01"), None);
        assert_eq!(license_loaner_from_param_label(code, "gt4lcnpr0m07r_car_x_01"), None);
        assert_eq!(license_loaner_from_param_label(code, "gt4lcnspr0a07_"), None);
    }

    #[test]
    fn license_settings_and_loaners_use_course_and_parts_records() {
        let mut row = [0u8; 151];
        row[62] = 1;
        row[64] = 3;
        row[66] = 125;
        row[68] = 2;
        row[137] = 3;
        assert_eq!(
            LicenseSettings::decode(&row),
            Some(LicenseSettings {
                finish: LicenseFinish::Sector,
                section: Some(3),
                start_speed_kmh: 125,
            })
        );
        row[68] = 6;
        assert!(LicenseSettings::decode(&row).is_none());
        row[62] = 2;
        row[64] = 1;
        row[66] = 0;
        row[137] = 255;
        let guide = LicenseSettings::decode(&row).unwrap();
        assert_eq!(guide.finish, LicenseFinish::GuideLap);
        assert_eq!(guide.section, None);
        assert_eq!(guide.start_speed_kmh, 0);
        let entry = |label: &str| IdIndexEntry {
            row_id: 0,
            label: label.into(),
        };
        let map = license_loaners(
            &[entry("gt4lcnspt0s16__car_y"), entry("gt4lcnsptib02_old")],
            &[entry("gt4lcnsprib02_car_x"), entry("gt4lcnspr0b03_")],
        );
        assert_eq!(map[&license_param_key("l0s0016").unwrap()], "_car_y");
        assert_eq!(map[&license_param_key("lib0002").unwrap()], "car_x");
        assert_eq!(map.len(), 2);
        assert!(parse_license_race_label("坏l0b001").is_none());
    }

    #[test]
    fn decodes_full_medal_times_without_shifting_or_inventing_bronze() {
        let mut row = [0u8; 151];
        row[118..126].copy_from_slice(&[0, 10, 0, 10, 0, 11, 99, 90]);
        for (i, ms) in [150u16, 400, 300].into_iter().enumerate() {
            row[26 + 2 * i..28 + 2 * i].copy_from_slice(&ms.to_le_bytes());
        }
        assert_eq!(decode_license_medal_times(&row), Some([10.15, 10.4, 11.3]));
        row[118..124].copy_from_slice(&[5, 47, 6, 9, 6, 43]);
        assert_eq!(
            decode_license_medal_times(&row),
            Some([347.15, 369.4, 403.3])
        );
        row[30..32].fill(0);
        row[118..124].copy_from_slice(&[0, 11, 0, 13, 0, 0]);
        assert_eq!(decode_license_medal_times(&row), Some([11.15, 13.4, 0.0]));
        assert_eq!(decode_license_medal_times(&row[..123]), None);
        row[119] = 60;
        assert_eq!(decode_license_medal_times(&row), None);
        row[119] = 14;
        assert_eq!(decode_license_medal_times(&row), None);
        row[119] = 11;
        row[26..28].copy_from_slice(&1000u16.to_le_bytes());
        assert_eq!(decode_license_medal_times(&row), None);
    }
}
