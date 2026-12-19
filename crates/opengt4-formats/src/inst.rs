//! Clean-room parser for PS2 `INST` (`SShd`/`SSbd`) VAG ADPCM SFX banks
//! (`sound/gt4sys.ins`, `sound/gt4count.ins`, `sound/gt4race.ins`).

use crate::ads::decode_vag_block;
use crate::{Error, Result};

const INST_MAGIC: &[u8; 4] = b"INST";

#[derive(Debug, Clone)]
pub struct InstClip {
    /// Decoded mono PCM samples normalized to `[-1.0, 1.0]`.
    pub pcm: Vec<f32>,
    /// Native nominal playback sample rate (Hz).
    pub sample_rate: u32,
}

#[derive(Debug, Clone, Default)]
pub struct InstBank {
    pub clips: Vec<InstClip>,
}

impl InstBank {
    pub fn parse(data: &[u8], default_rate_hz: u32) -> Result<Self> {
        if data.len() < 0x30 || &data[0..4] != INST_MAGIC {
            return Err(Error::Format("invalid INST header".to_string()));
        }
        let bd_off = u32::from_le_bytes(data[0x08..0x0C].try_into().unwrap()) as usize;
        let bd_sz = u32::from_le_bytes(data[0x10..0x14].try_into().unwrap()) as usize;
        let bd_end = bd_off.saturating_add(bd_sz).min(data.len());
        if bd_off >= bd_end || bd_end - bd_off < 16 {
            return Err(Error::Format("INST body out of bounds".to_string()));
        }

        let bd = &data[bd_off..bd_end];
        let mut clips = Vec::new();
        let mut pos = 0usize;
        let mut clip_start = 0usize;
        let rate = default_rate_hz.clamp(8_000, 48_000);

        while pos + 16 <= bd.len() {
            let flags = bd[pos + 1];
            pos += 16;
            if flags & 1 != 0 {
                let raw = &bd[clip_start..pos];
                if raw.len() >= 48 {
                    let pcm = decode_vag_stream(raw);
                    if !pcm.is_empty() {
                        clips.push(InstClip {
                            pcm,
                            sample_rate: rate,
                        });
                    }
                }
                clip_start = pos;
            }
        }
        Ok(Self { clips })
    }

    pub fn clip(&self, idx: usize) -> Option<&InstClip> {
        self.clips.get(idx)
    }

    /// Pick a short crisp clip whose duration lies within `[min_s, max_s]`,
    /// falling back to `fallback_idx` modulo clip count.
    pub fn pick_by_duration(&self, min_s: f32, max_s: f32, nth: usize, fallback_idx: usize) -> Option<&InstClip> {
        let mut matched = 0usize;
        for c in &self.clips {
            let dur = c.pcm.len() as f32 / c.sample_rate.max(1) as f32;
            if dur >= min_s && dur <= max_s {
                if matched == nth {
                    return Some(c);
                }
                matched += 1;
            }
        }
        if self.clips.is_empty() {
            None
        } else {
            Some(&self.clips[fallback_idx % self.clips.len()])
        }
    }
}

fn decode_vag_stream(raw: &[u8]) -> Vec<f32> {
    let n_blocks = raw.len() / 16;
    let mut pcm = Vec::with_capacity(n_blocks * 28);
    let mut s1 = 0.0f64;
    let mut s2 = 0.0f64;
    let mut tmp = Vec::with_capacity(28);
    let mut peak = 0.0f32;
    for blk in raw.chunks_exact(16) {
        let flags = blk[1];
        if flags == 7 {
            break;
        }
        tmp.clear();
        decode_vag_block(blk, &mut s1, &mut s2, &mut tmp);
        for &s in &tmp {
            let f = f32::from(s) / 32768.0;
            peak = peak.max(f.abs());
            pcm.push(f);
        }
        if flags & 1 != 0 {
            break;
        }
    }
    if peak < 1e-4 {
        return Vec::new();
    }
    // Trim leading/trailing near-silence for snappy SFX trigger latency.
    let thr = (peak * 0.015).max(0.002);
    let first = pcm.iter().position(|v| v.abs() > thr).unwrap_or(0);
    let last = pcm.iter().rposition(|v| v.abs() > thr).map_or(pcm.len(), |i| (i + 64).min(pcm.len()));
    let mut trimmed = pcm[first..last].to_vec();
    let gain = (0.85 / peak.max(0.15)).min(2.0);
    for v in &mut trimmed {
        *v = (*v * gain).clamp(-1.0, 1.0);
    }
    // Short 48-sample fade-out prevents clicks on truncated clips.
    let fade = trimmed.len().min(48);
    let len = trimmed.len();
    for i in 0..fade {
        let w = (fade - i) as f32 / fade as f32;
        trimmed[len - fade + i] *= w;
    }
    trimmed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_synthetic_inst_bank() {
        let mut buf = vec![0u8; 0x100];
        buf[0..4].copy_from_slice(INST_MAGIC);
        buf[0x08..0x0C].copy_from_slice(&0x40u32.to_le_bytes());
        buf[0x10..0x14].copy_from_slice(&0x40u32.to_le_bytes());
        // 4 VAG blocks: non-zero impulse in block 0, end flag in block 3
        buf[0x40] = 0x00;
        buf[0x42] = 0x77;
        buf[0x43] = 0x77;
        buf[0x70 + 1] = 0x01;
        let bank = InstBank::parse(&buf, 22_050).unwrap();
        assert_eq!(bank.clips.len(), 1);
        assert!(!bank.clips[0].pcm.is_empty());
    }
}
