//! `RoFS` v3.1 B-tree volume reader and `PS2ZIP` raw deflate decompression.
//!
//! Reads the user's own `.VOL` container (either standalone or inside an ISO9660
//! image). Locates the v3.1 header (skipping any v2.2 decoy header at offset 0),
//! unpacks the slotted-page B-tree leaf pages, and serves file reads on demand.

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::Mutex;

use flate2::{Decompress, FlushDecompress, Status};

use crate::iso::SECTOR_SIZE;
use crate::{Error, Result};

const MAGIC_PLAIN: u32 = u32::from_le_bytes(*b"RoFS");
const MAGIC_NEGATED: u32 = !MAGIC_PLAIN; // 0xACB990AD
const PS2ZIP_MAGIC: u32 = u32::from_le_bytes([0xC5, 0xEE, 0xF7, 0xFF]);
const TOC_OFFSET_KEY: u32 = 0x14AC_327A;
const TOC_PAGE_XOR: u8 = 0x55;
const HEADER_SIZE: usize = 0x40;
const MAX_SCAN_SECTORS: u64 = 65_536; // 128 MiB scan window for v3.1 header

#[derive(Debug, Clone)]
pub struct VolumeEntry {
    pub path: String,
    pub page_index: u32,
    pub mtime: u32,
    pub compressed_size: u32,
    pub uncompressed_size: u32,
    pub compressed: bool,
}

#[derive(Debug, Clone)]
pub struct VolumeStats {
    pub version_major: u16,
    pub version_minor: u16,
    pub obfuscated_toc: bool,
    pub volume_start_sector: u64,
    pub toc_rel_sector: u64,
    pub data_start_sector: u64,
    pub page_size: u32,
    pub toc_page_count: u16,
    pub dir_count: usize,
    pub file_count: usize,
    pub compressed_file_count: usize,
    pub total_compressed_bytes: u64,
    pub total_uncompressed_bytes: u64,
}

pub struct RoFsVolume {
    file: Mutex<File>,
    stats: VolumeStats,
    entries: HashMap<String, VolumeEntry>,
    sorted_paths: Vec<String>,
}

