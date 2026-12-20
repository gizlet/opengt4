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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PackPreset {
    #[default]
    Custom,
    /// Compact handheld showcase (~20 balanced cars, ~10 diverse circuits incl. rally/wet/endurance).
    Lite,
    /// Expanded roster (~64 diverse cars, ~24 circuits across every category).
    Standard,
    /// Complete disc conversion (all playable cars & courses, streaming ETC2 memory).
    Full,
}

impl PackPreset {
    pub fn parse_str(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "lite" | "compact" | "handheld" => Some(Self::Lite),
            "standard" | "std" | "medium" => Some(Self::Standard),
            "full" | "all" | "complete" => Some(Self::Full),
            "custom" => Some(Self::Custom),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct PackOptions {
    pub format: PackFormat,
    pub mode: PackMode,
    pub preset: PackPreset,
    pub include_bgm: bool,
    /// When `> 0` and `include_bgm` is set, cap bundled `.ads` tracks to a balanced
    /// menu + race subset of full-length songs (ignoring short jingles).
    pub bgm_limit: usize,
    /// Explicit BGM track basenames or VFS paths to include (even in subset mode).
    pub bgm_tracks: Vec<String>,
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
            preset: PackPreset::Custom,
            include_bgm: false,
            bgm_limit: 0,
            bgm_tracks: Vec::new(),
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
            course_lod_ratio: 0.62,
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
    let filter_cars = !car_filter.is_empty()
        || (opts.mode == PackMode::Subset && course_filter.is_empty());
    let filter_courses = !course_filter.is_empty()
        || (opts.mode == PackMode::Subset && car_filter.is_empty());
    let selective = filter_cars || filter_courses;

    let all_paths = source.list_paths();
    let all_refs: Vec<&str> = all_paths.iter().map(String::as_str).collect();
    let bgm_selected: HashSet<&str> = select_bgm_paths(source, &all_refs, opts).into_iter().collect();
    let mut selected = Vec::new();
    let mut skipped = 0usize;

    for path in all_paths {
        let top = path.split('/').next().unwrap_or("");
        let keep = if matches!(top, "bgm" | "music") {
            if !opts.bgm_tracks.is_empty() || opts.bgm_limit > 0 {
                bgm_selected.contains(path.as_str())
            } else {
                !selective && opts.include_bgm
            }
        } else {
            should_include(path, opts, selective, filter_cars, filter_courses, &car_filter, &course_filter)
        };
        if keep {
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
    filter_cars: bool,
    filter_courses: bool,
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
        "projects"
            if (path.starts_with("projects/arcade/") || path.starts_with("projects/gtmode/"))
                && path.ends_with("/rtext.rt2") =>
        {
            true
        }
        "car" => {
            if let Some(rest) = path.strip_prefix("car/menu/") {
                !filter_cars || car_filter.contains(rest)
            } else if let Some(rest) = path.strip_prefix("car/lod/") {
                let stem = rest.strip_suffix(".pat").unwrap_or(rest);
                opts.include_lod && (!filter_cars || car_filter.contains(stem))
            } else if let Some(rest) = path.strip_prefix("car/open/") {
                !filter_cars || car_filter.contains(rest)
            } else {
                false
            }
        }
        "crs" => {
            if path.starts_with("crs/bestline/") {
                // License best-line overlays are tiny and keyed by test code, not course code;
                // keep them all so license tests get their disc start pose in any pack.
                true
            } else if let Some(rest) = path.strip_prefix("crs/") {
                let stem = rest.split('.').next().unwrap_or(rest);
                !filter_courses || course_filter.contains(stem)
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

/// Select BGM / music paths according to `opts.bgm_tracks`, `opts.include_bgm`, and
/// `opts.bgm_limit`.
pub(crate) fn select_bgm_paths<'a>(
    source: &AssetSource,
    all_paths: &[&'a str],
    opts: &PackOptions,
) -> Vec<&'a str> {
    if !opts.bgm_tracks.is_empty() {
        let want: HashSet<String> = opts
            .bgm_tracks
            .iter()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect();
        return all_paths
            .iter()
            .copied()
            .filter(|p| {
                let low = p.to_ascii_lowercase();
                let base = low.rsplit('/').next().unwrap_or(&low);
                want.contains(&low) || want.contains(base)
            })
            .collect();
    }
    if !opts.include_bgm {
        return Vec::new();
    }
    if opts.bgm_limit == 0 {
        return all_paths
            .iter()
            .copied()
            .filter(|p| matches!(p.split('/').next(), Some("bgm" | "music")))
            .collect();
    }
    let mut menu: Vec<(u64, &'a str)> = Vec::new();
    let mut race: Vec<(u64, &'a str)> = Vec::new();
    let mut fallback: Vec<(u64, &'a str)> = Vec::new();
    for &p in all_paths {
        if !(p.starts_with("bgm/") && p.ends_with(".ads")) {
            continue;
        }
        let Some((sz, _, _)) = source.file_size(p) else { continue };
        let base = p.rsplit('/').next().unwrap_or(p).to_ascii_lowercase();
        if base.starts_with("demo_") || base.starts_with("gt4jg-") {
            continue;
        }
        if sz >= 1024 * 1024 {
            if base.starts_with("photo_")
                || base.starts_with("gt4qm")
                || base.starts_with("gt4jglf")
                || base.starts_with("str")
                || base.starts_with("spu_")
            {
                menu.push((sz, p));
            } else {
                race.push((sz, p));
            }
        } else if sz >= 128 * 1024 {
            fallback.push((sz, p));
        }
    }
    // Prefer compact full-length tracks (>= 3 MiB first, then 1..3 MiB) to keep packs lean.
    fn sort_key<'b>(&(sz, p): &(u64, &'b str)) -> (u8, u64, &'b str) {
        (u8::from(sz < 3 * 1024 * 1024), sz, p)
    }
    menu.sort_by(|a, b| sort_key(a).cmp(&sort_key(b)));
    race.sort_by(|a, b| sort_key(a).cmp(&sort_key(b)));
    fallback.sort_by(|a, b| (std::cmp::Reverse(a.0), a.1).cmp(&(std::cmp::Reverse(b.0), b.1)));

    let limit = opts.bgm_limit;
    let want_menu = if limit >= 2 { (limit / 3).max(1) } else { 0 };
    let mut out: Vec<&'a str> = Vec::with_capacity(limit);
    for &(_, p) in menu.iter().take(want_menu) {
        out.push(p);
    }
    for &(_, p) in race.iter() {
        if out.len() >= limit {
            break;
        }
        out.push(p);
    }
    for &(_, p) in menu.iter().skip(want_menu) {
        if out.len() >= limit {
            break;
        }
        out.push(p);
    }
    for &(_, p) in fallback.iter() {
        if out.len() >= limit {
            break;
        }
        out.push(p);
    }
    out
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

        assert!(should_include("specdb/DB/GENERIC_CAR.idi", &opts, true, true, true, &cars, &courses));
        assert!(should_include("car/menu/car_01", &opts, true, true, true, &cars, &courses));
        assert!(!should_include("car/menu/car_02", &opts, true, true, true, &cars, &courses));
        assert!(should_include("crs/track_01", &opts, true, true, true, &cars, &courses));
        assert!(!should_include("bgm/track.ads", &opts, true, true, true, &cars, &courses));
        assert!(!should_include("dnas/blob", &opts, false, true, true, &cars, &courses));
        // When filtering only cars (`filter_courses == false`), courses remain included.
        assert!(should_include("crs/other_track", &opts, true, true, false, &cars, &courses));
    }

    #[test]
    fn pack_preset_parses_aliases() {
        assert_eq!(PackPreset::parse_str("lite"), Some(PackPreset::Lite));
        assert_eq!(PackPreset::parse_str("Standard"), Some(PackPreset::Standard));
        assert_eq!(PackPreset::parse_str("FULL"), Some(PackPreset::Full));
        assert_eq!(PackPreset::parse_str("custom"), Some(PackPreset::Custom));
        assert_eq!(PackPreset::parse_str("unknown"), None);
    }
}
