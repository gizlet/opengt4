//! Clean-room pure-Rust MPEG-2 Main Profile 4:2:0 Intra-frame (`I`-picture) decoder
//! and incremental DVD-9 `.pss` intro video frame reader (zero `unsafe`).

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// Decoded RGBA8 video frame.
#[derive(Debug, Clone)]
pub struct VideoFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

const DEFAULT_INTRA_QUANT: [u8; 64] = [
    8, 16, 19, 22, 26, 27, 29, 34,
    16, 16, 22, 24, 27, 29, 34, 37,
    19, 22, 26, 27, 29, 34, 34, 38,
    22, 22, 26, 27, 29, 34, 37, 40,
    22, 26, 27, 29, 32, 35, 40, 48,
    26, 27, 29, 32, 35, 40, 48, 58,
    26, 27, 29, 34, 38, 46, 56, 69,
    27, 29, 35, 38, 46, 56, 69, 83,
];

const ZIGZAG: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10,
    17, 24, 32, 25, 18, 11, 4, 5,
    12, 19, 26, 33, 40, 48, 41, 34,
    27, 20, 13, 6, 7, 14, 21, 28,
    35, 42, 49, 56, 57, 50, 43, 36,
    29, 22, 15, 23, 30, 37, 44, 51,
    58, 59, 52, 45, 38, 31, 39, 46,
    53, 60, 61, 54, 47, 55, 62, 63,
];

const ALT_SCAN: [usize; 64] = [
    0, 8, 16, 24, 1, 9, 2, 10,
    17, 25, 32, 40, 48, 56, 57, 49,
    41, 33, 26, 18, 3, 11, 4, 12,
    19, 27, 34, 42, 50, 58, 35, 43,
    51, 59, 20, 28, 5, 13, 6, 14,
    21, 29, 36, 44, 52, 60, 37, 45,
    53, 61, 22, 30, 7, 15, 23, 31,
    38, 46, 54, 62, 39, 47, 55, 63,
];

const NON_LINEAR_QSCALE: [i32; 32] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 10, 12, 14, 16, 18, 20, 22,
    24, 28, 32, 36, 40, 44, 48, 52, 56, 64, 72, 80, 88, 96, 104, 112,
];

struct BitReader<'a> {
    data: &'a [u8],
    bit_pos: usize,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, bit_pos: 0 }
    }

    #[inline]
    fn bits_left(&self) -> usize {
        self.data.len().saturating_mul(8).saturating_sub(self.bit_pos)
    }

    #[inline]
    fn peek_u32(&self, n: usize) -> u32 {
        if n == 0 {
            return 0;
        }
        let byte_idx = self.bit_pos >> 3;
        let bit_off = self.bit_pos & 7;
        let mut acc = 0u64;
        for k in 0..5 {
            let b = self.data.get(byte_idx + k).copied().unwrap_or(0);
            acc = (acc << 8) | u64::from(b);
        }
        let shift = 40 - bit_off - n;
        ((acc >> shift) & ((1u64 << n) - 1)) as u32
    }

    #[inline]
    fn skip(&mut self, n: usize) {
        self.bit_pos = (self.bit_pos + n).min(self.data.len() * 8);
    }

    #[inline]
    fn read(&mut self, n: usize) -> u32 {
        let v = self.peek_u32(n);
        self.skip(n);
        v
    }
}

/// Table B.1: Macroblock Address Increment VLC (returns `Some(inc)`, `0` = escape `+33`, `None` = invalid).
fn decode_mba_inc(br: &mut BitReader<'_>) -> Option<usize> {
    let mut total = 0usize;
    loop {
        if br.bits_left() < 1 {
            return None;
        }
        let p11 = br.peek_u32(11);
        if p11 == 0x008 {
            // Macroblock escape (+33)
            br.skip(11);
            total += 33;
            continue;
        }
        if p11 == 0x00F {
            // MPEG-1 stuffing (rare)
            br.skip(11);
            continue;
        }
        let (bits, val): (usize, usize) = if p11 >= 0x400 {
            (1, 1)
        } else if p11 >= 0x300 {
            (3, 2)
        } else if p11 >= 0x200 {
            (3, 3)
        } else if p11 >= 0x180 {
            (4, 4)
        } else if p11 >= 0x100 {
            (4, 5)
        } else if p11 >= 0x0C0 {
            (5, 6)
        } else if p11 >= 0x080 {
            (5, 7)
        } else if p11 >= 0x070 {
            (7, 8)
        } else if p11 >= 0x060 {
            (7, 9)
        } else if p11 >= 0x058 {
            (8, 10)
        } else if p11 >= 0x050 {
            (8, 11)
        } else if p11 >= 0x048 {
            (8, 12)
        } else if p11 >= 0x040 {
            (8, 13)
        } else if p11 >= 0x038 {
            (8, 14)
        } else if p11 >= 0x030 {
            (8, 15)
        } else if p11 >= 0x028 {
            (10, 16)
        } else if p11 >= 0x026 {
            (10, 17)
        } else if p11 >= 0x024 {
            (10, 18)
        } else if p11 >= 0x022 {
            (10, 19)
        } else if p11 >= 0x020 {
            (10, 20)
        } else if p11 >= 0x01E {
            (10, 21)
        } else if p11 >= 0x01C {
            (11, 22)
        } else if p11 >= 0x018 {
            match p11 {
                0x01B => (11, 23),
                0x01A => (11, 24),
                0x019 => (11, 25),
                0x018 => (11, 26),
                _ => return None,
            }
        } else {
            match p11 {
                0x017 => (11, 27),
                0x016 => (11, 28),
                0x015 => (11, 29),
                0x014 => (11, 30),
                0x013 => (11, 31),
                0x012 => (11, 32),
                0x011 => (11, 33),
                _ => return None,
            }
        };
        br.skip(bits);
        return Some(total + val);
    }
}