impl RoFsVolume {
    /// Open a `RoFS` v3.1 volume located at byte offset `volume_start_sector * 2048`
    /// inside `path` (pass `0` for a standalone `.VOL` file).
    pub fn open(path: &Path, volume_start_sector: u64, volume_bytes: u64) -> Result<Self> {
        let mut file = File::open(path)?;
        let file_len = file.metadata()?.len();
        let vol_base = volume_start_sector * SECTOR_SIZE;
        if vol_base >= file_len {
            return Err(Error::Format(format!(
                "volume start sector {volume_start_sector} beyond end of file"
            )));
        }
        let available = (file_len - vol_base).min(volume_bytes.max(SECTOR_SIZE));
        let scan_sectors = (available / SECTOR_SIZE).min(MAX_SCAN_SECTORS);

        let (toc_rel_sector, obfuscated) = find_v3_header(&mut file, vol_base, scan_sectors)?;
        let toc_abs_offset = vol_base + toc_rel_sector * SECTOR_SIZE;

        let mut hdr = [0u8; HEADER_SIZE];
        file.seek(SeekFrom::Start(toc_abs_offset))?;
        file.read_exact(&mut hdr)?;

        let version_minor = u16::from_le_bytes(hdr[4..6].try_into().unwrap());
        let version_major = u16::from_le_bytes(hdr[6..8].try_into().unwrap());
        let comp_toc_len = u32::from_le_bytes(hdr[8..12].try_into().unwrap()) as usize;
        let total_toc_pages = u32::from_le_bytes(hdr[12..16].try_into().unwrap()) as u64;
        let page_size = u16::from_le_bytes(hdr[16..18].try_into().unwrap()) as usize;
        let toc_page_count = u16::from_le_bytes(hdr[18..20].try_into().unwrap());

        if page_size == 0 || page_size > 65_536 || page_size % 512 != 0 {
            return Err(Error::Format(format!("invalid RoFS page size {page_size}")));
        }
        let offset_table_end = HEADER_SIZE + (toc_page_count as usize + 1) * 4;
        if comp_toc_len < offset_table_end || comp_toc_len > 64 * 1024 * 1024 {
            return Err(Error::Format(format!(
                "invalid RoFS ToC length {comp_toc_len}"
            )));
        }

        let mut toc_blob = vec![0u8; comp_toc_len];
        file.seek(SeekFrom::Start(toc_abs_offset))?;
        file.read_exact(&mut toc_blob)?;

        let mut page_offsets = Vec::with_capacity(toc_page_count as usize + 1);
        for i in 0..=(toc_page_count as usize) {
            let pos = HEADER_SIZE + i * 4;
            let raw = u32::from_le_bytes(toc_blob[pos..pos + 4].try_into().unwrap());
            let decoded = if obfuscated {
                let mask = (i as u32)
                    .wrapping_mul(TOC_OFFSET_KEY)
                    .wrapping_add(TOC_OFFSET_KEY);
                raw ^ mask
            } else {
                raw
            } as usize;
            if decoded < offset_table_end || decoded > comp_toc_len {
                return Err(Error::Format(format!(
                    "RoFS ToC page offset[{i}] out of range: {decoded:#x}"
                )));
            }
            if let Some(&prev) = page_offsets.last() {
                if decoded < prev {
                    return Err(Error::Format(format!(
                        "RoFS ToC page offsets not monotonic at index {i}"
                    )));
                }
            }
            page_offsets.push(decoded);
        }

        let mut dir_meta: HashMap<u32, (u32, String)> = HashMap::new();
        let mut raw_files: Vec<(u32, String, VolumeEntry)> = Vec::new();

        for pid in 0..(toc_page_count as usize) {
            let slice = &toc_blob[page_offsets[pid]..page_offsets[pid + 1]];
            let mut page_buf = inflate_raw_lenient(slice, page_size)?;
            if page_buf.len() < 12 {
                return Err(Error::Format(format!(
                    "RoFS ToC page {pid} truncated ({} bytes)",
                    page_buf.len()
                )));
            }
            if obfuscated {
                for b in &mut page_buf {
                    *b ^= TOC_PAGE_XOR;
                }
            }
            let flags = u16::from_le_bytes(page_buf[0..2].try_into().unwrap());
            let slot_count = u16::from_le_bytes(page_buf[2..4].try_into().unwrap()) as usize;
            if flags != 0 {
                continue; // Internal B-tree node; scan leaf pages directly.
            }
            let plen = page_buf.len();
            if slot_count * 4 + 12 > plen {
                return Err(Error::Format(format!(
                    "RoFS leaf page {pid} has invalid slot_count {slot_count}"
                )));
            }
            let mut s = 0usize;
            while s + 1 < slot_count {
                let v_slot = plen - (s + 1) * 4;
                let k_slot = plen - (s + 2) * 4;
                let v_off = u16::from_le_bytes(page_buf[v_slot..v_slot + 2].try_into().unwrap())
                    as usize;
                let v_len = u16::from_le_bytes(page_buf[v_slot + 2..v_slot + 4].try_into().unwrap())
                    as usize;
                let k_off = u16::from_le_bytes(page_buf[k_slot..k_slot + 2].try_into().unwrap())
                    as usize;
                let k_len = u16::from_le_bytes(page_buf[k_slot + 2..k_slot + 4].try_into().unwrap())
                    as usize;
                s += 2;

                if k_len < 4 || k_off + k_len > plen || v_len < 1 || v_off + v_len > plen {
                    continue;
                }
                let parent_id =
                    u32::from_be_bytes(page_buf[k_off..k_off + 4].try_into().unwrap());
                let name = String::from_utf8_lossy(&page_buf[k_off + 4..k_off + k_len]).to_string();
                let val = &page_buf[v_off..v_off + v_len];
                match val[0] {
                    0 if v_len >= 5 => {
                        let dir_id = u32::from_le_bytes(val[1..5].try_into().unwrap());
                        dir_meta.insert(dir_id, (parent_id, name));
                    }
                    1 if v_len >= 13 => {
                        let page_index = u32::from_le_bytes(val[1..5].try_into().unwrap());
                        let mtime = u32::from_le_bytes(val[5..9].try_into().unwrap());
                        let size = u32::from_le_bytes(val[9..13].try_into().unwrap());
                        raw_files.push((
                            parent_id,
                            name,
                            VolumeEntry {
                                path: String::new(),
                                page_index,
                                mtime,
                                compressed_size: size,
                                uncompressed_size: size,
                                compressed: false,
                            },
                        ));
                    }
                    2 if v_len >= 17 => {
                        let page_index = u32::from_le_bytes(val[1..5].try_into().unwrap());
                        let mtime = u32::from_le_bytes(val[5..9].try_into().unwrap());
                        let comp_size = u32::from_le_bytes(val[9..13].try_into().unwrap());
                        let uncomp_size = u32::from_le_bytes(val[13..17].try_into().unwrap());
                        raw_files.push((
                            parent_id,
                            name,
                            VolumeEntry {
                                path: String::new(),
                                page_index,
                                mtime,
                                compressed_size: comp_size,
                                uncompressed_size: uncomp_size,
                                compressed: true,
                            },
                        ));
                    }
                    _ => {}
                }
            }
        }

        let mut dir_cache: HashMap<u32, String> = HashMap::new();
        dir_cache.insert(0, String::new());
        let dir_ids: Vec<u32> = dir_meta.keys().copied().collect();
        for did in dir_ids {
            resolve_dir(did, &dir_meta, &mut dir_cache, 0);
        }

        let mut entries = HashMap::with_capacity(raw_files.len());
        let mut sorted_paths = Vec::with_capacity(raw_files.len());
        let mut compressed_file_count = 0usize;
        let mut total_compressed_bytes = 0u64;
        let mut total_uncompressed_bytes = 0u64;

        for (parent_id, name, mut entry) in raw_files {
            let parent = dir_cache.get(&parent_id).map(String::as_str).unwrap_or("");
            let full_path = if parent.is_empty() {
                name
            } else {
                format!("{parent}/{name}")
            };
            if entry.compressed {
                compressed_file_count += 1;
            }
            total_compressed_bytes += entry.compressed_size as u64;
            total_uncompressed_bytes += entry.uncompressed_size as u64;
            entry.path = full_path.clone();
            sorted_paths.push(full_path.clone());
            entries.insert(full_path, entry);
        }
        sorted_paths.sort();

        let data_start_sector = volume_start_sector + toc_rel_sector + total_toc_pages;
        let stats = VolumeStats {
            version_major,
            version_minor,
            obfuscated_toc: obfuscated,
            volume_start_sector,
            toc_rel_sector,
            data_start_sector,
            page_size: page_size as u32,
            toc_page_count,
            dir_count: dir_meta.len(),
            file_count: entries.len(),
            compressed_file_count,
            total_compressed_bytes,
            total_uncompressed_bytes,
        };

        Ok(Self {
            file: Mutex::new(file),
            stats,
            entries,
            sorted_paths,
        })
    }

