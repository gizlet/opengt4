//! Clean-room header & metadata readers for PS2 `Mot1` motion/animation chunks
//! and `GTRC` camera track containers (`cameras/{replay,start,attach}.cam`).

use crate::{Error, Result};

const MOT1_MAGIC: &[u8; 4] = b"Mot1";
const GTRC_MAGIC: &[u8; 4] = b"GTRC";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mot1Header {
    pub data_offset: u32,
    pub track_count: u16,
    pub channel_count: u16,
    pub keyframe_offset: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GtrcHeader {
    pub file_size: u32,
    pub version: u32,
    pub group_count: u32,
    pub camera_count: u32,
    pub table_offset: u32,
    pub data_offset: u32,
}

pub fn parse_mot1_header(data: &[u8]) -> Result<Mot1Header> {
    if data.len() < 0x20 || &data[0..4] != MOT1_MAGIC {
        return Err(Error::Format("invalid Mot1 header".to_string()));
    }
    Ok(Mot1Header {
        data_offset: u32::from_le_bytes(data[0x10..0x14].try_into().unwrap()),
        track_count: u16::from_le_bytes(data[0x14..0x16].try_into().unwrap()),
        channel_count: u16::from_le_bytes(data[0x16..0x18].try_into().unwrap()),
        keyframe_offset: u32::from_le_bytes(data[0x18..0x1C].try_into().unwrap()),
    })
}

pub fn parse_gtrc_header(data: &[u8]) -> Result<GtrcHeader> {
    if data.len() < 0x38 || &data[0..4] != GTRC_MAGIC {
        return Err(Error::Format("invalid GTRC header".to_string()));
    }
    Ok(GtrcHeader {
        file_size: u32::from_le_bytes(data[0x0C..0x10].try_into().unwrap()),
        version: u32::from_le_bytes(data[0x10..0x14].try_into().unwrap()),
        group_count: u32::from_le_bytes(data[0x20..0x24].try_into().unwrap()),
        camera_count: u32::from_le_bytes(data[0x24..0x28].try_into().unwrap()),
        table_offset: u32::from_le_bytes(data[0x28..0x2C].try_into().unwrap()),
        data_offset: u32::from_le_bytes(data[0x30..0x34].try_into().unwrap()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_synthetic_mot1_and_gtrc() {
        let mut m = vec![0u8; 0x20];
        m[0..4].copy_from_slice(b"Mot1");
        m[0x10..0x14].copy_from_slice(&0x8B0u32.to_le_bytes());
        m[0x14..0x16].copy_from_slice(&1u16.to_le_bytes());
        m[0x16..0x18].copy_from_slice(&4u16.to_le_bytes());
        m[0x18..0x1C].copy_from_slice(&0x900u32.to_le_bytes());
        let mh = parse_mot1_header(&m).unwrap();
        assert_eq!(mh.channel_count, 4);

        let mut g = vec![0u8; 0x40];
        g[0..4].copy_from_slice(b"GTRC");
        g[0x0C..0x10].copy_from_slice(&5252u32.to_le_bytes());
        g[0x10..0x14].copy_from_slice(&4u32.to_le_bytes());
        g[0x20..0x24].copy_from_slice(&1u32.to_le_bytes());
        g[0x24..0x28].copy_from_slice(&33u32.to_le_bytes());
        g[0x28..0x2C].copy_from_slice(&0x40u32.to_le_bytes());
        g[0x30..0x34].copy_from_slice(&0x10C0u32.to_le_bytes());
        let gh = parse_gtrc_header(&g).unwrap();
        assert_eq!(gh.camera_count, 33);
        assert_eq!(gh.version, 4);
    }
}