/// Table B.12 (luma) / B.13 (chroma): DCT DC size VLC + differential value.
fn decode_dc_diff(br: &mut BitReader<'_>, chroma: bool) -> i32 {
    let size: usize = if !chroma {
        let p9 = br.peek_u32(9);
        let (bits, sz) = if p9 >= 0x180 {
            (3, 1) // 100.. wait: B.12: 100=0(3), 00=1(2), 01=2(2), 101=3(3), 110=4(3), 1110=5(4), 11110=6(5)...
        } else {
            (0, 0)
        };
        let _ = (bits, sz);
        // Exact ISO/IEC 13818-2 Table B.12 (Luminance):
        if (p9 >> 7) == 0b00 {
            br.skip(2);
            1
        } else if (p9 >> 7) == 0b01 {
            br.skip(2);
            2
        } else if (p9 >> 6) == 0b100 {
            br.skip(3);
            0
        } else if (p9 >> 6) == 0b101 {
            br.skip(3);
            3
        } else if (p9 >> 6) == 0b110 {
            br.skip(3);
            4
        } else if (p9 >> 5) == 0b1110 {
            br.skip(4);
            5
        } else if (p9 >> 4) == 0b11110 {
            br.skip(5);
            6
        } else if (p9 >> 3) == 0b111110 {
            br.skip(6);
            7
        } else if (p9 >> 2) == 0b1111110 {
            br.skip(7);
            8
        } else if (p9 >> 1) == 0b11111110 {
            br.skip(8);
            9
        } else if p9 == 0b111111110 {
            br.skip(9);
            10
        } else {
            br.skip(9);
            11
        }
    } else {
        // Exact ISO/IEC 13818-2 Table B.13 (Chrominance):
        let p10 = br.peek_u32(10);
        if (p10 >> 8) == 0b00 {
            br.skip(2);
            0
        } else if (p10 >> 8) == 0b01 {
            br.skip(2);
            1
        } else if (p10 >> 8) == 0b10 {
            br.skip(2);
            2
        } else if (p10 >> 7) == 0b110 {
            br.skip(3);
            3
        } else if (p10 >> 6) == 0b1110 {
            br.skip(4);
            4
        } else if (p10 >> 5) == 0b11110 {
            br.skip(5);
            5
        } else if (p10 >> 4) == 0b111110 {
            br.skip(6);
            6
        } else if (p10 >> 3) == 0b1111110 {
            br.skip(7);
            7
        } else if (p10 >> 2) == 0b11111110 {
            br.skip(8);
            8
        } else if (p10 >> 1) == 0b111111110 {
            br.skip(9);
            9
        } else if p10 == 0b1111111110 {
            br.skip(10);
            10
        } else {
            br.skip(10);
            11
        }
    };
    if size == 0 {
        return 0;
    }
    let raw = br.read(size) as i32;
    let half = 1i32 << (size - 1);
    if raw >= half {
        raw
    } else {
        raw - ((1 << size) - 1)
    }
}

/// Compact VLC table entry `(code, len, run, level)`.
/// `run == 254` => End of Block, `run == 255` => Escape (6-bit run + 12-bit signed level).
type AcEntry = (u16, u8, u8, i16);

