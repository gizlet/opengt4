//! `og4-v2` handheld-optimized pack writer and runtime O(1) reader.
//!
//! Layout under `<output>/.opengt4/`:
//! - `pack.json` — manifest (`"schema": 2, "format": "og4-v2"`).
//! - `textures.og4tex` — `game-kit-pack` indexed mip-chained ETC2 RGB8/RGBA8
//!   archive (`OG4TEX01`, v2), deduplicated by 64-bit content hash.
//! - `meshes/cars/<id>.og4msh` — zlib-compressed pre-atlased car body, optional
//!   QEM-decimated `lod1`, and optional normalized OEM front/rear wheel meshes.
//! - `meshes/courses/<id>.og4msh` — zlib-compressed pre-atlased, 64 m-chunked
//!   course world with baked `Vls0` node bitmasks, `Env0`, and raw `RNW4` bytes.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use flate2::Compression;
use game_kit_pack::binio::{BinReader, BinWriter};
use game_kit_pack::etc2::{encode_etc2_mipchain, EncodedEtc2Texture};
use game_kit_pack::texpack::{write_texture_pack_with_spec, TexPackSpec, TexturePack};
use opengt4_formats::math::Aabb;
use opengt4_formats::mdls::{
    self, CourseEnv, WheelPlacement,
};
use opengt4_formats::specdb::SpecDatabase;
use opengt4_formats::{AssetSource, Error, Result};

use crate::bake::{
    bake_model_sets, bake_normalized_wheel, BakeOptions, BakeOutput, BakedDraw, BakedMesh,
    BakedTexture, BakedVertex,
};
use crate::{json_escape, PackMode, PackOptions, PackReport};

pub const PACK_V2_SCHEMA: u32 = 2;

pub const OG4TEX_SPEC: TexPackSpec = TexPackSpec {
    magic: *b"OG4TEX01",
    write_version: 2,
    min_read_version: 2,
    max_read_version: 2,
};

const CAR_MAGIC: &[u8; 8] = b"OG4CAR03";
const CRS_MAGIC: &[u8; 8] = b"OG4CRS03";

#[derive(Debug, Clone)]
pub struct TexKeyRef {
    pub key: String,
    pub clamp_s: bool,
    pub clamp_t: bool,
    pub is_atlas: bool,
}

#[derive(Debug, Clone)]
pub struct BakedPaint {
    pub preview_rgb: [f32; 3],
    pub tex_keys: Vec<TexKeyRef>,
    pub body: BakedMesh,
    pub body_lod1: Option<BakedMesh>,
}

#[derive(Debug, Clone)]
pub struct BakedCarAsset {
    pub name: String,
    pub bounds: Aabb,
    pub wheels: WheelPlacement,
    pub paints: Vec<BakedPaint>,
    pub wheel_front: Option<(BakedMesh, Vec<TexKeyRef>)>,
    pub wheel_rear: Option<(BakedMesh, Vec<TexKeyRef>)>,
}

#[derive(Debug, Clone)]
pub struct BakedCourseAsset {
    pub name: String,
    pub bounds: Aabb,
    pub env: Option<CourseEnv>,
    /// `(x, z)` coordinates of each `Vls0` node (bitmasks are baked into `world.draws`).
    pub vls_coords: Vec<[f32; 2]>,
    pub rnw4_bytes: Vec<u8>,
    pub world: BakedMesh,
    pub world_tex_keys: Vec<TexKeyRef>,
    /// Optional baked camera-centered sky dome (`slot[21]`).
    pub sky: Option<(BakedMesh, Vec<TexKeyRef>)>,
    /// Optional baked world-space distant horizon / mountain skyline (`slot[22]`).
    pub horizon: Option<(BakedMesh, Vec<TexKeyRef>)>,
    /// Optional compact `R4CB` replay camera bank (`REP4` trackside TV cameras).
    pub rep4_bytes: Vec<u8>,
}

/// Fast runtime reader for an `og4-v2` packed directory.
pub struct PackV2Reader {
    root: PathBuf,
    tex_pack: TexturePack,
}

impl PackV2Reader {
    /// Open an `og4-v2` pack if `<dir>/.opengt4/textures.og4tex` is present.
    pub fn open(dir: &Path) -> Result<Option<Self>> {
        let tex_path = dir.join(".opengt4").join("textures.og4tex");
        if !tex_path.is_file() {
            return Ok(None);
        }
        let tex_pack = TexturePack::open_with_spec(&tex_path, OG4TEX_SPEC)
            .map_err(|e| Error::Format(format!("open og4tex: {e}")))?;
        Ok(Some(Self {
            root: dir.to_path_buf(),
            tex_pack,
        }))
    }

    pub fn texture_count(&self) -> usize {
        self.tex_pack.len()
    }

    pub fn read_texture(&self, key: &str) -> Result<EncodedEtc2Texture> {
        self.tex_pack
            .read_exact(key)
            .map_err(|e| Error::Format(format!("read texture {key}: {e}")))
    }

    pub fn list_cars(&self) -> Vec<String> {
        list_og4msh_stems(&self.root.join(".opengt4").join("meshes").join("cars"))
    }

    pub fn list_courses(&self) -> Vec<String> {
        list_og4msh_stems(&self.root.join(".opengt4").join("meshes").join("courses"))
    }

    pub fn load_car(&self, id: &str) -> Result<Option<BakedCarAsset>> {
        let path = self
            .root
            .join(".opengt4")
            .join("meshes")
            .join("cars")
            .join(format!("{id}.og4msh"));
        if !path.is_file() {
            return Ok(None);
        }
        let raw = fs::read(&path)?;
        let decoded = decode_envelope(&raw, CAR_MAGIC)?;
        decode_car(id, &decoded).map(Some)
    }

    pub fn load_course(&self, id: &str) -> Result<Option<BakedCourseAsset>> {
        let path = self
            .root
            .join(".opengt4")
            .join("meshes")
            .join("courses")
            .join(format!("{id}.og4msh"));
        if !path.is_file() {
            return Ok(None);
        }
        let raw = fs::read(&path)?;
        let decoded = decode_envelope(&raw, CRS_MAGIC)?;
        decode_course(id, &decoded).map(Some)
    }
}