    pub fn stats(&self) -> &VolumeStats {
        &self.stats
    }

    pub fn paths(&self) -> &[String] {
        &self.sorted_paths
    }

    pub fn entry(&self, path: &str) -> Option<&VolumeEntry> {
        let key = path.trim_start_matches('/');
        self.entries.get(key)
    }

    pub fn read_file(&self, path: &str) -> Result<Vec<u8>> {
        let key = path.trim_start_matches('/');
        let entry = self
            .entries
            .get(key)
            .ok_or_else(|| Error::NotFound(key.to_string()))?;

        let abs_offset = self.stats.data_start_sector * SECTOR_SIZE
            + entry.page_index as u64 * self.stats.page_size as u64;
        let mut raw = vec![0u8; entry.compressed_size as usize];
        {
            let mut file = self.file.lock().unwrap();
            file.seek(SeekFrom::Start(abs_offset))?;
            file.read_exact(&mut raw)?;
        }

        if entry.compressed {
            decompress_ps2zip(&raw, Some(entry.uncompressed_size as usize))
        } else {
            Ok(raw)
        }
    }
}

pub fn is_ps2zip(raw: &[u8]) -> bool {
    raw.len() >= 8 && u32::from_le_bytes(raw[0..4].try_into().unwrap()) == PS2ZIP_MAGIC
}

/// Transparently inflate a `PS2ZIP`-compressed buffer or return the original slice unchanged.
pub fn maybe_decompress_ps2zip(raw: &[u8]) -> std::borrow::Cow<'_, [u8]> {
    if is_ps2zip(raw) {
        if let Ok(buf) = decompress_ps2zip(raw, None) {
            return std::borrow::Cow::Owned(buf);
        }
    }
    std::borrow::Cow::Borrowed(raw)
}

pub fn decompress_ps2zip(raw: &[u8], expected_len: Option<usize>) -> Result<Vec<u8>> {
    if raw.len() < 8 {
        return Err(Error::Format("PS2ZIP payload shorter than 8 bytes".to_string()));
    }
    let magic = u32::from_le_bytes(raw[0..4].try_into().unwrap());
    if magic != PS2ZIP_MAGIC {
        return Err(Error::Format(format!(
            "unexpected PS2ZIP magic {magic:#010x}"
        )));
    }
    let neg_size = i32::from_le_bytes(raw[4..8].try_into().unwrap());
    let header_len = neg_size.wrapping_neg() as u32 as usize;
    let cap = expected_len.unwrap_or(header_len).min(128 * 1024 * 1024);
    let out = inflate_raw_lenient(&raw[8..], cap.max(1))?;
    if let Some(exp) = expected_len {
        if out.len() != exp && out.len() != header_len {
            return Err(Error::Format(format!(
                "PS2ZIP decompressed size mismatch: got {}, expected {exp}",
                out.len()
            )));
        }
    }
    Ok(out)
}