// ISO/IEC 13818-2 Table B.14 (MPEG-1 / MPEG-2 intra_vlc_format == 0), without trailing sign bit.
const AC_B14: &[AcEntry] = &[
    (0b10, 2, 254, 0),      // EOB
    (0b11, 2, 0, 1),
    (0b011, 3, 1, 1),
    (0b0100, 4, 0, 2),
    (0b0101, 4, 2, 1),
    (0b00101, 5, 0, 3),
    (0b00111, 5, 3, 1),
    (0b00110, 5, 4, 1),
    (0b000110, 6, 1, 2),
    (0b000111, 6, 5, 1),
    (0b000101, 6, 6, 1),
    (0b000100, 6, 7, 1),
    (0b000001, 6, 255, 0),  // ESCAPE
    (0b0000110, 7, 0, 4),
    (0b0000100, 7, 2, 2),
    (0b0000111, 7, 8, 1),
    (0b0000101, 7, 9, 1),
    (0b00100110, 8, 0, 5),
    (0b00100001, 8, 0, 6),
    (0b00100101, 8, 1, 3),
    (0b00100100, 8, 3, 2),
    (0b00100111, 8, 10, 1),
    (0b00100011, 8, 11, 1),
    (0b00100010, 8, 12, 1),
    (0b00100000, 8, 13, 1),
    (0b0000001010, 10, 0, 7),
    (0b0000001100, 10, 1, 4),
    (0b0000001011, 10, 2, 3),
    (0b0000001111, 10, 4, 2),
    (0b0000001001, 10, 5, 2),
    (0b0000001110, 10, 14, 1),
    (0b0000001101, 10, 15, 1),
    (0b0000001000, 10, 16, 1),
    (0b000000011101, 12, 0, 8),
    (0b000000011000, 12, 0, 9),
    (0b000000010011, 12, 0, 10),
    (0b000000010000, 12, 0, 11),
    (0b000000011011, 12, 1, 5),
    (0b000000010100, 12, 2, 4),
    (0b000000011100, 12, 3, 3),
    (0b000000010010, 12, 4, 3),
    (0b000000011110, 12, 6, 2),
    (0b000000010101, 12, 7, 2),
    (0b000000010001, 12, 8, 2),
    (0b000000011111, 12, 17, 1),
    (0b000000011010, 12, 18, 1),
    (0b000000011001, 12, 19, 1),
    (0b000000010111, 12, 20, 1),
    (0b000000010110, 12, 21, 1),
    (0b0000000011010, 13, 0, 12),
    (0b0000000011001, 13, 0, 13),
    (0b0000000011000, 13, 0, 14),
    (0b0000000010111, 13, 0, 15),
    (0b0000000010110, 13, 1, 6),
    (0b0000000010101, 13, 1, 7),
    (0b0000000010100, 13, 2, 5),
    (0b0000000010011, 13, 3, 4),
    (0b0000000010010, 13, 5, 3),
    (0b0000000010001, 13, 9, 2),
    (0b0000000010000, 13, 10, 2),
    (0b0000000011111, 13, 22, 1),
    (0b0000000011110, 13, 23, 1),
    (0b0000000011101, 13, 24, 1),
    (0b0000000011100, 13, 25, 1),
    (0b0000000011011, 13, 26, 1),
    (0b00000000011111, 14, 0, 16),
    (0b00000000011110, 14, 0, 17),
    (0b00000000011101, 14, 0, 18),
    (0b00000000011100, 14, 0, 19),
    (0b00000000011011, 14, 0, 20),
    (0b00000000011010, 14, 0, 21),
    (0b00000000011001, 14, 0, 22),
    (0b00000000011000, 14, 0, 23),
    (0b00000000010111, 14, 0, 24),
    (0b00000000010110, 14, 0, 25),
    (0b00000000010101, 14, 0, 26),
    (0b00000000010100, 14, 0, 27),
    (0b00000000010011, 14, 0, 28),
    (0b00000000010010, 14, 0, 29),
    (0b00000000010001, 14, 0, 30),
    (0b00000000010000, 14, 0, 31),
    (0b000000000010000, 15, 0, 40),
    (0b000000000010001, 15, 0, 39),
    (0b000000000010010, 15, 0, 38),
    (0b000000000010011, 15, 0, 37),
    (0b000000000010100, 15, 0, 36),
    (0b000000000010101, 15, 0, 35),
    (0b000000000010110, 15, 0, 34),
    (0b000000000010111, 15, 0, 33),
    (0b000000000011000, 15, 0, 32),
    (0b000000000011001, 15, 1, 14),
    (0b000000000011010, 15, 1, 13),
    (0b000000000011011, 15, 1, 12),
    (0b000000000011100, 15, 1, 11),
    (0b000000000011101, 15, 1, 10),
    (0b000000000011110, 15, 1, 9),
    (0b000000000011111, 15, 1, 8),
    (0b0000000000010011, 16, 1, 15),
    (0b0000000000010010, 16, 1, 16),
    (0b0000000000010001, 16, 1, 17),
    (0b0000000000010000, 16, 1, 18),
    (0b0000000000010100, 16, 6, 3),
    (0b0000000000011010, 16, 11, 2),
    (0b0000000000011001, 16, 12, 2),
    (0b0000000000011000, 16, 13, 2),
    (0b0000000000010111, 16, 14, 2),
    (0b0000000000010110, 16, 15, 2),
    (0b0000000000010101, 16, 16, 2),
    (0b0000000000011111, 16, 27, 1),
    (0b0000000000011110, 16, 28, 1),
    (0b0000000000011101, 16, 29, 1),
    (0b0000000000011100, 16, 30, 1),
    (0b0000000000011011, 16, 31, 1),
];