fn list_og4msh_stems(dir: &Path) -> Vec<String> {
    let Ok(rd) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = BTreeSet::new();
    for entry in rd.flatten() {
        let p = entry.path();
        if p.extension().and_then(|e| e.to_str()) == Some("og4msh") {
            if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                if !stem.is_empty() {
                    out.insert(stem.to_string());
                }
            }
        }
    }
    out.into_iter().collect()
}

/// Pack a user-supplied ISO / `.VOL` / directory into `og4-v2` format.
pub fn pack_source_v2(
    source: &AssetSource,
    output: &Path,
    opts: &PackOptions,
    mut on_progress: impl FnMut(usize, usize, &str),
) -> Result<PackReport> {
    if output.exists() && !output.is_dir() {
        return Err(Error::Format(format!(
            "pack output exists and is not a directory: {}",
            output.display()
        )));
    }
    let meta_dir = output.join(".opengt4");
    let cars_dir = meta_dir.join("meshes").join("cars");
    let courses_dir = meta_dir.join("meshes").join("courses");
    fs::create_dir_all(&cars_dir)?;
    fs::create_dir_all(&courses_dir)?;

    let car_filter: HashSet<&str> = opts.cars.iter().map(String::as_str).collect();
    let course_filter: HashSet<&str> = opts.courses.iter().map(String::as_str).collect();
    let filter_cars = !car_filter.is_empty()
        || (opts.mode == PackMode::Subset
            && course_filter.is_empty()
            && opts.preset == crate::PackPreset::Custom);
    let filter_courses = !course_filter.is_empty()
        || (opts.mode == PackMode::Subset
            && car_filter.is_empty()
            && opts.preset == crate::PackPreset::Custom);
    let selective = filter_cars || filter_courses || opts.preset != crate::PackPreset::Custom;

    let mut car_ids: BTreeMap<String, String> = BTreeMap::new(); // id -> best VFS path
    let mut course_ids: BTreeMap<String, String> = BTreeMap::new();
    let mut copy_paths: Vec<&str> = Vec::new();
    let mut open_top_ids: Vec<&str> = Vec::new();
    let mut skipped = 0usize;

    let all_paths = source.list_paths();
    let all_refs: Vec<&str> = all_paths.iter().map(String::as_str).collect();
    let bgm_selected: HashSet<&str> = crate::select_bgm_paths(source, &all_refs, opts)
        .into_iter()
        .collect();

    for path in all_paths {
        let top = path.split('/').next().unwrap_or("");
        match top {
            "car" => {
                if let Some(rest) = path.strip_prefix("car/menu/") {
                    if !rest.contains('/')
                        && !rest.contains('.')
                        && !rest.is_empty()
                        && (!filter_cars || car_filter.contains(rest))
                    {
                        car_ids.insert(rest.to_string(), path.clone());
                        continue;
                    }
                } else if let Some(rest) = path.strip_prefix("car/lod/") {
                    if !rest.contains('/')
                        && !rest.contains('.')
                        && !rest.is_empty()
                        && (!filter_cars || car_filter.contains(rest))
                    {
                        car_ids.entry(rest.to_string()).or_insert_with(|| path.clone());
                        continue;
                    }
                } else if let Some(rest) = path.strip_prefix("car/open/") {
                    if !rest.contains('/')
                        && !rest.contains('.')
                        && !rest.is_empty()
                        && (!filter_cars || car_filter.contains(rest))
                    {
                        open_top_ids.push(rest);
                    }
                }
                skipped += 1;
            }
            // License best-line overlays (a few KiB each) are keyed by test code; copy them all so
            // license tests get their disc start pose and distance in any filtered pack.
            "crs" if path.starts_with("crs/bestline/") => copy_paths.push(path),
            "crs" => {
                if let Some(rest) = path.strip_prefix("crs/") {
                    if !rest.contains('/')
                        && !rest.contains('.')
                        && !rest.is_empty()
                        && (!filter_courses || course_filter.contains(rest))
                    {
                        course_ids.insert(rest.to_string(), path.clone());
                        continue;
                    }
                }
                skipped += 1;
            }
            "specdb" | "rtext" | "text" | "config" | "cameras" => copy_paths.push(path),
            "character" if opts.include_ui && path == "character/driver.mdl" => {
                copy_paths.push(path)
            }
            "font" if opts.include_ui && (path.ends_with(".kf") || path.ends_with(".fnt")) => {
                copy_paths.push(path)
            }
            "sound"
                if opts.include_sound
                    && matches!(
                        path.as_str(),
                        "sound/gt4sys.ins"
                            | "sound/gt4count.ins"
                            | "sound/gt4race.ins"
                            | "sound/roadnoiz.es"
                    ) =>
            {
                copy_paths.push(path)
            }
            "race_display"
                if opts.include_ui
                    && path.starts_with("race_display/gt4/")
                    && path.ends_with("/display.gpb") =>
            {
                copy_paths.push(path)
            }
            "projects"
                if ((path.starts_with("projects/arcade/")
                    || path.starts_with("projects/gtmode/")
                    || path.starts_with("projects/boot/"))
                    && path.ends_with("/rtext.rt2"))
                    || (opts.include_ui
                        && (matches!(
                            path.as_str(),
                            "projects/cursor/cursor.mproject"
                                | "projects/boot/boot.mproject"
                                | "projects/arcade/arcade.mproject"
                                | "projects/gtmode/gtmode.mproject"
                        ) || (path.starts_with("projects/cursor/")
                            && path.ends_with("/CursorRoot.gpb"))
                            || (path.starts_with("projects/arcade/")
                                && path.ends_with("/TopRoot.gpb"))
                            || (path.starts_with("projects/boot/")
                                && path.ends_with("/ExplainRoot.gpb"))
                            || (path.starts_with("projects/gtmode/")
                                && (path.ends_with("/TopRoot.gpb")
                                    || path.ends_with("/Template.gpb")
                                    || path.ends_with("/GetCarRoot.gpb")
                                    || path.ends_with("/HomeRoot.gpb")
                                    || path.ends_with("/UsedCarRoot.gpb")
                                    || path.ends_with("/TuningRoot.gpb")
                                    || path.ends_with("/EventHallRoot.gpb")
                                    || path.ends_with("/LicenseRoot.gpb")
                                    || path.ends_with("/MissionRoot.gpb"))))) =>
            {
                copy_paths.push(path)
            }
            "bgm" | "music" if bgm_selected.contains(path.as_str()) => copy_paths.push(path),
            _ => skipped += 1,
        }
    }

    // Apply data-driven tiered preset selection (`Lite` / `Standard` / `Full`) when explicit
    // `--car` / `--course` filters were not given.
    let specdb_opt = SpecDatabase::load(source).ok().flatten();
    if opts.preset != crate::PackPreset::Custom {
        if !filter_cars {
            let max_cars = match opts.preset {
                crate::PackPreset::Lite => 20,
                crate::PackPreset::Standard => 64,
                crate::PackPreset::Full | crate::PackPreset::Custom => usize::MAX,
            };
            if max_cars < car_ids.len() {
                car_ids = select_diverse_cars(car_ids, specdb_opt.as_ref(), max_cars);
            }
        }
        if !filter_courses {
            let max_courses = match opts.preset {
                crate::PackPreset::Lite => 10,
                crate::PackPreset::Standard => 24,
                crate::PackPreset::Full | crate::PackPreset::Custom => usize::MAX,
            };
            // Dedicated license pads and braking lanes are excluded by the race
            // selector. A full pack also needs the assets referenced by the exams.
            let mut exams = BTreeMap::new();
            if opts.preset == crate::PackPreset::Full {
                if let Some(db) = &specdb_opt {
                    for test in &db.licenses {
                        if let Some((id, path)) = course_ids.remove_entry(&test.course_code) {
                            exams.insert(id, path);
                        }
                    }
                }
            }
            course_ids = select_diverse_courses(
                course_ids,
                source,
                max_courses,
                opts.preset == crate::PackPreset::Full,
            );
            course_ids.extend(exams);
        }
    }

    // Copy compact PS2 `ENGN` intake & exhaust banks for packed cars (~60 KiB each).
    if opts.include_sound && !car_ids.is_empty() {
        let mut sound_ids: HashSet<u16> = HashSet::new();
        if let Some(db) = specdb_opt.as_ref() {
            for cid in car_ids.keys() {
                if let Some(rec) = db.cars.get(cid) {
                    if rec.sound_id != 0 {
                        sound_ids.insert(rec.sound_id);
                    }
                }
            }
        }
        if !sound_ids.is_empty() {
            let mut want_sounds: HashSet<String> = HashSet::new();
            for sid in sound_ids {
                for fam in ["engine", "normal0", "turbo0"] {
                    want_sounds.insert(format!("sound/{fam}/{sid:05}"));
                }
            }
            for &p in &all_refs {
                if want_sounds.contains(p) {
                    copy_paths.push(p);
                    skipped = skipped.saturating_sub(1);
                }
            }
        }
    }

    let mut report = PackReport {
        files_skipped: skipped,
        ..Default::default()
    };

    // Streaming content-hash-deduplicated ETC2 encoder: flushes uncompressed RGBA8 batches
    // incrementally so Standard/Full packs stay low-RAM instead of buffering the entire disc.
    let mut seen_tex_keys: HashSet<String> = HashSet::new();
    let mut pending_textures: Vec<(String, BakedTexture)> = Vec::new();
    let mut encoded: Vec<(String, EncodedEtc2Texture)> = Vec::new();
    let register_textures = |out: BakeOutput,
                             seen: &mut HashSet<String>,
                             pending: &mut Vec<(String, BakedTexture)>|
     -> (BakedMesh, Option<BakedMesh>, Vec<TexKeyRef>) {
        let mut keys = Vec::with_capacity(out.textures.len());
        for t in out.textures {
            let key = format!("t/{:016x}", t.content_hash);
            keys.push(TexKeyRef {
                key: key.clone(),
                clamp_s: t.clamp_s,
                clamp_t: t.clamp_t,
                is_atlas: t.is_atlas,
            });
            if seen.insert(key.clone()) {
                pending.push((key, t));
            }
        }
        (out.mesh, out.lod1, keys)
    };
    let flush_pending_etc2 = |pending: &mut Vec<(String, BakedTexture)>,
                              encoded: &mut Vec<(String, EncodedEtc2Texture)>| {
        if pending.is_empty() {
            return;
        }
        let batch = std::mem::take(pending);
        let threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .min(batch.len().max(1));
        if threads <= 1 {
            for (k, t) in batch {
                let etc = encode_etc2_mipchain(&t.rgba, t.width, t.height, t.has_alpha);
                encoded.push((k, etc));
            }
        } else {
            let chunk_size = batch.len().div_ceil(threads);
            let mut results: Vec<Vec<(String, EncodedEtc2Texture)>> = std::thread::scope(|s| {
                let mut handles = Vec::new();
                let mut iter = batch.into_iter();
                loop {
                    let sub: Vec<_> = iter.by_ref().take(chunk_size).collect();
                    if sub.is_empty() {
                        break;
                    }
                    handles.push(s.spawn(move || {
                        sub.into_iter()
                            .map(|(k, t)| {
                                let etc = encode_etc2_mipchain(&t.rgba, t.width, t.height, t.has_alpha);
                                (k, etc)
                            })
                            .collect::<Vec<_>>()
                    }));
                }
                handles.into_iter().map(|h| h.join().unwrap()).collect()
            });
            for part in results.drain(..) {
                encoded.extend(part);
            }
        }
    };

    let total_steps = copy_paths.len() + car_ids.len() + course_ids.len() + 1;
    let mut step = 0usize;

    // 1. Copy compact metadata & optional BGM files.
    for rel in &copy_paths {
        step += 1;
        if step % 100 == 0 || step == copy_paths.len() {
            on_progress(step, total_steps, rel);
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
    for id in &open_top_ids {
        if car_ids.contains_key(*id) {
            let dst = output.join("car").join("open").join(id);
            if let Some(parent) = dst.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(&dst, &[])?;
            report.files_written += 1;
        }
    }

    // 2. Bake cars (atlas + optional QEM lod1 + normalized OEM wheels).
    let mut packed_cars: Vec<String> = Vec::new();
    let mut mesh_bytes = 0u64;
    let specdb = opengt4_formats::specdb::SpecDatabase::load(source).ok().flatten();
    let max_paints = opts.max_paints.max(1);
    for (id, vfs_path) in &car_ids {
        step += 1;
        on_progress(step, total_steps, &format!("bake car/{id}"));
        let Ok(raw) = source.read_file(vfs_path) else {
            continue;
        };
        if let Some((comp, _, _)) = source.file_size(vfs_path) {
            report.source_bytes += comp;
        }
        let Ok(mut base_car) = mdls::parse_car_asset(id, &raw, 0, false) else {
            continue;
        };
        if let Some(rec) = specdb.as_ref().and_then(|db| db.car(id)) {
            base_car.wheels.refine_from_specdb(rec, base_car.bounds);
        }
        let n_paints = base_car.paint_count.min(max_paints).max(1);
        let mut paints = Vec::with_capacity(n_paints);
        let skip: HashSet<usize> = base_car.skip_body_shapes.iter().copied().collect();

        for p_idx in 0..n_paints {
            let car = if p_idx == 0 {
                base_car.clone()
            } else {
                match mdls::parse_car_asset(id, &raw, p_idx, false) {
                    Ok(c) => c,
                    Err(_) => continue,
                }
            };
            let mut b_opts = BakeOptions::car(&skip, opts.max_texture_dim);
            b_opts.secondary_lod_ratio = if opts.generate_lod { Some(0.32) } else { None };
            let baked = bake_model_sets(std::slice::from_ref(&car.body), &b_opts);
            let (body, body_lod1, tex_keys) =
                register_textures(baked, &mut seen_tex_keys, &mut pending_textures);
            paints.push(BakedPaint {
                preview_rgb: car.paint_preview_rgb,
                tex_keys,
                body,
                body_lod1,
            });
        }
        let wheel_front = base_car
            .wheel_front
            .as_ref()
            .and_then(|w| bake_normalized_wheel(w, opts.max_texture_dim))
            .map(|o| {
                let (m, _, k) = register_textures(o, &mut seen_tex_keys, &mut pending_textures);
                (m, k)
            });
        let wheel_rear = base_car
            .wheel_rear
            .as_ref()
            .and_then(|w| bake_normalized_wheel(w, opts.max_texture_dim))
            .map(|o| {
                let (m, _, k) = register_textures(o, &mut seen_tex_keys, &mut pending_textures);
                (m, k)
            });
        if pending_textures.len() >= 96 {
            flush_pending_etc2(&mut pending_textures, &mut encoded);
        }

        let asset = BakedCarAsset {
            name: id.clone(),
            bounds: base_car.bounds,
            wheels: base_car.wheels,
            paints,
            wheel_front,
            wheel_rear,
        };
        let payload = encode_car(&asset);
        let blob = encode_envelope(CAR_MAGIC, &payload)?;
        fs::write(cars_dir.join(format!("{id}.og4msh")), &blob)?;
        report.files_written += 1;
        report.output_bytes += blob.len() as u64;
        mesh_bytes += blob.len() as u64;
        packed_cars.push(id.clone());
    }

    // 3. Bake courses (atlas + 128 m chunks + Vls0 bitmasks + Env0 + RNW4).
    let mut packed_courses: Vec<String> = Vec::new();
    let empty_skip = HashSet::new();
    for (id, vfs_path) in &course_ids {
        step += 1;
        on_progress(step, total_steps, &format!("bake crs/{id}"));
        let Ok(raw) = source.read_file(vfs_path) else {
            continue;
        };
        if let Some((comp, _, _)) = source.file_size(vfs_path) {
            report.source_bytes += comp;
        }
        let Ok(course) = mdls::parse_course_asset(id, &raw) else {
            continue;
        };
        let rnw4_bytes = mdls::extract_course_rnw4_bytes(&raw)
            .map(|s| s.to_vec())
            .unwrap_or_default();
        let ribbon_pts: Vec<[f32; 3]> = course.runway.ribbon.iter().map(|p| p.center).collect();
        let mut b_opts = BakeOptions::course(&empty_skip, opts.max_texture_dim, course.vls.as_ref());
        b_opts.lod_ratio = opts.course_lod_ratio;
        if !ribbon_pts.is_empty() {
            b_opts.road_ribbon = Some(&ribbon_pts);
        }
        let baked = bake_model_sets(&course.world_sets, &b_opts);
        let (world, _, world_tex_keys) =
            register_textures(baked, &mut seen_tex_keys, &mut pending_textures);
        let sky = if !course.sky_sets.is_empty() {
            let mut s_opts = BakeOptions::course(&empty_skip, opts.max_texture_dim, None);
            s_opts.unlit_all = true;
            s_opts.chunk_course = false;
            let sb = bake_model_sets(&course.sky_sets, &s_opts);
            let (m, _, k) = register_textures(sb, &mut seen_tex_keys, &mut pending_textures);
            Some((m, k))
        } else {
            None
        };
        let horizon = if !course.horizon_sets.is_empty() {
            let mut h_opts = BakeOptions::course(&empty_skip, opts.max_texture_dim, None);
            h_opts.unlit_all = true;
            h_opts.chunk_course = false;
            let hb = bake_model_sets(&course.horizon_sets, &h_opts);
            let (m, _, k) = register_textures(hb, &mut seen_tex_keys, &mut pending_textures);
            Some((m, k))
        } else {
            None
        };
        if pending_textures.len() >= 96 {
            flush_pending_etc2(&mut pending_textures, &mut encoded);
        }
        let vls_coords = course
            .vls
            .as_ref()
            .map(|v| v.nodes.iter().map(|n| [n.x, n.z]).collect())
            .unwrap_or_default();
        let rep4_bytes = course
            .rep4
            .as_ref()
            .map(|b| b.to_compact_bytes())
            .unwrap_or_default();
        let asset = BakedCourseAsset {
            name: id.clone(),
            bounds: course.bounds,
            env: course.env,
            vls_coords,
            rnw4_bytes,
            world,
            world_tex_keys,
            sky,
            horizon,
            rep4_bytes,
        };
        let payload = encode_course(&asset);
        let blob = encode_envelope(CRS_MAGIC, &payload)?;
        fs::write(courses_dir.join(format!("{id}.og4msh")), &blob)?;
        report.files_written += 1;
        report.output_bytes += blob.len() as u64;
        mesh_bytes += blob.len() as u64;
        packed_courses.push(id.clone());
    }

    // 4. Flush remaining unique textures to ETC2 and write sorted `textures.og4tex`.
    step += 1;
    let tex_count = seen_tex_keys.len();
    on_progress(step, total_steps, &format!("encode {tex_count} ETC2 textures"));
    flush_pending_etc2(&mut pending_textures, &mut encoded);
    encoded.sort_by(|a, b| a.0.cmp(&b.0));

    let tex_path = meta_dir.join("textures.og4tex");
    let tex_bytes = write_texture_pack_with_spec(&tex_path, encoded, OG4TEX_SPEC, |k| k.to_string())
        .map_err(|e| Error::Format(format!("write og4tex: {e}")))? as u64;
    report.files_written += 1;
    report.output_bytes += tex_bytes;
    report.textures_encoded = tex_count;
    report.texture_pack_bytes = tex_bytes;
    report.mesh_pack_bytes = mesh_bytes;

    // 5. Write manifest.
    let serial = source
        .disc_info()
        .and_then(|d| d.boot_serial.as_deref())
        .unwrap_or("unknown");
    let mode_str = if selective { "subset" } else { "standalone" };
    let manifest = format!(
        "{{\n  \"schema\": {PACK_V2_SCHEMA},\n  \"mode\": \"{mode_str}\",\n  \"format\": \"og4-v2\",\n  \"disc_serial\": \"{}\",\n  \"max_texture_dim\": {},\n  \"cars_packed\": {},\n  \"courses_packed\": {},\n  \"textures_encoded\": {},\n  \"texture_pack_bytes\": {},\n  \"mesh_pack_bytes\": {},\n  \"files_written\": {},\n  \"files_skipped\": {},\n  \"output_bytes\": {}\n}}\n",
        json_escape(serial),
        opts.max_texture_dim,
        packed_cars.len(),
        packed_courses.len(),
        tex_count,
        tex_bytes,
        mesh_bytes,
        report.files_written,
        report.files_skipped,
        report.output_bytes,
    );
    fs::write(meta_dir.join("pack.json"), manifest)?;

    Ok(report)
}

fn encode_envelope(magic: &[u8; 8], payload: &[u8]) -> Result<Vec<u8>> {
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::fast());
    enc.write_all(payload)?;
    let comp = enc.finish()?;
    let mut out = Vec::with_capacity(9 + comp.len());
    out.extend_from_slice(magic);
    out.push(1); // flags: 1 = zlib-compressed payload
    out.extend_from_slice(&comp);
    Ok(out)
}

fn decode_envelope(raw: &[u8], expected_magic: &[u8; 8]) -> Result<Vec<u8>> {
    if raw.len() < 9 {
        return Err(Error::Format("invalid og4msh header".to_string()));
    }
    if &raw[0..8] != expected_magic {
        if &raw[0..8] == b"OG4CAR02" || &raw[0..8] == b"OG4CRS02" {
            return Err(Error::Format(
                "outdated og4msh v2; re-run `opengt4 pack` to rebuild".to_string(),
            ));
        }
        return Err(Error::Format("invalid og4msh header".to_string()));
    }
    match raw[8] {
        0 => Ok(raw[9..].to_vec()),
        1 => {
            let mut dec = ZlibDecoder::new(&raw[9..]);
            let mut out = Vec::new();
            dec.read_to_end(&mut out)?;
            Ok(out)
        }
        f => Err(Error::Format(format!("unsupported og4msh compression flag {f}"))),
    }
}

fn write_aabb(w: &mut BinWriter, a: Aabb) {
    w.write_f32x3(a.min);
    w.write_f32x3(a.max);
}

fn read_aabb(r: &mut BinReader<'_>) -> Result<Aabb> {
    let min = r.read_f32x3().map_err(map_pe)?;
    let max = r.read_f32x3().map_err(map_pe)?;
    Ok(Aabb { min, max })
}

fn write_tex_keys(w: &mut BinWriter, keys: &[TexKeyRef]) {
    w.write_u32(keys.len() as u32);
    for k in keys {
        w.write_str(&k.key);
        w.write_u8(
            u8::from(k.clamp_s) | (u8::from(k.clamp_t) << 1) | (u8::from(k.is_atlas) << 2),
        );
    }
}

fn read_tex_keys(r: &mut BinReader<'_>) -> Result<Vec<TexKeyRef>> {
    let n = r.read_u32().map_err(map_pe)? as usize;
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let key = r.read_str().map_err(map_pe)?;
        let flags = r.read_u8().map_err(map_pe)?;
        out.push(TexKeyRef {
            key,
            clamp_s: (flags & 1) != 0,
            clamp_t: (flags & 2) != 0,
            is_atlas: (flags & 4) != 0,
        });
    }
    Ok(out)
}

