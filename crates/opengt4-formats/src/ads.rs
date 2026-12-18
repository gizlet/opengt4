//! Sony PS2 `SShd`/`SSbd` (`.ads`) interleaved SPU2 VAG ADPCM decoder.
//!
//! Each 16-byte VAG block decodes to 28 signed 16-bit PCM samples using the
//! standard 5-entry SPU2 predictor filter table.

use crate::{Error, Result};

const SSHD_MAGIC: &[u8; 4] = b"SShd";
const SSBD_MAGIC: &[u8; 4] = b"SSbd";

const VAG_F0: [f64; 5] = [0.0, 60.0 / 64.0, 115.0 / 64.0, 98.0 / 64.0, 122.0 / 64.0];
const VAG_F1: [f64; 5] = [0.0, 0.0, -52.0 / 64.0, -55.0 / 64.0, -60.0 / 64.0];

#[derive(Debug, Clone)]
pub struct DecodedAudio {
    pub sample_rate: u32,
    pub channels: u32,
    /// Interleaved signed 16-bit PCM samples.
    pub samples: Vec<i16>,
}

/// Decode a PS2 `.ads` (`SShd` + `SSbd`) stream into interleaved PCM16.
/// `max_seconds` caps decoding duration so loading large streaming BGM files stays fast.
pub fn decode_ads(data: &[u8], max_seconds: Option<f32>) -> Result<DecodedAudio> {
    if data.len() < 40 || &data[0..4] != SSHD_MAGIC {
        return Err(Error::Format("invalid SShd header".to_string()));
    }
    let hdr_size = u32::from_le_bytes(data[4..8].try_into().unwrap()) as usize;
    let codec = u32::from_le_bytes(data[8..12].try_into().unwrap());
    let sample_rate = u32::from_le_bytes(data[12..16].try_into().unwrap());
    let channels = u32::from_le_bytes(data[16..20].try_into().unwrap()).clamp(1, 2);
    let interleave = u32::from_le_bytes(data[20..24].try_into().unwrap()) as usize;

    if codec != 0x10 && codec != 0x01 {
        return Err(Error::Format(format!("unsupported ADS codec {codec:#x}")));
    }
    if sample_rate < 8000 || sample_rate > 96_000 {
        return Err(Error::Format(format!("invalid ADS sample rate {sample_rate}")));
    }

    let body_hdr = 8 + hdr_size;
    if body_hdr + 8 > data.len() || &data[body_hdr..body_hdr + 4] != SSBD_MAGIC {
        return Err(Error::Format("missing SSbd chunk".to_string()));
    }
    let body_len = u32::from_le_bytes(data[body_hdr + 4..body_hdr + 8].try_into().unwrap()) as usize;
    let body_start = body_hdr + 8;
    let body = &data[body_start..(body_start + body_len).min(data.len())];

    let max_frames = max_seconds
        .map(|s| (s.max(0.1) * sample_rate as f32) as usize)
        .unwrap_or(usize::MAX);

    if codec == 0x01 {
        // Raw uncompressed 16-bit PCM.
        let total_samples = (body.len() / 2).min(max_frames.saturating_mul(channels as usize));
        let mut samples = Vec::with_capacity(total_samples);
        for i in 0..total_samples {
            samples.push(i16::from_le_bytes([body[i * 2], body[i * 2 + 1]]));
        }
        return Ok(DecodedAudio {
            sample_rate,
            channels,
            samples,
        });
    }

    let ch = channels as usize;
    let block_stride = if interleave >= 16 && interleave % 16 == 0 {
        interleave
    } else {
        16
    };
    let blocks_per_chunk = block_stride / 16;
    let chunk_bytes = block_stride * ch;
    let num_chunks = body.len() / chunk_bytes.max(16);

    let est_frames = (num_chunks * blocks_per_chunk * 28).min(max_frames);
    let mut samples = Vec::with_capacity(est_frames.saturating_mul(ch).min(16 * 1024 * 1024));
    let mut s1 = [0.0f64; 2];
    let mut s2 = [0.0f64; 2];
    let mut ch_buf = [Vec::with_capacity(blocks_per_chunk * 28), Vec::with_capacity(blocks_per_chunk * 28)];
    let mut frames_written = 0usize;

    'outer: for ci in 0..num_chunks {
        let base = ci * chunk_bytes;
        let mut end_flag = false;
        for c in 0..ch {
            ch_buf[c].clear();
            let c_base = base + c * block_stride;
            for bi in 0..blocks_per_chunk {
                let blk = &body[c_base + bi * 16..c_base + bi * 16 + 16];
                if decode_vag_block(blk, &mut s1[c], &mut s2[c], &mut ch_buf[c]) {
                    end_flag = true;
                }
            }
        }
        let n = ch_buf[0].len();
        for i in 0..n {
            if frames_written >= max_frames {
                break 'outer;
            }
            for c in 0..ch {
                samples.push(ch_buf[c][i]);
            }
            frames_written += 1;
        }
        if end_flag {
            break;
        }
    }

    Ok(DecodedAudio {
        sample_rate,
        channels,
        samples,
    })
}

fn decode_vag_block(blk: &[u8], s1: &mut f64, s2: &mut f64, out: &mut Vec<i16>) -> bool {
    let shift = (blk[0] & 0x0F).min(12) as i32;
    let predict = ((blk[0] >> 4) & 0x0F).min(4) as usize;
    let flags = blk[1];
    let f0 = VAG_F0[predict];
    let f1 = VAG_F1[predict];
    for &byte in &blk[2..16] {
        for nib_idx in 0..2 {
            let nib = if nib_idx == 0 {
                (byte & 0x0F) as i32
            } else {
                ((byte >> 4) & 0x0F) as i32
            };
            let signed = if nib >= 8 { nib - 16 } else { nib };
            let scaled = ((signed << 12) >> shift) as f64;
            let sample = scaled + *s1 * f0 + *s2 * f1;
            *s2 = *s1;
            *s1 = sample;
            out.push(sample.round().clamp(-32768.0, 32767.0) as i16);
        }
    }
    flags == 0x01 || flags == 0x07
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_synthetic_silent_ads() {
        let mut buf = Vec::new();
        buf.extend_from_slice(b"SShd");
        buf.extend_from_slice(&0x18u32.to_le_bytes());
        buf.extend_from_slice(&0x10u32.to_le_bytes());
        buf.extend_from_slice(&44100u32.to_le_bytes());
        buf.extend_from_slice(&2u32.to_le_bytes());
        buf.extend_from_slice(&16u32.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(b"SSbd");
        buf.extend_from_slice(&32u32.to_le_bytes());
        buf.extend_from_slice(&[0u8; 32]);
        let audio = decode_ads(&buf, Some(1.0)).unwrap();
        assert_eq!(audio.sample_rate, 44100);
        assert_eq!(audio.channels, 2);
        assert_eq!(audio.samples.len(), 56);
    }
}
