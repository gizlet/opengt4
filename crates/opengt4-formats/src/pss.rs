//! Clean-room MPEG-2 Program Stream (`.pss`) pack scanner and PES demuxer for
//! PS2-era optical disc FMV assets (e.g. unindexed streams residing on DVD-9 Layer 1).
//!
//! Demuxes `0x000001BA` pack headers and `0x000001E0..=0xEF` (video) /
//! `0x000001BD` & `0xC0..=0xDF` (audio) PES payloads, and parses standard
//! MPEG-2 sequence headers (`0x000001B3`) when present unencrypted.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

const SECTOR_SIZE: u64 = 2048;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PssStreamInfo {
    pub start_sector: u64,
    pub byte_offset: u64,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub fps_code: u8,
    pub has_video: bool,
    pub has_audio: bool,
}

impl PssStreamInfo {
    pub fn fps_approx(&self) -> Option<f32> {
        match self.fps_code {
            1 => Some(23.976),
            2 => Some(24.0),
            3 => Some(25.0),
            4 => Some(29.97),
            5 => Some(30.0),
            6 => Some(50.0),
            7 => Some(59.94),
            8 => Some(60.0),
            _ => None,
        }
    }
}

/// Scan `[start_sector, end_sector)` of an ISO image for contiguous MPEG-2 PS
/// (`0x000001BA`) stream starts, returning up to `max_streams` descriptors.
pub fn scan_iso_pss_streams(
    iso_path: &Path,
    start_sector: u64,
    end_sector: u64,
    max_streams: usize,
) -> Vec<PssStreamInfo> {
    let mut out = Vec::new();
    let Ok(mut f) = File::open(iso_path) else {
        return out;
    };
    let mut buf = [0u8; 2048];
    let mut probe = vec![0u8; 64 * 1024];
    let mut s = start_sector;
    let step = 2048u64; // 4 MiB coarse stride (fast on multi-GB DVD-9)
    while s < end_sector && out.len() < max_streams {
        if f.seek(SeekFrom::Start(s * SECTOR_SIZE)).is_err() || f.read_exact(&mut buf).is_err() {
            break;
        }
        if buf[0..4] == [0x00, 0x00, 0x01, 0xBA] {
            // Binary-search backward within the last coarse stride for the stream start.
            let mut lo = s.saturating_sub(step).max(start_sector);
            let mut hi = s;
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                if f.seek(SeekFrom::Start(mid * SECTOR_SIZE)).is_ok()
                    && f.read_exact(&mut buf).is_ok()
                    && buf[0..4] == [0x00, 0x00, 0x01, 0xBA]
                {
                    hi = mid;
                } else {
                    lo = mid + 1;
                }
            }
            if out.last().is_none_or(|prev: &PssStreamInfo| lo > prev.start_sector + 4096) {
                let mut info = PssStreamInfo {
                    start_sector: lo,
                    byte_offset: lo * SECTOR_SIZE,
                    width: None,
                    height: None,
                    fps_code: 0,
                    has_video: false,
                    has_audio: false,
                };
                if f.seek(SeekFrom::Start(lo * SECTOR_SIZE)).is_ok()
                    && f.read_exact(&mut probe).is_ok()
                {
                    for (sid, payload) in demux_pss_packets(&probe) {
                        if (0xE0..=0xEF).contains(&sid) {
                            info.has_video = true;
                            if info.width.is_none() {
                                if let Some((w, h, fc)) = find_mpeg2_seq_header(payload) {
                                    info.width = Some(w);
                                    info.height = Some(h);
                                    info.fps_code = fc;
                                }
                            }
                        } else if sid == 0xBD || (0xC0..=0xDF).contains(&sid) {
                            info.has_audio = true;
                        }
                    }
                }
                out.push(info);
            }
            // Skip ahead 16 MiB to jump past the current movie body during coarse cataloging.
            s = s.saturating_add(8192);
            continue;
        }
        s = s.saturating_add(step);
    }
    out
}

/// Demux standard MPEG-2 PS PES packets from a contiguous byte slice.
/// Returns `(stream_id, elementary_payload)` slices.
pub fn demux_pss_packets(data: &[u8]) -> Vec<(u8, &[u8])> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while i + 4 <= data.len() {
        if data[i] != 0x00 || data[i + 1] != 0x00 || data[i + 2] != 0x01 {
            i += 1;
            continue;
        }
        let code = data[i + 3];
        match code {
            // MPEG-2 pack start header (14 bytes + stuffing).
            0xBA => {
                if i + 14 > data.len() {
                    break;
                }
                let stuff = if (data[i + 4] & 0xC0) == 0x40 {
                    (data[i + 13] & 0x07) as usize + 14
                } else {
                    12
                };
                i += stuff;
            }
            // System header / padding / program stream map / private2: skip by length.
            0xBB | 0xBC | 0xBE | 0xBF => {
                if i + 6 > data.len() {
                    break;
                }
                let len = u16::from_be_bytes([data[i + 4], data[i + 5]]) as usize;
                i = i.saturating_add(6 + len);
            }
            // MPEG program end code.
            0xB9 => break,
            // Audio / video / private1 PES packets.
            0xBD | 0xC0..=0xEF => {
                if i + 9 > data.len() {
                    break;
                }
                let pes_len = u16::from_be_bytes([data[i + 4], data[i + 5]]) as usize;
                let hdr_extra = data[i + 8] as usize;
                let payload_start = i + 9 + hdr_extra;
                let packet_end = if pes_len == 0 {
                    data.len()
                } else {
                    (i + 6 + pes_len).min(data.len())
                };
                if payload_start <= packet_end {
                    out.push((code, &data[payload_start..packet_end]));
                }
                i = packet_end.max(i + 4);
            }
            _ => i += 4,
        }
    }
    out
}

/// Locate an MPEG-2 video sequence header (`0x000001B3`) and return `(width, height, fps_code)`.
pub fn find_mpeg2_seq_header(es: &[u8]) -> Option<(u32, u32, u8)> {
    for i in 0..es.len().saturating_sub(8) {
        if es[i..i + 4] == [0x00, 0x00, 0x01, 0xB3] {
            let w = ((es[i + 4] as u32) << 4) | ((es[i + 5] as u32) >> 4);
            let h = (((es[i + 5] as u32) & 0x0F) << 8) | (es[i + 6] as u32);
            let fc = es[i + 7] & 0x0F;
            if (64..=2048).contains(&w) && (64..=2048).contains(&h) {
                return Some((w, h, fc));
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn demux_synthetic_pss_video_and_seq_header() {
        let mut pkt = vec![0x00, 0x00, 0x01, 0xBA, 0x44, 0, 0, 0, 0, 0, 0, 0, 0, 0xF8];
        // Video PES 0xE0 containing a 640x448 @ 29.97fps sequence header.
        let mut es = vec![0x00, 0x00, 0x01, 0xB3, 0x28, 0x01, 0xC0, 0x14, 0xAA, 0xBB];
        let pes_len = (3 + es.len()) as u16;
        pkt.extend_from_slice(&[0x00, 0x00, 0x01, 0xE0]);
        pkt.extend_from_slice(&pes_len.to_be_bytes());
        pkt.extend_from_slice(&[0x80, 0x00, 0x00]);
        pkt.append(&mut es);
        pkt.extend_from_slice(&[0x00, 0x00, 0x01, 0xB9]);

        let out = demux_pss_packets(&pkt);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].0, 0xE0);
        assert_eq!(find_mpeg2_seq_header(out[0].1), Some((640, 448, 4)));
    }
}
