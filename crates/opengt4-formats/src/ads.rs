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

/// On-demand streaming decoder for PS2 `.ads` (`SShd` + `SSbd`) files.
/// Keeps only the compact raw ADPCM bytes in memory (~4× smaller than decoded PCM)
/// and decodes one interleaved chunk at a time with seamless looping.
pub struct AdsStream {
    data: Vec<u8>,
    body_start: usize,
    body_end: usize,
    codec: u32,
    pub sample_rate: u32,
    pub channels: usize,
    block_stride: usize,
    blocks_per_chunk: usize,
    chunk_bytes: usize,
    chunk_cursor: usize,
    num_chunks: usize,
    s1: [f64; 2],
    s2: [f64; 2],
    ch_buf: [Vec<i16>; 2],
    cur_pcm: Vec<[f32; 2]>,
    cur_pos: f64,
    prev_frame: [f32; 2],
    pub looping: bool,
    pub finished: bool,
}

impl AdsStream {
    pub fn from_bytes(data: Vec<u8>, looping: bool) -> Result<Self> {
        if data.len() < 40 || &data[0..4] != SSHD_MAGIC {
            return Err(Error::Format("invalid SShd header".to_string()));
        }
        let hdr_size = u32::from_le_bytes(data[4..8].try_into().unwrap()) as usize;
        let codec = u32::from_le_bytes(data[8..12].try_into().unwrap());
        let sample_rate = u32::from_le_bytes(data[12..16].try_into().unwrap());
        let channels = u32::from_le_bytes(data[16..20].try_into().unwrap()).clamp(1, 2) as usize;
        let interleave = u32::from_le_bytes(data[20..24].try_into().unwrap()) as usize;
        if codec != 0x10 && codec != 0x01 {
            return Err(Error::Format(format!("unsupported ADS codec {codec:#x}")));
        }
        if !(8000..=96_000).contains(&sample_rate) {
            return Err(Error::Format(format!("invalid ADS sample rate {sample_rate}")));
        }
        let body_hdr = 8 + hdr_size;
        if body_hdr + 8 > data.len() || &data[body_hdr..body_hdr + 4] != SSBD_MAGIC {
            return Err(Error::Format("missing SSbd chunk".to_string()));
        }
        let body_len = u32::from_le_bytes(data[body_hdr + 4..body_hdr + 8].try_into().unwrap()) as usize;
        let body_start = body_hdr + 8;
        let body_end = (body_start + body_len).min(data.len());
        let block_stride = if interleave >= 16 && interleave % 16 == 0 {
            interleave
        } else {
            16
        };
        let blocks_per_chunk = block_stride / 16;
        let chunk_bytes = if codec == 0x01 {
            (channels * 2 * 1024).max(4)
        } else {
            (block_stride * channels).max(16)
        };
        let num_chunks = (body_end.saturating_sub(body_start)) / chunk_bytes;
        Ok(Self {
            data,
            body_start,
            body_end,
            codec,
            sample_rate,
            channels,
            block_stride,
            blocks_per_chunk,
            chunk_bytes,
            chunk_cursor: 0,
            num_chunks,
            s1: [0.0; 2],
            s2: [0.0; 2],
            ch_buf: [
                Vec::with_capacity(blocks_per_chunk * 28),
                Vec::with_capacity(blocks_per_chunk * 28),
            ],
            cur_pcm: Vec::with_capacity(blocks_per_chunk * 28),
            cur_pos: 0.0,
            prev_frame: [0.0; 2],
            looping,
            finished: num_chunks == 0,
        })
    }

    pub fn raw_bytes(&self) -> usize {
        self.data.len()
    }

    fn rewind(&mut self) {
        self.chunk_cursor = 0;
        self.s1 = [0.0; 2];
        self.s2 = [0.0; 2];
    }

    fn decode_next_chunk(&mut self) -> bool {
        if self.num_chunks == 0 {
            self.finished = true;
            return false;
        }
        if self.chunk_cursor >= self.num_chunks {
            if self.looping {
                self.rewind();
            } else {
                self.finished = true;
                return false;
            }
        }
        let body = &self.data[self.body_start..self.body_end];
        let base = self.chunk_cursor * self.chunk_bytes;
        self.chunk_cursor += 1;
        self.cur_pcm.clear();
        if self.codec == 0x01 {
            let step = self.channels * 2;
            let slice = &body[base..(base + self.chunk_bytes).min(body.len())];
            for fr in slice.chunks_exact(step) {
                let l = i16::from_le_bytes([fr[0], fr[1]]) as f32 / 32768.0;
                let r = if self.channels == 2 {
                    i16::from_le_bytes([fr[2], fr[3]]) as f32 / 32768.0
                } else {
                    l
                };
                self.cur_pcm.push([l, r]);
            }
        } else {
            let mut end_flag = false;
            for c in 0..self.channels {
                self.ch_buf[c].clear();
                let c_base = base + c * self.block_stride;
                for bi in 0..self.blocks_per_chunk {
                    let blk = &body[c_base + bi * 16..c_base + bi * 16 + 16];
                    if decode_vag_block(blk, &mut self.s1[c], &mut self.s2[c], &mut self.ch_buf[c]) {
                        end_flag = true;
                    }
                }
            }
            let n = self.ch_buf[0].len();
            for i in 0..n {
                let l = self.ch_buf[0][i] as f32 / 32768.0;
                let r = if self.channels == 2 {
                    self.ch_buf[1][i] as f32 / 32768.0
                } else {
                    l
                };
                self.cur_pcm.push([l, r]);
            }
            if end_flag {
                self.chunk_cursor = self.num_chunks;
            }
        }
        !self.cur_pcm.is_empty()
    }

    /// Return the next resampled stereo frame in `[-1.0, 1.0]` at `dst_rate` Hz.
    #[inline]
    pub fn next_stereo_frame(&mut self, dst_rate: u32) -> [f32; 2] {
        if self.finished {
            return [0.0; 2];
        }
        while (self.cur_pos as usize) >= self.cur_pcm.len() {
            if let Some(&last) = self.cur_pcm.last() {
                self.prev_frame = last;
            }
            self.cur_pos -= self.cur_pcm.len() as f64;
            if self.cur_pos < 0.0 {
                self.cur_pos = 0.0;
            }
            if !self.decode_next_chunk() {
                return [0.0; 2];
            }
        }
        let idx = self.cur_pos as usize;
        let frac = (self.cur_pos - idx as f64) as f32;
        let a = if idx == 0 { self.prev_frame } else { self.cur_pcm[idx - 1] };
        let b = self.cur_pcm[idx];
        self.cur_pos += self.sample_rate as f64 / dst_rate.max(8000) as f64;
        [a[0] + (b[0] - a[0]) * frac, a[1] + (b[1] - a[1]) * frac]
    }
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

pub fn decode_vag_block(blk: &[u8], s1: &mut f64, s2: &mut f64, out: &mut Vec<i16>) -> bool {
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