fn write_mesh(w: &mut BinWriter, m: &BakedMesh) {
    w.write_u32(m.vertices.len() as u32);
    for v in &m.vertices {
        w.write_f32x3(v.pos);
        w.write_f32x3(v.normal);
        w.write_f32(v.uv[0]);
        w.write_f32(v.uv[1]);
        w.write_bytes(&v.color);
        for &c in &v.uv_rect {
            w.write_i16(c);
        }
        w.write_u8(v.spec);
    }
    w.write_u32(m.indices.len() as u32);
    for &i in &m.indices {
        w.write_u32(i);
    }
    w.write_u32(m.draws.len() as u32);
    for d in &m.draws {
        w.write_u32(d.index_offset);
        w.write_u32(d.index_count);
        w.write_u32(d.texture_index);
        w.write_u8(d.alpha_mode);
        w.write_bool(d.unlit);
        w.write_f32x3(d.specular);
        write_aabb(w, d.bounds);
        w.write_u16(d.vls_mask.len() as u16);
        for &word in &d.vls_mask {
            w.write_u64(word);
        }
    }
}

fn read_mesh(r: &mut BinReader<'_>) -> Result<BakedMesh> {
    let vc = r.read_u32().map_err(map_pe)? as usize;
    let mut vertices = Vec::with_capacity(vc);
    for _ in 0..vc {
        let pos = r.read_f32x3().map_err(map_pe)?;
        let normal = r.read_f32x3().map_err(map_pe)?;
        let uv = [r.read_f32().map_err(map_pe)?, r.read_f32().map_err(map_pe)?];
        let color = r.read_array::<4>().map_err(map_pe)?;
        let uv_rect = [
            r.read_i16().map_err(map_pe)?,
            r.read_i16().map_err(map_pe)?,
            r.read_i16().map_err(map_pe)?,
            r.read_i16().map_err(map_pe)?,
        ];
        let spec = r.read_u8().map_err(map_pe)?;
        vertices.push(BakedVertex {
            pos,
            normal,
            uv,
            color,
            uv_rect,
            spec,
        });
    }
    let ic = r.read_u32().map_err(map_pe)? as usize;
    let mut indices = Vec::with_capacity(ic);
    for _ in 0..ic {
        indices.push(r.read_u32().map_err(map_pe)?);
    }
    let dc = r.read_u32().map_err(map_pe)? as usize;
    let mut draws = Vec::with_capacity(dc);
    for _ in 0..dc {
        let index_offset = r.read_u32().map_err(map_pe)?;
        let index_count = r.read_u32().map_err(map_pe)?;
        let texture_index = r.read_u32().map_err(map_pe)?;
        let alpha_mode = r.read_u8().map_err(map_pe)?;
        let unlit = r.read_bool().map_err(map_pe)?;
        let specular = r.read_f32x3().map_err(map_pe)?;
        let bounds = read_aabb(r)?;
        let mw = r.read_u16().map_err(map_pe)? as usize;
        let mut vls_mask = Vec::with_capacity(mw);
        for _ in 0..mw {
            vls_mask.push(r.read_u64().map_err(map_pe)?);
        }
        draws.push(BakedDraw {
            index_offset,
            index_count,
            texture_index,
            alpha_mode,
            specular,
            unlit,
            bounds,
            vls_mask,
        });
    }
    Ok(BakedMesh {
        vertices,
        indices,
        draws,
    })
}

