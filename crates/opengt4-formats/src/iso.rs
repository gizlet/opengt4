//! Read-only ISO9660 / dual-layer DVD-9 disc image parser.
//!
//! Only inspects volume descriptors, root directory entries, and `SYSTEM.CNF`
//! metadata (no executables are loaded or executed).

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use crate::{Error, Result};

pub const SECTOR_SIZE: u64 = 2048;

#[derive(Debug, Clone)]
pub struct IsoFileEntry {
    pub name: String,
    pub sector: u32,
    pub size: u32,
    pub is_dir: bool,
}

#[derive(Debug, Clone)]
pub struct DiscInfo {
    pub path: PathBuf,
    pub total_bytes: u64,
    pub total_sectors: u64,
    pub volume_id: String,
    pub layer0_sectors: u32,
    pub layer1_sectors: Option<u32>,
    pub boot_serial: Option<String>,
    pub disc_version: Option<String>,
    pub video_mode: Option<String>,
    pub root_entries: Vec<IsoFileEntry>,
}

impl DiscInfo {
    /// Locate a root-level file by ASCII case-insensitive name (ignoring `;1`).
    pub fn find_root_file(&self, name: &str) -> Option<&IsoFileEntry> {
        self.root_entries
            .iter()
            .find(|e| !e.is_dir && e.name.eq_ignore_ascii_case(name))
    }

    /// Find the largest `.VOL` archive in the root directory.
    pub fn find_main_volume(&self) -> Option<&IsoFileEntry> {
        self.root_entries
            .iter()
            .filter(|e| !e.is_dir && e.name.to_ascii_uppercase().ends_with(".VOL"))
            .max_by_key(|e| e.size)
    }

    pub fn is_dual_layer(&self) -> bool {
        self.layer1_sectors.is_some()
    }
}

pub fn read_disc_info(path: &Path) -> Result<DiscInfo> {
    let mut file = File::open(path)?;
    let total_bytes = file.metadata()?.len();
    let total_sectors = total_bytes / SECTOR_SIZE;
    if total_sectors < 17 {
        return Err(Error::Format(format!(
            "ISO image too small ({total_bytes} bytes)"
        )));
    }

    let mut pvd = [0u8; 2048];
    file.seek(SeekFrom::Start(16 * SECTOR_SIZE))?;
    file.read_exact(&mut pvd)?;
    if pvd[0] != 1 || &pvd[1..6] != b"CD001" {
        return Err(Error::Format(
            "missing ISO9660 primary volume descriptor at sector 16".to_string(),
        ));
    }

    let volume_id = String::from_utf8_lossy(&pvd[40..72]).trim().to_string();
    let layer0_sectors = u32::from_le_bytes(pvd[80..84].try_into().unwrap());
    let root_sector = u32::from_le_bytes(pvd[158..162].try_into().unwrap());
    let root_len = u32::from_le_bytes(pvd[166..170].try_into().unwrap());

    // Detect optional second-layer PVD (DVD-9 OTP/PTP images place it at `layer0_sectors`
    // or `layer0_sectors + 16`).
    let mut layer1_sectors = None;
    for candidate in [layer0_sectors as u64, layer0_sectors as u64 + 16] {
        if candidate < total_sectors {
            let mut l1 = [0u8; 2048];
            file.seek(SeekFrom::Start(candidate * SECTOR_SIZE))?;
            if file.read_exact(&mut l1).is_ok() && l1[0] == 1 && &l1[1..6] == b"CD001" {
                layer1_sectors = Some(u32::from_le_bytes(l1[80..84].try_into().unwrap()));
                break;
            }
        }
    }

    let root_entries = parse_directory(&mut file, root_sector as u64, root_len as usize)?;

    let mut info = DiscInfo {
        path: path.to_path_buf(),
        total_bytes,
        total_sectors,
        volume_id,
        layer0_sectors,
        layer1_sectors,
        boot_serial: None,
        disc_version: None,
        video_mode: None,
        root_entries,
    };

    if let Some(cnf) = info.find_root_file("SYSTEM.CNF") {
        let len = (cnf.size as usize).min(4096);
        let mut buf = vec![0u8; len];
        file.seek(SeekFrom::Start(cnf.sector as u64 * SECTOR_SIZE))?;
        if file.read_exact(&mut buf).is_ok() {
            let text = String::from_utf8_lossy(&buf);
            for line in text.lines() {
                if let Some((k, v)) = line.split_once('=') {
                    let key = k.trim();
                    let val = v.trim();
                    match key {
                        "BOOT2" => {
                            let stripped = val
                                .rsplit(['\\', '/'])
                                .next()
                                .unwrap_or(val)
                                .split(';')
                                .next()
                                .unwrap_or(val)
                                .trim();
                            if !stripped.is_empty() {
                                info.boot_serial = Some(stripped.to_string());
                            }
                        }
                        "VER" => info.disc_version = Some(val.to_string()),
                        "VMODE" => info.video_mode = Some(val.to_string()),
                        _ => {}
                    }
                }
            }
        }
    }

    Ok(info)
}

fn parse_directory(file: &mut File, sector: u64, len: usize) -> Result<Vec<IsoFileEntry>> {
    if len == 0 || len > 4 * 1024 * 1024 {
        return Err(Error::Format(format!("invalid ISO directory length {len}")));
    }
    let mut buf = vec![0u8; len];
    file.seek(SeekFrom::Start(sector * SECTOR_SIZE))?;
    file.read_exact(&mut buf)?;

    let mut entries = Vec::new();
    let mut i = 0usize;
    while i < buf.len() {
        let rec_len = buf[i] as usize;
        if rec_len == 0 {
            let next = ((i / 2048) + 1) * 2048;
            if next <= i || next >= buf.len() {
                break;
            }
            i = next;
            continue;
        }
        if rec_len < 34 || i + rec_len > buf.len() {
            break;
        }
        let rec = &buf[i..i + rec_len];
        let ext = u32::from_le_bytes(rec[2..6].try_into().unwrap());
        let size = u32::from_le_bytes(rec[10..14].try_into().unwrap());
        let flags = rec[25];
        let name_len = rec[32] as usize;
        if 33 + name_len <= rec_len {
            let raw_name = &rec[33..33 + name_len];
            if raw_name != [0] && raw_name != [1] {
                let s = String::from_utf8_lossy(raw_name);
                let clean = s.split(';').next().unwrap_or(&s).to_string();
                entries.push(IsoFileEntry {
                    name: clean,
                    sector: ext,
                    size,
                    is_dir: (flags & 0x02) != 0,
                });
            }
        }
        i += rec_len;
    }
    Ok(entries)
}
