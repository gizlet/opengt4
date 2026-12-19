//! Clean-room parser for PS2 `ENGN` RPM-layered SPU2 VAG ADPCM engine/exhaust banks
//! (`sound/engine/*`, `sound/normal0..3/*`, `sound/turbo0..3/*`).
//!
//! Each file contains a 0x30-byte header, a table of 16-byte RPM-layer descriptors,
//! and a contiguous blob of standard 16-byte PS2 VAG ADPCM blocks carrying loop
//! start (`flags & 4`) and loop end (`flags & 1`) markers.

use crate::ads::decode_vag_block;
use crate::{AssetSource, Error, Result};

const ENGN_MAGIC: &[u8; 4] = b"ENGN";

/// One decoded, seamlessly loopable RPM slice from an `ENGN` bank.
#[derive(Debug, Clone)]
pub struct EngineSampleLayer {
    /// Recorded engine speed (RPM) corresponding to unity playback rate (`sample_rate` Hz).
    pub base_rpm: f32,
    /// Native sample rate (Hz) stored in the layer descriptor.
    pub sample_rate: f32,
    /// Normalized per-layer amplitude scale derived from the descriptor and RMS.
    pub gain: f32,
    /// Mono PCM loop samples in `[-1.0, 1.0]`.
    pub samples: Vec<f32>,
}

/// Complete RPM-layered engine or exhaust sample bank.
#[derive(Debug, Clone)]
pub struct EngineBank {
    pub layers: Vec<EngineSampleLayer>,
}

/// Paired intake/engine-bay (`sound/engine/*`) and exhaust (`sound/{normal,turbo}*`) banks
/// crossfaded by throttle load in the real-time mixer.
#[derive(Debug, Clone, Default)]
pub struct EngineSoundSet {
    pub sound_id: u16,
    pub intake: Option<EngineBank>,
    pub exhaust: Option<EngineBank>,
}

impl EngineSoundSet {
    /// Load matching `ENGN` banks for `sound_id` from `source`, returning `None` if neither
    /// intake nor exhaust bank exists (callers fall back to procedural synthesis).
    pub fn load_from_source(
        source: &AssetSource,
        sound_id: u16,
        is_turbo: bool,
        muffler_stage: u8,
    ) -> Option<Self> {
        if sound_id == 0 {
            return None;
        }
        let intake = source
            .read_file(&format!("sound/engine/{sound_id:05}"))
            .ok()
            .and_then(|b| parse_engn(&b).ok());

        let stage = muffler_stage.min(3);
        let mut exhaust = None;
        let families = if is_turbo { ["turbo", "normal"] } else { ["normal", "turbo"] };
        'outer: for fam in families {
            for st in (0..=stage).rev() {
                let path = format!("sound/{fam}{st}/{sound_id:05}");
                if let Ok(b) = source.read_file(&path) {
                    if let Ok(bank) = parse_engn(&b) {
                        exhaust = Some(bank);
                        break 'outer;
                    }
                }
            }
        }

        if intake.is_none() && exhaust.is_none() {
            return None;
        }
        Some(Self { sound_id, intake, exhaust })
    }

    pub fn is_empty(&self) -> bool {
        self.intake.is_none() && self.exhaust.is_none()
    }
}