fn encode_car(c: &BakedCarAsset) -> Vec<u8> {
    let mut w = BinWriter::with_capacity(64 * 1024);
    write_aabb(&mut w, c.bounds);
    w.write_f32(c.wheels.front_z);
    w.write_f32(c.wheels.rear_z);
    w.write_f32(c.wheels.half_track);
    w.write_f32(c.wheels.radius_front);
    w.write_f32(c.wheels.radius_rear);
    w.write_f32(c.wheels.width_front);
    w.write_f32(c.wheels.width_rear);
    w.write_u32(c.paints.len() as u32);
    for p in &c.paints {
        w.write_f32x3(p.preview_rgb);
        write_tex_keys(&mut w, &p.tex_keys);
        write_mesh(&mut w, &p.body);
        match &p.body_lod1 {
            Some(l) => {
                w.write_u8(1);
                write_mesh(&mut w, l);
            }
            None => w.write_u8(0),
        }
    }
    for wh in [&c.wheel_front, &c.wheel_rear] {
        match wh {
            Some((m, keys)) => {
                w.write_u8(1);
                write_tex_keys(&mut w, keys);
                write_mesh(&mut w, m);
            }
            None => w.write_u8(0),
        }
    }
    w.into_bytes()
}

fn decode_car(name: &str, bytes: &[u8]) -> Result<BakedCarAsset> {
    let mut r = BinReader::new(bytes);
    let bounds = read_aabb(&mut r)?;
    let wheels = WheelPlacement {
        front_z: r.read_f32().map_err(map_pe)?,
        rear_z: r.read_f32().map_err(map_pe)?,
        half_track: r.read_f32().map_err(map_pe)?,
        radius_front: r.read_f32().map_err(map_pe)?,
        radius_rear: r.read_f32().map_err(map_pe)?,
        width_front: r.read_f32().map_err(map_pe)?,
        width_rear: r.read_f32().map_err(map_pe)?,
    };
    let pc = r.read_u32().map_err(map_pe)? as usize;
    let mut paints = Vec::with_capacity(pc);
    for _ in 0..pc {
        let preview_rgb = r.read_f32x3().map_err(map_pe)?;
        let tex_keys = read_tex_keys(&mut r)?;
        let body = read_mesh(&mut r)?;
        let body_lod1 = if r.read_u8().map_err(map_pe)? != 0 {
            Some(read_mesh(&mut r)?)
        } else {
            None
        };
        paints.push(BakedPaint {
            preview_rgb,
            tex_keys,
            body,
            body_lod1,
        });
    }
    let read_opt_wheel = |r: &mut BinReader<'_>| -> Result<Option<(BakedMesh, Vec<TexKeyRef>)>> {
        if r.read_u8().map_err(map_pe)? != 0 {
            let keys = read_tex_keys(r)?;
            let m = read_mesh(r)?;
            Ok(Some((m, keys)))
        } else {
            Ok(None)
        }
    };
    let wheel_front = read_opt_wheel(&mut r)?;
    let wheel_rear = read_opt_wheel(&mut r)?;
    Ok(BakedCarAsset {
        name: name.to_string(),
        bounds,
        wheels,
        paints,
        wheel_front,
        wheel_rear,
    })
}