// ISO/IEC 13818-2 Table B.15 (MPEG-2 intra_vlc_format == 1), without trailing sign bit.
const AC_B15: &[AcEntry] = &[
    (0b10, 2, 0, 1),
    (0b010, 3, 1, 1),
    (0b110, 3, 0, 2),
    (0b0110, 4, 254, 0),    // EOB
    (0b0111, 4, 0, 3),
    (0b00101, 5, 2, 1),
    (0b00110, 5, 1, 2),
    (0b00111, 5, 3, 1),
    (0b11100, 5, 0, 4),
    (0b11101, 5, 0, 5),
    (0b000100, 6, 0, 7),
    (0b000101, 6, 0, 6),
    (0b000110, 6, 4, 1),
    (0b000111, 6, 5, 1),
    (0b000001, 6, 255, 0),  // ESCAPE
    (0b0000100, 7, 7, 1),
    (0b0000101, 7, 8, 1),
    (0b0000110, 7, 6, 1),
    (0b0000111, 7, 2, 2),
    (0b1111000, 7, 9, 1),
    (0b1111001, 7, 1, 3),
    (0b1111010, 7, 10, 1),
    (0b1111011, 7, 0, 8),
    (0b1111100, 7, 0, 9),
    (0b00100000, 8, 1, 5),
    (0b00100001, 8, 11, 1),
    (0b00100010, 8, 0, 11),
    (0b00100011, 8, 0, 10),
    (0b00100100, 8, 13, 1),
    (0b00100101, 8, 12, 1),
    (0b00100110, 8, 3, 2),
    (0b00100111, 8, 1, 4),
    (0b11111010, 8, 0, 12),
    (0b11111011, 8, 0, 13),
    (0b11111100, 8, 2, 3),
    (0b11111101, 8, 4, 2),
    (0b11111110, 8, 0, 14),
    (0b11111111, 8, 0, 15),
    (0b000000100, 9, 5, 2),
    (0b000000101, 9, 14, 1),
    (0b000000111, 9, 15, 1),
    (0b0000001100, 10, 2, 4),
    (0b0000001101, 10, 16, 1),
    (0b000000010001, 12, 8, 2),
    (0b000000010010, 12, 4, 3),
    (0b000000010101, 12, 7, 2),
    (0b000000010110, 12, 21, 1),
    (0b000000010111, 12, 20, 1),
    (0b000000011001, 12, 19, 1),
    (0b000000011010, 12, 18, 1),
    (0b000000011100, 12, 3, 3),
    (0b000000011110, 12, 6, 2),
    (0b000000011111, 12, 17, 1),
    (0b0000000010000, 13, 10, 2),
    (0b0000000010001, 13, 9, 2),
    (0b0000000010010, 13, 5, 3),
    (0b0000000010011, 13, 3, 4),
    (0b0000000010100, 13, 2, 5),
    (0b0000000010101, 13, 1, 7),
    (0b0000000010110, 13, 1, 6),
    (0b0000000011011, 13, 26, 1),
    (0b0000000011100, 13, 25, 1),
    (0b0000000011101, 13, 24, 1),
    (0b0000000011110, 13, 23, 1),
    (0b0000000011111, 13, 22, 1),
    (0b00000000010000, 14, 0, 31),
    (0b00000000010001, 14, 0, 30),
    (0b00000000010010, 14, 0, 29),
    (0b00000000010011, 14, 0, 28),
    (0b00000000010100, 14, 0, 27),
    (0b00000000010101, 14, 0, 26),
    (0b00000000010110, 14, 0, 25),
    (0b00000000010111, 14, 0, 24),
    (0b00000000011000, 14, 0, 23),
    (0b00000000011001, 14, 0, 22),
    (0b00000000011010, 14, 0, 21),
    (0b00000000011011, 14, 0, 20),
    (0b00000000011100, 14, 0, 19),
    (0b00000000011101, 14, 0, 18),
    (0b00000000011110, 14, 0, 17),
    (0b00000000011111, 14, 0, 16),
    (0b000000000010000, 15, 0, 40),
    (0b000000000010001, 15, 0, 39),
    (0b000000000010010, 15, 0, 38),
    (0b000000000010011, 15, 0, 37),
    (0b000000000010100, 15, 0, 36),
    (0b000000000010101, 15, 0, 35),
    (0b000000000010110, 15, 0, 34),
    (0b000000000010111, 15, 0, 33),
    (0b000000000011000, 15, 0, 32),
    (0b000000000011001, 15, 1, 14),
    (0b000000000011010, 15, 1, 13),
    (0b000000000011011, 15, 1, 12),
    (0b000000000011100, 15, 1, 11),
    (0b000000000011101, 15, 1, 10),
    (0b000000000011110, 15, 1, 9),
    (0b000000000011111, 15, 1, 8),
    (0b0000000000010000, 16, 1, 18),
    (0b0000000000010001, 16, 1, 17),
    (0b0000000000010010, 16, 1, 16),
    (0b0000000000010011, 16, 1, 15),
    (0b0000000000010100, 16, 6, 3),
    (0b0000000000010101, 16, 16, 2),
    (0b0000000000010110, 16, 15, 2),
    (0b0000000000010111, 16, 14, 2),
    (0b0000000000011000, 16, 13, 2),
    (0b0000000000011001, 16, 12, 2),
    (0b0000000000011010, 16, 11, 2),
    (0b0000000000011011, 16, 31, 1),
    (0b0000000000011100, 16, 30, 1),
    (0b0000000000011101, 16, 29, 1),
    (0b0000000000011110, 16, 28, 1),
    (0b0000000000011111, 16, 27, 1),
];

/// Fast prefix lookup built once per decoder (`65536` entries? No, split 8-bit fast + fallback!).
struct AcTable {
    fast: [(u8, u8, i16); 256], // (len, run, level) for len <= 8
    slow: &'static [AcEntry],
}