/// Parse a raw `ENGN` buffer into decoded mono PCM RPM loops sorted ascending by `base_rpm`.
pub fn parse_engn(data: &[u8]) -> Result<EngineBank> {
    if data.len() < 0x30 || &data[0..4] != ENGN_MAGIC {
        return Err(Error::Format("invalid ENGN header".to_string()));
    }
    let data_off = r_u32(data, 0x08) as usize;
    let data_sz = r_u32(data, 0x10) as usize;
    let count = r_u32(data, 0x18) as usize;
    let tbl_off = r_u32(data, 0x1C) as usize;

    if count == 0 || count > 64 {
        return Err(Error::Format(format!("invalid ENGN layer count {count}")));
    }
    if tbl_off < 0x20 || tbl_off + count * 16 > data.len() {
        return Err(Error::Format("ENGN descriptor table out of bounds".to_string()));
    }
    if data_off > data.len() {
        return Err(Error::Format("ENGN data offset out of bounds".to_string()));
    }
    let blob_end = (data_off.saturating_add(data_sz)).min(data.len());
    let blob = &data[data_off..blob_end];

    let mut offsets = Vec::with_capacity(count);
    for i in 0..count {
        let o = tbl_off + i * 16;
        offsets.push(r_u32(data, o + 12) as usize);
    }

    let mut layers = Vec::with_capacity(count);
    for i in 0..count {
        let o = tbl_off + i * 16;
        let base_rpm = r_u16(data, o).max(200) as f32;
        let sr_raw = r_u16(data, o + 6) as f32;
        let gain_raw = r_u16(data, o + 8) as f32;
        let start = offsets[i];
        let end = if i + 1 < count {
            offsets[i + 1].min(blob.len())
        } else {
            blob.len()
        };
        if start >= end || end - start < 16 {
            continue;
        }
        let slice = &blob[start..end];
        let nblk = slice.len() / 16;
        let mut s1 = 0.0f64;
        let mut s2 = 0.0f64;
        let mut pcm_i16 = Vec::with_capacity(nblk * 28);
        let mut loop_start_blk: Option<usize> = None;
        let mut loop_end_blk: Option<usize> = None;

        for bi in 0..nblk {
            let blk = &slice[bi * 16..bi * 16 + 16];
            let flags = blk[1];
            if (flags & 4) != 0 && loop_start_blk.is_none() {
                loop_start_blk = Some(bi);
            }
            decode_vag_block(blk, &mut s1, &mut s2, &mut pcm_i16);
            if (flags & 1) != 0 && loop_end_blk.is_none() {
                loop_end_blk = Some(bi);
            }
        }
        if pcm_i16.len() < 28 {
            continue;
        }

        let (ls, le) = match (loop_start_blk, loop_end_blk) {
            (Some(a), Some(b)) if b > a => ((a * 28).min(pcm_i16.len()), ((b + 1) * 28).min(pcm_i16.len())),
            _ => (0, pcm_i16.len()),
        };
        let region = if le >= ls + 56 { &pcm_i16[ls..le] } else { &pcm_i16[..] };
        let mut samples: Vec<f32> = Vec::with_capacity(region.len());
        let mut sum_sq = 0.0f64;
        for &v in region {
            let f = v as f32 / 32768.0;
            sum_sq += (f as f64) * (f as f64);
            samples.push(f);
        }
        // Short 16-sample crossfade at loop seam so ADPCM predictor mismatch never clicks.
        let fade = 16usize.min(samples.len() / 8);
        let len = samples.len();
        for k in 0..fade {
            let t = k as f32 / fade as f32;
            let a = samples[k];
            let b = samples[len - fade + k];
            samples[len - fade + k] = b * (1.0 - t) + a * t;
        }

        let rms = (sum_sq / samples.len().max(1) as f64).sqrt() as f32;
        let desc_gain = if gain_raw > 1.0 {
            (gain_raw / 1800.0).clamp(0.45, 1.55)
        } else {
            1.0
        };
        let rms_norm = if rms > 0.01 { (0.36 / rms).clamp(0.4, 2.0) } else { 1.0 };
        layers.push(EngineSampleLayer {
            base_rpm,
            sample_rate: sr_raw.clamp(2_000.0, 48_000.0),
            gain: (desc_gain * 0.4 + rms_norm * 0.6).clamp(0.35, 1.8),
            samples,
        });
    }

    if layers.is_empty() {
        return Err(Error::Format("ENGN bank contained no decodable layers".to_string()));
    }
    layers.sort_by(|a, b| a.base_rpm.total_cmp(&b.base_rpm));
    Ok(EngineBank { layers })
}

#[inline]
fn r_u16(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}

#[inline]
fn r_u32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_synthetic_two_layer_engn() {
        let mut buf = vec![0u8; 0x50 + 6 * 16];
        buf[0..4].copy_from_slice(b"ENGN");
        buf[0x08..0x0C].copy_from_slice(&0x50u32.to_le_bytes());
        buf[0x10..0x14].copy_from_slice(&((6 * 16) as u32).to_le_bytes());
        buf[0x18..0x1C].copy_from_slice(&2u32.to_le_bytes());
        buf[0x1C..0x20].copy_from_slice(&0x30u32.to_le_bytes());

        // Layer 0 (4000 RPM, unsorted on purpose to test sorting)
        buf[0x30..0x32].copy_from_slice(&4000u16.to_le_bytes());
        buf[0x36..0x38].copy_from_slice(&12000u16.to_le_bytes());
        buf[0x38..0x3A].copy_from_slice(&1600u16.to_le_bytes());
        buf[0x3C..0x40].copy_from_slice(&0u32.to_le_bytes());

        // Layer 1 (1000 RPM)
        buf[0x40..0x42].copy_from_slice(&1000u16.to_le_bytes());
        buf[0x46..0x48].copy_from_slice(&8000u16.to_le_bytes());
        buf[0x48..0x4A].copy_from_slice(&1400u16.to_le_bytes());
        buf[0x4C..0x50].copy_from_slice(&(3 * 16u32).to_le_bytes());

        // VAG loop flags: start on block 0, end on block 2 for each 3-block layer.
        for layer in 0..2 {
            let base = 0x50 + layer * 48;
            buf[base] = 0x04;
            buf[base + 1] = 0x06;
            buf[base + 2..base + 16].fill(0x22);
            buf[base + 16] = 0x04;
            buf[base + 17] = 0x02;
            buf[base + 18..base + 32].fill(0x55);
            buf[base + 32] = 0x04;
            buf[base + 33] = 0x03;
            buf[base + 34..base + 48].fill(0x33);
        }

        let bank = parse_engn(&buf).expect("valid synthetic ENGN");
        assert_eq!(bank.layers.len(), 2);
        assert_eq!(bank.layers[0].base_rpm, 1000.0);
        assert_eq!(bank.layers[1].base_rpm, 4000.0);
        assert_eq!(bank.layers[0].sample_rate, 8000.0);
        assert_eq!(bank.layers[0].samples.len(), 3 * 28);
        assert!(bank.layers[0].samples.iter().all(|v| v.is_finite()));
    }
}