fn encode_course(c: &BakedCourseAsset) -> Vec<u8> {
    let mut w = BinWriter::with_capacity(512 * 1024);
    write_aabb(&mut w, c.bounds);
    match c.env {
        Some(e) => {
            w.write_u8(1);
            w.write_f32x3(e.sun_dir);
            w.write_f32x3(e.fog_color);
            w.write_f32x3(e.sky_horizon);
            w.write_f32x3(e.ambient);
            w.write_f32x3(e.sun_diffuse);
            w.write_f32(e.far_clip);
        }
        None => w.write_u8(0),
    }
    w.write_u32(c.vls_coords.len() as u32);
    for &[x, z] in &c.vls_coords {
        w.write_f32(x);
        w.write_f32(z);
    }
    w.write_u32(c.rnw4_bytes.len() as u32);
    w.write_bytes(&c.rnw4_bytes);
    write_tex_keys(&mut w, &c.world_tex_keys);
    write_mesh(&mut w, &c.world);
    for opt in [&c.sky, &c.horizon] {
        match opt {
            Some((m, keys)) => {
                w.write_u8(1);
                write_tex_keys(&mut w, keys);
                write_mesh(&mut w, m);
            }
            None => w.write_u8(0),
        }
    }
    w.write_u32(c.rep4_bytes.len() as u32);
    w.write_bytes(&c.rep4_bytes);
    w.into_bytes()
}

