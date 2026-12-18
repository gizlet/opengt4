//! `SpecDB` (`GTID` / `GTDB` / `SDB`) and `RText` (`RT03`) metadata readers.
//!
//! Discovers database directories dynamically from the mounted asset source so
//! regional and modded discs work without hardcoded region paths.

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

/// Parse a `GTID` label-to-row-ID index table.
pub fn parse_gtid(data: &[u8]) -> Result<Vec<IdIndexEntry>> {
    if data.len() < 16 || &data[0..4] != GTID_MAGIC {
        return Err(Error::Format("invalid GTID header".to_string()));
    }
    let count = u32::from_le_bytes(data[4..8].try_into().unwrap()) as usize;
    let table_end = 16usize
        .checked_add(count.checked_mul(8).ok_or_else(|| {
            Error::Format("GTID entry count overflow".to_string())
        })?)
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

/// Parse a `GTST` string table (`*_StrDB.sdb`) into lossy UTF-8 strings.
pub fn parse_gtst(data: &[u8]) -> Result<Vec<String>> {
    if data.len() < 16 || &data[0..4] != GTST_MAGIC {
        return Err(Error::Format("invalid GTST header".to_string()));
    }
    let count = u32::from_le_bytes(data[4..8].try_into().unwrap()) as usize;
    let base = 16usize
        .checked_add(count.checked_mul(4).ok_or_else(|| {
            Error::Format("GTST count overflow".to_string())
        })?)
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
    let db_dir = marker
        .trim_end_matches("/GENERIC_CAR.idi")
        .to_string();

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
        // Entry 0: offset 0, row 10
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(&10u32.to_le_bytes());
        // Entry 1: offset 8, row 25
        buf.extend_from_slice(&8u32.to_le_bytes());
        buf.extend_from_slice(&25u32.to_le_bytes());
        // Strings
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
}
