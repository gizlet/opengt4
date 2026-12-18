//! Offline local handheld asset packer (`opengt4 pack`).
//!
//! Converts a user's own ISO image (or standalone `.VOL`) into a compact,
//! standalone directory under `<output>` with `<output>/.opengt4/pack.json`.
//!
//! - **v1 (M1)**: strips FMV movies, optionally omits bulky uncompressed `bgm/`
//!   and `narration/`, supports full or selective (`--car` / `--course`) subset
//!   packing, and writes `AssetSource`-compatible files ready to copy to a
//!   Gizlet handheld and launch via `opengt4 --data <output>`.
//! - **v2 (M3 roadmap)**: adds pure-Rust ETC2/EAC mip-chained texture baking
//!   (`.og4tex`), pre-decoded meshes (`.og4msh`), and compact `SpecDB` index
//!   (`.og4idx`).
//!
//! Packed output is derived solely from the user's legally owned disc on their
//! own machine and must never be committed or redistributed.

pub mod bake;
pub mod v2;

use std::collections::HashSet;
use std::fs;
use std::path::Path;

pub use game_kit_pack::etc2;
use opengt4_formats::{AssetSource, Error, Result};

/// Manifest schema version stored in `<output>/.opengt4/pack.json` for `raw-v1`.
pub const PACK_MANIFEST_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackFormat {
    /// Raw extracted VFS files (v1).
    RawV1,
    /// Pre-atlased ETC2 `.og4tex` + zlib `.og4msh` with QEM LOD1 (v2, default).
    Og4V2,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackMode {
    /// Standalone directory: copy straight to the handheld, no ISO required.
    Standalone,
    /// Subset pack: includes `specdb/`, `rtext/`, plus only selected cars/courses.
    Subset,
}

#[derive(Debug, Clone)]
pub struct PackOptions {
    pub format: PackFormat,
    pub mode: PackMode,
    pub include_bgm: bool,
    pub include_narration: bool,
    pub include_sound: bool,
    pub include_lod: bool,
    pub include_wheels: bool,
    pub include_ui: bool,
    pub cars: Vec<String>,
    pub courses: Vec<String>,
    pub max_texture_dim: u32,
    /// Maximum `Pat0` paint variations to bake per car in `og4-v2` (default `1`).
    pub max_paints: usize,
    /// Generate QEM-decimated distant-car `lod1` meshes in `og4-v2` (default `true`).
    pub generate_lod: bool,
    /// QEM triangle retention ratio for course geometry in `og4-v2` (`0.20..=1.0`, default `0.45`).
    pub course_lod_ratio: f32,
}

impl Default for PackOptions {
    fn default() -> Self {
        Self {
            format: PackFormat::Og4V2,
            mode: PackMode::Standalone,
            include_bgm: false,
            include_narration: false,
            include_sound: true,
            include_lod: true,
            include_wheels: true,
            include_ui: true,
            cars: Vec::new(),
            courses: Vec::new(),
            max_texture_dim: 512,
            max_paints: 1,
            generate_lod: true,
            course_lod_ratio: 0.35,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct PackReport {
    pub files_written: usize,
    pub files_skipped: usize,
    pub source_bytes: u64,
    pub output_bytes: u64,
    pub textures_encoded: usize,
    pub texture_pack_bytes: u64,
    pub mesh_pack_bytes: u64,
}

/// Returns `true` if `dir` contains a locally packed dataset marker.
pub fn is_packed_dir(dir: &Path) -> bool {
    dir.join(".opengt4").join("pack.json").is_file()
}

/// Pack a user-supplied ISO / `.VOL` / unpacked directory into `output`.
pub fn pack_source(
    source: &AssetSource,
    output: &Path,
    opts: &PackOptions,
    mut on_progress: impl FnMut(usize, usize, &str),
) -> Result<PackReport> {
    if opts.format == PackFormat::Og4V2 {
        return v2::pack_source_v2(source, output, opts, on_progress);
    }
    if output.exists() && !output.is_dir() {
        return Err(Error::Format(format!(
            "pack output exists and is not a directory: {}",
            output.display()
        )));
    }
    fs::create_dir_all(output)?;

    let car_filter: HashSet<&str> = opts.cars.iter().map(String::as_str).collect();
    let course_filter: HashSet<&str> = opts.courses.iter().map(String::as_str).collect();
    let selective = opts.mode == PackMode::Subset
        || !car_filter.is_empty()
        || !course_filter.is_empty();

    let all_paths = source.list_paths();
    let mut selected = Vec::new();
    let mut skipped = 0usize;

    for path in all_paths {
        if should_include(path, opts, selective, &car_filter, &course_filter) {
            selected.push(path);
        } else {
            skipped += 1;
        }
    }

    let mut report = PackReport {
        files_skipped: skipped,
        ..Default::default()
    };

    let total = selected.len();
    for (idx, rel) in selected.iter().enumerate() {
        if idx % 100 == 0 || idx + 1 == total {
            on_progress(idx + 1, total, rel);
        }
        if let Some((comp, _, _)) = source.file_size(rel) {
            report.source_bytes += comp;
        }
        let data = source.read_file(rel)?;
        let dst = output.join(rel);
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&dst, &data)?;
        report.files_written += 1;
        report.output_bytes += data.len() as u64;
    }

    let meta_dir = output.join(".opengt4");
    fs::create_dir_all(&meta_dir)?;
    let serial = source
        .disc_info()
        .and_then(|d| d.boot_serial.as_deref())
        .unwrap_or("unknown");
    let mode_str = if selective { "subset" } else { "standalone" };
    let manifest = format!(
        "{{\n  \"schema\": {PACK_MANIFEST_VERSION},\n  \"mode\": \"{mode_str}\",\n  \"format\": \"raw-v1\",\n  \"disc_serial\": \"{}\",\n  \"include_bgm\": {},\n  \"include_narration\": {},\n  \"include_sound\": {},\n  \"max_texture_dim\": {},\n  \"files_written\": {},\n  \"files_skipped\": {},\n  \"output_bytes\": {}\n}}\n",
        json_escape(serial),
        opts.include_bgm && !selective,
        opts.include_narration && !selective,
        opts.include_sound && !selective,
        opts.max_texture_dim,
        report.files_written,
        report.files_skipped,
        report.output_bytes,
    );
    fs::write(meta_dir.join("pack.json"), manifest)?;

    Ok(report)
}

fn should_include(
    path: &str,
    opts: &PackOptions,
    selective: bool,
    car_filter: &HashSet<&str>,
    course_filter: &HashSet<&str>,
) -> bool {
    let top = path.split('/').next().unwrap_or("");
    match top {
        "bgm" | "music" => !selective && opts.include_bgm,
        "narration" => !selective && opts.include_narration,
        "sound" => !selective && opts.include_sound,
        "dnas" | "eyetoy" | "printer" => false,
        "specdb" | "rtext" | "text" | "config" | "cameras" => true,
        "projects" if path.starts_with("projects/arcade/") && path.ends_with("/rtext.rt2") => true,
        "car" => {
            if let Some(rest) = path.strip_prefix("car/menu/") {
                if !selective {
                    true
                } else {
                    car_filter.contains(rest)
                }
            } else if let Some(rest) = path.strip_prefix("car/lod/") {
                let stem = rest.strip_suffix(".pat").unwrap_or(rest);
                if !selective {
                    opts.include_lod
                } else {
                    opts.include_lod && car_filter.contains(stem)
                }
            } else if let Some(rest) = path.strip_prefix("car/open/") {
                if !selective {
                    true
                } else {
                    car_filter.contains(rest)
                }
            } else {
                false
            }
        }
        "crs" => {
            if let Some(rest) = path.strip_prefix("crs/bestline/") {
                if !selective {
                    true
                } else {
                    course_filter.contains(rest)
                }
            } else if let Some(rest) = path.strip_prefix("crs/") {
                let stem = rest.split('.').next().unwrap_or(rest);
                if !selective {
                    true
                } else {
                    course_filter.contains(stem)
                }
            } else {
                false
            }
        }
        "wheel" | "tire" | "wing" => !selective && opts.include_wheels,
        "font" | "icon" | "menu" | "piece" | "projects" | "race" | "race_display"
        | "script" | "usedcar" | "character" | "pit" | "advertise" | "fep" | "replay"
        | "description" => !selective && opts.include_ui,
        _ => !selective,
    }
}

pub(crate) fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            c if (c as u32) < 0x20 => {}
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subset_filter_keeps_core_and_requested_items() {
        let opts = PackOptions {
            mode: PackMode::Subset,
            cars: vec!["car_01".to_string()],
            courses: vec!["track_01".to_string()],
            ..Default::default()
        };
        let cars: HashSet<&str> = ["car_01"].into_iter().collect();
        let courses: HashSet<&str> = ["track_01"].into_iter().collect();

        assert!(should_include("specdb/DB/GENERIC_CAR.idi", &opts, true, &cars, &courses));
        assert!(should_include("car/menu/car_01", &opts, true, &cars, &courses));
        assert!(!should_include("car/menu/car_02", &opts, true, &cars, &courses));
        assert!(should_include("crs/track_01", &opts, true, &cars, &courses));
        assert!(!should_include("bgm/track.ads", &opts, true, &cars, &courses));
        assert!(!should_include("dnas/blob", &opts, false, &cars, &courses));
    }
}