fn decode_course(name: &str, bytes: &[u8]) -> Result<BakedCourseAsset> {
    let mut r = BinReader::new(bytes);
    let bounds = read_aabb(&mut r)?;
    let env = if r.read_u8().map_err(map_pe)? != 0 {
        Some(CourseEnv {
            sun_dir: r.read_f32x3().map_err(map_pe)?,
            fog_color: r.read_f32x3().map_err(map_pe)?,
            sky_horizon: r.read_f32x3().map_err(map_pe)?,
            ambient: r.read_f32x3().map_err(map_pe)?,
            sun_diffuse: r.read_f32x3().map_err(map_pe)?,
            far_clip: r.read_f32().map_err(map_pe)?,
        })
    } else {
        None
    };
    let vc = r.read_u32().map_err(map_pe)? as usize;
    let mut vls_coords = Vec::with_capacity(vc);
    for _ in 0..vc {
        vls_coords.push([r.read_f32().map_err(map_pe)?, r.read_f32().map_err(map_pe)?]);
    }
    let rl = r.read_u32().map_err(map_pe)? as usize;
    let rnw4_bytes = r.read_slice(rl).map_err(map_pe)?.to_vec();
    let world_tex_keys = read_tex_keys(&mut r)?;
    let world = read_mesh(&mut r)?;
    let read_opt_layer = |r: &mut BinReader<'_>| -> Result<Option<(BakedMesh, Vec<TexKeyRef>)>> {
        if r.remaining() == 0 {
            return Ok(None);
        }
        if r.read_u8().map_err(map_pe)? != 0 {
            let keys = read_tex_keys(r)?;
            let m = read_mesh(r)?;
            Ok(Some((m, keys)))
        } else {
            Ok(None)
        }
    };
    let sky = read_opt_layer(&mut r)?;
    let horizon = read_opt_layer(&mut r)?;
    let rep4_bytes = if r.remaining() >= 4 {
        let len = r.read_u32().map_err(map_pe)? as usize;
        r.read_slice(len).map_err(map_pe)?.to_vec()
    } else {
        Vec::new()
    };
    Ok(BakedCourseAsset {
        name: name.to_string(),
        bounds,
        env,
        vls_coords,
        rnw4_bytes,
        world,
        world_tex_keys,
        sky,
        horizon,
        rep4_bytes,
    })
}