/// Inflate a raw RFC-1951 deflate stream, allowing streams that omit a trailing
/// `BFINAL=1` sync block (common in `RoFS` ToC pages).
fn inflate_raw_lenient(input: &[u8], hint_len: usize) -> Result<Vec<u8>> {
    let mut dec = Decompress::new(false);
    let mut out = Vec::with_capacity(hint_len.min(64 * 1024 * 1024));
    let mut tmp = [0u8; 16 * 1024];
    let mut in_pos = 0usize;
    loop {
        let before_in = dec.total_in();
        let before_out = dec.total_out();
        let status = dec
            .decompress(&input[in_pos..], &mut tmp, FlushDecompress::None)
            .map_err(|e| Error::Format(format!("deflate error: {e}")))?;
        let consumed = (dec.total_in() - before_in) as usize;
        let produced = (dec.total_out() - before_out) as usize;
        in_pos += consumed;
        if produced > 0 {
            out.extend_from_slice(&tmp[..produced]);
        }
        match status {
            Status::StreamEnd => break,
            Status::Ok | Status::BufError => {
                if in_pos >= input.len() && produced == 0 {
                    break;
                }
                if consumed == 0 && produced == 0 {
                    break;
                }
            }
        }
    }
    Ok(out)
}

fn find_v3_header(file: &mut File, vol_base: u64, scan_sectors: u64) -> Result<(u64, bool)> {
    const CHUNK_SECTORS: usize = 512;
    let mut buf = vec![0u8; CHUNK_SECTORS * SECTOR_SIZE as usize];
    let mut rel = 0u64;
    while rel < scan_sectors {
        let count = ((scan_sectors - rel) as usize).min(CHUNK_SECTORS);
        let bytes = count * SECTOR_SIZE as usize;
        file.seek(SeekFrom::Start(vol_base + rel * SECTOR_SIZE))?;
        file.read_exact(&mut buf[..bytes])?;
        for s in 0..count {
            let off = s * SECTOR_SIZE as usize;
            let magic = u32::from_le_bytes(buf[off..off + 4].try_into().unwrap());
            let obfuscated = if magic == MAGIC_NEGATED {
                true
            } else if magic == MAGIC_PLAIN {
                false
            } else {
                continue;
            };
            let vmin = u16::from_le_bytes(buf[off + 4..off + 6].try_into().unwrap());
            let vmaj = u16::from_le_bytes(buf[off + 6..off + 8].try_into().unwrap());
            if vmaj == 3 && (vmin == 1 || vmin == 0) {
                return Ok((rel + s as u64, obfuscated));
            }
        }
        rel += count as u64;
    }
    Err(Error::Format(
        "no RoFS v3.x header found inside volume".to_string(),
    ))
}

fn resolve_dir(
    did: u32,
    meta: &HashMap<u32, (u32, String)>,
    cache: &mut HashMap<u32, String>,
    depth: usize,
) -> String {
    if let Some(existing) = cache.get(&did) {
        return existing.clone();
    }
    if depth > 64 {
        return String::new();
    }
    let Some((parent_id, name)) = meta.get(&did) else {
        return String::new();
    };
    let resolved = if name == "." || name.is_empty() {
        String::new()
    } else {
        let parent = resolve_dir(*parent_id, meta, cache, depth + 1);
        if parent.is_empty() {
            name.clone()
        } else {
            format!("{parent}/{name}")
        }
    };
    cache.insert(did, resolved.clone());
    resolved
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::DeflateEncoder;
    use flate2::Compression;
    use std::io::Write;

    #[test]
    fn ps2zip_roundtrip() {
        let payload = b"clean-room synthetic payload for unit testing 12345";
        let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
        enc.write_all(payload).unwrap();
        let compressed = enc.finish().unwrap();

        let mut blob = Vec::new();
        blob.extend_from_slice(&PS2ZIP_MAGIC.to_le_bytes());
        blob.extend_from_slice(&(-(payload.len() as i32)).to_le_bytes());
        blob.extend_from_slice(&compressed);

        let decoded = decompress_ps2zip(&blob, Some(payload.len())).unwrap();
        assert_eq!(decoded, payload);
    }
}
