//! Pure-Rust clean-room parsers for PS2-era `RoFS` / `MDLS` / `Tex1` / `SpecDB`
//! racing game assets.
//!
//! No copyrighted data is embedded; callers mount their own ISO9660 image or
//! unpacked/locally-packed directory at runtime via [`AssetSource`].

pub mod ads;
pub mod bestline;
pub mod engn;
pub mod font;
pub mod gpb;
pub mod inst;
pub mod iso;
pub mod math;
pub mod mdls;
pub mod mot1;
pub mod mpeg2;
pub mod mproject;
pub mod pss;
pub mod rep4;
pub mod rofs;
pub mod runway;
pub mod specdb;
pub mod tex1;

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use crate::iso::DiscInfo;
use crate::rofs::{RoFsVolume, VolumeStats};

#[derive(Debug)]
pub enum Error {
    Io(std::io::Error),
    Format(String),
    NotFound(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(e) => write!(f, "I/O error: {e}"),
            Error::Format(m) => write!(f, "format error: {m}"),
            Error::NotFound(p) => write!(f, "asset not found: {p}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// Read-only virtual filesystem backed by a user-supplied ISO, standalone
/// `.VOL` archive, or unpacked/packed local directory.
pub enum AssetSource {
    Iso {
        disc: DiscInfo,
        volume_name: String,
        volume: RoFsVolume,
    },
    Volume {
        path: PathBuf,
        volume: RoFsVolume,
    },
    Dir {
        root: PathBuf,
        paths: Vec<String>,
    },
}

impl AssetSource {
    pub fn open_iso(path: &Path) -> Result<Self> {
        let disc = iso::read_disc_info(path)?;
        let vol_entry = disc
            .find_main_volume()
            .ok_or_else(|| Error::Format("no .VOL archive found in ISO root".to_string()))?
            .clone();
        let volume = RoFsVolume::open(path, vol_entry.sector as u64, vol_entry.size as u64)?;
        Ok(Self::Iso {
            disc,
            volume_name: vol_entry.name,
            volume,
        })
    }

    pub fn open_volume(path: &Path) -> Result<Self> {
        let len = fs::metadata(path)?.len();
        let volume = RoFsVolume::open(path, 0, len)?;
        Ok(Self::Volume {
            path: path.to_path_buf(),
            volume,
        })
    }

    pub fn open_dir(root: &Path) -> Result<Self> {
        if !root.is_dir() {
            return Err(Error::NotFound(root.display().to_string()));
        }
        let mut paths = Vec::new();
        collect_dir_paths(root, root, &mut paths)?;
        paths.sort();
        Ok(Self::Dir {
            root: root.to_path_buf(),
            paths,
        })
    }

    pub fn disc_info(&self) -> Option<&DiscInfo> {
        match self {
            Self::Iso { disc, .. } => Some(disc),
            _ => None,
        }
    }

    pub fn volume_stats(&self) -> Option<&VolumeStats> {
        match self {
            Self::Iso { volume, .. } | Self::Volume { volume, .. } => Some(volume.stats()),
            Self::Dir { .. } => None,
        }
    }

    pub fn list_paths(&self) -> &[String] {
        match self {
            Self::Iso { volume, .. } | Self::Volume { volume, .. } => volume.paths(),
            Self::Dir { paths, .. } => paths,
        }
    }

    pub fn exists(&self, rel: &str) -> bool {
        let key = rel.trim_start_matches('/');
        match self {
            Self::Iso { volume, .. } | Self::Volume { volume, .. } => volume.entry(key).is_some(),
            Self::Dir { root, .. } => root.join(key).is_file(),
        }
    }

    pub fn read_file(&self, rel: &str) -> Result<Vec<u8>> {
        let key = rel.trim_start_matches('/');
        if key.contains("..") {
            return Err(Error::Format(format!("invalid relative path: {key}")));
        }
        match self {
            Self::Iso { volume, .. } | Self::Volume { volume, .. } => volume.read_file(key),
            Self::Dir { root, .. } => {
                let full = root.join(key);
                match fs::read(&full) {
                    Ok(bytes) => Ok(bytes),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        Err(Error::NotFound(key.to_string()))
                    }
                    Err(e) => Err(Error::Io(e)),
                }
            }
        }
    }

    /// Return the underlying compressed/raw bytes plus compression flag when backed by a volume.
    pub fn file_size(&self, rel: &str) -> Option<(u64, u64, bool)> {
        let key = rel.trim_start_matches('/');
        match self {
            Self::Iso { volume, .. } | Self::Volume { volume, .. } => volume.entry(key).map(|e| {
                (
                    e.compressed_size as u64,
                    e.uncompressed_size as u64,
                    e.compressed,
                )
            }),
            Self::Dir { root, .. } => fs::metadata(root.join(key))
                .ok()
                .map(|m| (m.len(), m.len(), false)),
        }
    }
}

fn collect_dir_paths(root: &Path, dir: &Path, out: &mut Vec<String>) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let name = entry.file_name();
        if name.to_string_lossy().starts_with('.') {
            continue;
        }
        if path.is_dir() {
            collect_dir_paths(root, &path, out)?;
        } else if path.is_file() {
            if let Ok(rel) = path.strip_prefix(root) {
                out.push(rel.to_string_lossy().replace('\\', "/"));
            }
        }
    }
    Ok(())
}