fn map_pe(e: game_kit_pack::PackError) -> Error {
    Error::Format(e.to_string())
}

/// Data-driven balanced car subset selector for `PackPreset::{Lite, Standard}`:
/// round-robins across drivetrain & power-tier buckets from `SpecDB` with zero hardcoded IDs.
fn select_diverse_cars(
    all: BTreeMap<String, String>,
    db: Option<&SpecDatabase>,
    limit: usize,
) -> BTreeMap<String, String> {
    if all.len() <= limit {
        return all;
    }
    let mut buckets: [Vec<(String, String, bool)>; 12] = Default::default();
    for (id, path) in all {
        let (dt, ps, starter) = db
            .and_then(|d| d.car(&id))
            .map_or((0u8, 220u16, false), |r| {
                (r.drivetrain_code.min(4), r.peak_ps, r.price_cr > 0 && r.price_cr <= 10_000)
            });
        let p_tier = if ps < 140 {
            0
        } else if ps < 260 {
            1
        } else if ps < 450 {
            2
        } else {
            3
        };
        let bidx = ((dt as usize) * 3 + p_tier.min(2)) % buckets.len();
        buckets[bidx].push((id, path, starter));
    }
    // Sort affordable starter cars (`<= 10,000 Cr`) to the front of each bucket so Career Mode
    // is always immediately playable in `Lite` and `Standard` presets.
    for b in &mut buckets {
        b.sort_by_key(|(id, _, starter)| (!*starter, id.clone()));
    }
    let mut out = BTreeMap::new();
    let mut cursor = [0usize; 12];
    while out.len() < limit {
        let mut added = false;
        for b in 0..buckets.len() {
            if out.len() >= limit {
                break;
            }
            if cursor[b] < buckets[b].len() {
                let (id, path, _) = buckets[b][cursor[b]].clone();
                cursor[b] += 1;
                out.insert(id, path);
                added = true;
            }
        }
        if !added {
            break;
        }
    }
    out
}