impl AcTable {
    fn build(entries: &'static [AcEntry]) -> Self {
        let mut fast = [(0u8, 0u8, 0i16); 256];
        for &(code, len, run, level) in entries {
            if len <= 8 {
                let shift = 8 - len;
                let lo = (code as usize) << shift;
                let hi = lo + (1usize << shift);
                for slot in &mut fast[lo..hi] {
                    *slot = (len, run, level);
                }
            }
        }
        Self { fast, slow: entries }
    }

    #[inline]
    fn decode(&self, br: &mut BitReader<'_>) -> Option<(u8, i32)> {
        if br.bits_left() < 2 {
            return None;
        }
        let p16 = br.peek_u32(16) as u16;
        let top8 = (p16 >> 8) as usize;
        let (fl, fr, fv) = self.fast[top8];
        if fl != 0 {
            br.skip(fl as usize);
            if fr == 254 {
                return Some((254, 0));
            }
            if fr == 255 {
                let run = br.read(6) as u8;
                let raw = br.read(12) as i32;
                let lvl = if raw >= 2048 { raw - 4096 } else { raw };
                return Some((run, lvl));
            }
            let sign = br.read(1);
            let lvl = if sign != 0 { -i32::from(fv) } else { i32::from(fv) };
            return Some((fr, lvl));
        }
        for &(code, len, run, level) in self.slow {
            if len > 8 && (p16 >> (16 - len)) == code {
                br.skip(len as usize);
                let sign = br.read(1);
                let lvl = if sign != 0 { -i32::from(level) } else { i32::from(level) };
                return Some((run, lvl));
            }
        }
        None
    }
}

/// Separable floating-point 8×8 2D IDCT (fast enough for ~2–6 I-frames/sec in pure safe Rust).
fn idct_8x8(block: &[i32; 64], cos_tbl: &[[f32; 8]; 8], out: &mut [u8; 64]) {
    let mut tmp = [0.0f32; 64];
    for r in 0..8 {
        let row = r * 8;
        let mut any_ac = false;
        for c in 1..8 {
            if block[row + c] != 0 {
                any_ac = true;
                break;
            }
        }
        if !any_ac {
            let v = block[row] as f32 * 0.35355338;
            for x in 0..8 {
                tmp[row + x] = v;
            }
            continue;
        }
        for x in 0..8 {
            let mut sum = 0.0f32;
            for u in 0..8 {
                let b = block[row + u];
                if b != 0 {
                    sum += b as f32 * cos_tbl[u][x];
                }
            }
            tmp[row + x] = sum;
        }
    }
    for x in 0..8 {
        for y in 0..8 {
            let mut sum = 0.0f32;
            for v in 0..8 {
                sum += tmp[v * 8 + x] * cos_tbl[v][y];
            }
            out[y * 8 + x] = sum.round().clamp(0.0, 255.0) as u8;
        }
    }
}

fn build_idct_cos_table() -> [[f32; 8]; 8] {
    let mut tbl = [[0.0f32; 8]; 8];
    let inv_sqrt2 = std::f32::consts::FRAC_1_SQRT_2;
    for u in 0..8 {
        let cu = if u == 0 { inv_sqrt2 } else { 1.0 };
        for x in 0..8 {
            let ang = ((2 * x + 1) * u) as f32 * std::f32::consts::PI / 16.0;
            tbl[u][x] = 0.5 * cu * ang.cos();
        }
    }
    tbl
}

/// Stateful MPEG-2 I-frame decoder holding sequence headers and VLC tables.
pub struct Mpeg2IframeDecoder {
    width: usize,
    height: usize,
    intra_quant: [u8; 64],
    b14: AcTable,
    b15: AcTable,
    cos_tbl: [[f32; 8]; 8],
}

impl Default for Mpeg2IframeDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl Mpeg2IframeDecoder {
    pub fn new() -> Self {
        Self {
            width: 0,
            height: 0,
            intra_quant: DEFAULT_INTRA_QUANT,
            b14: AcTable::build(AC_B14),
            b15: AcTable::build(AC_B15),
            cos_tbl: build_idct_cos_table(),
        }
    }

