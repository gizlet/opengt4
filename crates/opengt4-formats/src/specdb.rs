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
    /// `0=FR, 1=FF, 2=AWD, 3=MR, 4=RR`.
    pub drivetrain_code: u8,
    pub gear_ratios_x1000: [u16; 7],
    pub gear_count: u8,
    pub reverse_ratio_x1000: u16,
    pub final_drive_x1000: u16,
    /// Five-digit `ENGN` bank ID from `ENGINE.dbt` (`sound/engine/{:05}`).
    pub sound_id: u16,
}

#[derive(Debug, Clone)]
pub struct CourseSpecRecord {
    pub code: String,
    pub name_en: String,
    pub name_zh: String,
}

/// Joined `SpecDB` catalog loaded dynamically from a user-supplied asset source.
#[derive(Debug, Clone, Default)]
pub struct SpecDatabase {
    pub db_dir: String,
    pub cars: HashMap<String, CarSpecRecord>,
    pub courses: HashMap<String, CourseSpecRecord>,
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
        let en_strings = read_sdb("american_StrDB.sdb");
        let zh_strings = read_sdb("big5_StrDB.sdb");
        let uni_strings = read_sdb("UnistrDB.sdb");

        let car_name_en = read_gtdb("CAR_NAME_american.dbt");
        let car_name_zh = read_gtdb("CAR_NAME_big5.dbt");
        let car_var = read_gtdb("CAR_VARIATION_american.dbt");
        let var_en = read_gtdb("VARIATIONamerican.dbt");
        let var_zh = read_gtdb("VARIATIONbig5.dbt");
        let var_idi: HashMap<u32, String> = read_gtid("VARIATIONamerican.idi")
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
                drivetrain_code: 0,
                gear_ratios_x1000: [0; 7],
                gear_count: 0,
                reverse_ratio_x1000: 0,
                final_drive_x1000: 0,
                sound_id: 0,
            };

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
            let cn_en = read_gtdb("COURSE_NAME_american.dbt");
            let cn_zh = read_gtdb("COURSE_NAME_big5.dbt");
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

        Ok(Some(Self {
            db_dir,
            cars,
            courses,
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
}