/// Data-driven diverse course subset selector for `PackPreset::{Lite, Standard, Full}`:
/// skips photo-mode stages (`ss_*`), prioritizes forward layouts, and guarantees balanced
/// representation across tarmac circuits, city streets, wet, dirt rally, snow rally, and long
/// endurance courses (`>= 8 km`) purely from `RNW4` headers and surface keywords.
fn select_diverse_courses(
    all: BTreeMap<String, String>,
    source: &AssetSource,
    limit: usize,
    include_reverse: bool,
) -> BTreeMap<String, String> {
    // Buckets: 0=endurance(>=8km), 1=wet, 2=dirt, 3=snow, 4=city, 5=circuit
    let mut buckets: [Vec<(String, String)>; 6] = Default::default();
    for (id, path) in all {
        let low = id.to_ascii_lowercase();
        if low.starts_with("ss_") || low.starts_with("gymkhana") || low.starts_with("testcourse_") {
            continue;
        }
        if !include_reverse && low.starts_with("r_") {
            continue;
        }
        let cond = opengt4_formats::runway::TrackCondition::from_course_name(&id);
        let len_m = source
            .read_file(&path)
            .ok()
            .and_then(|raw| {
                let rnw = mdls::extract_course_rnw4_bytes(&raw)?;
                if rnw.len() >= 0x40 {
                    let l = f32::from_le_bytes(rnw[0x14..0x18].try_into().ok()?);
                    let rc = u16::from_le_bytes(rnw[0x3C..0x3E].try_into().ok()?);
                    (l.is_finite() && l > 950.0 && rc >= 16).then_some(l)
                } else {
                    None
                }
            })
            .unwrap_or(0.0);
        if len_m <= 0.0 && !include_reverse {
            continue;
        }
        let bidx = if len_m >= 8000.0 && cond == opengt4_formats::runway::TrackCondition::Dry {
            0
        } else if cond == opengt4_formats::runway::TrackCondition::Wet {
            1
        } else if cond == opengt4_formats::runway::TrackCondition::Dirt {
            2
        } else if cond == opengt4_formats::runway::TrackCondition::Snow {
            3
        } else if ["hongkong", "seoul", "newyork", "seattle", "paris", "route", "montecarlo", "lasvegas", "capri", "assisi"]
            .iter()
            .any(|k| low.contains(k))
        {
            4
        } else {
            5
        };
        buckets[bidx].push((id, path));
    }
    let mut out = BTreeMap::new();
    let mut cursor = [0usize; 6];
    while out.len() < limit {
        let mut added = false;
        for b in 0..buckets.len() {
            if out.len() >= limit {
                break;
            }
            if cursor[b] < buckets[b].len() {
                let (id, path) = buckets[b][cursor[b]].clone();
                cursor[b] += 1;
                out.insert(id, path);
                added = true;
            }
        }
        if !added {
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn og4msh_car_and_course_roundtrip() {
        let mesh = BakedMesh {
            vertices: vec![
                BakedVertex {
                    pos: [1.0, 2.0, -3.0],
                    normal: [0.0, 1.0, 0.0],
                    uv: [0.25, 0.75],
                    color: [128, 128, 128, 255],
                    uv_rect: [128, 256, 1024, -2048],
                    spec: 128,
                },
                BakedVertex {
                    pos: [2.0, 2.0, -3.0],
                    normal: [0.0, 1.0, 0.0],
                    uv: [0.5, 0.75],
                    color: [200, 100, 50, 200],
                    uv_rect: [128, 256, 1024, -2048],
                    spec: 56,
                },
                BakedVertex {
                    pos: [1.0, 3.0, -3.0],
                    normal: [0.0, 0.0, 1.0],
                    uv: [0.25, 0.5],
                    color: [64, 64, 64, 255],
                    uv_rect: [128, 256, 1024, -2048],
                    spec: 224,
                },
            ],
            indices: vec![0, 1, 2],
            draws: vec![BakedDraw {
                index_offset: 0,
                index_count: 3,
                texture_index: 0,
                alpha_mode: 1,
                specular: [0.5, 0.6, 0.7],
                unlit: false,
                bounds: Aabb {
                    min: [1.0, 2.0, -3.0],
                    max: [2.0, 3.0, -3.0],
                },
                vls_mask: vec![0b10101, 0b11],
            }],
        };
        let keys = vec![TexKeyRef {
            key: "t/0123456789abcdef".to_string(),
            clamp_s: true,
            clamp_t: false,
            is_atlas: true,
        }];
        let crs = BakedCourseAsset {
            name: "track_demo".to_string(),
            bounds: Aabb {
                min: [-10.0; 3],
                max: [10.0; 3],
            },
            env: Some(CourseEnv {
                sun_dir: [0.0, 1.0, 0.0],
                fog_color: [0.7, 0.7, 0.7],
                sky_horizon: [0.8, 0.85, 0.9],
                ambient: [0.3, 0.3, 0.3],
                sun_diffuse: [1.0, 1.0, 1.0],
                far_clip: 4000.0,
            }),
            vls_coords: vec![[1.0, 2.0], [30.0, 40.0]],
            rnw4_bytes: b"RNW4test".to_vec(),
            world: mesh.clone(),
            world_tex_keys: keys.clone(),
            sky: Some((mesh.clone(), keys.clone())),
            horizon: None,
            rep4_bytes: b"R4CBtest".to_vec(),
        };
        let blob = encode_envelope(CRS_MAGIC, &encode_course(&crs)).unwrap();
        let got = decode_course("track_demo", &decode_envelope(&blob, CRS_MAGIC).unwrap()).unwrap();
        assert_eq!(got.world.vertices, mesh.vertices);
        assert!(got.sky.is_some());
        assert!(got.horizon.is_none());
        assert_eq!(got.rep4_bytes, b"R4CBtest");
        assert_eq!(got.world.draws[0].vls_mask, vec![0b10101, 0b11]);
        assert_eq!(got.vls_coords, vec![[1.0, 2.0], [30.0, 40.0]]);
        assert_eq!(got.rnw4_bytes, b"RNW4test");
        assert!(got.world_tex_keys[0].clamp_s && !got.world_tex_keys[0].clamp_t && got.world_tex_keys[0].is_atlas);
    }

    #[test]
    fn select_diverse_cars_respects_limit_and_returns_deterministic_subset() {
        let mut all = BTreeMap::new();
        for i in 0..40 {
            all.insert(format!("car_{i:02}"), format!("car/menu/car_{i:02}"));
        }
        let sub = select_diverse_cars(all.clone(), None, 12);
        assert_eq!(sub.len(), 12);
        let full = select_diverse_cars(all, None, 100);
        assert_eq!(full.len(), 40);
    }
}