    /// Decode the first complete MPEG-2 I-frame found in `es_bytes` (elementary video stream).
    /// Returns `(Some(VideoFrame), consumed_bytes)`.
    pub fn decode_next_iframe(&mut self, es: &[u8]) -> (Option<VideoFrame>, usize) {
        let mut pos = 0usize;
        let mut in_ipic = false;
        let mut pic_start = 0usize;
        let mut dc_prec = 0u8;
        let mut q_scale_type = false;
        let mut intra_vlc = false;
        let mut alt_scan = false;
        let mut frame_pred = true;
        let mut slices: Vec<(usize, usize)> = Vec::new();

        while let Some(sc_pos) = find_start_code(es, pos) {
            let code = es[sc_pos + 3];
            if in_ipic && !slices.is_empty() && (code == 0x00 || code == 0xB3 || code == 0xB8 || code == 0xB7) {
                if let Some(last) = slices.last_mut() {
                    last.1 = sc_pos;
                }
                let frame = self.decode_slices(es, &slices, dc_prec, q_scale_type, intra_vlc, alt_scan, frame_pred);
                return (frame, sc_pos);
            }
            if in_ipic && (0x01..=0xAF).contains(&code) {
                if let Some(last) = slices.last_mut() {
                    last.1 = sc_pos;
                }
                slices.push((sc_pos, es.len()));
                pos = sc_pos + 4;
                continue;
            }
            match code {
                0xB3 => {
                    // Sequence header
                    if sc_pos + 12 <= es.len() {
                        let w = ((usize::from(es[sc_pos + 4]) << 4) | (usize::from(es[sc_pos + 5]) >> 4)).min(1024);
                        let h = (((usize::from(es[sc_pos + 5]) & 0xF) << 8) | usize::from(es[sc_pos + 6])).min(1024);
                        if w >= 16 && h >= 16 {
                            self.width = w;
                            self.height = h;
                        }
                        let load_intra = (es[sc_pos + 11] & 2) != 0;
                        if load_intra && sc_pos + 12 + 64 <= es.len() {
                            let mut br = BitReader::new(&es[sc_pos + 11..]);
                            br.skip(7);
                            for i in 0..64 {
                                self.intra_quant[ZIGZAG[i]] = (br.read(8) as u8).max(1);
                            }
                        } else {
                            self.intra_quant = DEFAULT_INTRA_QUANT;
                        }
                    }
                    pos = sc_pos + 4;
                }
                0x00 => {
                    // Picture header
                    if sc_pos + 6 <= es.len() {
                        let ptype = (es[sc_pos + 5] >> 3) & 7;
                        in_ipic = ptype == 1;
                        pic_start = sc_pos;
                        slices.clear();
                    }
                    pos = sc_pos + 4;
                }
                0xB5 => {
                    // Extension header
                    if sc_pos + 9 <= es.len() {
                        let ext_id = es[sc_pos + 4] >> 4;
                        if ext_id == 8 && in_ipic {
                            // Picture coding extension (ISO 13818-2 6.2.3.1)
                            let mut br = BitReader::new(&es[sc_pos + 4..]);
                            br.skip(4); // ext_id
                            br.skip(16); // f_codes
                            dc_prec = br.read(2) as u8;
                            let _pic_struct = br.read(2);
                            let _tff = br.read(1);
                            frame_pred = br.read(1) != 0;
                            let _conceal = br.read(1);
                            q_scale_type = br.read(1) != 0;
                            intra_vlc = br.read(1) != 0;
                            alt_scan = br.read(1) != 0;
                        }
                    }
                    pos = sc_pos + 4;
                }
                _ => {
                    pos = sc_pos + 4;
                }
            }
        }
        let _ = pic_start;
        (None, es.len().saturating_sub(4))
    }

    #[allow(clippy::too_many_arguments)]
    fn decode_slices(
        &self,
        es: &[u8],
        slices: &[(usize, usize)],
        dc_prec: u8,
        q_scale_type: bool,
        intra_vlc: bool,
        alt_scan: bool,
        frame_pred: bool,
    ) -> Option<VideoFrame> {
        if self.width < 16 || self.height < 16 {
            return None;
        }
        let mb_w = self.width.div_ceil(16);
        let mb_h = self.height.div_ceil(16);
        let y_w = mb_w * 16;
        let y_h = mb_h * 16;
        let c_w = mb_w * 8;
        let c_h = mb_h * 8;
        let mut y_plane = vec![16u8; y_w * y_h];
        let mut cb_plane = vec![128u8; c_w * c_h];
        let mut cr_plane = vec![128u8; c_w * c_h];

        let scan = if alt_scan { &ALT_SCAN } else { &ZIGZAG };
        let ac_tbl = if intra_vlc { &self.b15 } else { &self.b14 };
        let dc_mult = match dc_prec {
            0 => 8,
            1 => 4,
            2 => 2,
            _ => 1,
        };
        let dc_reset = 128i32 << dc_prec;

        for &(start, end) in slices {
            if start + 5 >= end || end > es.len() {
                continue;
            }
            let slice_row = usize::from(es[start + 3].saturating_sub(1));
            if slice_row >= mb_h {
                continue;
            }
            let mut br = BitReader::new(&es[start + 4..end]);
            let qcode = br.read(5) as usize;
            let mut qscale = if q_scale_type {
                NON_LINEAR_QSCALE[qcode.min(31)]
            } else {
                (qcode as i32) * 2
            }
            .max(1);
            // Extra bit slice
            while br.bits_left() > 0 && br.read(1) != 0 {
                br.skip(8);
            }

            let mut dc_pred = [dc_reset; 3];
            let mut mb_x = 0usize;
            let mut first_mb = true;

            while br.bits_left() >= 8 {
                if br.peek_u32(23) == 0 {
                    break;
                }
                let Some(inc) = decode_mba_inc(&mut br) else {
                    break;
                };
                if first_mb {
                    mb_x = inc.saturating_sub(1);
                    first_mb = false;
                } else {
                    mb_x += inc;
                }
                if mb_x >= mb_w {
                    break;
                }
                // I-picture macroblock_type (Table B.2): `1` = intra, `01` = intra + quant.
                let has_quant = if br.read(1) == 1 {
                    false
                } else if br.read(1) == 1 {
                    true
                } else {
                    break;
                };
                let mut field_dct = false;
                if !frame_pred {
                    field_dct = br.read(1) != 0;
                }
                if has_quant {
                    let qc = br.read(5) as usize;
                    qscale = if q_scale_type {
                        NON_LINEAR_QSCALE[qc.min(31)]
                    } else {
                        (qc as i32) * 2
                    }
                    .max(1);
                }

                let mut blk_pixels = [[0u8; 64]; 6];
                for bi in 0..6usize {
                    let comp = if bi < 4 { 0 } else { bi - 3 };
                    let diff = decode_dc_diff(&mut br, comp != 0);
                    dc_pred[comp] = (dc_pred[comp] + diff).clamp(0, (256 << dc_prec) - 1);
                    let mut coeff = [0i32; 64];
                    coeff[0] = dc_pred[comp] * dc_mult;
                    let mut sum = coeff[0];
                    let mut k = 1usize;
                    let mut ac_ok = true;
                    let mut ac_cnt = 0usize;
                    loop {
                        let Some((run, level)) = ac_tbl.decode(&mut br) else {
                            ac_ok = false;
                            break;
                        };
                        if run == 254 {
                            break;
                        }
                        ac_cnt += 1;
                        if ac_cnt > 64 {
                            ac_ok = false;
                            break;
                        }
                        k += usize::from(run);
                        if k < 64 {
                            let pos = scan[k];
                            let mut val =
                                (2 * level * i32::from(self.intra_quant[pos]) * qscale) / 32;
                            val = val.clamp(-2048, 2047);
                            coeff[pos] = val;
                            sum += val;
                            k += 1;
                        }
                    }
                    if !ac_ok {
                        break;
                    }
                    if (sum & 1) == 0 {
                        coeff[63] ^= 1;
                    }
                    idct_8x8(&coeff, &self.cos_tbl, &mut blk_pixels[bi]);
                }

                // Store 4 luma blocks into Y plane
                let bx = mb_x * 16;
                let by = slice_row * 16;
                if !field_dct {
                    for bi in 0..4 {
                        let ox = bx + (bi & 1) * 8;
                        let oy = by + (bi >> 1) * 8;
                        for r in 0..8 {
                            let dst = (oy + r) * y_w + ox;
                            y_plane[dst..dst + 8].copy_from_slice(&blk_pixels[bi][r * 8..r * 8 + 8]);
                        }
                    }
                } else {
                    for bi in 0..4 {
                        let ox = bx + (bi & 1) * 8;
                        let field = bi >> 1;
                        for r in 0..8 {
                            let dst = (by + r * 2 + field) * y_w + ox;
                            y_plane[dst..dst + 8].copy_from_slice(&blk_pixels[bi][r * 8..r * 8 + 8]);
                        }
                    }
                }
                // Store Cb and Cr 8×8 blocks
                let cx = mb_x * 8;
                let cy = slice_row * 8;
                for r in 0..8 {
                    let dst = (cy + r) * c_w + cx;
                    cb_plane[dst..dst + 8].copy_from_slice(&blk_pixels[4][r * 8..r * 8 + 8]);
                    cr_plane[dst..dst + 8].copy_from_slice(&blk_pixels[5][r * 8..r * 8 + 8]);
                }
            }
        }

    // Convert YCbCr 4:2:0 to RGBA8 (BT.601 studio swing).
        // Detect PS2 field-packed 640x448 streams (two 640x224 fields stacked vertically)
        // by comparing upper and lower halves; when matched, emit the crisp progressive top field.
        let w = self.width;
        let full_h = self.height;
        let field_packed = full_h >= 256 && (full_h & 1) == 0 && {
            let half = full_h / 2;
            let mut diff_sum = 0u64;
            let mut samples = 0u64;
            for y in (16..half.saturating_sub(16)).step_by(8) {
                for x in (16..w.saturating_sub(16)).step_by(16) {
                    let a = i32::from(y_plane[y * y_w + x]);
                    let b = i32::from(y_plane[(y + half) * y_w + x]);
                    diff_sum += (a - b).unsigned_abs() as u64;
                    samples += 1;
                }
            }
            samples > 0 && (diff_sum / samples) < 16
        };
        let h = if field_packed { full_h / 2 } else { full_h };
        let mut rgba = vec![255u8; w * h * 4];
        for y in 0..h {
            let yrow = y * y_w;
            let crow = (y >> 1) * c_w;
            let drow = y * w * 4;
            for x in 0..w {
                let yy = (i32::from(y_plane[yrow + x]) - 16).max(0) * 298;
                let cb = i32::from(cb_plane[crow + (x >> 1)]) - 128;
                let cr = i32::from(cr_plane[crow + (x >> 1)]) - 128;
                let r = ((yy + 409 * cr + 128) >> 8).clamp(0, 255) as u8;
                let g = ((yy - 100 * cb - 208 * cr + 128) >> 8).clamp(0, 255) as u8;
                let b = ((yy + 516 * cb + 128) >> 8).clamp(0, 255) as u8;
                let di = drow + x * 4;
                rgba[di] = r;
                rgba[di + 1] = g;
                rgba[di + 2] = b;
                rgba[di + 3] = 255;
            }
        }
        Some(VideoFrame {
            width: w as u32,
            height: h as u32,
            rgba,
        })
    }
}

fn find_start_code(data: &[u8], mut i: usize) -> Option<usize> {
    while i + 4 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// Incremental DVD-9 Layer-1 `.pss` intro video frame reader (decodes I-frames on demand).
pub struct PssIntroReader {
    file: File,
    cursor: u64,
    end_offset: u64,
    es_buf: Vec<u8>,
    dec: Mpeg2IframeDecoder,
}

impl PssIntroReader {
    /// Locate and open the primary Layer-1 `.pss` intro video stream on a DVD-9 disc image.
    pub fn open_best_intro(iso_path: &Path, layer0_sectors: u64, total_sectors: u64) -> Option<Self> {
        let streams = crate::pss::scan_iso_pss_streams(iso_path, layer0_sectors, total_sectors, 24);
        let total_bytes = total_sectors.saturating_mul(2048);
        let best = streams
            .iter()
            .enumerate()
            .filter(|(_, s)| s.width.is_some())
            .max_by_key(|(i, s)| {
                let next = streams.get(i + 1).map_or(total_bytes, |n| n.byte_offset);
                next.saturating_sub(s.byte_offset)
            })
            .map(|(_, s)| s)
            .or_else(|| streams.first())?;
        Self::open(iso_path, best.byte_offset, 128 * 1024 * 1024).ok()
    }

    pub fn open(iso_path: &Path, start_offset: u64, max_bytes: u64) -> std::io::Result<Self> {
        let mut file = File::open(iso_path)?;
        let len = file.metadata()?.len();
        let end_offset = start_offset.saturating_add(max_bytes).min(len);
        file.seek(SeekFrom::Start(start_offset))?;
        Ok(Self {
            file,
            cursor: start_offset,
            end_offset,
            es_buf: Vec::with_capacity(512 * 1024),
            dec: Mpeg2IframeDecoder::new(),
        })
    }

    /// Read and decode the next MPEG-2 I-frame from the `.pss` stream (skipping `skip_iframes` first).
    pub fn next_iframe(&mut self, skip_iframes: usize) -> Option<VideoFrame> {
        let mut skipped = 0usize;
        let mut raw_chunk = vec![0u8; 256 * 1024];
        for _ in 0..48 {
            if self.es_buf.len() >= 192 * 1024 {
                let (frame, consumed) = self.dec.decode_next_iframe(&self.es_buf);
                if consumed > 0 {
                    self.es_buf.drain(..consumed.min(self.es_buf.len()));
                }
                if let Some(f) = frame {
                    if skipped < skip_iframes {
                        skipped += 1;
                        continue;
                    }
                    return Some(f);
                }
            }
            if self.cursor >= self.end_offset {
                if !self.es_buf.is_empty() {
                    let (frame, _) = self.dec.decode_next_iframe(&self.es_buf);
                    self.es_buf.clear();
                    return frame;
                }
                return None;
            }
            let want = ((self.end_offset - self.cursor) as usize).min(raw_chunk.len());
            let n = self.file.read(&mut raw_chunk[..want]).ok()?;
            if n == 0 {
                return None;
            }
            let used = demux_pes_video(&raw_chunk[..n], &mut self.es_buf);
            // Rewind any partial trailing PES packet so it parses cleanly on the next read.
            if used < n && used > 0 {
                let back = (n - used) as i64;
                let _ = self.file.seek(SeekFrom::Current(-back));
                self.cursor += used as u64;
            } else {
                self.cursor += n as u64;
            }
            if self.es_buf.len() > 2 * 1024 * 1024 {
                let drop = self.es_buf.len() - 1024 * 1024;
                self.es_buf.drain(..drop);
            }
        }
        None
    }
}

fn demux_pes_video(buf: &[u8], out: &mut Vec<u8>) -> usize {
    let mut pos = 0usize;
    while pos + 6 <= buf.len() {
        if buf[pos] == 0 && buf[pos + 1] == 0 && buf[pos + 2] == 1 {
            let code = buf[pos + 3];
            if code == 0xBA {
                if pos + 14 > buf.len() {
                    return pos;
                }
                pos += 14;
                continue;
            }
            if code == 0xBB || code == 0xBE || code == 0xBF || code == 0xBD || (0xC0..=0xEF).contains(&code) {
                let plen = usize::from(u16::from_be_bytes([buf[pos + 4], buf[pos + 5]]));
                if pos + 6 + plen > buf.len() {
                    return pos;
                }
                if code == 0xE0 && pos + 9 <= buf.len() {
                    let hlen = usize::from(buf[pos + 8]);
                    let pay_start = pos + 9 + hlen;
                    let pay_end = pos + 6 + plen;
                    if pay_start < pay_end {
                        out.extend_from_slice(&buf[pay_start..pay_end]);
                    }
                }
                pos += 6 + plen;
                continue;
            }
        }
        pos += 1;
    }
    pos
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idct_dc_only_block_produces_flat_luma() {
        let cos = build_idct_cos_table();
        let mut blk = [0i32; 64];
        blk[0] = 1024; // 1024 / 8 = 128
        let mut out = [0u8; 64];
        idct_8x8(&blk, &cos, &mut out);
        assert!(out.iter().all(|&v| (i32::from(v) - 128).abs() <= 1));
    }
}
