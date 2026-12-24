//! `opengt4` CLI entrypoint: playable 3D showroom & arcade racing loop,
//! single-asset viewer, local handheld asset packer, and automated E2E tests.

mod gtmode;
mod gtmode_ui;
mod license_check;
mod race_hud;
mod resolution;
mod save;
mod ui;
mod world_map;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process;
use std::time::Instant;

use opengt4_formats::ads;
use opengt4_formats::bestline::BestLine;
use opengt4_formats::engn::{self, EngineSoundSet};
use opengt4_formats::font::{Ft01Font, KnjiFont};
use opengt4_formats::inst::InstBank;
use opengt4_formats::math::{dot, length, sub, Aabb, Mat4};
use opengt4_formats::mdls::{self, CarAsset, CourseAsset, SceneMesh, WheelPlacement};
use opengt4_formats::math::Mat4 as GfxMat4;
use opengt4_formats::mot1::{parse_gtrc_header, parse_gtrc_track};
use opengt4_formats::mpeg2::PssIntroReader;
use opengt4_formats::pss::scan_iso_pss_streams;
use opengt4_formats::rep4::Rep4Bank;
use opengt4_formats::runway::{Runway, SurfaceKind};
use opengt4_formats::specdb::{title_case_code, LicenseTestRecord, SpecDatabase};
use opengt4_formats::AssetSource;
use opengt4_gfx::font::FontConfig;
use opengt4_gfx::gfx::{BackendPreference, GfxDevice};
use opengt4_gfx::input::{Button, InputHost};
use opengt4_gfx::sdl::*;
use opengt4_gfx::{
    mirror_rect_px, AudioMixer, CarGpuHandle, CarRender, EngineAudioState, FrameStats,
    ParticleRender, QualityPreset, Renderer, SfxEvent, ShadingMode, SAMPLE_RATE,
};
use opengt4_pack::v2::{BakedCarAsset, PackV2Reader};
use opengt4_pack::{self, PackFormat, PackMode, PackOptions, PackPreset};
use opengt4_sim::career::{
    format_credits, is_special_training_course, resolve_part_offer, used_car_lot, CareerState,
    CourseCategory, PartSlot,
};
use opengt4_sim::ghost::GhostRecording;
use opengt4_sim::physics::{CarSpecs, DriveInput};
use opengt4_sim::race::{
    AiDifficulty, LicenseConfig, RaceCameraMode, RaceEntry, RaceMode, RacePhase,
    RaceSession, SimParticle,
};
use opengt4_sim::replay::{
    compute_doppler, ReplayCamMode, ReplayPlayer, ReplayRecording, REPLAY_SPEEDS,
};
use opengt4_sim::{CameraMode, SimCatalog, ViewerCamera};

use crate::gtmode::{
    CarFilter, CareerRaceKind, GtAction, GtInput, GtLaunchRequest,
    GtModeController, KeyBindings, SC_PAGEDOWN, SC_PAGEUP,
};
use crate::gtmode_ui::{draw_gtmode_ui_with_art, GtSubPage};
use crate::race_hud::RaceHudArt;
use crate::save::SaveData;
use crate::ui::{
    draw_bspec_hud, draw_intro_screen, draw_perf_overlay, draw_prize_reveal_screen, draw_race_hud,
    draw_race_hud_ex, draw_replay_hud, draw_showroom_ui, draw_showroom_ui_with_art,
    draw_title_screen, step_render_scale, HudExtras, PerfOverlay, PrizeRevealUiState, ScreenFade,
    ShowroomUiState, TitleUiState, UiArt, UiLang, UiSprite, PAUSE_ITEM_COUNT,
    PAUSE_OPT_ITEM_COUNT, SHOWROOM_ROWS, TITLE_ITEM_COUNT,
};
use crate::world_map::{
    draw_authentic_world_map, logical_view_width, WorldMapData, WorldMapHeader, WorldMapState,
};

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() || args.iter().any(|a| a == "-h" || a == "--help") {
        print_usage();
        return;
    }

    let res = if args[0] == "pack" {
        run_pack(&args[1..])
    } else {
        run_app(&args)
    };

    if let Err(e) = res {
        eprintln!("error: {e}");
        process::exit(1);
    }
}

fn print_usage() {
    println!(
        "\
opengt4 — clean-room pure-Rust racing engine (no game assets included)

USAGE:
  opengt4 [--iso <FILE> | --vol <FILE> | --data <DIR>] [OPTIONS]
  opengt4 pack --input <FILE|DIR> --output <DIR> [PACK OPTIONS]

GAME & VIEWER OPTIONS:
  --iso <FILE>              Read-only ISO9660/DVD-9 disc image
  --vol <FILE>              Read-only standalone RoFS v3.1 .VOL archive
  --data <DIR>              Unpacked or locally packed data directory
  --race                    Jump straight into a 6-car arcade race on the grid
  --time-trial              Jump straight into solo time trial
  --free-run                Jump straight into solo free run (no countdown)
  --viewer                  Launch single-asset 3D orbit/free-fly inspector
  --car <ID>                Initial car asset ID
  --course <ID>             Initial course asset ID
  --paint <N>               Initial factory paint variation index (default: 0)
  --laps <N>                Number of laps in arcade race (default: 3)
  --mt                      Use manual transmission (default: automatic)
  --lang <auto|en|zh>       UI language (default: auto via GIZLET_LANG/LANG)
  --difficulty <MODE>       AI level: easy | normal | hard (default: normal)
  --no-abs                  Disable ABS braking assist initially
  --no-tcs                  Disable TCS traction control initially
  --skip-countdown          Skip 3-2-1 countdown when launching with --race
  --no-audio                Disable SDL2 audio output
  --no-bgm                  Disable disc .ads BGM playback (keep engine SFX)
  --width <PX>              Viewport width (default: 1280)
  --height <PX>             Viewport height (default: 720)
  --render-scale <0.5..1.0> Internal 3D scale (auto ~448x336 on GLES; HUD native)
  --draw-dist <M>           Far draw distance in meters (default: 950 desktop, 450 GLES)
  --max-tex <DIM>           Runtime max texture dimension (0 = unlimited)
  --backend <MODE>          auto | gl | vk | vk-or-gl (default: auto)
  --vsync <on|off>          Override swap interval (default: on)
  --font <FILE>             Optional TTF/OTF/TTC override for HUD/CJK text
  --fps                     Show live FPS / frame-time / draw-call overlay (toggle F3)
  --bench <FRAMES>          Run uncapped 6-car race benchmark and print FPS/P99/DC stats
  --bench-menu <FRAMES>     Run uncapped GT World Map panning benchmark and print FPS/P99
  --shading <MODE>          textured | clay | normals | wireframe (default: textured)
  --info                    Print disc, volume, directory, and SpecDB summary
  --list-cars               Print discovered car asset IDs
  --list-courses            Print discovered course asset IDs
  --lod                     Prefer car/lod/<ID> over car/menu/<ID>
  --all-parts               Include auxiliary MDLS passes (viewer mode)
  --cam <X,Y,Z,YAW,PITCH>   Override viewer free-fly camera (degrees)
  --orbit <YAW,PITCH,DIST>  Override viewer orbit camera (degrees, meters)
  --headless-stats          Parse target scene, print stats, and exit
  --screenshot <FILE.ppm>   Render one frame offscreen to binary PPM and exit
  --smoke-catalog <N>       Parse N cars & N courses headlessly to check coverage
  --test-licenses           Check license menus, starts and retries without a window or save
  --test-drive <DIR>        Run automated E2E showroom + race verification & captures

PACK OPTIONS:
  --input <FILE|DIR>        Source ISO, .VOL, or directory
  --output <DIR>            Output directory for personal handheld pack
  --format <v2|v1>          og4-v2 (ETC2+atlased+LOD, default) or raw-v1
  --preset <MODE>           lite | standard | full (balanced car/course/BGM tiers)
  --mode <MODE>             standalone | subset (default: standalone)
  --car <ID>                Include only specified car(s) (repeatable; implies subset)
  --course <ID>             Include only specified course(s) (repeatable; implies subset)
  --paints <N>              Max Pat0 factory paints per car in v2 (default: 1)
  --no-qem-lod              Disable QEM-decimated distant-car LOD1 in v2
  --course-lod <0.20..1.0>  Course QEM retention ratio in v2 (default: 0.35)
  --include-bgm             Include bgm/ and music/ audio
  --bgm-limit <N>           Cap packed .ads BGM to N balanced full-length tracks
  --bgm <NAME>              Include a specific BGM filename or VFS path (repeatable)
  --include-narration       Include narration/ audio (v1)
  --no-sound                Exclude sound/ SFX (v1)
  --no-lod                  Exclude car/lod/ (v1)
  --no-wheels               Exclude wheel/, tire/, wing/ (v1)
  --no-ui                   Exclude UI/font/menu/project assets (v1)
  --max-tex <DIM>           Target max texture dimension (default: 512)"
    );
}

fn open_input_auto(path: &Path) -> Result<AssetSource, String> {
    if path.is_dir() {
        return AssetSource::open_dir(path).map_err(|e| e.to_string());
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    if ext == "vol" {
        AssetSource::open_volume(path).map_err(|e| e.to_string())
    } else {
        AssetSource::open_iso(path).map_err(|e| e.to_string())
    }
}

fn run_pack(args: &[String]) -> Result<(), String> {
    let mut input: Option<PathBuf> = None;
    let mut output: Option<PathBuf> = None;
    let mut opts = PackOptions::default();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--input" => {
                i += 1;
                input = Some(PathBuf::from(args.get(i).ok_or("--input requires a path")?));
            }
            "--output" => {
                i += 1;
                output = Some(PathBuf::from(args.get(i).ok_or("--output requires a path")?));
            }
            "--format" => {
                i += 1;
                opts.format = match args.get(i).ok_or("--format requires v1|v2")?.as_str() {
                    "v1" | "raw-v1" => PackFormat::RawV1,
                    "v2" | "og4-v2" => PackFormat::Og4V2,
                    other => return Err(format!("unknown pack format: {other}")),
                };
            }
            "--preset" => {
                i += 1;
                let pv = args
                    .get(i)
                    .ok_or("--preset requires lite|standard|full")?;
                let preset = PackPreset::parse_str(pv)
                    .ok_or_else(|| format!("unknown --preset: {pv} (expected lite|standard|full)"))?;
                opts.preset = preset;
                match preset {
                    PackPreset::Lite => {
                        opts.course_lod_ratio = 0.58;
                        opts.include_bgm = true;
                        if opts.bgm_limit == 0 {
                            opts.bgm_limit = 6;
                        }
                    }
                    PackPreset::Standard => {
                        opts.course_lod_ratio = 0.55;
                        opts.include_bgm = true;
                        if opts.bgm_limit == 0 {
                            opts.bgm_limit = 12;
                        }
                    }
                    PackPreset::Full => {
                        opts.course_lod_ratio = 0.52;
                        opts.include_bgm = true;
                    }
                    PackPreset::Custom => {}
                }
            }
            "--mode" => {
                i += 1;
                opts.mode = match args.get(i).ok_or("--mode requires a value")?.as_str() {
                    "standalone" => PackMode::Standalone,
                    "subset" => PackMode::Subset,
                    other => return Err(format!("unknown pack mode: {other}")),
                };
            }
            "--car" => {
                i += 1;
                opts.cars.push(args.get(i).ok_or("--car requires an ID")?.clone());
            }
            "--course" => {
                i += 1;
                opts.courses.push(args.get(i).ok_or("--course requires an ID")?.clone());
            }
            "--paints" => {
                i += 1;
                opts.max_paints = args
                    .get(i)
                    .ok_or("--paints requires a number")?
                    .parse::<usize>()
                    .map_err(|_| "invalid --paints")?
                    .clamp(1, 32);
            }
            "--no-qem-lod" => opts.generate_lod = false,
            "--course-lod" => {
                i += 1;
                opts.course_lod_ratio = args
                    .get(i)
                    .ok_or("--course-lod requires a float in 0.20..=1.0")?
                    .parse::<f32>()
                    .map_err(|_| "invalid --course-lod")?
                    .clamp(0.20, 1.0);
            }
            "--include-bgm" => opts.include_bgm = true,
            "--bgm-limit" => {
                i += 1;
                opts.bgm_limit = args
                    .get(i)
                    .ok_or("--bgm-limit requires a number")?
                    .parse()
                    .map_err(|_| "invalid --bgm-limit")?;
                opts.include_bgm = true;
            }
            "--bgm" => {
                i += 1;
                opts.bgm_tracks.push(args.get(i).ok_or("--bgm requires a filename")?.clone());
            }
            "--include-narration" => opts.include_narration = true,
            "--no-sound" => opts.include_sound = false,
            "--no-lod" => opts.include_lod = false,
            "--no-wheels" => opts.include_wheels = false,
            "--no-ui" => opts.include_ui = false,
            "--max-tex" => {
                i += 1;
                opts.max_texture_dim = args
                    .get(i)
                    .ok_or("--max-tex requires a number")?
                    .parse()
                    .map_err(|_| "invalid --max-tex")?;
            }
            other => return Err(format!("unknown pack argument: {other}")),
        }
        i += 1;
    }

    let input = input.ok_or("missing required --input <FILE|DIR>")?;
    let output = output.ok_or("missing required --output <DIR>")?;
    let t0 = Instant::now();
    println!("Opening {} ...", input.display());
    let source = open_input_auto(&input)?;
    let report = opengt4_pack::pack_source(&source, &output, &opts, |done, total, rel| {
        if total > 0 && (done == 1 || done % 250 == 0 || done == total || rel.starts_with("encode ")) {
            println!("  [{done}/{total}] {rel}");
        }
    })
    .map_err(|e| e.to_string())?;
    if report.textures_encoded > 0 {
        println!(
            "Packed {} files ({:.2} MiB total: {:.2} MiB ETC2 ({} tex), {:.2} MiB meshes; {} skipped) to {} in {:.2}s",
            report.files_written,
            report.output_bytes as f64 / (1024.0 * 1024.0),
            report.texture_pack_bytes as f64 / (1024.0 * 1024.0),
            report.textures_encoded,
            report.mesh_pack_bytes as f64 / (1024.0 * 1024.0),
            report.files_skipped,
            output.display(),
            t0.elapsed().as_secs_f64()
        );
    } else {
        println!(
            "Packed {} files ({:.2} MiB written, {} skipped) to {} in {:.2}s",
            report.files_written,
            report.output_bytes as f64 / (1024.0 * 1024.0),
            report.files_skipped,
            output.display(),
            t0.elapsed().as_secs_f64()
        );
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LaunchMode {
    Showroom,
    DirectRace(RaceMode),
    Viewer,
}

struct AppArgs {
    iso: Option<PathBuf>,
    vol: Option<PathBuf>,
    data: Option<PathBuf>,
    launch: LaunchMode,
    info: bool,
    list_cars: bool,
    list_courses: bool,
    car: Option<String>,
    course: Option<String>,
    paint: usize,
    laps: u32,
    auto_tx: Option<bool>,
    lang: Option<UiLang>,
    difficulty: Option<AiDifficulty>,
    abs_enabled: Option<bool>,
    tcs_enabled: Option<bool>,
    skip_countdown: bool,
    start_paused: bool,
    start_finish: bool,
    start_pit: bool,
    start_bspec: bool,
    start_replay: bool,
    start_title: bool,
    start_bumper: bool,
    start_braking: bool,
    start_gtmode_page: Option<String>,
    no_audio: bool,
    no_bgm: bool,
    prefer_lod: bool,
    all_parts: bool,
    shading: Option<ShadingMode>,
    width: i32,
    height: i32,
    render_scale: Option<f32>,
    draw_dist: Option<f32>,
    quality: Option<QualityPreset>,
    max_tex_dim: u32,
    backend: BackendPreference,
    vsync: Option<bool>,
    font_path: Option<PathBuf>,
    show_fps: bool,
    bench_frames: Option<usize>,
    bench_menu_frames: Option<usize>,
    cam: Option<String>,
    orbit: Option<(f32, f32, f32)>,
    headless_stats: bool,
    screenshot: Option<PathBuf>,
    smoke_catalog: Option<usize>,
    test_drive: Option<PathBuf>,
    gtmode_shot: Option<PathBuf>,
    p4_shot: Option<PathBuf>,
    test_career: bool,
    test_licenses: bool,
}

fn parse_app_args(args: &[String]) -> Result<AppArgs, String> {
    let mut cfg = AppArgs {
        iso: None,
        vol: None,
        data: None,
        launch: LaunchMode::Showroom,
        info: false,
        list_cars: false,
        list_courses: false,
        car: None,
        course: None,
        paint: 0,
        laps: 3,
        auto_tx: None,
        lang: None,
        difficulty: None,
        abs_enabled: None,
        tcs_enabled: None,
        skip_countdown: false,
        start_paused: false,
        start_finish: false,
        start_pit: false,
        start_bspec: false,
        start_replay: false,
        start_title: false,
        start_bumper: false,
        start_braking: false,
        start_gtmode_page: None,
        no_audio: false,
        no_bgm: false,
        prefer_lod: false,
        all_parts: false,
        shading: None,
        width: 1280,
        height: 720,
        render_scale: None,
        draw_dist: None,
        quality: None,
        max_tex_dim: 0,
        backend: BackendPreference::Auto,
        vsync: None,
        font_path: None,
        show_fps: false,
        bench_frames: None,
        bench_menu_frames: None,
        cam: None,
        orbit: None,
        headless_stats: false,
        screenshot: None,
        smoke_catalog: None,
        test_drive: None,
        gtmode_shot: None,
        p4_shot: None,
        test_career: false,
        test_licenses: false,
    };
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--iso" => {
                i += 1;
                cfg.iso = Some(PathBuf::from(args.get(i).ok_or("--iso requires a path")?));
            }
            "--vol" => {
                i += 1;
                cfg.vol = Some(PathBuf::from(args.get(i).ok_or("--vol requires a path")?));
            }
            "--data" => {
                i += 1;
                cfg.data = Some(PathBuf::from(args.get(i).ok_or("--data requires a path")?));
            }
            "--race" => cfg.launch = LaunchMode::DirectRace(RaceMode::ArcadeRace),
            "--time-trial" => cfg.launch = LaunchMode::DirectRace(RaceMode::TimeTrial),
            "--free-run" => cfg.launch = LaunchMode::DirectRace(RaceMode::FreeRun),
            "--viewer" => cfg.launch = LaunchMode::Viewer,
            "--info" => cfg.info = true,
            "--list-cars" => cfg.list_cars = true,
            "--list-courses" => cfg.list_courses = true,
            "--car" => {
                i += 1;
                cfg.car = Some(args.get(i).ok_or("--car requires an ID")?.clone());
            }
            "--course" => {
                i += 1;
                cfg.course = Some(args.get(i).ok_or("--course requires an ID")?.clone());
            }
            "--paint" => {
                i += 1;
                cfg.paint = args
                    .get(i)
                    .ok_or("--paint requires a number")?
                    .parse()
                    .map_err(|_| "invalid --paint")?;
            }
            "--laps" => {
                i += 1;
                cfg.laps = args
                    .get(i)
                    .ok_or("--laps requires a number")?
                    .parse::<u32>()
                    .map_err(|_| "invalid --laps")?
                    .clamp(1, 20);
            }
            "--mt" => cfg.auto_tx = Some(false),
            "--lang" => {
                i += 1;
                let raw = args.get(i).ok_or("--lang requires auto|en|zh")?;
                cfg.lang = Some(
                    UiLang::parse_str(raw).ok_or_else(|| format!("unknown --lang: {raw}"))?,
                );
            }
            "--difficulty" => {
                i += 1;
                let raw = args.get(i).ok_or("--difficulty requires easy|normal|hard")?;
                cfg.difficulty = Some(
                    AiDifficulty::parse_str(raw)
                        .ok_or_else(|| format!("unknown --difficulty: {raw}"))?,
                );
            }
            "--no-abs" => cfg.abs_enabled = Some(false),
            "--no-tcs" => cfg.tcs_enabled = Some(false),
            "--skip-countdown" => cfg.skip_countdown = true,
            "--paused" => cfg.start_paused = true,
            "--finish" => cfg.start_finish = true,
            "--pit" => cfg.start_pit = true,
            "--bspec" => cfg.start_bspec = true,
            "--replay" => cfg.start_replay = true,
            "--title" => cfg.start_title = true,
            "--bumper" => cfg.start_bumper = true,
            "--braking" => cfg.start_braking = true,
            "--gtmode-page" => {
                i += 1;
                cfg.start_gtmode_page = Some(
                    args.get(i)
                        .ok_or("--gtmode-page requires home|garage|dealership|tuning|events|licenses")?
                        .clone(),
                );
            }
            "--no-audio" => cfg.no_audio = true,
            "--no-bgm" => cfg.no_bgm = true,
            "--quality" => {
                i += 1;
                let v = args.get(i).ok_or("--quality requires handheld|balanced|high")?;
                cfg.quality = QualityPreset::from_str_opt(v);
            }
            "--lod" => cfg.prefer_lod = true,
            "--all-parts" => cfg.all_parts = true,
            "--shading" => {
                i += 1;
                cfg.shading = Some(match args.get(i).ok_or("--shading requires a mode")?.as_str() {
                    "textured" => ShadingMode::Textured,
                    "clay" => ShadingMode::Clay,
                    "normals" => ShadingMode::Normals,
                    "wireframe" => ShadingMode::Wireframe,
                    other => return Err(format!("unknown shading mode: {other}")),
                });
            }
            "--width" => {
                i += 1;
                cfg.width = args
                    .get(i)
                    .ok_or("--width requires a number")?
                    .parse::<i32>()
                    .map_err(|_| "invalid --width")?
                    .clamp(64, 4096);
            }
            "--height" => {
                i += 1;
                cfg.height = args
                    .get(i)
                    .ok_or("--height requires a number")?
                    .parse::<i32>()
                    .map_err(|_| "invalid --height")?
                    .clamp(64, 4096);
            }
            "--render-scale" => {
                i += 1;
                cfg.render_scale = Some(
                    args.get(i)
                        .ok_or("--render-scale requires a float in 0.5..=1.0")?
                        .parse::<f32>()
                        .map_err(|_| "invalid --render-scale")?
                        .clamp(0.5, 1.0),
                );
            }
            "--draw-dist" => {
                i += 1;
                cfg.draw_dist = Some(
                    args.get(i)
                        .ok_or("--draw-dist requires meters")?
                        .parse::<f32>()
                        .map_err(|_| "invalid --draw-dist")?
                        .clamp(200.0, 8000.0),
                );
            }
            "--max-tex" => {
                i += 1;
                cfg.max_tex_dim = args
                    .get(i)
                    .ok_or("--max-tex requires a number")?
                    .parse::<u32>()
                    .map_err(|_| "invalid --max-tex")?;
            }
            "--backend" => {
                i += 1;
                cfg.backend = match args.get(i).ok_or("--backend requires a value")?.as_str() {
                    "auto" => BackendPreference::Auto,
                    "gl" | "gles" => BackendPreference::Gl,
                    "vk" | "vulkan" => BackendPreference::Vulkan,
                    "vk-or-gl" | "vk_or_gl" => BackendPreference::VulkanOrGl,
                    other => return Err(format!("unknown --backend: {other}")),
                };
            }
            "--vsync" => {
                i += 1;
                cfg.vsync = Some(match args.get(i).ok_or("--vsync requires on|off")?.as_str() {
                    "on" | "1" | "true" => true,
                    "off" | "0" | "false" => false,
                    other => return Err(format!("invalid --vsync: {other}")),
                });
            }
            "--font" => {
                i += 1;
                cfg.font_path = Some(PathBuf::from(args.get(i).ok_or("--font requires a path")?));
            }
            "--fps" => cfg.show_fps = true,
            "--bench" => {
                i += 1;
                cfg.bench_frames = Some(
                    args.get(i)
                        .ok_or("--bench requires a frame count")?
                        .parse::<usize>()
                        .map_err(|_| "invalid --bench frame count")?
                        .clamp(10, 20_000),
                );
            }
            "--bench-menu" => {
                i += 1;
                cfg.bench_menu_frames = Some(
                    args.get(i)
                        .ok_or("--bench-menu requires a frame count")?
                        .parse::<usize>()
                        .map_err(|_| "invalid --bench-menu frame count")?
                        .clamp(10, 20_000),
                );
            }
            "--cam" => {
                i += 1;
                cfg.cam = Some(args.get(i).ok_or("--cam requires X,Y,Z,YAW,PITCH")?.clone());
            }
            "--orbit" => {
                i += 1;
                let raw = args.get(i).ok_or("--orbit requires YAW,PITCH,DIST")?;
                let parts: Vec<f32> = raw
                    .split(',')
                    .map(|s| s.trim().parse::<f32>())
                    .collect::<Result<_, _>>()
                    .map_err(|_| "invalid --orbit values")?;
                if parts.len() != 3 {
                    return Err("--orbit expects YAW_DEG,PITCH_DEG,DIST".to_string());
                }
                cfg.orbit = Some((parts[0], parts[1], parts[2]));
            }
            "--headless-stats" => cfg.headless_stats = true,
            "--screenshot" => {
                i += 1;
                cfg.screenshot = Some(PathBuf::from(
                    args.get(i).ok_or("--screenshot requires a path")?,
                ));
            }
            "--smoke-catalog" => {
                i += 1;
                cfg.smoke_catalog = Some(
                    args.get(i)
                        .ok_or("--smoke-catalog requires a count")?
                        .parse()
                        .map_err(|_| "invalid --smoke-catalog count")?,
                );
            }
            "--test-drive" => {
                i += 1;
                cfg.test_drive = Some(PathBuf::from(
                    args.get(i).ok_or("--test-drive requires an output dir")?,
                ));
            }
            "--gtmode-shot" => {
                i += 1;
                cfg.gtmode_shot = Some(PathBuf::from(
                    args.get(i).ok_or("--gtmode-shot requires an output dir")?,
                ));
            }
            "--p4-shot" => {
                i += 1;
                cfg.p4_shot = Some(PathBuf::from(
                    args.get(i).ok_or("--p4-shot requires an output dir")?,
                ));
            }
            "--test-career" => cfg.test_career = true,
            "--test-licenses" => cfg.test_licenses = true,
            other => return Err(format!("unknown argument: {other}")),
        }
        i += 1;
    }
    Ok(cfg)
}

fn run_app(args: &[String]) -> Result<(), String> {
    let cfg = parse_app_args(args)?;
    let mut pack_v2: Option<PackV2Reader> = None;
    let source = if let Some(p) = &cfg.iso {
        AssetSource::open_iso(p).map_err(|e| e.to_string())?
    } else if let Some(p) = &cfg.vol {
        AssetSource::open_volume(p).map_err(|e| e.to_string())?
    } else if let Some(p) = &cfg.data {
        pack_v2 = PackV2Reader::open(p).map_err(|e| e.to_string())?;
        if let Some(ref pv) = pack_v2 {
            eprintln!(
                "Detected og4-v2 pack at {} ({} ETC2 textures)",
                p.display(),
                pv.texture_count()
            );
        } else if opengt4_pack::is_packed_dir(p) {
            eprintln!("Detected packed dataset at {}", p.display());
        }
        AssetSource::open_dir(p).map_err(|e| e.to_string())?
    } else {
        return Err("provide one of --iso <FILE>, --vol <FILE>, or --data <DIR>".to_string());
    };

    let mut catalog = SimCatalog::from_source(&source).map_err(|e| e.to_string())?;
    if let Some(ref pv) = pack_v2 {
        let mut cars: BTreeSet<String> = catalog.cars.into_iter().collect();
        cars.extend(pv.list_cars());
        catalog.cars = cars.into_iter().collect();
        let mut courses: BTreeSet<String> = catalog.courses.into_iter().collect();
        courses.extend(pv.list_courses());
        catalog.courses = courses.into_iter().collect();
    }

    let specdb = match SpecDatabase::load(&source) {
        Ok(db) => db,
        Err(e) => {
            eprintln!("warning: failed to decode SpecDB ({e}); using fallback specs");
            None
        }
    };

    if cfg.info {
        print_info(&source, &catalog, specdb.as_ref());
        return Ok(());
    }
    if cfg.list_cars {
        for c in &catalog.cars {
            println!("{c}");
        }
        return Ok(());
    }
    if cfg.list_courses {
        for c in &catalog.courses {
            println!("{c}");
        }
        return Ok(());
    }
    if let Some(n) = cfg.smoke_catalog {
        return run_smoke_catalog(&source, &catalog, n);
    }
    if cfg.launch == LaunchMode::Viewer || cfg.headless_stats {
        return run_viewer(&source, &catalog, &cfg);
    }
    if let Some(frames) = cfg.bench_frames {
        return run_bench(&source, pack_v2.as_ref(), &catalog, specdb.as_ref(), &cfg, frames);
    }
    if let Some(frames) = cfg.bench_menu_frames {
        return run_bench_menu(&source, &catalog, specdb.as_ref(), &cfg, frames);
    }
    if cfg.test_licenses {
        return license_check::run(&source, pack_v2.as_ref(), &catalog, specdb.as_ref());
    }
    if cfg.test_career {
        return run_test_career(&catalog, specdb.as_ref());
    }
    if let Some(out_dir) = &cfg.gtmode_shot {
        return run_gtmode_shot(&source, pack_v2.as_ref(), &catalog, specdb.as_ref(), &cfg, out_dir);
    }
    if let Some(out_dir) = &cfg.p4_shot {
        return run_p4_shot(&source, pack_v2.as_ref(), &catalog, specdb.as_ref(), &cfg, out_dir);
    }
    if let Some(out_dir) = &cfg.test_drive {
        return run_test_drive(&source, pack_v2.as_ref(), &catalog, specdb.as_ref(), &cfg, out_dir);
    }
    run_game(&source, pack_v2.as_ref(), &catalog, specdb.as_ref(), &cfg)
}

fn is_good_rnw4(bytes: &[u8]) -> bool {
    if bytes.len() < 0x40 || &bytes[0..4] != b"RNW4" {
        return false;
    }
    let len = f32::from_le_bytes(bytes[0x14..0x18].try_into().unwrap());
    let rcnt = u16::from_le_bytes(bytes[0x3C..0x3E].try_into().unwrap());
    len > 800.0 && len < 30_000.0 && rcnt >= 20
}

fn filtered_course_indices(courses: &[String], filter: CourseCategory) -> Vec<usize> {
    let mut matching: Vec<usize> = courses
        .iter()
        .enumerate()
        .filter(|(_, c)| filter.matches(c))
        .map(|(i, _)| i)
        .collect();
    // Place forward circuits before `r_*` reverse layouts so iconic tracks come first.
    matching.sort_by(|&a, &b| {
        let ca = &courses[a];
        let cb = &courses[b];
        ca.starts_with("r_")
            .cmp(&cb.starts_with("r_"))
            .then_with(|| ca.cmp(cb))
    });
    matching
}

fn find_default_course_idx(
    source: &AssetSource,
    pack_v2: Option<&PackV2Reader>,
    catalog: &SimCatalog,
) -> usize {
    // Pick the first forward non-training RNW4 circuit (1.2..6 km, >= 20 ribbon points),
    // skipping gymkhana pads, drag strips, and `r_*` reverse variants.
    let ordered = filtered_course_indices(&catalog.courses, CourseCategory::All);
    for idx in ordered {
        let cid = &catalog.courses[idx];
        if cid.starts_with("r_") || is_special_training_course(cid) {
            continue;
        }
        if let Some(path) = catalog.course_path(source, cid) {
            if let Ok(bytes) = source.read_file(&path) {
                if bytes.len() >= 56 * 4 {
                    let rnw_off =
                        u32::from_le_bytes(bytes[55 * 4..56 * 4].try_into().unwrap()) as usize;
                    if rnw_off >= 0x100
                        && rnw_off + 0x40 <= bytes.len()
                        && is_good_rnw4(&bytes[rnw_off..])
                    {
                        return idx;
                    }
                }
            }
            continue;
        }
        if let Some(pv) = pack_v2 {
            if let Ok(Some(baked)) = pv.load_course(cid) {
                if is_good_rnw4(&baked.rnw4_bytes) {
                    return idx;
                }
            }
        }
    }
    0
}

fn load_car_asset(
    source: &AssetSource,
    catalog: &SimCatalog,
    car_id: &str,
    paint: usize,
    prefer_lod: bool,
) -> Result<CarAsset, String> {
    let path = catalog
        .car_path(source, car_id, prefer_lod)
        .ok_or_else(|| format!("missing car asset: {car_id}"))?;
    let bytes = source.read_file(&path).map_err(|e| e.to_string())?;
    mdls::parse_car_asset(car_id, &bytes, paint, prefer_lod).map_err(|e| e.to_string())
}

fn load_course_asset(
    source: &AssetSource,
    catalog: &SimCatalog,
    course_id: &str,
) -> Result<CourseAsset, String> {
    let path = catalog
        .course_path(source, course_id)
        .ok_or_else(|| format!("missing course asset: {course_id}"))?;
    let bytes = source.read_file(&path).map_err(|e| e.to_string())?;
    mdls::parse_course_asset(course_id, &bytes).map_err(|e| e.to_string())
}

enum LoadedCar {
    Raw(Box<CarAsset>),
    Baked(Box<BakedCarAsset>, usize),
}

impl LoadedCar {
    fn name(&self) -> &str {
        match self {
            Self::Raw(c) => &c.name,
            Self::Baked(c, _) => &c.name,
        }
    }

    fn bounds(&self) -> Aabb {
        match self {
            Self::Raw(c) => c.bounds,
            Self::Baked(c, _) => c.bounds,
        }
    }

    fn wheels(&self) -> WheelPlacement {
        match self {
            Self::Raw(c) => c.wheels,
            Self::Baked(c, _) => c.wheels,
        }
    }

    fn paint_count(&self) -> usize {
        match self {
            Self::Raw(c) => c.paint_count,
            Self::Baked(c, _) => c.paints.len().max(1),
        }
    }

    fn paint_index(&self) -> usize {
        match self {
            Self::Raw(c) => c.paint_index,
            Self::Baked(_, p) => *p,
        }
    }

    fn paint_preview_rgb(&self) -> [f32; 3] {
        match self {
            Self::Raw(c) => c.paint_preview_rgb,
            Self::Baked(c, p) => c
                .paints
                .get(*p % c.paints.len().max(1))
                .map_or([0.75, 0.78, 0.82], |pt| pt.preview_rgb),
        }
    }

    fn upload(&self, renderer: &mut Renderer, pack_v2: Option<&PackV2Reader>) -> CarGpuHandle {
        match (self, pack_v2) {
            (Self::Baked(c, p), Some(pv)) => renderer.upload_baked_car(c, *p, pv),
            (Self::Raw(c), _) => renderer.upload_car(c),
            (Self::Baked(..), None) => unreachable!("baked car without PackV2Reader"),
        }
    }
}

fn load_car_any(
    source: &AssetSource,
    pack_v2: Option<&PackV2Reader>,
    catalog: &SimCatalog,
    specdb: Option<&SpecDatabase>,
    car_id: &str,
    paint: usize,
    prefer_lod: bool,
) -> Result<LoadedCar, String> {
    let spec_rec = specdb.and_then(|db| db.car(car_id));
    if let Some(pv) = pack_v2 {
        if let Some(mut baked) = pv.load_car(car_id).map_err(|e| e.to_string())? {
            if !baked.paints.is_empty() {
                if let Some(rec) = spec_rec {
                    baked.wheels.refine_from_specdb(rec, baked.bounds);
                }
                let p = paint % baked.paints.len();
                return Ok(LoadedCar::Baked(Box::new(baked), p));
            }
        }
    }
    load_car_asset(source, catalog, car_id, paint, prefer_lod).map(|mut c| {
        if let Some(rec) = spec_rec {
            c.wheels.refine_from_specdb(rec, c.bounds);
        }
        LoadedCar::Raw(Box::new(c))
    })
}

fn load_and_upload_course(
    source: &AssetSource,
    pack_v2: Option<&PackV2Reader>,
    catalog: &SimCatalog,
    renderer: &mut Renderer,
    course_id: &str,
) -> Result<(Runway, Option<Rep4Bank>, usize, usize, bool, usize, &'static str), String> {
    if let Some(pv) = pack_v2 {
        if let Some(baked) = pv.load_course(course_id).map_err(|e| e.to_string())? {
            let mut runway = if !baked.rnw4_bytes.is_empty() {
                Runway::parse(&baked.rnw4_bytes)
                    .unwrap_or_else(|_| Runway::fallback_from_bounds(baked.bounds))
            } else {
                Runway::fallback_from_bounds(baked.bounds)
            };
            runway.infer_condition(course_id);
            let rep4 = if !baked.rep4_bytes.is_empty() {
                Rep4Bank::from_compact_bytes(&baked.rep4_bytes)
            } else {
                None
            };
            let has_env = baked.env.is_some();
            let vls_n = baked.vls_coords.len();
            let (draws, vram) = renderer.upload_baked_course(&baked, pv);
            return Ok((runway, rep4, draws, vram, has_env, vls_n, "og4-v2"));
        }
    }
    let mut course = load_course_asset(source, catalog, course_id)?;
    course.runway.infer_condition(course_id);
    let has_env = course.env.is_some();
    let vls_n = course.vls.as_ref().map_or(0, |v| v.nodes.len());
    let (draws, vram) = renderer.upload_course(&course);
    Ok((course.runway, course.rep4, draws, vram, has_env, vls_n, "raw"))
}

fn resolve_car_specs(
    specdb: Option<&SpecDatabase>,
    car_id: &str,
    bounds: Aabb,
    wheels: WheelPlacement,
) -> CarSpecs {
    if let Some(rec) = specdb.and_then(|db| db.car(car_id)) {
        CarSpecs::from_specdb(rec, bounds, wheels)
    } else {
        CarSpecs::derive(car_id, bounds, wheels)
    }
}

fn car_display_name<'a>(
    specdb: Option<&'a SpecDatabase>,
    car_id: &'a str,
    zh: bool,
    short: bool,
) -> &'a str {
    specdb.map_or(car_id, |db| db.car_name(car_id, zh, short))
}

fn course_display_name(specdb: Option<&SpecDatabase>, course_id: &str, zh: bool) -> String {
    specdb.map_or_else(|| title_case_code(course_id), |db| db.course_name(course_id, zh))
}

fn pick_ai_opponents(
    catalog: &SimCatalog,
    specdb: Option<&SpecDatabase>,
    player_car_idx: usize,
    needed: usize,
) -> Vec<usize> {
    if needed == 0 || catalog.cars.is_empty() {
        return Vec::new();
    }
    let player_id = &catalog.cars[player_car_idx];
    let pw_of = |id: &str| -> Option<f32> {
        let rec = specdb?.car(id)?;
        if rec.peak_ps == 0 || rec.mass_kg == 0 {
            return None;
        }
        Some(rec.peak_ps as f32 / (rec.mass_kg as f32 / 1000.0).max(0.4))
    };
    if let Some(player_pw) = pw_of(player_id) {
        let mut cands: Vec<(usize, f32)> = catalog
            .cars
            .iter()
            .enumerate()
            .filter(|&(i, _)| i != player_car_idx)
            .filter_map(|(i, id)| pw_of(id).map(|pw| (i, (pw - player_pw).abs())))
            .collect();
        cands.sort_by(|a, b| a.1.total_cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
        if !cands.is_empty() {
            let pool = cands.len().min(needed * 3);
            let mut picked = Vec::with_capacity(needed);
            let mut step = 0usize;
            while picked.len() < needed {
                let idx = if step < cands.len() {
                    if step < needed && pool > needed {
                        cands[(step * pool) / needed].0
                    } else {
                        cands[step].0
                    }
                } else {
                    cands[step % cands.len()].0
                };
                if !picked.contains(&idx) || cands.len() < needed {
                    picked.push(idx);
                }
                step += 1;
            }
            return picked;
        }
    }
    let stride = (catalog.cars.len() / 11).max(1);
    (0..needed)
        .map(|s| (player_car_idx + (s + 1) * stride) % catalog.cars.len())
        .collect()
}

fn cycle_assists(tcs: &mut bool, abs: &mut bool, delta: isize) {
    let states = [(true, true), (true, false), (false, true), (false, false)];
    let cur = states
        .iter()
        .position(|&st| st == (*tcs, *abs))
        .unwrap_or(0) as isize;
    let next = (cur + delta.signum()).rem_euclid(states.len() as isize) as usize;
    *tcs = states[next].0;
    *abs = states[next].1;
}

/// Read the disc best-line overlay of a license test (`crs/bestline/<region><code>`).
fn load_license_bestline(source: &AssetSource, code: &str) -> Option<BestLine> {
    let path = source
        .list_paths()
        .iter()
        .find(|p| p.strip_prefix("crs/bestline/").is_some_and(|n| n.ends_with(code)))?;
    BestLine::parse(&source.read_file(path).ok()?)
}

/// Start pose and driven ribbon distance of a license best line on `runway`. Returns `None`
/// when the line does not sit on this course's ribbon (wrong course or missing data).
fn license_line_span(runway: &Runway, line: &BestLine) -> Option<(([f32; 3], f32), f32)> {
    let (s, f) = (line.start(), line.finish());
    let (_, v0, lat0, _) = runway.project_onto_ribbon(s[0], s[2])?;
    let (_, v1, lat1, _) = runway.project_onto_ribbon(f[0], f[2])?;
    if lat0.abs() > 25.0 || lat1.abs() > 25.0 {
        return None;
    }
    let len = runway.track_length.max(1.0);
    let mut span = v1 - v0;
    if runway.is_circuit && span < 30.0 {
        span += len;
    }
    let line_len = line.length();
    // A ribbon span far from the drawn line length means the projection hit another branch.
    if !(30.0..=len * 1.02).contains(&span) || (span - line_len).abs() > line_len.max(100.0) * 0.35 {
        return None;
    }
    Some(((s, line.start_yaw()), span))
}

fn configure_license(source: &AssetSource, sess: &mut RaceSession, test: &LicenseTestRecord) {
    let has_section = test
        .settings
        .and_then(|s| s.section)
        .and_then(|i| sess.runway.license_sections.get(usize::from(i)))
        .is_some_and(Option::is_some);
    let line = if !has_section && test.course_code == sess.course_id {
        load_license_bestline(source, &test.code)
            .and_then(|line| license_line_span(&sess.runway, &line))
    } else {
        None
    };
    sess.set_license_config(LicenseConfig::from_test(
        test,
        &sess.course_id,
        &sess.runway,
        line,
    ));
}

#[allow(clippy::too_many_arguments)]
fn build_race_session(
    source: &AssetSource,
    pack_v2: Option<&PackV2Reader>,
    catalog: &SimCatalog,
    specdb: Option<&SpecDatabase>,
    renderer: &mut Renderer,
    player_car_idx: usize,
    player_paint: usize,
    course_id: &str,
    mode: RaceMode,
    difficulty: AiDifficulty,
    laps: u32,
    auto_tx: bool,
    abs_enabled: bool,
    tcs_enabled: bool,
    zh: bool,
    skip_countdown: bool,
    prefer_lod: bool,
) -> Result<(RaceSession, Vec<CarGpuHandle>), String> {
    let t0 = Instant::now();
    let (runway, rep4, draws, vram, has_env, vls_n, src_tag) =
        load_and_upload_course(source, pack_v2, catalog, renderer, course_id)?;
    let rep4_n = rep4.as_ref().map_or(0, |b| b.cameras.len());
    eprintln!(
        "Course {course_id} [{src_tag}]: length={:.0}m ribbon={} road_tris={} walls={} grid={} env0={} vls={} rep4={} | {} batched draws, {:.1} MiB tex ({:.0} ms)",
        runway.track_length,
        runway.ribbon.len(),
        runway.road_tris.len(),
        runway.wall_segments.len(),
        runway.grid.len(),
        has_env,
        vls_n,
        rep4_n,
        draws,
        vram as f64 / (1024.0 * 1024.0),
        t0.elapsed().as_secs_f64() * 1000.0
    );

    renderer.clear_cars();
    let total_cars = if mode == RaceMode::ArcadeRace {
        6.min(catalog.cars.len().max(1))
    } else if mode == RaceMode::LicenseTest && laps == 2 {
        // A one-model pack can use another paint of the same car for the guide.
        2
    } else {
        1
    };
    let player_slot = if total_cars >= 4 { 3 } else { total_cars - 1 };
    let ai_picks = pick_ai_opponents(catalog, specdb, player_car_idx, total_cars.saturating_sub(1));
    let mut ai_cursor = 0usize;

    let mut handles = Vec::new();
    let mut entries = Vec::new();
    let mut uploaded: HashMap<(String, usize), (usize, CarSpecs)> = HashMap::new();

    for slot in 0..total_cars {
        let is_player = slot == player_slot;
        let (cidx, paint) = if is_player {
            (player_car_idx, player_paint)
        } else {
            let ci = ai_picks[ai_cursor % ai_picks.len().max(1)];
            ai_cursor += 1;
            (ci, (slot + 1) % 6)
        };
        let cid = &catalog.cars[cidx];
        let loaded = match load_car_any(source, pack_v2, catalog, specdb, cid, paint, prefer_lod) {
            Ok(a) => a,
            Err(_) => load_car_any(
                source,
                pack_v2,
                catalog,
                specdb,
                &catalog.cars[player_car_idx],
                paint,
                prefer_lod,
            )?,
        };
        let key = (loaded.name().to_string(), loaded.paint_index());
        let (gpu_slot, specs) = if let Some(&cached) = uploaded.get(&key) {
            cached
        } else {
            let specs = resolve_car_specs(specdb, loaded.name(), loaded.bounds(), loaded.wheels());
            let handle = loaded.upload(renderer, pack_v2);
            let slot_idx = handles.len();
            handles.push(handle);
            uploaded.insert(key, (slot_idx, specs));
            (slot_idx, specs)
        };
        let display_name = car_display_name(specdb, loaded.name(), zh, true).to_string();
        entries.push(RaceEntry {
            car_id: loaded.name().to_string(),
            display_name,
            paint_index: loaded.paint_index(),
            gpu_slot,
            specs,
            is_player,
        });
    }

    let course_name = course_display_name(specdb, course_id, zh);
    let mut session = RaceSession::new(
        course_id.to_string(),
        course_name,
        runway,
        mode,
        difficulty,
        laps,
        entries,
        auto_tx,
        abs_enabled,
        tcs_enabled,
        skip_countdown,
    );
    session.rep4 = rep4;
    let start_cam = source
        .read_file("cameras/start.cam")
        .ok()
        .and_then(|b| parse_gtrc_track(&b).ok());
    session.set_start_cam(start_cam);
    let tunnel_factors = renderer.compute_tunnel_factors(&session.runway.ribbon);
    session.set_tunnel_factors(tunnel_factors);
    session.max_particles = if renderer.quality == QualityPreset::Handheld { 144 } else { 220 };
    Ok((session, handles))
}

fn load_car_engine_sound(
    source: &AssetSource,
    specdb: Option<&SpecDatabase>,
    car_id: &str,
    muffler_stage: u8,
) -> (Option<EngineSoundSet>, bool) {
    load_car_engine_sound_ex(source, specdb, car_id, muffler_stage, false)
}

fn load_car_engine_sound_ex(
    source: &AssetSource,
    specdb: Option<&SpecDatabase>,
    car_id: &str,
    muffler_stage: u8,
    force_turbo: bool,
) -> (Option<EngineSoundSet>, bool) {
    let Some(rec) = specdb.and_then(|db| db.cars.get(car_id)) else {
        return (None, force_turbo);
    };
    let is_turbo = force_turbo || rec.aspiration.to_ascii_uppercase().contains("TURBO");
    let set = EngineSoundSet::load_from_source(source, rec.sound_id, is_turbo, muffler_stage);
    (set, is_turbo)
}

fn resolve_font_config(explicit: Option<&Path>) -> FontConfig {
    if let Some(p) = explicit {
        return FontConfig {
            explicit_path: Some(p.to_path_buf()),
            force_bitmap: false,
        };
    }
    if let Ok(dir) = env::var("GIZLET_FONT_DIR") {
        let regular = PathBuf::from(&dir).join("GizletSans-Regular.ttf");
        if regular.is_file() {
            return FontConfig {
                explicit_path: Some(regular),
                force_bitmap: false,
            };
        }
    }
    FontConfig {
        explicit_path: None,
        force_bitmap: false,
    }
}

fn load_disc_fonts_from_source(source: &AssetSource, renderer: &mut Renderer) {
    let race_fnt = source
        .read_file("font/race.fnt")
        .ok()
        .and_then(|b| Ft01Font::parse(&b).ok());
    let menu_fnt = source
        .read_file("font/menu.fnt")
        .ok()
        .and_then(|b| Ft01Font::parse(&b).ok());
    // Discover any regional `.kf` glyph atlas dynamically (TW, JP, KR, CN, or unicode).
    let mut kf_candidates: Vec<String> = vec![
        "font/tw_menu.kf".into(),
        "font/jp_menu.kf".into(),
        "font/kr_menu.kf".into(),
        "font/cn_menu.kf".into(),
        "font/unicode.kf".into(),
    ];
    for p in source.list_paths() {
        if p.starts_with("font/") && p.ends_with(".kf") && !kf_candidates.contains(p) {
            kf_candidates.push(p.clone());
        }
    }
    let knji = kf_candidates
        .iter()
        .find_map(|p| source.read_file(p).ok().and_then(|b| KnjiFont::parse(&b).ok()));
    if race_fnt.is_some() || menu_fnt.is_some() || knji.is_some() {
        renderer.load_disc_fonts(race_fnt, menu_fnt, knji);
    }
}

fn load_inst_banks_from_source(source: &AssetSource, mixer: &mut AudioMixer) {
    let sys = source
        .read_file("sound/gt4sys.ins")
        .ok()
        .and_then(|b| InstBank::parse(&b, 22_050).ok());
    let count = source
        .read_file("sound/gt4count.ins")
        .ok()
        .and_then(|b| InstBank::parse(&b, 22_050).ok());
    let race = source
        .read_file("sound/gt4race.ins")
        .ok()
        .and_then(|b| InstBank::parse(&b, 22_050).ok());
    let road = source
        .read_file("sound/roadnoiz.es")
        .ok()
        .and_then(|b| engn::parse_engn(&b).ok());
    mixer.load_inst_banks(sys, count, race, road);
}

fn load_bgm_track(
    source: &AssetSource,
    playlist: &[String],
    idx: usize,
    mixer: &mut AudioMixer,
) -> Option<String> {
    if playlist.is_empty() {
        return None;
    }
    let looping = playlist.len() <= 1;
    for attempt in 0..playlist.len().min(4) {
        let path = &playlist[(idx + attempt) % playlist.len()];
        if let Ok(bytes) = source.read_file(path) {
            if let Ok(stream) = ads::AdsStream::from_bytes(bytes, looping) {
                let label = path.rsplit('/').next().unwrap_or(path).to_string();
                mixer.set_bgm_stream_fade(Some(stream), 0.6);
                return Some(label);
            }
        }
    }
    None
}

struct ReplayState {
    player: ReplayPlayer,
    handles: Vec<CarGpuHandle>,
    runway: Runway,
    course_name: String,
    car_names: Vec<String>,
    /// Per-car audio metadata: `(car_id, redline_rpm, cylinders, is_turbo)`.
    car_audio: Vec<(String, f32, u8, bool)>,
    loaded_audio_car: usize,
    open_flags: Vec<bool>,
    tunnel_factors: Vec<f32>,
    smooth_tunnel: f32,
    exposure_boost: f32,
    particles: Vec<SimParticle>,
    particle_rng: u32,
    cam_pose: ([f32; 3], [f32; 3], f32),
    status: Option<String>,
}

fn auto_save_latest_replay(save_writes: Option<&Path>, rec: &ReplayRecording) {
    if rec.frames.len() < 15 {
        return;
    }
    if let Some(dir) = save_writes.and_then(Path::parent) {
        let rdir = dir.join("replays");
        if std::fs::create_dir_all(&rdir).is_ok() {
            let _ = std::fs::write(rdir.join("_latest.og4r"), rec.to_bytes());
        }
    }
}

struct ActiveCareerRace {
    kind: CareerRaceKind,
    settled: bool,
    sim_speed: u8,
    payout_banner: Option<String>,
    prize_reveal: Option<(String, String)>,
}

struct IntroState {
    elapsed: f32,
    frame_timer: f32,
    reader: Option<Box<PssIntroReader>>,
    video_tex: Option<UiSprite>,
}

struct TitleState {
    selected: usize,
    options_open: bool,
    options_sel: usize,
}

struct PrizeRevealState {
    car_id: String,
    event_name: String,
    elapsed: f32,
}

enum Screen {
    Intro(IntroState),
    Title(TitleState),
    Showroom,
    GtMode,
    PrizeReveal(PrizeRevealState),
    Race(Box<RaceSession>, Vec<CarGpuHandle>),
    Replay(Box<ReplayState>),
}

fn load_course_contour(
    cache: &mut HashMap<String, Vec<[f32; 2]>>,
    source: &AssetSource,
    pack_v2: Option<&PackV2Reader>,
    catalog: &SimCatalog,
    course_id: &str,
) -> Vec<[f32; 2]> {
    if let Some(pts) = cache.get(course_id) {
        return pts.clone();
    }
    let pts = if let Some(pv) = pack_v2 {
        pv.load_course(course_id)
            .ok()
            .flatten()
            .and_then(|c| Runway::parse(&c.rnw4_bytes).ok())
            .map(|rw| rw.ribbon.iter().map(|p| [p.center[0], p.center[2]]).collect())
            .unwrap_or_default()
    } else if let Some(p) = catalog.course_path(source, course_id) {
        source
            .read_file(&p)
            .ok()
            .and_then(|b| mdls::extract_course_rnw4_bytes(&b).and_then(|s| Runway::parse(s).ok()))
            .map(|rw| rw.ribbon.iter().map(|pt| [pt.center[0], pt.center[2]]).collect())
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    if cache.len() > 24 {
        cache.clear();
    }
    cache.insert(course_id.to_string(), pts.clone());
    pts
}

fn ghost_file_path(save_path: Option<&Path>, course_id: &str) -> Option<PathBuf> {
    let dir = save_path?.parent()?.join("ghosts");
    let safe: String = course_id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' })
        .collect();
    Some(dir.join(format!("{safe}.og4g")))
}

fn load_ghost_for_course(save_path: Option<&Path>, course_id: &str) -> Option<GhostRecording> {
    let p = ghost_file_path(save_path, course_id)?;
    let bytes = std::fs::read(p).ok()?;
    GhostRecording::from_bytes(&bytes)
}

fn save_ghost_for_course(save_path: Option<&Path>, ghost: &GhostRecording) {
    if let Some(p) = ghost_file_path(save_path, &ghost.course_id) {
        if let Some(parent) = p.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(p, ghost.to_bytes());
    }
}

fn persist_save(path: Option<&Path>, data: &SaveData) {
    if let Some(p) = path {
        if let Err(e) = data.save(p) {
            eprintln!("warning: failed to write save file ({e})");
        }
    }
}

fn run_game(
    source: &AssetSource,
    pack_v2: Option<&PackV2Reader>,
    catalog: &SimCatalog,
    specdb: Option<&SpecDatabase>,
    cfg: &AppArgs,
) -> Result<(), String> {
    if catalog.cars.is_empty() || catalog.courses.is_empty() {
        return Err("dataset must contain at least one car and one course".to_string());
    }
    let save_path = save::default_save_path();
    let mut save_data = save_path.as_deref().map(SaveData::load).unwrap_or_default();
    let save_writes = if cfg.screenshot.is_none() {
        save_path.as_deref()
    } else {
        None
    };

    let mut lang = cfg
        .lang
        .or_else(|| save_data.lang.as_deref().and_then(UiLang::parse_str))
        .unwrap_or_default();
    let mut zh = lang.resolve_zh();
    if let Some(db) = specdb {
        eprintln!(
            "SpecDB decoded from {}: {} cars, {} courses (lang={})",
            db.db_dir,
            db.cars.len(),
            db.courses.len(),
            if zh { "zh" } else { "en" }
        );
    }

    let mut car_idx = if let Some(id) = &cfg.car {
        catalog
            .cars
            .iter()
            .position(|c| c == id)
            .ok_or_else(|| format!("car '{id}' not found (try --list-cars)"))?
    } else {
        0
    };
    let mut course_idx = if let Some(id) = &cfg.course {
        catalog
            .courses
            .iter()
            .position(|c| c == id)
            .ok_or_else(|| format!("course '{id}' not found (try --list-courses)"))?
    } else {
        find_default_course_idx(source, pack_v2, catalog)
    };
    let mut paint_idx = cfg.paint;
    let mut mode = match cfg.launch {
        LaunchMode::DirectRace(m) => m,
        _ => RaceMode::ArcadeRace,
    };
    let mut laps = cfg.laps;
    let mut auto_tx = cfg.auto_tx.or(save_data.auto_tx).unwrap_or(true);
    let mut difficulty = cfg
        .difficulty
        .or_else(|| save_data.difficulty.as_deref().and_then(AiDifficulty::parse_str))
        .unwrap_or_default();
    let mut abs_enabled = cfg.abs_enabled.or(save_data.abs_enabled).unwrap_or(true);
    let mut tcs_enabled = cfg.tcs_enabled.or(save_data.tcs_enabled).unwrap_or(true);
    let mut camera_mode = save_data
        .camera_mode
        .as_deref()
        .and_then(RaceCameraMode::parse_str)
        .unwrap_or(RaceCameraMode::Chase);
    let mut showroom_row = SHOWROOM_ROWS - 1; // Focus "START RACE" initially.
    let mut pause_sel = 0usize;
    let mut pause_options_open = false;
    let mut pause_opt_sel = 0usize;
    // Progressive hydraulic ramp for digital throttle/brake buttons (handhelds & keyboards)
    // while keeping analog triggers direct and responsive.
    let mut digital_thr_ramp = 0.0f32;
    let mut digital_brk_ramp = 0.0f32;
    let mut digital_str_ramp = 0.0f32;

    let hidden = cfg.screenshot.is_some();
    let (mut win, gpu) = open_window_and_gfx(
        "opengt4",
        cfg.width,
        cfg.height,
        hidden,
        cfg.backend,
        cfg.vsync,
    )?;
    let mut input_host = InputHost::new();
    let mut show_fps = cfg.show_fps;
    let mut frame_ms_ring = [16.67f32; 120];
    let mut frame_ms_idx = 0usize;
    let mut last_frame_stats = FrameStats::default();
    let mut last_rumble_t = 0.0f64;
    let audio_dev = if !cfg.no_audio && !hidden {
        win.open_audio_device(SAMPLE_RATE as i32, 2, 2048)
    } else {
        None
    };
    let audio_ok = audio_dev.is_some();
    let mut mixer = AudioMixer::new();
    mixer.muted = cfg.no_audio || !audio_ok || save_data.muted.unwrap_or(false);
    mixer.bgm_enabled = !cfg.no_bgm;
    load_inst_banks_from_source(source, &mut mixer);
    let mut bgm_menu_idx = 0usize;
    let mut bgm_race_idx = 0usize;
    let mut bgm_label: Option<String> = None;

    let font_cfg = resolve_font_config(cfg.font_path.as_deref());
    let mut renderer = Renderer::new_with_font(gpu, &font_cfg)?;
    load_disc_fonts_from_source(source, &mut renderer);
    let (init_dw, init_dh) = win.drawable_size();
    let mut drs_auto = renderer.gpu().caps().is_gles
        && cfg.render_scale.is_none()
        && save_data.render_scale.is_none();
    let mut panfrost_drs = resolution::RaceResolution::default();
    let mut drs_ema_ms = 26.0f32;
    let mut drs_cooldown = 45u32;
    renderer.render_scale = cfg
        .render_scale
        .or(save_data.render_scale)
        .unwrap_or_else(|| default_render_scale(renderer.gpu().caps().is_gles, init_dw, init_dh));
    if let Some(q) = cfg
        .quality
        .or_else(|| save_data.quality.as_deref().and_then(QualityPreset::from_str_opt))
    {
        renderer.set_quality(q);
    }
    if let Some(m) = save_data.mirror {
        renderer.mirror_enabled = m;
    }
    if let Ok(drv_bytes) = source.read_file("character/driver.mdl") {
        if let Ok(drv_ms) = mdls::parse_mdls(&drv_bytes, true) {
            renderer.upload_driver(&drv_ms);
        }
    }
    if let Some(dd) = cfg.draw_dist {
        renderer.draw_dist = dd;
    }
    renderer.max_tex_dim = cfg.max_tex_dim;
    if let Some(m) = cfg.shading {
        renderer.shading = m;
    }

    let disc_serial = source
        .disc_info()
        .and_then(|d| d.boot_serial.clone())
        .unwrap_or_else(|| "LOCAL-PACK".to_string());

    // Showroom live car state.
    let mut sr_car = load_car_any(source, pack_v2, catalog, specdb, &catalog.cars[car_idx], paint_idx, cfg.prefer_lod)?;
    paint_idx = sr_car.paint_index();
    let mut sr_specs = resolve_car_specs(specdb, sr_car.name(), sr_car.bounds(), sr_car.wheels());
    let mut sr_handle = Some(sr_car.upload(&mut renderer, pack_v2));
    let mut sr_angle = std::f32::consts::PI - 0.65;
    let mut sr_auto_pause = 0.0f32;
    let mut sr_dragging = false;
    let mut career = save_data.career.clone().unwrap_or_default();
    let mut keybinds = KeyBindings::from_map(&save_data.keybinds);
    let mut gt_ctrl: Option<GtModeController> = None;
    let mut gtmode_selected = false;
    let mut car_filter = CarFilter::All;
    let mut course_filter = CourseCategory::All;
    let mut contour_cache: HashMap<String, Vec<[f32; 2]>> = HashMap::new();
    let mut ui_art = UiArt::load_from_source(source, &mut renderer, 640, 480);
    let mut race_hud_art = RaceHudArt::load_from_source(source, &mut renderer);
    let mut world_map = WorldMapData::load_from_source(source, &mut renderer);
    let mut map_state = WorldMapState::default();
    let mut screen_fade = ScreenFade::default();
    let mut ui_pulse_t = 0.0f32;
    let mut active_career_race: Option<ActiveCareerRace> = None;
    let mut return_to_gtmode = false;

    let mut screen = match cfg.launch {
        LaunchMode::DirectRace(rm) => {
            if let Some(h) = sr_handle.take() {
                renderer.remove_car(h);
            }
            let (mut sess, handles) = build_race_session(
                source,
                pack_v2,
                catalog,
                specdb,
                &mut renderer,
                car_idx,
                paint_idx,
                &catalog.courses[course_idx],
                rm,
                difficulty,
                laps,
                auto_tx,
                abs_enabled,
                tcs_enabled,
                zh,
                cfg.skip_countdown,
                cfg.prefer_lod,
            )?;
            sess.set_initial_best_lap(
                save_data.best_laps.get(&catalog.courses[course_idx]).map(|r| r.seconds),
            );
            if rm == RaceMode::TimeTrial {
                sess.best_ghost = load_ghost_for_course(save_writes, &catalog.courses[course_idx]);
            }
            sess.camera.mode = if cfg.start_bumper {
                RaceCameraMode::Bumper
            } else {
                camera_mode
            };
            let p_state = sess.player().state;
            sess.camera.snap_to(&p_state);
            if cfg.start_braking {
                sess.phase = RacePhase::Racing;
                for _ in 0..150 {
                    sess.update(1.0 / 60.0, DriveInput { throttle: 1.0, ..Default::default() });
                }
                for _ in 0..32 {
                    sess.update(1.0 / 60.0, DriveInput { brake: 1.0, ..Default::default() });
                }
            }
            if cfg.start_paused {
                sess.phase = RacePhase::Paused;
            }
            if cfg.start_pit {
                sess.phase = RacePhase::Racing;
                sess.open_pit_menu();
            }
            if cfg.start_bspec {
                sess.phase = RacePhase::Racing;
                sess.bspec_order = Some((3, true));
            }
            if cfg.start_finish {
                sess.phase = RacePhase::Finished;
                for (k, r) in sess.racers.iter_mut().enumerate() {
                    r.finished = true;
                    r.rank = k + 1;
                    r.finish_time = 108.425 + k as f32 * 1.835;
                }
            }
            Screen::Race(Box::new(sess), handles)
        }
        _ => {
            if let Some(ref pg_name) = cfg.start_gtmode_page {
                let mut ctrl = GtModeController::new(&catalog.cars, specdb, &career);
                ctrl.page = match pg_name.to_ascii_lowercase().as_str() {
                    "home" | "worldmap" => GtSubPage::Home,
                    "garage" => GtSubPage::Garage,
                    "dealership" | "dealer" => GtSubPage::Dealership,
                    "used" | "usedcars" => GtSubPage::UsedCars,
                    "tuning" | "tune" => GtSubPage::Tuning,
                    "events" | "eventhall" => GtSubPage::EventHall,
                    "licenses" | "license" => GtSubPage::Licenses,
                    "setup" => GtSubPage::Setup,
                    _ => GtSubPage::Dealership,
                };
                if career.garage.is_empty() {
                    let _ = career.buy_car(&catalog.cars[car_idx], 0, paint_idx as u16);
                }
                ctrl.sel = 0;
                ctrl.cursor_row_smooth = 0.0;
                ctrl.toast = None;
                gt_ctrl = Some(ctrl);
                Screen::GtMode
            } else if cfg.start_title {
                Screen::Title(TitleState {
                    selected: 0,
                    options_open: false,
                    options_sel: 0,
                })
            } else if cfg.screenshot.is_none() {
                let mut reader = source.disc_info().and_then(|d| {
                    if d.layer1_sectors.is_some() && d.total_sectors > u64::from(d.layer0_sectors) {
                        PssIntroReader::open_best_intro(&d.path, u64::from(d.layer0_sectors), d.total_sectors)
                            .map(Box::new)
                    } else {
                        None
                    }
                });
                let video_tex = reader.as_mut().and_then(|r| {
                    let mut chosen = None;
                    for step in 0..24 {
                        let f = r.next_iframe(if step == 0 { 2 } else { 0 })?;
                        let avg: u64 = f.rgba.chunks_exact(16).map(|p| (p[0] as u64 + p[1] as u64 + p[2] as u64) / 3).sum::<u64>()
                            / (f.rgba.len() / 16).max(1) as u64;
                        chosen = Some(f);
                        if avg >= 18 {
                            break;
                        }
                    }
                    let f = chosen?;
                    let tex = renderer.create_ui_texture(f.width, f.height, &f.rgba, "pss_intro").ok()?;
                    Some(UiSprite { tex, w: f.width, h: f.height })
                });
                Screen::Intro(IntroState {
                    elapsed: 0.0,
                    frame_timer: 0.0,
                    reader,
                    video_tex,
                })
            } else {
                Screen::Showroom
            }
        }
    };
    let mut player_is_turbo = false;
    let mut bgm_in_race = matches!(screen, Screen::Race(..));
    if audio_ok {
        if let Screen::Race(ref sess, _) = screen {
            let (eset, turbo) = load_car_engine_sound(source, specdb, &sess.player().car_id, 0);
            mixer.set_engine_sound(eset);
            player_is_turbo = turbo;
        }
        if !cfg.no_bgm {
            let pl = catalog.bgm_playlist(bgm_in_race);
            if !pl.is_empty() {
                bgm_label = load_bgm_track(source, pl, 0, &mut mixer);
            }
        }
    }

    if let Some(out) = &cfg.screenshot {
        let aspect = cfg.width as f32 / cfg.height as f32;
        match &screen {
            Screen::Intro(intro) => {
                if let Some(h) = sr_handle {
                    let (view, proj, eye, cars) = showroom_frame_params(h, sr_car.bounds(), sr_angle, aspect);
                    let vf = intro.video_tex;
                    let el = intro.elapsed;
                    renderer.render_race_to_ppm(
                        cfg.width,
                        cfg.height,
                        view,
                        proj,
                        eye,
                        &cars,
                        &[],
                        true,
                        out,
                        |hud| draw_intro_screen(hud, cfg.width, cfg.height, vf, &ui_art, el, zh),
                    )?;
                }
            }
            Screen::Title(ts) => {
                if let Some(h) = sr_handle {
                    let (view, proj, eye, cars) = showroom_frame_params(h, sr_car.bounds(), sr_angle, aspect);
                    let raceable_courses = filtered_course_indices(&catalog.courses, CourseCategory::All).len();
                    let tst = TitleUiState {
                        zh,
                        selected: ts.selected,
                        pulse_t: ui_pulse_t,
                        disc_serial: &disc_serial,
                        car_count: catalog.cars.len(),
                        course_count: raceable_courses.max(1),
                        muted: mixer.muted,
                        auto_tx,
                        options_open: ts.options_open,
                        options_sel: ts.options_sel,
                    };
                    renderer.render_race_to_ppm(
                        cfg.width,
                        cfg.height,
                        view,
                        proj,
                        eye,
                        &cars,
                        &[],
                        true,
                        out,
                        |hud| draw_title_screen(hud, cfg.width, cfg.height, &ui_art, &tst),
                    )?;
                }
            }
            Screen::PrizeReveal(pr) => {
                if let Some(h) = sr_handle {
                    let (view, proj, eye, cars) = showroom_frame_params(h, sr_car.bounds(), sr_angle, aspect);
                    let pst = PrizeRevealUiState {
                        zh,
                        car_name: car_display_name(specdb, &pr.car_id, zh, false),
                        event_name: &pr.event_name,
                        specs: sr_specs,
                        pulse_t: ui_pulse_t,
                    };
                    renderer.render_race_to_ppm(
                        cfg.width,
                        cfg.height,
                        view,
                        proj,
                        eye,
                        &cars,
                        &[],
                        true,
                        out,
                        |hud| draw_prize_reveal_screen(hud, cfg.width, cfg.height, &ui_art, &pst),
                    )?;
                }
            }
            Screen::Showroom => {
                let (view, proj, eye, cars) = showroom_frame_params(sr_handle.unwrap(), sr_car.bounds(), sr_angle, aspect);
                let cid = &catalog.cars[car_idx];
                let course_id = &catalog.courses[course_idx];
                let course_label = course_display_name(specdb, course_id, zh);
                let eng_sum = specdb.and_then(|db| db.format_engine_summary(cid));
                let filtered_c = filtered_course_indices(&catalog.courses, course_filter);
                let disp_course_idx = filtered_c.iter().position(|&i| i == course_idx).unwrap_or(0);
                let disp_course_cnt = filtered_c.len().max(1);
                let contour_pts = load_course_contour(&mut contour_cache, source, pack_v2, catalog, course_id);
                let ui_st = ShowroomUiState {
                    zh,
                    selected_row: showroom_row,
                    mode,
                    car_id: cid,
                    car_name: car_display_name(specdb, cid, zh, false),
                    car_short_name: car_display_name(specdb, cid, zh, true),
                    car_index: car_idx,
                    car_count: catalog.cars.len(),
                    paint_index: paint_idx,
                    paint_count: sr_car.paint_count(),
                    paint_name: specdb.and_then(|db| db.paint_name(cid, paint_idx, zh)),
                    paint_rgb: sr_car.paint_preview_rgb(),
                    course_name: &course_label,
                    course_index: disp_course_idx,
                    course_count: disp_course_cnt,
                    course_best_lap: save_data
                        .best_laps
                        .get(course_id)
                        .map(|r| r.seconds),
                    laps,
                    auto_tx,
                    difficulty,
                    abs_enabled,
                    tcs_enabled,
                    specs: sr_specs,
                    engine_summary: eng_sum.as_deref(),
                    disc_serial: &disc_serial,
                    status_msg: None,
                    muted: mixer.muted,
                    gtmode_selected: false,
                    car_filter_label: car_filter.label(),
                    course_filter_label: course_filter.label(zh),
                    course_contour: (!contour_pts.is_empty()).then_some(contour_pts.as_slice()),
                };
                renderer.render_race_to_ppm(
                    cfg.width,
                    cfg.height,
                    view,
                    proj,
                    eye,
                    &cars,
                    &[],
                    true,
                    out,
                    |hud| draw_showroom_ui_with_art(hud, cfg.width, cfg.height, &ui_st, Some(&ui_art)),
                )?;
            }
            Screen::Race(sess, handles) => {
                let (cars, parts) = collect_race_render_ex(sess, handles, Some(&catalog.open_top_cars));
                let cur_scale = renderer.render_scale;
                renderer.tunnel_factor = sess.player_tunnel;
                renderer.exposure_boost = if renderer.env.sky_mode <= 1 {
                    sess.tunnel_exposure
                } else {
                    sess.tunnel_exposure * 0.25
                };
                let mirror_drawn = prepare_mirror_pose(&mut renderer, sess);
                let view = sess.camera.view_matrix();
                let proj = sess.camera.proj_matrix_with_far(aspect, renderer.draw_dist);
                let sun_screen = if renderer.env.sky_mode <= 1 && renderer.env.sun_intensity > 0.1 {
                    project_sun_screen(view, proj, sess.camera.eye, renderer.env.sun_dir, cfg.width, cfg.height)
                } else {
                    None
                };
                let extras = HudExtras {
                    quality_label: renderer.quality.label(zh),
                    mirror_on: renderer.mirror_enabled,
                    mirror_rect: mirror_drawn.then(|| mirror_rect_px(cfg.width, cfg.height)),
                    sun_screen,
                    hide_hud: false,
                    race_hud: Some(&race_hud_art),
                    pause_options: pause_options_open,
                    pause_opt_sel,
                    show_fps,
                };
                renderer.render_race_to_ppm(
                    cfg.width,
                    cfg.height,
                    view,
                    proj,
                    sess.camera.eye,
                    &cars,
                    &parts,
                    false,
                    out,
                    |hud| {
                        if cfg.start_replay {
                            draw_replay_hud(
                                hud,
                                cfg.width,
                                cfg.height,
                                &sess.course_name,
                                &sess.player().display_name,
                                0,
                                sess.racers.len(),
                                if zh { "实况转播" } else { "BROADCAST" },
                                42.35,
                                108.42,
                                1.0,
                                false,
                                None,
                                zh,
                                Some(&race_hud_art),
                            );
                        } else {
                            draw_race_hud_ex(
                                hud,
                                cfg.width,
                                cfg.height,
                                sess,
                                pause_sel,
                                mixer.muted,
                                bgm_label.as_deref(),
                                cur_scale,
                                zh,
                                &extras,
                            );
                            if let Some((pace, ot)) = sess.bspec_order {
                                draw_bspec_hud(hud, cfg.width, cfg.height, pace, ot, 2, zh);
                            }
                        }
                    },
                )?;
            }
            Screen::GtMode => {
                if let Some(ctrl) = gt_ctrl.as_mut() {
                    if let Some(h) = sr_handle {
                        let (view, proj, eye, cars) = showroom_frame_params(h, sr_car.bounds(), sr_angle, aspect);
                        let hi_course = ctrl.highlighted_course(specdb, &catalog.courses);
                        let contour_pts = hi_course
                            .as_deref()
                            .map(|cid| load_course_contour(&mut contour_cache, source, pack_v2, catalog, cid))
                            .unwrap_or_default();
                        let active_sp = career.active().map(|c| {
                            resolve_car_specs(specdb, &c.car_id, sr_car.bounds(), sr_car.wheels())
                        });
                        let is_home = ctrl.page == GtSubPage::Home;
                        let mut label_buf = String::new();
                        let frame = ctrl.build_frame(
                            &career,
                            &keybinds,
                            &catalog.cars,
                            &catalog.courses,
                            specdb,
                            active_sp,
                            (!contour_pts.is_empty()).then_some(contour_pts.as_slice()),
                            zh,
                            &mut label_buf,
                        );
                        let g_empty = career.garage.is_empty();
                        renderer.render_race_to_ppm(
                            cfg.width,
                            cfg.height,
                            view,
                            proj,
                            eye,
                            &cars,
                            &[],
                            true,
                            out,
                            |hud| {
                                if is_home {
                                    let active_label = career
                                        .active()
                                        .map(|c| car_display_name(specdb, &c.car_id, zh, true))
                                        .unwrap_or("--");
                                    let hdr = WorldMapHeader {
                                        zh,
                                        credits: career.credits,
                                        day: career.day,
                                        active_car_label: active_label,
                                        active_car_rgb: sr_car.paint_preview_rgb(),
                                        has_active_car: career.active().is_some(),
                                        garage_empty: g_empty,
                                        toast: None,
                                    };
                                    draw_authentic_world_map(hud, cfg.width, cfg.height, &world_map, &map_state, &ui_art, &hdr);
                                } else {
                                    draw_gtmode_ui_with_art(hud, cfg.width, cfg.height, &frame, Some(&ui_art), g_empty, ui_pulse_t);
                                }
                            },
                        )?;
                    }
                }
            }
            Screen::Replay(_) => {}
        }
        println!("Saved screenshot to {}", out.display());
        return Ok(());
    }

    let mut keys = [false; 512];
    let mut last_t = win.now_seconds();
    let mut running = true;
    let mut status_msg: Option<String> = None;

    while running {
        let now = win.now_seconds();
        let dt = (now - last_t).clamp(0.0005, 0.05) as f32;
        last_t = now;

        let mut nav_up = false;
        let mut nav_down = false;
        let mut nav_left = false;
        let mut nav_right = false;
        let mut confirm = false;
        let mut back_pause = false;
        let mut cam_cycle = false;
        let mut reset_car = false;
        let mut shift_up = false;
        let mut shift_down = false;
        let mut toggle_mute = false;
        let mut next_bgm = false;
        let mut toggle_hud = false;
        let mut action_f = false;
        let mut open_gtmode = false;
        let mut aux_x_pad = false;
        let mut tab_key = false;
        let mut page_up = false;
        let mut page_down = false;
        let mut raw_key_pressed: Option<usize> = None;

        while let Some(ev) = win.poll_event() {
            match ev {
                SdlEvent::Quit => running = false,
                SdlEvent::ControllerAdded { index } => win.open_controller(index),
                SdlEvent::ControllerRemoved { .. } => win.prune_detached_controllers(),
                SdlEvent::KeyDown { scancode: sc, .. } => {
                    if sc < keys.len() {
                        let was = keys[sc];
                        keys[sc] = true;
                        if !was {
                            raw_key_pressed = Some(sc);
                            match sc {
                                SCANCODE_UP | SCANCODE_W => nav_up = true,
                                SCANCODE_DOWN | SCANCODE_S => nav_down = true,
                                SCANCODE_LEFT | SCANCODE_A => nav_left = true,
                                SCANCODE_RIGHT | SCANCODE_D => nav_right = true,
                                SCANCODE_RETURN => confirm = true,
                                SCANCODE_SPACE => {
                                    if matches!(screen, Screen::Showroom) {
                                        confirm = true;
                                    }
                                }
                                SCANCODE_ESCAPE | SCANCODE_P => back_pause = true,
                                SCANCODE_C => cam_cycle = true,
                                SCANCODE_TAB => {
                                    cam_cycle = true;
                                    tab_key = true;
                                }
                                SCANCODE_R => reset_car = true,
                                SCANCODE_E | SCANCODE_X => shift_up = true,
                                SCANCODE_Q | SCANCODE_Z => shift_down = true,
                                SCANCODE_M => toggle_mute = true,
                                SCANCODE_N => next_bgm = true,
                                SCANCODE_H => toggle_hud = true,
                                SCANCODE_F => action_f = true,
                                SCANCODE_G => open_gtmode = true,
                                SC_PAGEUP => page_up = true,
                                SC_PAGEDOWN => page_down = true,
                                SCANCODE_T => renderer.shading = renderer.shading.next(),
                                SCANCODE_F3 => show_fps = !show_fps,
                                _ => {}
                            }
                        }
                    }
                }
                SdlEvent::KeyUp { scancode: sc } => {
                    if sc < keys.len() {
                        keys[sc] = false;
                    }
                }
                SdlEvent::MouseButtonDown { button, .. } => {
                    if button == 1 && matches!(screen, Screen::Showroom) {
                        sr_dragging = true;
                    }
                }
                SdlEvent::MouseButtonUp { button, .. } => {
                    if button == 1 {
                        sr_dragging = false;
                    }
                }
                SdlEvent::MouseMotion { xrel, state, .. } => {
                    if matches!(screen, Screen::Showroom) && (sr_dragging || (state & 1) != 0) {
                        sr_angle += xrel as f32 * 0.0085;
                        sr_auto_pause = 3.0;
                    }
                }
                _ => {}
            }
        }

        // Read unified gizlet-device-input frame (Linux evdev on Gizlet OS, SDL2 pads on desktop).
        let pad_frame = input_host.read(&win, now);
        let has_pad = !pad_frame.keyboard_is_gamepad;
        if has_pad {
            let pressed = |b: Button| pad_frame.presses[b as usize];
            if pressed(Button::Up) { nav_up = true; }
            if pressed(Button::Down) { nav_down = true; }
            if pressed(Button::Left) { nav_left = true; }
            if pressed(Button::Right) { nav_right = true; }
            if pressed(Button::A) { confirm = true; }
            if pressed(Button::B)
                && !matches!(
                    screen,
                    Screen::Race(ref s, _)
                        if matches!(s.phase, RacePhase::Countdown | RacePhase::Racing)
                )
            {
                back_pause = true;
            }
            if pressed(Button::Start) { back_pause = true; }
            if pressed(Button::Y) {
                cam_cycle = true;
                if matches!(screen, Screen::Showroom) {
                    open_gtmode = true;
                }
            }
            if pressed(Button::X) {
                aux_x_pad = true;
                if matches!(screen, Screen::Replay(_)) {
                    toggle_hud = true;
                }
            }
            if pressed(Button::Select)
                && !pad_frame.mapped.down(Button::Start)
                && matches!(screen, Screen::Replay(_))
            {
                action_f = true;
            }
            if pressed(Button::R1) {
                shift_up = true;
                if matches!(screen, Screen::Showroom) { nav_right = true; }
            }
            if pressed(Button::L1) {
                shift_down = true;
                if matches!(screen, Screen::Showroom) { nav_left = true; }
            }
            if pad_frame.mapped.down(Button::Select) && pad_frame.mapped.down(Button::Start) {
                running = false;
            }
        }
        if toggle_mute {
            mixer.muted = !mixer.muted;
            save_data.muted = Some(mixer.muted);
            persist_save(save_writes, &save_data);
        }
        if next_bgm && audio_ok && !catalog.bgm_tracks.is_empty() {
            let in_race = matches!(screen, Screen::Race(..));
            let ctx_pl = catalog.bgm_playlist(in_race);
            let pl = if ctx_pl.len() > 1 { ctx_pl } else { &catalog.bgm_tracks };
            let slot = if in_race { &mut bgm_race_idx } else { &mut bgm_menu_idx };
            *slot = (*slot + 1) % pl.len();
            bgm_label = load_bgm_track(source, pl, *slot, &mut mixer);
            mixer.bgm_enabled = true;
        }

        let mut transition_to_race = false;
        let mut transition_to_showroom = false;
        let mut transition_to_title = false;
        let mut transition_to_replay = false;
        let mut transition_to_gtmode = false;
        let mut pending_gt_launch: Option<GtLaunchRequest> = None;
        let mut pending_replay_file: Option<PathBuf> = None;
        let mut reload_showroom_car = false;
        let mut eng_audio = EngineAudioState::default();
        ui_pulse_t += dt;

        match &mut screen {
            Screen::Intro(intro) => {
                intro.elapsed += dt;
                intro.frame_timer += dt;
                let any_skip = confirm || back_pause || nav_left || nav_right || nav_up || nav_down || raw_key_pressed.is_some();
                if intro.reader.is_some() {
                    if intro.frame_timer >= 0.45 {
                        intro.frame_timer = 0.0;
                        if let Some(r) = intro.reader.as_mut() {
                            if let Some(f) = r.next_iframe(0) {
                                if let Some(sp) = intro.video_tex {
                                    if sp.w == f.width && sp.h == f.height {
                                        renderer.update_ui_texture(sp.tex, f.width, f.height, &f.rgba);
                                    } else {
                                        renderer.destroy_ui_texture(sp.tex);
                                        intro.video_tex = renderer
                                            .create_ui_texture(f.width, f.height, &f.rgba, "pss_intro")
                                            .ok()
                                            .map(|tex| UiSprite { tex, w: f.width, h: f.height });
                                    }
                                } else {
                                    intro.video_tex = renderer
                                        .create_ui_texture(f.width, f.height, &f.rgba, "pss_intro")
                                        .ok()
                                        .map(|tex| UiSprite { tex, w: f.width, h: f.height });
                                }
                            } else {
                                transition_to_title = true;
                            }
                        }
                    }
                    if any_skip || intro.elapsed >= 18.0 {
                        transition_to_title = true;
                    }
                } else if any_skip || intro.elapsed >= 2.2 {
                    transition_to_title = true;
                }
                if transition_to_title {
                    if let Some(sp) = intro.video_tex.take() {
                        renderer.destroy_ui_texture(sp.tex);
                    }
                    if any_skip {
                        mixer.trigger(SfxEvent::UiConfirm);
                    }
                }
            }
            Screen::Title(ts) => {
                sr_angle += dt * 0.36;
                if ts.options_open {
                    if nav_up {
                        ts.options_sel = (ts.options_sel + 3) % 4;
                        mixer.trigger(SfxEvent::UiMove);
                    }
                    if nav_down {
                        ts.options_sel = (ts.options_sel + 1) % 4;
                        mixer.trigger(SfxEvent::UiMove);
                    }
                    if back_pause {
                        ts.options_open = false;
                        mixer.trigger(SfxEvent::UiMove);
                    } else if confirm || nav_left || nav_right {
                        match ts.options_sel {
                            0 => {
                                lang = if zh { UiLang::En } else { UiLang::Zh };
                                zh = lang.resolve_zh();
                                save_data.lang = Some(lang.as_str().to_string());
                                persist_save(save_writes, &save_data);
                                mixer.trigger(SfxEvent::UiMove);
                            }
                            1 => {
                                auto_tx = !auto_tx;
                                save_data.auto_tx = Some(auto_tx);
                                persist_save(save_writes, &save_data);
                                mixer.trigger(SfxEvent::UiMove);
                            }
                            2 => {
                                mixer.muted = !mixer.muted;
                                save_data.muted = Some(mixer.muted);
                                persist_save(save_writes, &save_data);
                            }
                            _ => {
                                if confirm {
                                    ts.options_open = false;
                                    mixer.trigger(SfxEvent::UiMove);
                                }
                            }
                        }
                    }
                } else {
                    if nav_left || nav_up {
                        ts.selected = (ts.selected + TITLE_ITEM_COUNT - 1) % TITLE_ITEM_COUNT;
                        mixer.trigger(SfxEvent::UiMove);
                    }
                    if nav_right || nav_down {
                        ts.selected = (ts.selected + 1) % TITLE_ITEM_COUNT;
                        mixer.trigger(SfxEvent::UiMove);
                    }
                    if confirm {
                        mixer.trigger(SfxEvent::UiConfirm);
                        match ts.selected {
                            0 => transition_to_gtmode = true,
                            1 => transition_to_showroom = true,
                            2 => {
                                ts.options_open = true;
                                ts.options_sel = 0;
                            }
                            _ => running = false,
                        }
                    } else if back_pause {
                        running = false;
                    }
                }
            }
            Screen::PrizeReveal(pr) => {
                pr.elapsed += dt;
                sr_angle += dt * 0.55;
                if (confirm || back_pause) && pr.elapsed >= 0.45 {
                    mixer.trigger(SfxEvent::UiConfirm);
                    transition_to_gtmode = true;
                }
            }
            Screen::Showroom => {
                let spin_kb = (if keys[SCANCODE_E] { 1.0f32 } else { 0.0 })
                    - (if keys[SCANCODE_Q] { 1.0f32 } else { 0.0 });
                let spin_gc = if has_pad {
                    pad_frame
                        .mapped
                        .sticks
                        .get(1)
                        .map_or(0.0, |st| if st.0.abs() > 0.14 { st.0 } else { 0.0 })
                } else {
                    0.0
                };
                let spin = if spin_kb != 0.0 { spin_kb } else { spin_gc };
                if spin.abs() > 0.01 {
                    sr_angle += spin * dt * 1.9;
                    sr_auto_pause = 3.0;
                } else if !sr_dragging {
                    if sr_auto_pause > 0.0 {
                        sr_auto_pause = (sr_auto_pause - dt).max(0.0);
                    } else {
                        sr_angle += dt * 0.36;
                    }
                }
                let step = if keys[SCANCODE_LSHIFT] || page_up || page_down { 10isize } else { 1isize };
                if nav_up {
                    showroom_row = (showroom_row + SHOWROOM_ROWS - 1) % SHOWROOM_ROWS;
                    mixer.trigger(SfxEvent::UiMove);
                }
                if nav_down {
                    showroom_row = (showroom_row + 1) % SHOWROOM_ROWS;
                    mixer.trigger(SfxEvent::UiMove);
                }
                if action_f || aux_x_pad {
                    if showroom_row == 1 {
                        car_filter = car_filter.next();
                        if !car_filter.matches(&catalog.cars[car_idx], specdb, Some(&career)) {
                            if let Some(ni) = catalog.cars.iter().position(|c| car_filter.matches(c, specdb, Some(&career))) {
                                car_idx = ni;
                                paint_idx = 0;
                                reload_showroom_car = true;
                            }
                        }
                        mixer.trigger(SfxEvent::UiMove);
                    } else if showroom_row == 3 {
                        course_filter = course_filter.next();
                        let matching = filtered_course_indices(&catalog.courses, course_filter);
                        if !matching.contains(&course_idx) {
                            if let Some(&ni) = matching.first() {
                                course_idx = ni;
                            }
                        }
                        mixer.trigger(SfxEvent::UiMove);
                    }
                }
                if open_gtmode {
                    transition_to_gtmode = true;
                    mixer.trigger(SfxEvent::UiConfirm);
                }
                let delta = if nav_right || page_down { step } else if nav_left || page_up { -step } else { 0 };
                if delta != 0 {
                    status_msg = None;
                    match showroom_row {
                        0 => {
                            if gtmode_selected {
                                gtmode_selected = false;
                                mode = if delta > 0 { RaceMode::ArcadeRace } else { RaceMode::FreeRun };
                            } else if delta > 0 && mode == RaceMode::FreeRun {
                                gtmode_selected = true;
                            } else if delta < 0 && mode == RaceMode::ArcadeRace {
                                gtmode_selected = true;
                            } else {
                                mode = if delta > 0 { mode.next() } else { mode.prev() };
                            }
                        }
                        1 => {
                            let matching: Vec<usize> = catalog
                                .cars
                                .iter()
                                .enumerate()
                                .filter(|(_, c)| car_filter.matches(c, specdb, Some(&career)))
                                .map(|(i, _)| i)
                                .collect();
                            if !matching.is_empty() {
                                let pos = matching.iter().position(|&i| i == car_idx).unwrap_or(0) as isize;
                                car_idx = matching[(pos + delta).rem_euclid(matching.len() as isize) as usize];
                                paint_idx = 0;
                                reload_showroom_car = true;
                            }
                        }
                        2 => {
                            let n = sr_car.paint_count().max(1) as isize;
                            paint_idx = ((paint_idx as isize + delta).rem_euclid(n)) as usize;
                            reload_showroom_car = true;
                        }
                        3 => {
                            let matching = filtered_course_indices(&catalog.courses, course_filter);
                            if !matching.is_empty() {
                                let pos = matching.iter().position(|&i| i == course_idx).unwrap_or(0) as isize;
                                course_idx = matching[(pos + delta).rem_euclid(matching.len() as isize) as usize];
                            }
                        }
                        4 => {
                            laps = (laps as isize + delta.signum()).clamp(1, 20) as u32;
                        }
                        5 => {
                            auto_tx = !auto_tx;
                            save_data.auto_tx = Some(auto_tx);
                            persist_save(save_writes, &save_data);
                        }
                        6 => {
                            difficulty = if delta > 0 { difficulty.next() } else { difficulty.prev() };
                            save_data.difficulty = Some(difficulty.as_str().to_string());
                            persist_save(save_writes, &save_data);
                        }
                        7 => {
                            cycle_assists(&mut tcs_enabled, &mut abs_enabled, delta);
                            save_data.tcs_enabled = Some(tcs_enabled);
                            save_data.abs_enabled = Some(abs_enabled);
                            persist_save(save_writes, &save_data);
                        }
                        _ => {}
                    }
                    mixer.trigger(SfxEvent::UiMove);
                }
                if confirm {
                    if gtmode_selected && (showroom_row == 0 || showroom_row == SHOWROOM_ROWS - 1) {
                        mixer.trigger(SfxEvent::UiConfirm);
                        transition_to_gtmode = true;
                    } else if showroom_row == SHOWROOM_ROWS - 1 {
                        mixer.trigger(SfxEvent::UiConfirm);
                        transition_to_race = true;
                    } else {
                        showroom_row = SHOWROOM_ROWS - 1;
                        mixer.trigger(SfxEvent::UiMove);
                    }
                }
                if back_pause {
                    mixer.trigger(SfxEvent::UiMove);
                    transition_to_title = true;
                }
            }
            Screen::GtMode => {
                sr_angle += dt * 0.34;
                let ctrl = gt_ctrl.get_or_insert_with(|| {
                    GtModeController::new(&catalog.cars, specdb, &career)
                });
                ctrl.tick_toast(dt);
                let g_in = GtInput {
                    up: nav_up || page_up,
                    down: nav_down || page_down,
                    left: nav_left,
                    right: nav_right,
                    tab_prev: shift_down && has_pad,
                    tab_next: shift_up && has_pad,
                    confirm,
                    back: back_pause,
                    aux_x: action_f || aux_x_pad,
                    aux_y: cam_cycle,
                    fast: keys[SCANCODE_LSHIFT] || page_up || page_down,
                    raw_key: raw_key_pressed,
                };
                let mut dirty_save = false;
                let action = if ctrl.page == GtSubPage::Home {
                    let (dw_now, dh_now) = win.drawable_size();
                    let vw = logical_view_width(dw_now.max(1), dh_now.max(1));
                    if !map_state.initialized {
                        let start_id = if career.garage.is_empty() { "UsedCarUSA" } else { "Home" };
                        if !map_state.focus_by_id(&world_map, start_id, true, vw) {
                            map_state.focus_node(&world_map, 0, true, vw);
                        }
                    }
                    let mut moved = false;
                    let dx_nav = (if g_in.right { 1.0f32 } else { 0.0 }) - (if g_in.left { 1.0f32 } else { 0.0 });
                    let dy_nav = (if g_in.down { 1.0f32 } else { 0.0 }) - (if g_in.up { 1.0f32 } else { 0.0 });
                    if dx_nav != 0.0 || dy_nav != 0.0 {
                        moved = map_state.navigate_dir(&world_map, dx_nav, dy_nav, vw);
                    } else if has_pad {
                        let (ax, ay) = pad_frame.mapped.sticks[0];
                        if ax.abs() > 0.16 || ay.abs() > 0.16 {
                            moved = map_state.move_cursor_analog(&world_map, ax, ay, dt, vw);
                        }
                    }
                    if moved {
                        mixer.trigger(SfxEvent::UiMove);
                    }
                    map_state.update(&world_map, dt, vw);
                    if g_in.back {
                        mixer.trigger(SfxEvent::UiMove);
                        transition_to_title = true;
                        return_to_gtmode = false;
                        GtAction::None
                    } else if g_in.aux_y {
                        mixer.trigger(SfxEvent::UiConfirm);
                        ctrl.page = GtSubPage::Controls;
                        ctrl.sel = 0;
                        screen_fade.trigger();
                        GtAction::None
                    } else if g_in.confirm {
                        if let Some(node) = world_map.nodes.get(map_state.selected) {
                            mixer.trigger(SfxEvent::UiConfirm);
                            screen_fade.trigger();
                            let act = ctrl.enter_map_action(&node.action, &career, &catalog.cars, specdb);
                            if ctrl.page == GtSubPage::ReplayTheater {
                                let rdir = save_writes.and_then(Path::parent).map(|d| d.join("replays"));
                                ctrl.refresh_replays(rdir.as_deref());
                            }
                            act
                        } else {
                            GtAction::None
                        }
                    } else {
                        GtAction::None
                    }
                } else {
                    if g_in.up || g_in.down || g_in.left || g_in.right {
                        mixer.trigger(SfxEvent::UiMove);
                    }
                    let prev_page = ctrl.page;
                    let act = ctrl.handle_input(
                        &g_in,
                        &mut career,
                        &mut keybinds,
                        &catalog.cars,
                        &catalog.courses,
                        specdb,
                        zh,
                        &mut dirty_save,
                    );
                    if ctrl.page != prev_page {
                        screen_fade.trigger();
                    }
                    act
                };
                match action {
                    GtAction::None => {}
                    GtAction::ExitToShowroom => {
                        transition_to_showroom = true;
                        return_to_gtmode = false;
                    }
                    GtAction::PreviewCar(cid, p_idx) => {
                        if let Some(ci) = catalog.cars.iter().position(|c| c == &cid) {
                            car_idx = ci;
                            paint_idx = p_idx;
                            reload_showroom_car = true;
                        }
                    }
                    GtAction::Launch(req) => {
                        mixer.trigger(SfxEvent::UiConfirm);
                        pending_gt_launch = Some(req);
                    }
                    GtAction::PlayReplay(path) => {
                        mixer.trigger(SfxEvent::UiConfirm);
                        pending_replay_file = Some(path);
                    }
                }
                if dirty_save {
                    save_data.career = Some(career.clone());
                    save_data.keybinds = keybinds.to_map();
                    persist_save(save_writes, &save_data);
                }
            }
            Screen::Race(sess, _handles) => {
                match sess.phase {
                    RacePhase::Paused => {
                        if !pause_options_open {
                            if nav_up {
                                pause_sel = (pause_sel + PAUSE_ITEM_COUNT - 1) % PAUSE_ITEM_COUNT;
                                mixer.trigger(SfxEvent::UiMove);
                            }
                            if nav_down {
                                pause_sel = (pause_sel + 1) % PAUSE_ITEM_COUNT;
                                mixer.trigger(SfxEvent::UiMove);
                            }
                            if back_pause {
                                sess.phase = if sess.countdown > 0.0 {
                                    RacePhase::Countdown
                                } else {
                                    RacePhase::Racing
                                };
                                mixer.trigger(SfxEvent::UiConfirm);
                            }
                            if confirm {
                                mixer.trigger(SfxEvent::UiConfirm);
                                match pause_sel {
                                    0 => {
                                        sess.phase = if sess.countdown > 0.0 {
                                            RacePhase::Countdown
                                        } else {
                                            RacePhase::Racing
                                        };
                                    }
                                    1 => {
                                        sess.restart(auto_tx);
                                        if let Some(ref mut acr) = active_career_race {
                                            acr.settled = false;
                                            acr.payout_banner = None;
                                        }
                                    }
                                    2 => {
                                        if sess.replay.frames.len() >= 15 {
                                            transition_to_replay = true;
                                        }
                                    }
                                    3 => {
                                        pause_options_open = true;
                                        pause_opt_sel = 0;
                                    }
                                    4 => transition_to_showroom = true,
                                    _ => running = false,
                                }
                            }
                        } else {
                            if nav_up {
                                pause_opt_sel = (pause_opt_sel + PAUSE_OPT_ITEM_COUNT - 1) % PAUSE_OPT_ITEM_COUNT;
                                mixer.trigger(SfxEvent::UiMove);
                            }
                            if nav_down {
                                pause_opt_sel = (pause_opt_sel + 1) % PAUSE_OPT_ITEM_COUNT;
                                mixer.trigger(SfxEvent::UiMove);
                            }
                            if back_pause {
                                pause_options_open = false;
                                mixer.trigger(SfxEvent::UiMove);
                            }
                            let lr_delta: isize = if nav_left {
                                -1
                            } else if nav_right || confirm {
                                1
                            } else {
                                0
                            };
                            let is_toggle_row = pause_opt_sel <= 8;
                            if (confirm && !is_toggle_row) || (lr_delta != 0 && is_toggle_row) {
                                mixer.trigger(SfxEvent::UiConfirm);
                                let mut save_dirty = false;
                                match pause_opt_sel {
                                    0 => {
                                        auto_tx = !auto_tx;
                                        let pi = sess.player_idx;
                                        sess.racers[pi].state.auto_transmission = auto_tx;
                                        save_data.auto_tx = Some(auto_tx);
                                        save_dirty = true;
                                    }
                                    1 => {
                                        tcs_enabled = !tcs_enabled;
                                        let pi = sess.player_idx;
                                        sess.racers[pi].state.tcs_enabled = tcs_enabled;
                                        save_data.tcs_enabled = Some(tcs_enabled);
                                        save_dirty = true;
                                    }
                                    2 => {
                                        abs_enabled = !abs_enabled;
                                        let pi = sess.player_idx;
                                        sess.racers[pi].state.abs_enabled = abs_enabled;
                                        save_data.abs_enabled = Some(abs_enabled);
                                        save_dirty = true;
                                    }
                                    3 => {
                                        renderer.render_scale =
                                            step_render_scale(renderer.render_scale, lr_delta);
                                        save_data.render_scale = Some(renderer.render_scale);
                                        drs_auto = false;
                                        save_dirty = true;
                                    }
                                    4 => {
                                        let next_q = renderer.quality.step(lr_delta);
                                        renderer.set_quality(next_q);
                                        if next_q != QualityPreset::Handheld && save_data.mirror.is_none() {
                                            renderer.mirror_enabled = true;
                                        }
                                        save_data.quality = Some(next_q.as_str().to_string());
                                        save_dirty = true;
                                    }
                                    5 => {
                                        renderer.mirror_enabled = !renderer.mirror_enabled;
                                        save_data.mirror = Some(renderer.mirror_enabled);
                                        save_dirty = true;
                                    }
                                    6 => {
                                        show_fps = !show_fps;
                                    }
                                    7 => {
                                        lang = if zh { UiLang::En } else { UiLang::Zh };
                                        zh = lang.resolve_zh();
                                        sess.course_name =
                                            course_display_name(specdb, &sess.course_id, zh);
                                        for r in &mut sess.racers {
                                            r.display_name =
                                                car_display_name(specdb, &r.car_id, zh, true)
                                                    .to_string();
                                        }
                                        let car_lbl =
                                            car_display_name(specdb, &catalog.cars[car_idx], zh, true);
                                        win.set_title(&format!(
                                            "opengt4 — {} @ {}",
                                            car_lbl, sess.course_name
                                        ));
                                        save_data.lang = Some(lang.as_str().to_string());
                                        save_dirty = true;
                                    }
                                    8 => {
                                        mixer.muted = !mixer.muted;
                                        save_data.muted = Some(mixer.muted);
                                        save_dirty = true;
                                    }
                                    9 => {
                                        if audio_ok && !catalog.bgm_tracks.is_empty() {
                                            let ctx_pl = catalog.bgm_playlist(true);
                                            let pl = if ctx_pl.len() > 1 {
                                                ctx_pl
                                            } else {
                                                &catalog.bgm_tracks
                                            };
                                            bgm_race_idx = (bgm_race_idx + 1) % pl.len();
                                            bgm_label =
                                                load_bgm_track(source, pl, bgm_race_idx, &mut mixer);
                                        }
                                    }
                                    _ => {
                                        pause_options_open = false;
                                    }
                                }
                                if save_dirty {
                                    persist_save(save_writes, &save_data);
                                }
                            }
                        }
                    }
                    RacePhase::Finished => {
                        let ev = sess.update(dt, DriveInput::default());
                        let _ = ev;
                        if confirm {
                            sess.restart(auto_tx);
                            if let Some(ref mut acr) = active_career_race {
                                acr.settled = false;
                                acr.payout_banner = None;
                            }
                        } else if (reset_car || cam_cycle) && !sess.replay.frames.is_empty() {
                            transition_to_replay = true;
                        } else if back_pause {
                            transition_to_showroom = true;
                        }
                    }
                    RacePhase::Countdown | RacePhase::Racing => {
                        if sess.pit_menu.open {
                            if nav_up {
                                sess.pit_menu.row = (sess.pit_menu.row + 2) % 3;
                                mixer.trigger(SfxEvent::UiMove);
                            }
                            if nav_down {
                                sess.pit_menu.row = (sess.pit_menu.row + 1) % 3;
                                mixer.trigger(SfxEvent::UiMove);
                            }
                            if nav_left || nav_right {
                                let d: i8 = if nav_right { 1 } else { -1 };
                                match sess.pit_menu.row {
                                    0 => {
                                        sess.pit_menu.tire_idx =
                                            ((sess.pit_menu.tire_idx as i8 + d).rem_euclid(9)) as u8;
                                        mixer.trigger(SfxEvent::UiMove);
                                    }
                                    1 => {
                                        sess.pit_menu.fuel_idx =
                                            ((sess.pit_menu.fuel_idx as i8 + d).rem_euclid(4)) as u8;
                                        mixer.trigger(SfxEvent::UiMove);
                                    }
                                    _ => {}
                                }
                            }
                            if confirm {
                                if sess.confirm_pit_menu(zh) {
                                    mixer.trigger(SfxEvent::PitStop);
                                }
                            } else if back_pause {
                                sess.pit_menu.open = false;
                                sess.pit_requested = false;
                                mixer.trigger(SfxEvent::UiMove);
                            }
                        } else if back_pause {
                            sess.camera.look_back = false;
                            sess.phase = RacePhase::Paused;
                            pause_sel = 0;
                            pause_options_open = false;
                            pause_opt_sel = 0;
                        } else {
                            if cam_cycle {
                                sess.camera.mode = sess.camera.mode.next();
                                camera_mode = sess.camera.mode;
                                save_data.camera_mode = Some(camera_mode.as_str().to_string());
                                persist_save(save_writes, &save_data);
                            }
                            if reset_car {
                                sess.reset_player();
                            }
                            if action_f {
                                let pv = sess.player().v_coord;
                                let tlen = sess.runway.track_length.max(100.0);
                                let in_zone = pv < 120.0 || pv > tlen - 180.0;
                                if sess.phase == RacePhase::Racing
                                    && in_zone
                                    && sess.player().state.speed_mps < 24.0
                                {
                                    sess.open_pit_menu();
                                    mixer.trigger(SfxEvent::UiConfirm);
                                } else {
                                    sess.pit_requested = !sess.pit_requested;
                                }
                            }
                            let kb_look_back = keys[SCANCODE_V] || keys[SCANCODE_BACKSPACE];
                            let gc_look_back = has_pad
                                && pad_frame.mapped.down(Button::Select)
                                && !pad_frame.mapped.down(Button::Start);
                            sess.camera.look_back = kb_look_back || gc_look_back;
                            let kb_thr_btn = keys[keybinds.codes[0]] || keys[SCANCODE_UP];
                            let kb_brk_btn = keys[keybinds.codes[1]] || keys[SCANCODE_DOWN];
                            let kb_str: f32 = (if keys[keybinds.codes[3]] || keys[SCANCODE_RIGHT] { 1.0 } else { 0.0 })
                                - (if keys[keybinds.codes[2]] || keys[SCANCODE_LEFT] { 1.0 } else { 0.0 });
                            let (gc_thr_analog, gc_brk_analog, gc_thr_btn, gc_brk_btn, gc_stick_x, gc_dpad_str, gc_hb) = if has_pad {
                                let m = &pad_frame.mapped;
                                let thr_a = m.triggers[1].clamp(0.0, 1.0).powf(1.20);
                                let brk_a = m.triggers[0].clamp(0.0, 1.0).powf(1.25);
                                let thr_b = m.down(Button::A) || m.down(Button::R2);
                                let brk_b = m.down(Button::X) || m.down(Button::L2);
                                let dpad_str: f32 = (if m.down(Button::Right) { 1.0 } else { 0.0 })
                                    - (if m.down(Button::Left) { 1.0 } else { 0.0 });
                                let raw_sx = m.sticks[0].0;
                                let stick_x = if raw_sx.abs() > 0.08 {
                                    (raw_sx.abs() - 0.08) / 0.92 * raw_sx.signum()
                                } else {
                                    0.0
                                };
                                (thr_a, brk_a, thr_b, brk_b, stick_x, dpad_str, m.down(Button::B))
                            } else {
                                (0.0, 0.0, false, false, 0.0, 0.0, false)
                            };
                            if kb_thr_btn || gc_thr_btn {
                                digital_thr_ramp = (digital_thr_ramp + dt * 5.8).min(1.0);
                            } else {
                                digital_thr_ramp = (digital_thr_ramp - dt * 12.0).max(0.0);
                            }
                            if kb_brk_btn || gc_brk_btn {
                                digital_brk_ramp = (digital_brk_ramp + dt * 5.2).min(1.0);
                            } else {
                                digital_brk_ramp = (digital_brk_ramp - dt * 11.5).max(0.0);
                            }
                            // Progressive D-pad/keyboard steering ramp matching PS2 DualShock 2 D-pad feel:
                            // short taps apply gentle lane corrections instead of instant 100% steering lock,
                            // while analog sticks pass directly through the physics progressive curve.
                            let dig_str_cmd = if kb_str != 0.0 { kb_str } else { gc_dpad_str };
                            if dig_str_cmd != 0.0 {
                                let rate = if digital_str_ramp * dig_str_cmd < 0.0 { 10.5 } else { 4.4 };
                                digital_str_ramp = (digital_str_ramp + dig_str_cmd * dt * rate).clamp(-1.0, 1.0);
                            } else if digital_str_ramp.abs() > 1e-4 {
                                let back = dt * 9.5;
                                if digital_str_ramp.abs() <= back {
                                    digital_str_ramp = 0.0;
                                } else {
                                    digital_str_ramp -= digital_str_ramp.signum() * back;
                                }
                            }
                            // Progressive curve so quick taps modulate trail-braking instead of instant 100% slam.
                            let dig_thr = digital_thr_ramp * (0.45 + 0.55 * digital_thr_ramp);
                            let dig_brk = digital_brk_ramp * (0.40 + 0.60 * digital_brk_ramp);
                            let gc_nos = has_pad && auto_tx && pad_frame.mapped.down(Button::L1);
                            let final_steer = if gc_stick_x != 0.0 && kb_str == 0.0 {
                                gc_stick_x
                            } else {
                                digital_str_ramp
                            };
                            let mut input = DriveInput {
                                throttle: dig_thr.max(gc_thr_analog),
                                brake: dig_brk.max(gc_brk_analog),
                                steer: final_steer,
                                handbrake: keys[keybinds.codes[4]] || gc_hb,
                                shift_up: shift_up || raw_key_pressed == Some(keybinds.codes[5]),
                                shift_down: shift_down || raw_key_pressed == Some(keybinds.codes[6]),
                                nos: keys[keybinds.codes[7]] || gc_nos,
                            };
                            let mut substeps = 1u8;
                            if let Some((ref mut pace, ref mut overtake)) = sess.bspec_order {
                                if nav_right { *pace = (*pace + 1).min(5); }
                                if nav_left { *pace = (*pace).saturating_sub(1).max(1); }
                                if confirm { *overtake = !*overtake; }
                                if let Some(ref mut acr) = active_career_race {
                                    if tab_key || shift_up {
                                        acr.sim_speed = match acr.sim_speed {
                                            1 => 2,
                                            2 => 3,
                                            _ => 1,
                                        };
                                    }
                                    substeps = acr.sim_speed.clamp(1, 3);
                                }
                                input = DriveInput::default();
                            }
                            let mut ev = sess.update(dt, input);
                            for _ in 1..substeps {
                                if sess.phase == RacePhase::Finished { break; }
                                let e2 = sess.update(dt, DriveInput::default());
                                ev.player_lap_completed |= e2.player_lap_completed;
                                ev.player_finished |= e2.player_finished;
                                if e2.last_completed_lap.is_some() {
                                    ev.last_completed_lap = e2.last_completed_lap;
                                }
                            }
                            if let Some(ref mut acr) = active_career_race {
                                if !acr.settled {
                                    let lic_done = matches!(acr.kind, CareerRaceKind::License { .. }) && ev.last_completed_lap.is_some();
                                    if ev.player_finished || lic_done {
                                        acr.settled = true;
                                        let rank = sess.player().rank;
                                        let dist_km = (sess.runway.track_length * sess.player().lap.max(1) as f32) * 0.001;
                                        let msg = match &acr.kind {
                                            CareerRaceKind::Event { event, bspec } => {
                                                let ap = sess.compute_aspec_points();
                                                let pay = career.record_event_finish(
                                                    event, rank, dist_km, ap, *bspec, &catalog.cars, specdb,
                                                );
                                                let mut s = format!("P{rank}  +{} CR", format_credits(pay.prize_cr + pay.bonus_cr));
                                                if pay.aspec_gained > 0 { s.push_str(&format!("  +{} A-SPEC", pay.aspec_gained)); }
                                                if pay.bspec_gained > 0.0 { s.push_str(&format!("  +{:.0} B-SPEC", pay.bspec_gained)); }
                                                if let Some(ref pc) = pay.prize_car_id {
                                                    s.push_str(&format!("  PRIZE: {}", car_display_name(specdb, pc, zh, true)));
                                                    acr.prize_reveal = Some((pc.clone(), event.display_name(zh)));
                                                }
                                                s
                                            }
                                            CareerRaceKind::License { test } => {
                                                if let Some(reason) = sess.license_failed {
                                                    format!("{}  FAIL ({reason})", test.code.to_uppercase())
                                                } else {
                                                    let lt = ev.last_completed_lap.unwrap_or(sess.player().finish_time);
                                                    let medal = sess.license_cfg.as_ref().map_or(0, |cfg| cfg.medal(lt));
                                                    let pay = career.record_license_finish_full(
                                                        test, medal, &catalog.cars, specdb,
                                                    );
                                                    let ml = match medal { 1 => "GOLD", 2 => "SILVER", 3 => "BRONZE", _ => "TRY AGAIN" };
                                                    sess.phase = RacePhase::Finished;
                                                    let mut s = format!("{}  {}  ({:.2}s)  +{} CR", test.code.to_uppercase(), ml, lt, format_credits(pay.bonus_cr));
                                                    if let Some(ref pc) = pay.prize_car_id {
                                                        let tlbl = opengt4_formats::specdb::LicenseTestRecord::tier_label(test.tier);
                                                        let badge_txt = match pay.tier_cleared.map(|x| x.1) {
                                                            Some(1) => format!("{tlbl} LICENSE ALL GOLD"),
                                                            Some(2) => format!("{tlbl} LICENSE ALL SILVER"),
                                                            _ => format!("{tlbl} LICENSE PASSED"),
                                                        };
                                                        s.push_str(&format!("  PRIZE: {}", car_display_name(specdb, pc, zh, true)));
                                                        acr.prize_reveal = Some((pc.clone(), badge_txt));
                                                    }
                                                    s
                                                }
                                            }
                                            CareerRaceKind::Mission { mission } => {
                                                let cleared = rank == 1;
                                                let cr = career.record_mission_finish(&mission.code, cleared);
                                                if cleared {
                                                    format!("M{:02} CLEARED!  +{} CR  +50 A-SPEC", mission.number, format_credits(cr))
                                                } else {
                                                    format!("M{:02} P{rank} — FINISH P1 TO CLEAR", mission.number)
                                                }
                                            }
                                            CareerRaceKind::TrackDay => {
                                                if zh { "赛道日练习完成" } else { "TRACK DAY COMPLETE" }.to_string()
                                            }
                                        };
                                        save_data.career = Some(career.clone());
                                        persist_save(save_writes, &save_data);
                                        acr.payout_banner = Some(msg.clone());
                                        if let Some(ref mut c) = gt_ctrl {
                                            c.set_toast(msg, false);
                                        }
                                    }
                                }
                            }
                            if let Some(tick) = ev.countdown_tick {
                                mixer.trigger(if tick == 0 {
                                    SfxEvent::CountdownGo
                                } else {
                                    SfxEvent::CountdownLow
                                });
                            }
                            if let Some(lt) = ev.last_completed_lap {
                                let cid = sess.course_id.clone();
                                let car_id = sess.player().car_id.clone();
                                if save_data.record_best_lap(&cid, lt, &car_id) {
                                    persist_save(save_writes, &save_data);
                                }
                            }
                            if ev.player_lap_completed || ev.player_finished {
                                mixer.trigger(SfxEvent::LapChime);
                            }
                            if ev.player_finished {
                                auto_save_latest_replay(save_writes, &sess.replay);
                            }
                            if ev.new_best_ghost {
                                if let Some(g) = &sess.best_ghost {
                                    save_ghost_for_course(save_writes, g);
                                }
                            }
                            if ev.player_penalty {
                                mixer.trigger(SfxEvent::Penalty);
                            }
                            if ev.player_pit_stop {
                                mixer.trigger(SfxEvent::PitStop);
                            }
                            if ev.player_shifted {
                                mixer.trigger(SfxEvent::Shift);
                                if has_pad {
                                    input_host.rumble(0.18, 0.25, 45);
                                    last_rumble_t = now;
                                }
                            }
                            if ev.player_impact > 0.14 {
                                mixer.trigger(SfxEvent::Impact(ev.player_impact));
                                if has_pad {
                                    let s = ev.player_impact.clamp(0.25, 1.0);
                                    input_host.rumble(s, s * 0.85, 140);
                                    last_rumble_t = now;
                                }
                            }
                            let pr = sess.player();
                            if has_pad && now - last_rumble_t > 0.06 {
                                let spd = (pr.state.speed_mps / 35.0).clamp(0.0, 1.0);
                                match pr.state.surface {
                                    SurfaceKind::OffTrack if pr.state.speed_mps > 3.0 => {
                                        input_host.rumble(0.32 * spd, 0.42 * spd, 80);
                                        last_rumble_t = now;
                                    }
                                    SurfaceKind::Curb if pr.state.speed_mps > 5.0 => {
                                        input_host.rumble(0.18 * spd, 0.36 * spd, 60);
                                        last_rumble_t = now;
                                    }
                                    _ if pr.state.rpm >= pr.specs.redline_rpm * 0.98
                                        && pr.state.throttle_applied > 0.4 =>
                                    {
                                        input_host.rumble(0.08, 0.18, 45);
                                        last_rumble_t = now;
                                    }
                                    _ => {}
                                }
                            }
                            let surf_code = match pr.state.surface {
                                SurfaceKind::Asphalt => {
                                    if renderer.env.sky_mode == 3 { 3 } else { 0 }
                                }
                                SurfaceKind::Curb => 1,
                                SurfaceKind::OffTrack => 2,
                                SurfaceKind::Wet => 3,
                                SurfaceKind::Dirt | SurfaceKind::Snow => 4,
                            };
                            // Compute stereo passing-car Doppler whoosh from closest fast-moving rival.
                            let p_pos = pr.state.pos;
                            let p_vel = pr.state.vel;
                            let p_right = pr.state.right();
                            let mut passing_whoosh = 0.0f32;
                            let mut passing_pan = 0.0f32;
                            for (ri_idx, rival) in sess.racers.iter().enumerate() {
                                if ri_idx == sess.player_idx {
                                    continue;
                                }
                                let dx = rival.state.pos[0] - p_pos[0];
                                let dy = rival.state.pos[1] - p_pos[1];
                                let dz = rival.state.pos[2] - p_pos[2];
                                let dist = (dx * dx + dy * dy + dz * dz).sqrt();
                                if dist < 18.0 && dist > 0.5 {
                                    let rvx = rival.state.vel[0] - p_vel[0];
                                    let rvz = rival.state.vel[2] - p_vel[2];
                                    let rel_spd = (rvx * rvx + rvz * rvz).sqrt();
                                    let prox = (1.0 - dist / 18.0).powi(2);
                                    let w = (prox * (rel_spd / 22.0).clamp(0.0, 1.0)).clamp(0.0, 1.0);
                                    if w > passing_whoosh {
                                        passing_whoosh = w;
                                        let lat = (dx * p_right[0] + dz * p_right[2]) / dist.max(1.0);
                                        passing_pan = lat.clamp(-1.0, 1.0);
                                    }
                                }
                            }
                            // Probe left & right front tires for stereo wheel-specific curb panning.
                            let ht = pr.specs.half_track.clamp(0.65, 1.05);
                            let left_curb = sess
                                .runway
                                .sample_ground(p_pos[0] - p_right[0] * ht, p_pos[2] - p_right[2] * ht, p_pos[1] + 0.6)
                                .is_some_and(|h| h.surface == SurfaceKind::Curb);
                            let right_curb = sess
                                .runway
                                .sample_ground(p_pos[0] + p_right[0] * ht, p_pos[2] + p_right[2] * ht, p_pos[1] + 0.6)
                                .is_some_and(|h| h.surface == SurfaceKind::Curb);
                            let curb_pan = match (left_curb, right_curb) {
                                (true, false) => -1.0,
                                (false, true) => 1.0,
                                _ => 0.0,
                            };
                            let eff_surf_code = if (left_curb || right_curb) && surf_code == 0 {
                                1
                            } else {
                                surf_code
                            };
                            eng_audio = EngineAudioState {
                                active: true,
                                rpm: pr.state.rpm,
                                redline: pr.specs.redline_rpm,
                                throttle: pr.state.throttle_applied,
                                speed_mps: pr.state.speed_mps,
                                tire_slip: pr.state.tire_slip,
                                off_track: pr.state.surface == SurfaceKind::OffTrack,
                                cylinders: pr.specs.cylinders,
                                surface: eff_surf_code,
                                is_turbo: player_is_turbo || pr.specs.is_forced_induction,
                                is_raining: renderer.env.sky_mode == 3,
                                in_tunnel: sess.player_tunnel > 0.30,
                                tunnel_wet: sess.player_tunnel,
                                doppler: 1.0,
                                passing_whoosh,
                                passing_pan,
                                gear: pr.state.gear,
                                braking: pr.state.braking,
                                afterfire: pr.state.afterfire_timer > 0.10,
                                boost_bar: pr.state.boost_bar,
                                is_supercharged: pr.specs.is_supercharged,
                                is_straight_cut: pr.specs.is_straight_cut,
                                layout_kind: pr.specs.engine_layout,
                                curb_pan,
                                slipstream: pr.state.slipstream_factor,
                            };
                        }
                    }
                }
            }
            Screen::Replay(rep) => {
                if confirm {
                    rep.player.paused = !rep.player.paused;
                }
                if rep.player.paused {
                    if nav_right {
                        rep.player.seek_by(3.0);
                    } else if nav_left {
                        rep.player.seek_by(-3.0);
                    }
                } else if nav_right {
                    rep.player.speed_idx = (rep.player.speed_idx + 1).min(REPLAY_SPEEDS.len() - 1);
                } else if nav_left {
                    rep.player.speed_idx = rep.player.speed_idx.saturating_sub(1);
                }
                if page_down {
                    rep.player.seek_by(5.0);
                } else if page_up {
                    rep.player.seek_by(-5.0);
                }
                if shift_up {
                    rep.player.jump_lap(1);
                } else if shift_down {
                    rep.player.jump_lap(-1);
                }
                let nc = rep.handles.len().max(1);
                if nav_up {
                    rep.player.target_car = (rep.player.target_car + nc - 1) % nc;
                } else if nav_down {
                    rep.player.target_car = (rep.player.target_car + 1) % nc;
                }
                if cam_cycle {
                    rep.player.cam_mode = rep.player.cam_mode.next();
                }
                if toggle_hud {
                    rep.player.hide_hud = !rep.player.hide_hud;
                }
                if action_f {
                    if let Some(dir) = save_writes.and_then(Path::parent) {
                        let rdir = dir.join("replays");
                        let _ = std::fs::create_dir_all(&rdir);
                        let safe: String = rep
                            .player
                            .recording
                            .course_id
                            .chars()
                            .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' })
                            .collect();
                        let rp = rdir.join(format!("{safe}.og4r"));
                        if std::fs::write(&rp, rep.player.recording.to_bytes()).is_ok() {
                            rep.status = Some(if zh { "回放已保存" } else { "REPLAY SAVED" }.to_string());
                        }
                    }
                }
                if back_pause {
                    transition_to_showroom = true;
                }
                rep.player.step(dt);
                if let Some(fr) = rep.player.recording.sample_at(rep.player.cursor_t) {
                    let tc = rep.player.target_car.min(fr.cars.len().saturating_sub(1));
                    if audio_ok && tc != rep.loaded_audio_car {
                        if let Some((cid, _, _, is_t)) = rep.car_audio.get(tc) {
                            let (eset, _) = load_car_engine_sound_ex(source, specdb, cid, 0, *is_t);
                            mixer.set_engine_sound(eset);
                            rep.loaded_audio_car = tc;
                        }
                    }
                    let c = fr.cars[tc];
                    let raw_tun = if c.tunnel_factor > 0.01 {
                        c.tunnel_factor
                    } else if !rep.tunnel_factors.is_empty() {
                        rep.runway
                            .project_onto_ribbon(c.pos[0], c.pos[2])
                            .and_then(|(ri, _, _, _)| rep.tunnel_factors.get(ri).copied())
                            .unwrap_or(0.0)
                    } else {
                        0.0
                    };
                    let prev_tun = rep.smooth_tunnel;
                    rep.smooth_tunnel += (raw_tun - rep.smooth_tunnel) * (dt * 6.0).min(1.0);
                    if prev_tun > 0.45 && rep.smooth_tunnel < prev_tun - 0.015 && c.speed_mps > 12.0 {
                        rep.exposure_boost = (rep.exposure_boost + (prev_tun - rep.smooth_tunnel) * 5.0).min(0.85);
                    } else {
                        rep.exposure_boost = (rep.exposure_boost - dt * 0.85).max(0.0);
                    }
                    // Step and synthesize live tire smoke/spray/dust/snow plumes for replayed cars.
                    if !rep.player.paused {
                        let sim_dt = dt * rep.player.speed().clamp(0.25, 2.0);
                        for p in &mut rep.particles {
                            p.age += sim_dt;
                            p.pos[0] += p.vel[0] * sim_dt;
                            p.pos[1] += p.vel[1] * sim_dt;
                            p.pos[2] += p.vel[2] * sim_dt;
                            p.size = (p.size + p.grow * sim_dt).max(0.03);
                            let t = (p.age / p.life.max(0.01)).clamp(0.0, 1.0);
                            p.color[3] = p.peak_alpha * (t / 0.12).min(1.0) * (1.0 - t) * (1.0 - t);
                        }
                        rep.particles.retain(|p| p.age < p.life);
                        for rc in &fr.cars {
                            let wet = rc.surface == 2 && rc.speed_mps > 7.5;
                            let dust = (rc.surface == 3 || rc.surface == 5) && rc.speed_mps > 4.5;
                            let snow = rc.surface == 4 && rc.speed_mps > 4.5;
                            let smoke = rc.surface == 0 && rc.tire_slip > 0.22 && rc.speed_mps > 4.0;
                            if !(wet || dust || snow || smoke) || rep.particles.len() >= 120 {
                                continue;
                            }
                            let mut x = rep.particle_rng;
                            x ^= x << 13;
                            x ^= x >> 17;
                            x ^= x << 5;
                            rep.particle_rng = x;
                            let rnd = (x as f32) / (u32::MAX as f32);
                            if rnd > 0.65 {
                                continue;
                            }
                            let fwd = [rc.yaw.sin(), 0.0, rc.yaw.cos()];
                            let right = [-rc.yaw.cos(), 0.0, rc.yaw.sin()];
                            let side = if (x & 1) == 0 { -0.75 } else { 0.75 };
                            let (rgb, pa, sz, gr) = if dust {
                                ([0.70, 0.57, 0.39], 0.36, 0.44, 1.8)
                            } else if snow {
                                ([0.94, 0.97, 1.0], 0.34, 0.42, 1.7)
                            } else if wet {
                                ([0.84, 0.91, 0.98], 0.36, 0.50, 2.4)
                            } else {
                                ([0.93, 0.95, 0.98], 0.34, 0.42, 1.9)
                            };
                            rep.particles.push(SimParticle {
                                pos: [
                                    rc.pos[0] - fwd[0] * 1.4 + right[0] * side,
                                    rc.pos[1] + 0.18,
                                    rc.pos[2] - fwd[2] * 1.4 + right[2] * side,
                                ],
                                vel: [fwd[0] * rc.speed_mps * 0.4, 0.95, fwd[2] * rc.speed_mps * 0.4],
                                size: sz,
                                grow: gr,
                                age: 0.0,
                                life: 0.72,
                                peak_alpha: pa,
                                color: [rgb[0], rgb[1], rgb[2], 0.0],
                                gravity: 0.0,
                                floor_y: rc.pos[1],
                                additive: false,
                            });
                        }
                    }
                    let (eye, tgt, fov) = rep.player.smooth_camera(dt, &rep.runway, &c);
                    rep.cam_pose = (eye, tgt, fov);
                    let vel = [c.yaw.sin() * c.speed_mps, 0.0, c.yaw.cos() * c.speed_mps];
                    let dop = if rep.player.cam_mode == ReplayCamMode::Tv {
                        compute_doppler(eye, c.pos, vel)
                    } else {
                        1.0
                    };
                    let (_, redline, cylinders, is_turbo) = rep
                        .car_audio
                        .get(tc)
                        .map_or(("", 7800.0, 6u8, false), |(id, r, cy, tb)| (id.as_str(), *r, *cy, *tb));
                    eng_audio = EngineAudioState {
                        active: !rep.player.paused,
                        rpm: c.rpm,
                        redline,
                        throttle: c.throttle,
                        speed_mps: c.speed_mps,
                        tire_slip: c.tire_slip,
                        surface: c.surface,
                        doppler: dop * rep.player.speed().clamp(0.5, 1.5),
                        gear: c.gear,
                        braking: c.braking,
                        afterfire: c.afterfire > 0.5,
                        cylinders,
                        is_turbo,
                        in_tunnel: rep.smooth_tunnel > 0.35,
                        tunnel_wet: rep.smooth_tunnel,
                        ..Default::default()
                    };
                }
            }
        }

        if reload_showroom_car {
            match load_car_any(source, pack_v2, catalog, specdb, &catalog.cars[car_idx], paint_idx, cfg.prefer_lod) {
                Ok(next) => {
                    if let Some(h) = sr_handle.take() {
                        renderer.remove_car(h);
                    }
                    paint_idx = next.paint_index();
                    sr_specs = resolve_car_specs(specdb, next.name(), next.bounds(), next.wheels());
                    sr_handle = Some(next.upload(&mut renderer, pack_v2));
                    sr_car = next;
                }
                Err(e) => {
                    status_msg = Some(format!("LOAD FAILED: {e}"));
                }
            }
        }

        if transition_to_title {
            screen_fade.trigger();
            screen = Screen::Title(TitleState {
                selected: 0,
                options_open: false,
                options_sel: 0,
            });
        } else if let Some(req) = pending_gt_launch.take() {
            if let Some(ci) = catalog.cars.iter().position(|c| c == &req.car_id) {
                if let Some(h) = sr_handle.take() {
                    renderer.remove_car(h);
                }
                match build_race_session(
                    source,
                    pack_v2,
                    catalog,
                    specdb,
                    &mut renderer,
                    ci,
                    req.paint_idx,
                    &req.course_id,
                    req.mode,
                    req.difficulty,
                    req.laps,
                    auto_tx,
                    abs_enabled,
                    tcs_enabled,
                    zh,
                    false,
                    cfg.prefer_lod,
                ) {
                    Ok((mut sess, handles)) => {
                        let pi = sess.player_idx;
                        if !matches!(req.kind, CareerRaceKind::License { .. }) {
                            sess.racers[pi].specs = sess.racers[pi].specs.with_tuning(&req.tuning);
                        }
                        sess.bspec_order = req.bspec.then_some((3, false));
                        if let CareerRaceKind::License { ref test } = req.kind {
                            configure_license(source, &mut sess, test);
                        }
                        sess.camera.mode = camera_mode;
                        sess.reapply_start_camera();
                        if audio_ok {
                            let (eset, turbo) = load_car_engine_sound_ex(
                                source,
                                specdb,
                                &sess.player().car_id,
                                req.tuning.muffler_stage,
                                req.tuning.is_turbo,
                            );
                            mixer.set_engine_sound(eset);
                            player_is_turbo = turbo;
                        }
                        active_career_race = Some(ActiveCareerRace {
                            kind: req.kind,
                            settled: false,
                            sim_speed: 1,
                            payout_banner: None,
                            prize_reveal: None,
                        });
                        return_to_gtmode = true;
                        screen = Screen::Race(Box::new(sess), handles);
                    }
                    Err(e) => {
                        if let Some(ref mut c) = gt_ctrl {
                            c.set_toast(format!("LAUNCH FAILED: {e}"), true);
                        }
                        sr_handle = Some(sr_car.upload(&mut renderer, pack_v2));
                    }
                }
            }
        } else if transition_to_gtmode {
            if let Some(c) = career.active() {
                if let Some(ci) = catalog.cars.iter().position(|id| id == &c.car_id) {
                    if ci != car_idx || paint_idx != c.paint_idx as usize {
                        car_idx = ci;
                        paint_idx = c.paint_idx as usize;
                        if let Ok(next) = load_car_any(source, pack_v2, catalog, specdb, &catalog.cars[car_idx], paint_idx, cfg.prefer_lod) {
                            if let Some(h) = sr_handle.take() {
                                renderer.remove_car(h);
                            }
                            sr_specs = resolve_car_specs(specdb, next.name(), next.bounds(), next.wheels());
                            sr_handle = Some(next.upload(&mut renderer, pack_v2));
                            sr_car = next;
                        }
                    }
                }
            }
            if sr_handle.is_none() {
                sr_handle = Some(sr_car.upload(&mut renderer, pack_v2));
            }
            gt_ctrl = Some(GtModeController::new(&catalog.cars, specdb, &career));
            let (dw_now, dh_now) = win.drawable_size();
            let vw = logical_view_width(dw_now.max(1), dh_now.max(1));
            let start_id = if career.garage.is_empty() { "UsedCarUSA" } else { "Home" };
            if !map_state.focus_by_id(&world_map, start_id, true, vw) {
                map_state.focus_node(&world_map, 0, true, vw);
            }
            screen_fade.trigger();
            screen = Screen::GtMode;
        } else if transition_to_race {
            if let Some(h) = sr_handle.take() {
                renderer.remove_car(h);
            }
            let cid = catalog.courses[course_idx].clone();
            match build_race_session(
                source,
                pack_v2,
                catalog,
                specdb,
                &mut renderer,
                car_idx,
                paint_idx,
                &cid,
                mode,
                difficulty,
                laps,
                auto_tx,
                abs_enabled,
                tcs_enabled,
                zh,
                false,
                cfg.prefer_lod,
            ) {
                Ok((mut sess, handles)) => {
                    sess.set_initial_best_lap(
                        save_data.best_laps.get(&cid).map(|r| r.seconds),
                    );
                    if sess.mode == RaceMode::TimeTrial {
                        sess.best_ghost = load_ghost_for_course(save_writes, &cid);
                    }
                    sess.camera.mode = camera_mode;
                    sess.reapply_start_camera();
                    let car_lbl = car_display_name(specdb, &catalog.cars[car_idx], zh, true);
                    win.set_title(&format!("opengt4 — {} @ {}", car_lbl, sess.course_name));
                    if audio_ok {
                        let (eset, turbo) =
                            load_car_engine_sound(source, specdb, &sess.player().car_id, 0);
                        mixer.set_engine_sound(eset);
                        player_is_turbo = turbo;
                    }
                    screen = Screen::Race(Box::new(sess), handles);
                }
                Err(e) => {
                    status_msg = Some(format!("COURSE FAILED: {e}"));
                    sr_handle = Some(sr_car.upload(&mut renderer, pack_v2));
                }
            }
        } else if let Some(rp_path) = pending_replay_file.take() {
            if let Ok(raw) = std::fs::read(&rp_path) {
                if let Some(rec) = ReplayRecording::from_bytes(&raw) {
                    if let Some(h) = sr_handle.take() {
                        renderer.remove_car(h);
                    }
                    renderer.clear_course();
                    renderer.clear_cars();
                    let cid = if catalog.courses.iter().any(|c| c == &rec.course_id) {
                        rec.course_id.clone()
                    } else {
                        catalog.courses.first().cloned().unwrap_or_else(|| rec.course_id.clone())
                    };
                    match load_and_upload_course(source, pack_v2, catalog, &mut renderer, &cid) {
                        Ok((rw, rep4, _, _, _, _, _)) => {
                            let tunnel_factors = renderer.compute_tunnel_factors(&rw.ribbon);
                            let mut handles = Vec::new();
                            let mut car_names = Vec::new();
                            let mut car_audio = Vec::new();
                            let mut open_flags = Vec::new();
                            for raw_car in &rec.car_ids {
                                let play_car = if catalog.cars.iter().any(|c| c == raw_car) {
                                    raw_car.clone()
                                } else {
                                    catalog.cars.first().cloned().unwrap_or_else(|| raw_car.clone())
                                };
                                if let Ok(loaded) = load_car_any(source, pack_v2, catalog, specdb, &play_car, 0, cfg.prefer_lod) {
                                    let sp = resolve_car_specs(specdb, loaded.name(), loaded.bounds(), loaded.wheels());
                                    let is_t = specdb.and_then(|d| d.car(&play_car)).is_some_and(|r| r.aspiration.eq_ignore_ascii_case("turbo"));
                                    handles.push(loaded.upload(&mut renderer, pack_v2));
                                    car_names.push(car_display_name(specdb, &play_car, zh, true).to_string());
                                    car_audio.push((play_car.clone(), sp.redline_rpm, sp.cylinders, is_t));
                                    open_flags.push(is_open_top_car(&play_car, Some(&catalog.open_top_cars)));
                                }
                            }
                            if !handles.is_empty() {
                                if audio_ok {
                                    if let Some((c0, _, _, t0)) = car_audio.first() {
                                        let (eset, _) = load_car_engine_sound_ex(source, specdb, c0, 0, *t0);
                                        mixer.set_engine_sound(eset);
                                    }
                                }
                                let cname = course_display_name(specdb, &cid, zh);
                                return_to_gtmode = true;
                                screen = Screen::Replay(Box::new(ReplayState {
                                    player: ReplayPlayer::new(rec, 0).with_rep4(rep4),
                                    handles,
                                    runway: rw,
                                    course_name: cname,
                                    car_names,
                                    car_audio,
                                    loaded_audio_car: 0,
                                    open_flags,
                                    tunnel_factors,
                                    smooth_tunnel: 0.0,
                                    exposure_boost: 0.0,
                                    particles: Vec::new(),
                                    particle_rng: 0x9e37_79b9,
                                    cam_pose: ([0.0, 2.0, -5.0], [0.0, 0.8, 0.0], 45.0),
                                    status: None,
                                }));
                            } else {
                                sr_handle = Some(sr_car.upload(&mut renderer, pack_v2));
                            }
                        }
                        Err(e) => {
                            if let Some(ref mut c) = gt_ctrl {
                                c.set_toast(format!("REPLAY LOAD FAILED: {e}"), true);
                            }
                            sr_handle = Some(sr_car.upload(&mut renderer, pack_v2));
                        }
                    }
                }
            }
        } else if transition_to_replay {
            let prev = std::mem::replace(&mut screen, Screen::Showroom);
            if let Screen::Race(sess, handles) = prev {
                auto_save_latest_replay(save_writes, &sess.replay);
                let open_flags: Vec<bool> = sess
                    .racers
                    .iter()
                    .map(|r| is_open_top_car(&r.car_id, Some(&catalog.open_top_cars)))
                    .collect();
                let car_names: Vec<String> = sess.racers.iter().map(|r| r.display_name.clone()).collect();
                let car_audio: Vec<(String, f32, u8, bool)> = sess
                    .racers
                    .iter()
                    .map(|r| {
                        let is_t = specdb
                            .and_then(|d| d.car(&r.car_id))
                            .is_some_and(|rec| rec.aspiration.eq_ignore_ascii_case("turbo"));
                        (r.car_id.clone(), r.specs.redline_rpm, r.specs.cylinders, is_t)
                    })
                    .collect();
                let pi = sess.player_idx;
                let cname = sess.course_name;
                let rw = sess.runway;
                let rec = sess.replay;
                let rep4 = sess.rep4;
                let tunnel_factors = renderer.compute_tunnel_factors(&rw.ribbon);
                screen = Screen::Replay(Box::new(ReplayState {
                    player: ReplayPlayer::new(rec, pi).with_rep4(rep4),
                    handles,
                    runway: rw,
                    course_name: cname,
                    car_names,
                    car_audio,
                    loaded_audio_car: pi,
                    open_flags,
                    tunnel_factors,
                    smooth_tunnel: 0.0,
                    exposure_boost: 0.0,
                    particles: Vec::new(),
                    particle_rng: 0x9e37_79b9,
                    cam_pose: ([0.0, 2.0, -5.0], [0.0, 0.8, 0.0], 45.0),
                    status: None,
                }));
            }
        } else if transition_to_showroom {
            let pending_prize = active_career_race.as_mut().and_then(|a| a.prize_reveal.take());
            renderer.clear_course();
            renderer.clear_cars();
            active_career_race = None;
            mixer.set_engine_sound(None);
            player_is_turbo = false;
            win.set_title("opengt4");
            if let Some((prize_cid, ev_name)) = pending_prize {
                return_to_gtmode = false;
                if let Some(ci) = catalog.cars.iter().position(|id| id == &prize_cid) {
                    car_idx = ci;
                    paint_idx = 0;
                    if let Ok(next) = load_car_any(source, pack_v2, catalog, specdb, &catalog.cars[car_idx], 0, cfg.prefer_lod) {
                        sr_specs = resolve_car_specs(specdb, next.name(), next.bounds(), next.wheels());
                        sr_car = next;
                    }
                }
                sr_handle = Some(sr_car.upload(&mut renderer, pack_v2));
                sr_angle = std::f32::consts::PI - 0.55;
                mixer.trigger(SfxEvent::LapChime);
                screen = Screen::PrizeReveal(PrizeRevealState {
                    car_id: prize_cid,
                    event_name: ev_name,
                    elapsed: 0.0,
                });
            } else if return_to_gtmode {
                return_to_gtmode = false;
                if let Some(c) = career.active() {
                    if let Some(ci) = catalog.cars.iter().position(|id| id == &c.car_id) {
                        car_idx = ci;
                        paint_idx = c.paint_idx as usize;
                        if let Ok(next) = load_car_any(source, pack_v2, catalog, specdb, &catalog.cars[car_idx], paint_idx, cfg.prefer_lod) {
                            sr_specs = resolve_car_specs(specdb, next.name(), next.bounds(), next.wheels());
                            sr_car = next;
                        }
                    }
                }
                sr_handle = Some(sr_car.upload(&mut renderer, pack_v2));
                screen = Screen::GtMode;
            } else {
                sr_handle = Some(sr_car.upload(&mut renderer, pack_v2));
                screen = Screen::Showroom;
            }
        }

        // Switch BGM playlist on Showroom <-> Race transitions and auto-advance finished tracks.
        if audio_ok && mixer.bgm_enabled && !catalog.bgm_tracks.is_empty() {
            let now_race = matches!(screen, Screen::Race(..));
            let has_distinct =
                !catalog.menu_bgm_tracks.is_empty() && !catalog.race_bgm_tracks.is_empty();
            if now_race != bgm_in_race {
                bgm_in_race = now_race;
                if has_distinct {
                    let pl = catalog.bgm_playlist(now_race);
                    let slot = if now_race { &mut bgm_race_idx } else { &mut bgm_menu_idx };
                    bgm_label = load_bgm_track(source, pl, *slot, &mut mixer);
                }
            } else if mixer.is_bgm_finished() {
                let pl = catalog.bgm_playlist(now_race);
                if !pl.is_empty() {
                    let slot = if now_race { &mut bgm_race_idx } else { &mut bgm_menu_idx };
                    *slot = (*slot + 1) % pl.len();
                    bgm_label = load_bgm_track(source, pl, *slot, &mut mixer);
                }
            }
        }

        // Pump SDL2 software audio queue (keep ~90 ms buffered to avoid handheld underruns).
        if let Some(dev) = audio_dev {
            let target_bytes = (SAMPLE_RATE * 4) * 90 / 1000;
            let queued = win.queued_audio_bytes(dev);
            if queued < target_bytes {
                let need_frames = ((target_bytes - queued) / 4) as usize;
                let samples = mixer.render_frames(need_frames.max(256), eng_audio);
                win.queue_audio(dev, samples);
            }
        }

        // Render frame.
        frame_ms_ring[frame_ms_idx] = (dt * 1000.0).clamp(0.1, 250.0);
        frame_ms_idx = (frame_ms_idx + 1) % frame_ms_ring.len();
        let perf_opt = if show_fps {
            let mut sorted = frame_ms_ring;
            sorted.sort_by(f32::total_cmp);
            let avg_ms = sorted.iter().sum::<f32>() / sorted.len() as f32;
            let p99_ms = sorted[(sorted.len() * 99) / 100];
            Some(PerfOverlay {
                fps: if avg_ms > 0.01 { 1000.0 / avg_ms } else { 0.0 },
                frame_ms: avg_ms,
                p99_ms,
                draw_calls: last_frame_stats.draw_calls,
                triangles: last_frame_stats.triangles,
                culled_draws: last_frame_stats.culled_draws,
                vram_mib: last_frame_stats.vram_bytes as f32 / (1024.0 * 1024.0),
                render_w: last_frame_stats.render_w,
                render_h: last_frame_stats.render_h,
                backend: renderer.backend_label(),
            })
        } else {
            None
        };
        let (dw, dh) = win.drawable_size();
        screen_fade.update(dt);
        let aspect = dw as f32 / dh as f32;
        match &screen {
            Screen::Intro(intro) => {
                if let Some(h) = sr_handle {
                    let (view, proj, eye, cars) = showroom_frame_params(h, sr_car.bounds(), sr_angle, aspect);
                    let vf = intro.video_tex;
                    let el = intro.elapsed;
                    last_frame_stats = renderer.render_race_frame(dw, dh, view, proj, eye, &cars, &[], true, |hud| {
                        draw_intro_screen(hud, dw, dh, vf, &ui_art, el, zh);
                    });
                }
            }
            Screen::Title(ts) => {
                if let Some(h) = sr_handle {
                    let (view, proj, eye, cars) = showroom_frame_params(h, sr_car.bounds(), sr_angle, aspect);
                    let raceable_courses = filtered_course_indices(&catalog.courses, CourseCategory::All).len();
                    let tst = TitleUiState {
                        zh,
                        selected: ts.selected,
                        pulse_t: ui_pulse_t,
                        disc_serial: &disc_serial,
                        car_count: catalog.cars.len(),
                        course_count: raceable_courses.max(1),
                        muted: mixer.muted,
                        auto_tx,
                        options_open: ts.options_open,
                        options_sel: ts.options_sel,
                    };
                    last_frame_stats = renderer.render_race_frame(dw, dh, view, proj, eye, &cars, &[], true, |hud| {
                        draw_title_screen(hud, dw, dh, &ui_art, &tst);
                        screen_fade.draw(hud, dw, dh);
                    });
                }
            }
            Screen::PrizeReveal(pr) => {
                if let Some(h) = sr_handle {
                    let (view, proj, eye, cars) = showroom_frame_params(h, sr_car.bounds(), sr_angle, aspect);
                    let pst = PrizeRevealUiState {
                        zh,
                        car_name: car_display_name(specdb, &pr.car_id, zh, false),
                        event_name: &pr.event_name,
                        specs: sr_specs,
                        pulse_t: ui_pulse_t,
                    };
                    last_frame_stats = renderer.render_race_frame(dw, dh, view, proj, eye, &cars, &[], true, |hud| {
                        draw_prize_reveal_screen(hud, dw, dh, &ui_art, &pst);
                    });
                }
            }
            Screen::Showroom => {
                if let Some(h) = sr_handle {
                    let (view, proj, eye, cars) = showroom_frame_params(h, sr_car.bounds(), sr_angle, aspect);
                    let cid = &catalog.cars[car_idx];
                    let course_id = &catalog.courses[course_idx];
                    let course_label = course_display_name(specdb, course_id, zh);
                    let eng_sum = specdb.and_then(|db| db.format_engine_summary(cid));
                    let filtered_c = filtered_course_indices(&catalog.courses, course_filter);
                    let disp_course_idx = filtered_c.iter().position(|&i| i == course_idx).unwrap_or(0);
                    let disp_course_cnt = filtered_c.len().max(1);
                    let contour_pts = load_course_contour(&mut contour_cache, source, pack_v2, catalog, course_id);
                    let ui_st = ShowroomUiState {
                        zh,
                        selected_row: showroom_row,
                        mode,
                        car_id: cid,
                        car_name: car_display_name(specdb, cid, zh, false),
                        car_short_name: car_display_name(specdb, cid, zh, true),
                        car_index: car_idx,
                        car_count: catalog.cars.len(),
                        paint_index: paint_idx,
                        paint_count: sr_car.paint_count(),
                        paint_name: specdb.and_then(|db| db.paint_name(cid, paint_idx, zh)),
                        paint_rgb: sr_car.paint_preview_rgb(),
                        course_name: &course_label,
                        course_index: disp_course_idx,
                        course_count: disp_course_cnt,
                        course_best_lap: save_data
                            .best_laps
                            .get(course_id)
                            .map(|r| r.seconds),
                        laps,
                        auto_tx,
                        difficulty,
                        abs_enabled,
                        tcs_enabled,
                        specs: sr_specs,
                        engine_summary: eng_sum.as_deref(),
                        disc_serial: &disc_serial,
                        status_msg: status_msg.as_deref(),
                        muted: mixer.muted,
                        gtmode_selected,
                        car_filter_label: car_filter.label(),
                        course_filter_label: course_filter.label(zh),
                        course_contour: (!contour_pts.is_empty()).then_some(contour_pts.as_slice()),
                    };
                    last_frame_stats = renderer.render_race_frame(dw, dh, view, proj, eye, &cars, &[], true, |hud| {
                        draw_showroom_ui_with_art(hud, dw, dh, &ui_st, Some(&ui_art));
                        if let Some(p) = &perf_opt {
                            draw_perf_overlay(hud, dw, dh, p);
                        }
                        screen_fade.draw(hud, dw, dh);
                    });
                }
            }
            Screen::GtMode => {
                if let Some(ctrl) = gt_ctrl.as_mut() {
                    if ctrl.page == GtSubPage::Home {
                        let active_label = career
                            .active()
                            .map(|c| car_display_name(specdb, &c.car_id, zh, true))
                            .unwrap_or("--");
                        let hdr = WorldMapHeader {
                            zh,
                            credits: career.credits,
                            day: career.day,
                            active_car_label: active_label,
                            active_car_rgb: sr_car.paint_preview_rgb(),
                            has_active_car: career.active().is_some(),
                            garage_empty: career.garage.is_empty(),
                            toast: ctrl.toast.as_ref().map(|(m, e, _)| (m.as_str(), *e)),
                        };
                        last_frame_stats = renderer.render_ui_frame(dw, dh, |hud| {
                            draw_authentic_world_map(hud, dw, dh, &world_map, &map_state, &ui_art, &hdr);
                            if let Some(p) = &perf_opt {
                                draw_perf_overlay(hud, dw, dh, p);
                            }
                            screen_fade.draw(hud, dw, dh);
                        });
                    } else if let Some(h) = sr_handle {
                        let (view, proj, eye, cars) = showroom_frame_params(h, sr_car.bounds(), sr_angle, aspect);
                        let hi_course = ctrl.highlighted_course(specdb, &catalog.courses);
                        let contour_pts = hi_course
                            .as_deref()
                            .map(|cid| load_course_contour(&mut contour_cache, source, pack_v2, catalog, cid))
                            .unwrap_or_default();
                        let active_sp = career.active().map(|c| {
                            resolve_car_specs(specdb, &c.car_id, sr_car.bounds(), sr_car.wheels())
                        });
                        let mut label_buf = String::new();
                        let frame = ctrl.build_frame(
                            &career,
                            &keybinds,
                            &catalog.cars,
                            &catalog.courses,
                            specdb,
                            active_sp,
                            (!contour_pts.is_empty()).then_some(contour_pts.as_slice()),
                            zh,
                            &mut label_buf,
                        );
                        let g_empty = career.garage.is_empty();
                        last_frame_stats = renderer.render_race_frame(dw, dh, view, proj, eye, &cars, &[], true, |hud| {
                            draw_gtmode_ui_with_art(hud, dw, dh, &frame, Some(&ui_art), g_empty, ui_pulse_t);
                            screen_fade.draw(hud, dw, dh);
                        });
                    }
                }
            }
            Screen::Race(sess, handles) => {
                let (cars, parts) = collect_race_render_ex(sess, handles, Some(&catalog.open_top_cars));
                let cur_scale = renderer.render_scale;
                renderer.tunnel_factor = sess.player_tunnel;
                renderer.exposure_boost = if renderer.env.sky_mode <= 1 {
                    sess.tunnel_exposure
                } else {
                    sess.tunnel_exposure * 0.25
                };
                let mirror_drawn = prepare_mirror_pose(&mut renderer, sess);
                let view = sess.camera.view_matrix();
                let proj = sess.camera.proj_matrix_with_far(aspect, renderer.draw_dist);
                let sun_screen = if renderer.env.sky_mode <= 1 && renderer.env.sun_intensity > 0.1 {
                    project_sun_screen(view, proj, sess.camera.eye, renderer.env.sun_dir, dw, dh)
                } else {
                    None
                };
                let extras = HudExtras {
                    quality_label: renderer.quality.label(zh),
                    mirror_on: renderer.mirror_enabled,
                    mirror_rect: mirror_drawn.then(|| mirror_rect_px(dw, dh)),
                    sun_screen,
                    hide_hud: false,
                    race_hud: Some(&race_hud_art),
                    pause_options: pause_options_open,
                    pause_opt_sel,
                    show_fps,
                };
                last_frame_stats = renderer.render_race_frame(
                    dw,
                    dh,
                    view,
                    proj,
                    sess.camera.eye,
                    &cars,
                    &parts,
                    false,
                    |hud| {
                        draw_race_hud_ex(
                            hud,
                            dw,
                            dh,
                            sess,
                            pause_sel,
                            mixer.muted,
                            bgm_label.as_deref(),
                            cur_scale,
                            zh,
                            &extras,
                        );
                        if let Some((pace, ot)) = sess.bspec_order {
                            if matches!(sess.phase, RacePhase::Countdown | RacePhase::Racing) {
                                let spd = active_career_race.as_ref().map_or(1, |a| a.sim_speed);
                                draw_bspec_hud(hud, dw, dh, pace, ot, spd, zh);
                            }
                        }
                        if sess.phase == RacePhase::Finished {
                            if let Some(ref banner) = active_career_race.as_ref().and_then(|a| a.payout_banner.clone()) {
                                let s = (dh as f32 / 720.0).clamp(0.62, 1.5);
                                let bw = (dw as f32 - 60.0 * s).min(680.0 * s);
                                let bx = (dw as f32 - bw) * 0.5;
                                let by = dh as f32 * 0.14;
                                hud.rect(bx, by, bw, 40.0 * s, [0.10, 0.36, 0.18, 0.94]);
                                hud.rect_outline(bx, by, bw, 40.0 * s, 1.6, [0.98, 0.82, 0.26, 1.0]);
                                let fit = hud.truncate_text(banner, 1.65 * s, bw - 20.0 * s);
                                hud.text_center(&fit, dw as f32 * 0.5, by + 11.0 * s, 1.65 * s, [1.0, 0.96, 0.72, 1.0]);
                            }
                        }
                        if let Some(p) = &perf_opt {
                            draw_perf_overlay(hud, dw, dh, p);
                        }
                    },
                );
            }
            Screen::Replay(rep) => {
                renderer.mirror_pose = None;
                renderer.tunnel_factor = rep.smooth_tunnel;
                renderer.exposure_boost = rep.exposure_boost;
                let frame = rep.player.recording.sample_at(rep.player.cursor_t);
                if let Some(fr) = frame {
                    let tc = rep.player.target_car.min(fr.cars.len().saturating_sub(1));
                    let (eye, tgt, fov) = rep.cam_pose;
                    let view = GfxMat4::look_at(eye, tgt, [0.0, 1.0, 0.0]);
                    let proj = GfxMat4::perspective(fov.to_radians(), aspect, 0.2, renderer.draw_dist);
                    let hide_tgt = matches!(rep.player.cam_mode, ReplayCamMode::Hood | ReplayCamMode::Bumper);
                    let cars: Vec<CarRender> = fr
                        .cars
                        .iter()
                        .enumerate()
                        .filter_map(|(i, c)| {
                            let &h = rep.handles.get(i)?;
                            Some(CarRender {
                                handle: h,
                                body_matrix: c.body_matrix(),
                                shadow_matrix: c.shadow_matrix(),
                                steer_rad: -c.steer,
                                wheel_spin_rad: c.wheel_spin,
                                braking: c.braking,
                                reversing: c.gear < 0,
                                afterfire: c.afterfire,
                                brake_heat: if c.braking { 0.65 } else { 0.0 },
                                is_hero: i == tc,
                                pace_strobe: 0.0,
                                ghost: false,
                                show_driver: rep.open_flags.get(i).copied().unwrap_or(false),
                                driver_lean: c.lat_g * 0.08,
                                hidden: i == tc && hide_tgt,
                            })
                        })
                        .collect();
                    let parts: Vec<ParticleRender> = rep
                        .particles
                        .iter()
                        .map(|p| ParticleRender {
                            pos: p.pos,
                            size: p.size,
                            color: p.color,
                            flat_quad: None,
                            additive: p.additive,
                        })
                        .collect();
                    let cname = rep.course_name.clone();
                    let car_nm = rep.car_names.get(tc).cloned().unwrap_or_default();
                    let ncars = fr.cars.len();
                    let cam_lbl = if rep.player.cam_mode == ReplayCamMode::Tv && rep.player.rep4.is_some() {
                        format!("{} [REP4]", rep.player.cam_mode.label(zh))
                    } else {
                        rep.player.cam_mode.label(zh).to_string()
                    };
                    let ct = rep.player.cursor_t;
                    let dur = rep.player.recording.duration();
                    let spd = rep.player.speed();
                    let paused = rep.player.paused;
                    let hide = rep.player.hide_hud;
                    let st_msg = rep.status.clone();
                    last_frame_stats = renderer.render_race_frame(
                        dw,
                        dh,
                        view,
                        proj,
                        eye,
                        &cars,
                        &parts,
                        false,
                        |hud| {
                            if !hide {
                                draw_replay_hud(
                                    hud,
                                    dw,
                                    dh,
                                    &cname,
                                    &car_nm,
                                    tc,
                                    ncars,
                                    &cam_lbl,
                                    ct,
                                    dur,
                                    spd,
                                    paused,
                                    st_msg.as_deref(),
                                    zh,
                                    Some(&race_hud_art),
                                );
                            }
                        },
                    );
                }
            }
        }
        win.swap();
        // Explicit settings disable auto scaling. Panfrost measures sustained load in windows.
        if drs_auto && matches!(screen, Screen::Race(_, _)) {
            let frame_ms = (win.now_seconds() - now) as f32 * 1000.0;
            if renderer.uses_panfrost() {
                panfrost_drs.sample(&mut renderer.render_scale, frame_ms);
            } else if frame_ms > 1.0 && frame_ms < 120.0 {
                drs_ema_ms = drs_ema_ms * 0.90 + frame_ms * 0.10;
                if drs_cooldown > 0 {
                    drs_cooldown -= 1;
                } else if drs_ema_ms > 31.5 && renderer.render_scale > 0.605 {
                    renderer.render_scale = (renderer.render_scale - 0.05).max(0.60);
                    drs_cooldown = 45;
                } else if drs_ema_ms < 21.0 && renderer.render_scale < 0.795 {
                    renderer.render_scale = (renderer.render_scale + 0.05).min(0.80);
                    drs_cooldown = 60;
                }
            }
        }
    }

    world_map.destroy(&mut renderer);
    race_hud_art.destroy(&mut renderer);
    ui_art.destroy(&mut renderer);
    input_host.stop_rumble();
    if let Some(dev) = audio_dev {
        win.close_audio_device(dev);
    }
    Ok(())
}

/// Pick a default internal 3D render scale targeting ~448×336 (150k px) offscreen FBO on GLES
/// handheld TBDR GPUs (e.g. 640×480 -> 0.70, 1024×768 -> 0.50, 1280×720 -> 0.50) while keeping
/// desktop and small displays at native 1.0.
fn default_render_scale(is_gles: bool, w: i32, h: i32) -> f32 {
    if !is_gles {
        return 1.0;
    }
    let px = (w.max(1) as f64) * (h.max(1) as f64);
    if px <= 480.0 * 360.0 {
        return 1.0;
    }
    let target_px = 448.0 * 336.0;
    ((target_px / px).sqrt() as f32).clamp(0.50, 0.85)
}

fn open_window_and_gfx(
    title: &str,
    width: i32,
    height: i32,
    hidden: bool,
    backend: BackendPreference,
    vsync: Option<bool>,
) -> Result<(SdlWindow, GfxDevice), String> {
    let mut win_cfg = WindowConfig::new(title, width, height);
    win_cfg.hidden = hidden;
    win_cfg.high_dpi = false;
    win_cfg.vsync = vsync;
    GfxDevice::create_window_and_device(&win_cfg, backend)
}

fn showroom_frame_params(
    handle: CarGpuHandle,
    bounds: Aabb,
    yaw: f32,
    aspect: f32,
) -> (Mat4, Mat4, [f32; 3], [CarRender; 1]) {
    let rad = bounds.radius().max(2.0);
    // Keep car centered on the turntable (origin) and pull back / shift framing on 4:3 displays
    // so neither the left selector card nor the top-right spec card overlaps the vehicle.
    let narrow = ((1.65 - aspect) / 0.35).clamp(0.0, 1.0);
    let lerp = |a: f32, b: f32| a + (b - a) * narrow;
    let car_mat = Mat4::rotation_y(yaw);
    let eye = [
        lerp(-1.20, -1.04),
        lerp(1.48, 1.70),
        rad * lerp(2.22, 3.16) + lerp(0.95, 1.30),
    ];
    let target = [lerp(-0.95, -0.82), lerp(0.62, 0.88), 0.0];
    let view = Mat4::look_at(eye, target, [0.0, 1.0, 0.0]);
    let proj = Mat4::perspective(lerp(40.0, 44.0).to_radians(), aspect, 0.1, 200.0);
    let inst = CarRender {
        handle,
        body_matrix: car_mat,
        shadow_matrix: car_mat,
        steer_rad: -0.16,
        wheel_spin_rad: 0.0,
        braking: false,
        reversing: false,
        afterfire: 0.0,
        brake_heat: 0.0,
        is_hero: true,
        pace_strobe: 0.0,
        ghost: false,
        show_driver: false,
        driver_lean: 0.0,
        hidden: false,
    };
    (view, proj, eye, [inst])
}

fn project_sun_screen(
    view: GfxMat4,
    proj: GfxMat4,
    eye: [f32; 3],
    sun_dir: [f32; 3],
    w: i32,
    h: i32,
) -> Option<[f32; 3]> {
    let sp = [eye[0] + sun_dir[0] * 500.0, eye[1] + sun_dir[1] * 500.0, eye[2] + sun_dir[2] * 500.0];
    let vp = proj.mul(view);
    let m = vp.0;
    let cx = m[0] * sp[0] + m[4] * sp[1] + m[8] * sp[2] + m[12];
    let cy = m[1] * sp[0] + m[5] * sp[1] + m[9] * sp[2] + m[13];
    let cw = m[3] * sp[0] + m[7] * sp[1] + m[11] * sp[2] + m[15];
    if cw <= 0.1 {
        return None;
    }
    let nx = cx / cw;
    let ny = cy / cw;
    if nx.abs() > 1.25 || ny.abs() > 1.25 || sun_dir[1] < 0.02 {
        return None;
    }
    let sx = (nx * 0.5 + 0.5) * w as f32;
    let sy = (0.5 - ny * 0.5) * h as f32;
    let edge = (1.0 - (nx.abs().max(ny.abs()) - 0.7).max(0.0) / 0.55).clamp(0.0, 1.0);
    Some([sx, sy, edge])
}

fn prepare_mirror_pose(renderer: &mut Renderer, sess: &RaceSession) -> bool {
    // Match authentic PS2 GT4: show the live rearview mirror in Bumper and Hood views only,
    // keeping Chase views unobstructed with full skyline visibility on all quality presets.
    let cam_wants_mirror =
        matches!(sess.camera.mode, RaceCameraMode::Bumper | RaceCameraMode::Hood);
    let show = renderer.mirror_enabled
        && cam_wants_mirror
        && !sess.camera.look_back
        && sess.phase == RacePhase::Racing;
    if show {
        let st = sess.player().state;
        let fwd = st.forward();
        let eye = [st.pos[0] - fwd[0] * 0.4, st.pos[1] + 1.48, st.pos[2] - fwd[2] * 0.4];
        let back = [-fwd[0], -0.04, -fwd[2]];
        renderer.mirror_pose = Some((eye, back));
    } else {
        renderer.mirror_pose = None;
    }
    show
}

fn is_open_top_car(car_id: &str, open_set: Option<&std::collections::BTreeSet<String>>) -> bool {
    open_set.is_some_and(|s| s.contains(car_id))
}

fn collect_race_render(
    sess: &RaceSession,
    handles: &[CarGpuHandle],
) -> (Vec<CarRender>, Vec<ParticleRender>) {
    collect_race_render_ex(sess, handles, None)
}

fn collect_race_render_ex(
    sess: &RaceSession,
    handles: &[CarGpuHandle],
    open_top: Option<&std::collections::BTreeSet<String>>,
) -> (Vec<CarRender>, Vec<ParticleRender>) {
    let hide_player = matches!(sess.camera.mode, RaceCameraMode::Hood | RaceCameraMode::Bumper);
    let mut cars: Vec<CarRender> = sess
        .racers
        .iter()
        .enumerate()
        .map(|(ri, r)| CarRender {
            handle: handles[r.gpu_slot],
            body_matrix: r.state.body_matrix(),
            shadow_matrix: r.state.shadow_matrix(),
            steer_rad: -r.state.steer_angle,
            wheel_spin_rad: r.state.wheel_spin,
            braking: r.state.braking,
            reversing: r.state.gear < 0,
            afterfire: (r.state.afterfire_timer / 0.16).clamp(0.0, 1.0),
            brake_heat: r.state.brake_heat,
            is_hero: r.is_player,
            pace_strobe: if sess.pace_car_idx == Some(ri) {
                sess.race_clock.max(0.01)
            } else {
                0.0
            },
            ghost: false,
            show_driver: is_open_top_car(&r.car_id, open_top) && !(r.is_player && hide_player),
            driver_lean: r.state.g_lat * 0.08,
            hidden: r.is_player && hide_player,
        })
        .collect();
    if let Some(gp) = sess.ghost_pose() {
        if let Some(&ph) = handles.get(sess.player().gpu_slot) {
            let gmat = GfxMat4::translation(gp.pos).mul(GfxMat4::rotation_y(gp.yaw));
            cars.push(CarRender {
                handle: ph,
                body_matrix: gmat,
                shadow_matrix: gmat,
                steer_rad: -gp.steer,
                wheel_spin_rad: 0.0,
                braking: false,
                reversing: false,
                afterfire: 0.0,
                brake_heat: 0.0,
                is_hero: false,
                pace_strobe: 0.0,
                ghost: true,
                show_driver: false,
                driver_lean: 0.0,
                hidden: false,
            });
        }
    }
    let mut parts: Vec<ParticleRender> = Vec::with_capacity(
        sess.skidmarks.len()
            + sess.particles.len()
            + sess.braking_box_quads.len()
            + sess.slalom_cones.len() * 2,
    );
    // License Test 3D Asphalt Red/White Braking Stop Box (rendered in the batched flat-quad pass).
    for &(q, col) in &sess.braking_box_quads {
        let cx = (q[0][0] + q[1][0] + q[2][0] + q[3][0]) * 0.25;
        let cy = (q[0][1] + q[1][1] + q[2][1] + q[3][1]) * 0.25;
        let cz = (q[0][2] + q[1][2] + q[2][2] + q[3][2]) * 0.25;
        parts.push(ParticleRender {
            pos: [cx, cy, cz],
            size: 1.0,
            color: col,
            flat_quad: Some(q),
            additive: false,
        });
    }
    // License Test 3D Orange/White Traffic Cones for Slalom drills (zero extra draw calls).
    for cone in &sess.slalom_cones {
        if cone.knocked {
            continue;
        }
        parts.push(ParticleRender {
            pos: [cone.pos[0], cone.pos[1] + 0.36, cone.pos[2]],
            size: 0.88,
            color: [1.0, 0.38, 0.06, 0.98],
            flat_quad: None,
            additive: false,
        });
        parts.push(ParticleRender {
            pos: [cone.pos[0], cone.pos[1] + 0.52, cone.pos[2]],
            size: 0.42,
            color: [1.0, 0.98, 0.94, 0.98],
            flat_quad: None,
            additive: false,
        });
    }
    for sk in &sess.skidmarks {
        let a = sk.alpha();
        if a > 0.005 {
            let cx = (sk.p[0][0] + sk.p[1][0] + sk.p[2][0] + sk.p[3][0]) * 0.25;
            let cy = (sk.p[0][1] + sk.p[1][1] + sk.p[2][1] + sk.p[3][1]) * 0.25;
            let cz = (sk.p[0][2] + sk.p[1][2] + sk.p[2][2] + sk.p[3][2]) * 0.25;
            parts.push(ParticleRender {
                pos: [cx, cy, cz],
                size: 0.0,
                color: [sk.color[0], sk.color[1], sk.color[2], a],
                flat_quad: Some(sk.p),
                additive: false,
            });
        }
    }
    for p in &sess.particles {
        parts.push(ParticleRender {
            pos: p.pos,
            size: p.size,
            color: p.color,
            flat_quad: None,
            additive: p.additive,
        });
    }
    (cars, parts)
}

fn run_test_drive(
    source: &AssetSource,
    pack_v2: Option<&PackV2Reader>,
    catalog: &SimCatalog,
    specdb: Option<&SpecDatabase>,
    cfg: &AppArgs,
    out_dir: &Path,
) -> Result<(), String> {
    fs::create_dir_all(out_dir).map_err(|e| e.to_string())?;
    let zh = cfg.lang.unwrap_or_default().resolve_zh();
    if let Some(db) = specdb {
        println!(
            "SpecDB decoded: {} cars, {} courses (lang={})",
            db.cars.len(),
            db.courses.len(),
            if zh { "zh" } else { "en" }
        );
    }
    let car_idx = cfg
        .car
        .as_ref()
        .and_then(|id| catalog.cars.iter().position(|c| c == id))
        .unwrap_or(0);
    let course_idx = cfg
        .course
        .as_ref()
        .and_then(|id| catalog.courses.iter().position(|c| c == id))
        .unwrap_or_else(|| find_default_course_idx(source, pack_v2, catalog));
    let w = cfg.width;
    let h = cfg.height;
    let aspect = w as f32 / h as f32;

    let (_win, gpu) = open_window_and_gfx("opengt4-e2e", w, h, true, cfg.backend, Some(false))?;
    let font_cfg = resolve_font_config(cfg.font_path.as_deref());
    let mut renderer = Renderer::new_with_font(gpu, &font_cfg)?;
    load_disc_fonts_from_source(source, &mut renderer);
    let mut ui_art = UiArt::load_from_source(source, &mut renderer, 640, 480);
    let mut test_mixer = AudioMixer::new();
    load_inst_banks_from_source(source, &mut test_mixer);
    renderer.render_scale = cfg
        .render_scale
        .unwrap_or_else(|| default_render_scale(renderer.gpu().caps().is_gles, w, h));
    let cur_scale = renderer.render_scale;
    if let Some(dd) = cfg.draw_dist {
        renderer.draw_dist = dd;
    }
    renderer.max_tex_dim = cfg.max_tex_dim;
    println!(
        "Renderer: backend={} gpu=\"{}\" etc2={} font=\"{}\" disc_race_fnt={} disc_knji={} disc_sfx={} ui_gpb2_art={} scale={:.2}",
        renderer.backend_label(),
        renderer.gpu().caps().renderer_name,
        renderer.gpu().caps().supports_etc2,
        renderer.hud.font_name(),
        renderer.hud.has_disc_race_font(),
        renderer.hud.has_disc_knji(),
        test_mixer.has_disc_sfx(),
        ui_art.has_any(),
        renderer.render_scale
    );
    ui_art.destroy(&mut renderer);

    // 1. Showroom + Pat0 paint swatch check.
    let car0 = load_car_any(source, pack_v2, catalog, specdb, &catalog.cars[car_idx], 0, false)?;
    let w0 = car0.wheels();
    println!(
        "Car {}: wheels fz={:.3} rz={:.3} track={:.3} rf={:.3} rr={:.3} paints={} swatch0={:?}",
        car0.name(),
        w0.front_z,
        w0.rear_z,
        w0.half_track * 2.0,
        w0.radius_front,
        w0.radius_rear,
        car0.paint_count(),
        car0.paint_preview_rgb()
    );
    let paint_count = car0.paint_count();
    let specs0 = resolve_car_specs(specdb, car0.name(), car0.bounds(), w0);
    let cid0 = &catalog.cars[car_idx];
    let course_label0 = course_display_name(specdb, &catalog.courses[course_idx], zh);
    let eng_sum0 = specdb.and_then(|db| db.format_engine_summary(cid0));
    println!(
        "  Spec: name=\"{}\" db={} {}PS {:.0}Nm {:.0}kg {} {}-spd",
        car_display_name(specdb, cid0, zh, false),
        specs0.from_db,
        specs0.horsepower_ps(),
        specs0.peak_torque_nm,
        specs0.mass_kg,
        specs0.drivetrain.label(),
        specs0.max_gear()
    );
    let h0 = car0.upload(&mut renderer, pack_v2);
    let (view, proj, eye, cars) = showroom_frame_params(h0, car0.bounds(), std::f32::consts::PI - 0.62, aspect);
    let ui0 = ShowroomUiState {
        zh,
        selected_row: SHOWROOM_ROWS - 1,
        mode: RaceMode::ArcadeRace,
        car_id: cid0,
        car_name: car_display_name(specdb, cid0, zh, false),
        car_short_name: car_display_name(specdb, cid0, zh, true),
        car_index: car_idx,
        car_count: catalog.cars.len(),
        paint_index: 0,
        paint_count,
        paint_name: specdb.and_then(|db| db.paint_name(cid0, 0, zh)),
        paint_rgb: car0.paint_preview_rgb(),
        course_name: &course_label0,
        course_index: course_idx,
        course_count: catalog.courses.len(),
        course_best_lap: None,
        laps: 3,
        auto_tx: true,
        difficulty: cfg.difficulty.unwrap_or_default(),
        abs_enabled: cfg.abs_enabled.unwrap_or(true),
        tcs_enabled: cfg.tcs_enabled.unwrap_or(true),
        specs: specs0,
        engine_summary: eng_sum0.as_deref(),
        disc_serial: source.disc_info().and_then(|d| d.boot_serial.as_deref()).unwrap_or("LOCAL"),
        status_msg: None,
        muted: false,
        gtmode_selected: false,
        car_filter_label: "ALL",
        course_filter_label: "ALL",
        course_contour: None,
    };
    renderer.render_race_to_ppm(w, h, view, proj, eye, &cars, &[], true, &out_dir.join("01_showroom.ppm"), |hud| {
        draw_showroom_ui(hud, w, h, &ui0);
    })?;
    renderer.remove_car(h0);

    // 2. Alternate factory paint color (Pat0).
    let alt_paint = if paint_count > 1 { 2 % paint_count } else { 0 };
    let car1 = load_car_any(source, pack_v2, catalog, specdb, &catalog.cars[car_idx], alt_paint, false)?;
    println!(
        "Car {} paint {}: name={:?} swatch={:?}",
        car1.name(),
        alt_paint,
        specdb.and_then(|db| db.paint_name(cid0, alt_paint, zh)),
        car1.paint_preview_rgb()
    );
    let h1 = car1.upload(&mut renderer, pack_v2);
    let (view1, proj1, eye1, cars1) = showroom_frame_params(h1, car1.bounds(), std::f32::consts::PI + 0.55, aspect);
    let mut ui1 = ui0;
    ui1.paint_index = alt_paint;
    ui1.paint_name = specdb.and_then(|db| db.paint_name(cid0, alt_paint, zh));
    ui1.paint_rgb = car1.paint_preview_rgb();
    ui1.selected_row = 2;
    renderer.render_race_to_ppm(w, h, view1, proj1, eye1, &cars1, &[], true, &out_dir.join("02_paint.ppm"), |hud| {
        draw_showroom_ui(hud, w, h, &ui1);
    })?;
    renderer.remove_car(h1);

    // 3. Launch 6-car Arcade Race & inspect starting grid + countdown.
    let course_id = &catalog.courses[course_idx];
    let (mut sess, handles) = build_race_session(
        source,
        pack_v2,
        catalog,
        specdb,
        &mut renderer,
        car_idx,
        cfg.paint,
        course_id,
        RaceMode::ArcadeRace,
        cfg.difficulty.unwrap_or_default(),
        3,
        true,
        cfg.abs_enabled.unwrap_or(true),
        cfg.tcs_enabled.unwrap_or(true),
        zh,
        false,
        false,
    )?;
    if let Some(g0) = sess.runway.grid.first() {
        let hit = sess.runway.sample_ground(g0.pos[0], g0.pos[2], g0.pos[1] + 2.0);
        println!("Grid[0] pos={:?} yaw={:.3} ground={:?}", g0.pos, g0.yaw, hit);
    }
    for _ in 0..85 {
        sess.update(1.0 / 60.0, DriveInput { throttle: 0.7, ..Default::default() });
    }
    let (rc, rp) = collect_race_render(&sess, &handles);
    renderer.render_race_to_ppm(
        w,
        h,
        sess.camera.view_matrix(),
        sess.camera.proj_matrix_with_far(aspect, renderer.draw_dist),
        sess.camera.eye,
        &rc,
        &rp,
        false,
        &out_dir.join("03_grid.ppm"),
        |hud| draw_race_hud(hud, w, h, &sess, 0, false, None, cur_scale, zh),
    )?;

    // 4. Advance past countdown and accelerate for 5 seconds along the centerline.
    let start_pos = sess.player().state.pos;
    let ai_start = sess.racers[0].state.pos;
    let mut saw_go = false;
    let mut max_kmh = 0.0f32;
    let mut max_gear = 1i8;
    for _ in 0..540 {
        let p = sess.player();
        // Gentle centerline-following test steering so the car stays cleanly down the straight.
        let steer = if let Some(tgt) = sess.runway.sample_ribbon_at(p.v_coord + 22.0) {
            let to = sub(
                sess.runway.driving_target(p.state.pos, tgt.center),
                p.state.pos,
            );
            let fwd = p.state.forward();
            let right = p.state.right();
            (dot(to, right).atan2(dot(to, fwd)) * 1.8).clamp(-1.0, 1.0)
        } else {
            0.0
        };
        let ev = sess.update(
            1.0 / 60.0,
            DriveInput {
                throttle: 1.0,
                steer,
                ..Default::default()
            },
        );
        if ev.countdown_tick == Some(0) {
            saw_go = true;
        }
        let st = sess.player().state;
        max_kmh = max_kmh.max(st.speed_kmh());
        max_gear = max_gear.max(st.gear);
    }

    let end_pos = sess.player().state.pos;
    let dist_m = length(sub(end_pos, start_pos));
    let ai_dist = length(sub(sess.racers[0].state.pos, ai_start));
    println!(
        "E2E drive: saw_go={saw_go} player_dist={dist_m:.1}m max_kmh={max_kmh:.1} max_gear={max_gear} ai_p1_dist={ai_dist:.1}m rank={} surface={:?} pos={:?}",
        sess.player().rank,
        sess.player().state.surface,
        end_pos
    );
    if !saw_go {
        return Err("E2E failed: never transitioned past countdown to GO".to_string());
    }
    if !end_pos[0].is_finite() || !end_pos[1].is_finite() || !end_pos[2].is_finite() {
        return Err("E2E failed: player position became NaN/Inf".to_string());
    }
    if dist_m < 40.0 || max_kmh < 70.0 {
        return Err(format!("E2E failed: insufficient movement (dist={dist_m:.1}m, max_kmh={max_kmh:.1})"));
    }
    if ai_dist < 30.0 {
        return Err(format!("E2E failed: AI rival did not drive (ai_dist={ai_dist:.1}m)"));
    }

    let (rc, rp) = collect_race_render(&sess, &handles);
    renderer.render_race_to_ppm(
        w,
        h,
        sess.camera.view_matrix(),
        sess.camera.proj_matrix_with_far(aspect, renderer.draw_dist),
        sess.camera.eye,
        &rc,
        &rp,
        false,
        &out_dir.join("04_chase_driving.ppm"),
        |hud| draw_race_hud(hud, w, h, &sess, 0, false, None, cur_scale, zh),
    )?;

    // 5. Hood camera capture.
    sess.camera.mode = RaceCameraMode::Hood;
    let ps = sess.player().state;
    sess.camera.snap_to(&ps);
    let (rc, rp) = collect_race_render(&sess, &handles);
    renderer.render_race_to_ppm(
        w,
        h,
        sess.camera.view_matrix(),
        sess.camera.proj_matrix_with_far(aspect, renderer.draw_dist),
        sess.camera.eye,
        &rc,
        &rp,
        false,
        &out_dir.join("05_hood_driving.ppm"),
        |hud| draw_race_hud(hud, w, h, &sess, 0, false, None, cur_scale, zh),
    )?;

    // 6. Drive another 5s with Chase cam (braking/cornering into turn 1) + Pause overlay.
    sess.camera.mode = RaceCameraMode::Chase;
    sess.camera.snap_to(&ps);
    for step in 0..300 {
        let p = sess.player();
        let steer = if let Some(tgt) = sess.runway.sample_ribbon_at(p.v_coord + 14.0) {
            let to = sub(
                sess.runway.driving_target(p.state.pos, tgt.center),
                p.state.pos,
            );
            let fwd = p.state.forward();
            let right = p.state.right();
            let err = dot(to, right).atan2(dot(to, fwd));
            (err * 2.2 + p.state.yaw_rate * 0.14).clamp(-1.0, 1.0)
        } else {
            0.0
        };
        let speed = p.state.speed_mps;
        let mut v_target = 95.0f32;
        for &ds in &[8.0f32, 16.0, 26.0, 38.0, 54.0, 74.0, 98.0, 128.0, 160.0] {
            if let Some(r) = sess.runway.sample_ribbon_at(p.v_coord + ds) {
                let mut c = r.curvature.abs().max(0.0005);
                if let (Some(ra), Some(rb)) = (
                    sess.runway.sample_ribbon_at(p.v_coord + ds - 14.0),
                    sess.runway.sample_ribbon_at(p.v_coord + ds + 14.0),
                ) {
                    let d = (ra.tangent[0] * rb.tangent[0] + ra.tangent[2] * rb.tangent[2])
                        .clamp(-1.0, 1.0);
                    c = c.max(d.acos() / 28.0);
                }
                let vc = (6.0 / c).sqrt();
                let va = (vc * vc + 2.0 * 6.8 * (ds - 12.0).max(0.0)).sqrt();
                v_target = v_target.min(va);
            }
        }
        let target_v = v_target.clamp(10.0, 95.0);
        let brake = if speed > target_v + 1.2 || step >= 288 {
            ((speed - target_v) / 6.0).clamp(0.40, 1.0)
        } else {
            0.0
        };
        let thr = if brake > 0.05 { 0.0 } else { 0.98 };
        sess.update(1.0 / 60.0, DriveInput { throttle: thr, brake, steer, ..Default::default() });
    }
    let (rc, rp) = collect_race_render(&sess, &handles);
    renderer.render_race_to_ppm(
        w,
        h,
        sess.camera.view_matrix(),
        sess.camera.proj_matrix_with_far(aspect, renderer.draw_dist),
        sess.camera.eye,
        &rc,
        &rp,
        false,
        &out_dir.join("06_cornering.ppm"),
        |hud| draw_race_hud(hud, w, h, &sess, 0, false, None, cur_scale, zh),
    )?;

    sess.phase = RacePhase::Paused;
    let (rc, rp) = collect_race_render(&sess, &handles);
    renderer.render_race_to_ppm(
        w,
        h,
        sess.camera.view_matrix(),
        sess.camera.proj_matrix_with_far(aspect, renderer.draw_dist),
        sess.camera.eye,
        &rc,
        &rp,
        false,
        &out_dir.join("07_pause.ppm"),
        |hud| draw_race_hud(hud, w, h, &sess, 5, false, None, cur_scale, zh),
    )?;

    // 7. Rear-view look-back capture.
    sess.phase = RacePhase::Racing;
    sess.camera.look_back = true;
    let ps_rear = sess.player().state;
    sess.camera.snap_to(&ps_rear);
    let (rc, rp) = collect_race_render(&sess, &handles);
    renderer.render_race_to_ppm(
        w,
        h,
        sess.camera.view_matrix(),
        sess.camera.proj_matrix_with_far(aspect, renderer.draw_dist),
        sess.camera.eye,
        &rc,
        &rp,
        false,
        &out_dir.join("08_rearview.ppm"),
        |hud| draw_race_hud(hud, w, h, &sess, 0, false, None, cur_scale, zh),
    )?;

    // Verify decoding the player car's authentic `ENGN` VAG ADPCM bank if present.
    let (eng_set, _) = load_car_engine_sound(source, specdb, &sess.player().car_id, 0);
    if let Some(es) = eng_set {
        let n_in = es.intake.as_ref().map_or(0, |b| b.layers.len());
        let n_ex = es.exhaust.as_ref().map_or(0, |b| b.layers.len());
        println!(
            "Engine sound OK: {:05} (intake={} layers, exhaust={} layers)",
            es.sound_id, n_in, n_ex
        );
    }

    // Also verify decoding a real `.ads` race BGM file if available.
    if let Some(first_bgm) = catalog.bgm_playlist(true).first() {
        let bytes = source.read_file(first_bgm).map_err(|e| e.to_string())?;
        let raw_kib = bytes.len() / 1024;
        let mut stream = ads::AdsStream::from_bytes(bytes, true).map_err(|e| e.to_string())?;
        for _ in 0..44_100 {
            let _ = stream.next_stereo_frame(SAMPLE_RATE);
        }
        println!(
            "BGM stream OK: {} ({} Hz, {} ch, {} KiB compressed)",
            first_bgm, stream.sample_rate, stream.channels, raw_kib
        );
    }

    println!("E2E test-drive PASSED! Captures written to {}", out_dir.display());
    Ok(())
}

fn run_bench(
    source: &AssetSource,
    pack_v2: Option<&PackV2Reader>,
    catalog: &SimCatalog,
    specdb: Option<&SpecDatabase>,
    cfg: &AppArgs,
    frames: usize,
) -> Result<(), String> {
    let zh = cfg.lang.unwrap_or_default().resolve_zh();
    if catalog.cars.is_empty() || catalog.courses.is_empty() {
        return Err("dataset must contain at least one car and one course".to_string());
    }
    let car_idx = cfg
        .car
        .as_deref()
        .and_then(|id| catalog.cars.iter().position(|c| c == id))
        .unwrap_or(0);
    let course_idx = cfg
        .course
        .as_deref()
        .and_then(|id| catalog.courses.iter().position(|c| c == id))
        .unwrap_or_else(|| find_default_course_idx(source, pack_v2, catalog));
    let course_id = &catalog.courses[course_idx];

    let (win, gpu) = open_window_and_gfx(
        "opengt4-bench",
        cfg.width,
        cfg.height,
        false,
        cfg.backend,
        Some(false),
    )?;
    let font_cfg = resolve_font_config(cfg.font_path.as_deref());
    let mut renderer = Renderer::new_with_font(gpu, &font_cfg)?;
    load_disc_fonts_from_source(source, &mut renderer);
    let (init_dw, init_dh) = win.drawable_size();
    if let Some(q) = cfg.quality {
        renderer.set_quality(q);
    }
    renderer.render_scale = cfg
        .render_scale
        .unwrap_or_else(|| default_render_scale(renderer.gpu().caps().is_gles, init_dw, init_dh));
    let mut cur_scale = renderer.render_scale;
    let mut min_scale = cur_scale;
    let mut max_scale = cur_scale;
    let auto = cfg.render_scale.is_none() && renderer.uses_panfrost();
    let mut drs = resolution::RaceResolution::default();
    if let Some(dd) = cfg.draw_dist {
        renderer.draw_dist = dd;
    }
    renderer.max_tex_dim = cfg.max_tex_dim;
    if let Some(m) = cfg.shading {
        renderer.shading = m;
    }

    let (mut sess, handles) = build_race_session(
        source,
        pack_v2,
        catalog,
        specdb,
        &mut renderer,
        car_idx,
        cfg.paint,
        course_id,
        // `--free-run --bench` measures the hero car alone (no AI field) for car-cost A/B runs.
        if matches!(cfg.launch, LaunchMode::DirectRace(RaceMode::FreeRun)) {
            RaceMode::FreeRun
        } else {
            RaceMode::ArcadeRace
        },
        cfg.difficulty.unwrap_or_default(),
        3,
        true,
        cfg.abs_enabled.unwrap_or(true),
        cfg.tcs_enabled.unwrap_or(true),
        zh,
        true,
        cfg.prefer_lod,
    )?;

    let (dw, dh) = win.drawable_size();
    let aspect = dw as f32 / dh as f32;
    let mut race_hud_art = RaceHudArt::load_from_source(source, &mut renderer);
    let hud_extras = HudExtras {
        quality_label: renderer.quality.label(zh),
        race_hud: Some(&race_hud_art),
        ..Default::default()
    };
    let autopilot = |s: &RaceSession| -> DriveInput {
        let p = s.player();
        let steer = if let Some(tgt) = s.runway.sample_ribbon_at(p.v_coord + 22.0) {
            let to = sub(
                s.runway.driving_target(p.state.pos, tgt.center),
                p.state.pos,
            );
            let fwd = p.state.forward();
            let right = p.state.right();
            (dot(to, right).atan2(dot(to, fwd)) * 2.0).clamp(-1.0, 1.0)
        } else {
            0.0
        };
        let mut max_c = 0.0005f32;
        for &la in &[22.0f32, 42.0, 68.0] {
            if let Some(r) = s.runway.sample_ribbon_at(p.v_coord + la) {
                max_c = max_c.max(r.curvature.abs());
            }
        }
        let target_v = (9.2 / max_c).sqrt().clamp(14.0, 95.0);
        let brake = if p.state.speed_mps > target_v + 2.5 {
            ((p.state.speed_mps - target_v) / 14.0).clamp(0.25, 0.95)
        } else {
            0.0
        };
        DriveInput {
            throttle: if brake > 0.05 { 0.0 } else { 0.98 },
            brake,
            steer,
            ..Default::default()
        }
    };

    // Warm up 15 frames so shader pipelines & font glyphs settle before timing.
    for _ in 0..15 {
        let inp = autopilot(&sess);
        sess.update(1.0 / 60.0, inp);
        let (rc, rp) = collect_race_render(&sess, &handles);
        renderer.render_race_frame(
            dw,
            dh,
            sess.camera.view_matrix(),
            sess.camera.proj_matrix_with_far(aspect, renderer.draw_dist),
            sess.camera.eye,
            &rc,
            &rp,
            false,
            |hud| draw_race_hud_ex(hud, dw, dh, &sess, 0, true, None, cur_scale, zh, &hud_extras),
        );
        win.swap();
    }

    let mut times_ms = Vec::with_capacity(frames);
    let mut sum_draws = 0u64;
    let mut sum_tris = 0u64;
    let mut sum_c_draws = 0u64;
    let mut sum_c_tris = 0u64;
    let mut sum_culled = 0u64;
    let mut sum_ubos = 0u64;
    let mut sum_sim_ms = 0.0f64;
    let mut sum_cpu_ms = 0.0f64;
    let mut sum_swap_ms = 0.0f64;
    let mut last_stats = FrameStats::default();
    let t_start = Instant::now();
    for _ in 0..frames {
        while let Some(ev) = win.poll_event() {
            if matches!(ev, SdlEvent::Quit) {
                break;
            }
        }
        let ft = Instant::now();
        let inp = autopilot(&sess);
        sess.update(1.0 / 60.0, inp);
        let sim_t = ft.elapsed().as_secs_f64() * 1000.0;
        let (rc, rp) = collect_race_render(&sess, &handles);
        cur_scale = renderer.render_scale;
        min_scale = min_scale.min(cur_scale);
        max_scale = max_scale.max(cur_scale);
        let st = renderer.render_race_frame(
            dw,
            dh,
            sess.camera.view_matrix(),
            sess.camera.proj_matrix_with_far(aspect, renderer.draw_dist),
            sess.camera.eye,
            &rc,
            &rp,
            false,
            |hud| draw_race_hud_ex(hud, dw, dh, &sess, 0, true, None, cur_scale, zh, &hud_extras),
        );
        let cpu_t = ft.elapsed().as_secs_f64() * 1000.0;
        win.swap();
        let total_t = ft.elapsed().as_secs_f64() * 1000.0;
        if auto {
            drs.sample(&mut renderer.render_scale, total_t as f32);
        }
        times_ms.push(total_t);
        sum_sim_ms += sim_t;
        sum_cpu_ms += cpu_t;
        sum_swap_ms += (total_t - cpu_t).max(0.0);
        sum_draws += st.draw_calls as u64;
        sum_tris += st.triangles as u64;
        sum_c_draws += st.course_draws as u64;
        sum_c_tris += st.course_tris as u64;
        sum_culled += st.culled_draws as u64;
        sum_ubos += st.ubo_uploads as u64;
        last_stats = st;
    }
    let wall_s = t_start.elapsed().as_secs_f64().max(1e-6);
    times_ms.sort_by(f64::total_cmp);
    let n = times_ms.len();
    let avg_ms = times_ms.iter().sum::<f64>() / n as f64;
    let p95_ms = times_ms[(n * 95) / 100];
    let p99_ms = times_ms[(n * 99) / 100];
    let avg_fps = n as f64 / wall_s;
    let p1_fps = if p99_ms > 0.01 { 1000.0 / p99_ms } else { 0.0 };
    println!(
        "BENCH backend={} gpu=\"{}\" etc2={} course={} out={}x{} render={}x{} scale={:.2} dist={:.0} frames={} \
         avg_fps={:.1} p1_fps={:.1} avg_ms={:.2} cpu_ms={:.2} swap_ms={:.2} sim_ms={:.2} p95_ms={:.2} p99_ms={:.2} \
         avg_draws={} c_draws={} avg_culled={} avg_ubos={} avg_tris={} c_tris={} vram_mib={:.1} auto_scale={auto} scale_min={min_scale:.2} scale_max={max_scale:.2}",
        renderer.backend_label(),
        renderer.gpu().caps().renderer_name,
        renderer.gpu().caps().supports_etc2,
        course_id,
        dw,
        dh,
        last_stats.render_w,
        last_stats.render_h,
        cur_scale,
        renderer.draw_dist,
        n,
        avg_fps,
        p1_fps,
        avg_ms,
        sum_cpu_ms / n as f64,
        sum_swap_ms / n as f64,
        sum_sim_ms / n as f64,
        p95_ms,
        p99_ms,
        sum_draws / n as u64,
        sum_c_draws / n as u64,
        sum_culled / n as u64,
        sum_ubos / n as u64,
        sum_tris / n as u64,
        sum_c_tris / n as u64,
        last_stats.vram_bytes as f64 / (1024.0 * 1024.0),
    );
    race_hud_art.destroy(&mut renderer);
    Ok(())
}

/// Uncapped GT World Map (`TopRoot`) smooth panning & cursor glide benchmark.
fn run_bench_menu(
    source: &AssetSource,
    catalog: &SimCatalog,
    specdb: Option<&SpecDatabase>,
    cfg: &AppArgs,
    frames: usize,
) -> Result<(), String> {
    let zh = cfg.lang.unwrap_or(UiLang::Zh).resolve_zh();
    let (win, gpu) = open_window_and_gfx(
        "opengt4-bench-menu",
        cfg.width,
        cfg.height,
        false,
        cfg.backend,
        Some(false),
    )?;
    let font_cfg = resolve_font_config(cfg.font_path.as_deref());
    let mut renderer = Renderer::new_with_font(gpu, &font_cfg)?;
    load_disc_fonts_from_source(source, &mut renderer);
    let (dw, dh) = win.drawable_size();
    let vw = logical_view_width(dw, dh);
    let mut ui_art = UiArt::load_from_source(source, &mut renderer, 640, 480);
    let mut world_map = WorldMapData::load_from_source(source, &mut renderer);
    let mut map_state = WorldMapState::default();
    let stops = ["Home", "ExtremeHall", "UsedCarUSA", "LicenseCentre", "Home"];
    if !map_state.focus_by_id(&world_map, stops[0], true, vw) {
        map_state.focus_node(&world_map, 0, true, vw);
    }
    let active_label = catalog
        .cars
        .first()
        .map(|cid| car_display_name(specdb, cid, zh, true))
        .unwrap_or("GT");
    let hdr = WorldMapHeader {
        zh,
        credits: 48_250,
        day: 12,
        active_car_label: active_label,
        active_car_rgb: [0.85, 0.14, 0.16],
        has_active_car: true,
        garage_empty: false,
        toast: None,
    };

    for _ in 0..15 {
        map_state.update(&world_map, 1.0 / 60.0, vw);
        renderer.render_ui_frame(dw, dh, |hud| {
            draw_authentic_world_map(hud, dw, dh, &world_map, &map_state, &ui_art, &hdr);
        });
        win.swap();
    }

    let mut times_ms = Vec::with_capacity(frames);
    let mut sum_cpu_ms = 0.0f64;
    let mut sum_swap_ms = 0.0f64;
    let t_start = Instant::now();
    for f in 0..frames {
        while let Some(ev) = win.poll_event() {
            if matches!(ev, SdlEvent::Quit) {
                break;
            }
        }
        if f > 0 && f % 30 == 0 {
            let stop = stops[(f / 30) % stops.len()];
            let _ = map_state.focus_by_id(&world_map, stop, false, vw);
        }
        let ft = Instant::now();
        map_state.update(&world_map, 1.0 / 60.0, vw);
        renderer.render_ui_frame(dw, dh, |hud| {
            draw_authentic_world_map(hud, dw, dh, &world_map, &map_state, &ui_art, &hdr);
        });
        let cpu_t = ft.elapsed().as_secs_f64() * 1000.0;
        win.swap();
        let total_t = ft.elapsed().as_secs_f64() * 1000.0;
        times_ms.push(total_t);
        sum_cpu_ms += cpu_t;
        sum_swap_ms += (total_t - cpu_t).max(0.0);
    }
    let wall_s = t_start.elapsed().as_secs_f64().max(1e-6);
    times_ms.sort_by(f64::total_cmp);
    let n = times_ms.len();
    let avg_ms = times_ms.iter().sum::<f64>() / n as f64;
    let p95_ms = times_ms[(n * 95) / 100];
    let p99_ms = times_ms[(n * 99) / 100];
    let avg_fps = n as f64 / wall_s;
    let p1_fps = if p99_ms > 0.01 { 1000.0 / p99_ms } else { 0.0 };
    println!(
        "MENU_BENCH backend={} gpu=\"{}\" out={}x{} frames={} avg_fps={:.1} p1_fps={:.1} \
         avg_ms={:.2} cpu_ms={:.2} swap_ms={:.2} p95_ms={:.2} p99_ms={:.2} buildings={} authentic={}",
        renderer.backend_label(),
        renderer.gpu().caps().renderer_name,
        dw,
        dh,
        n,
        avg_fps,
        p1_fps,
        avg_ms,
        sum_cpu_ms / n as f64,
        sum_swap_ms / n as f64,
        p95_ms,
        p99_ms,
        world_map.nodes.len(),
        world_map.is_authentic,
    );
    world_map.destroy(&mut renderer);
    ui_art.destroy(&mut renderer);
    Ok(())
}

fn run_smoke_catalog(source: &AssetSource, catalog: &SimCatalog, n: usize) -> Result<(), String> {
    let mut car_ok = 0usize;
    let mut car_fail = 0usize;
    let mut total_paints = 0usize;
    let c_step = (catalog.cars.len() / n.max(1)).max(1);
    for id in catalog.cars.iter().step_by(c_step).take(n) {
        match load_car_asset(source, catalog, id, 0, false) {
            Ok(a) => {
                car_ok += 1;
                total_paints += a.paint_count;
            }
            Err(e) => {
                eprintln!("  CAR FAIL {id}: {e}");
                car_fail += 1;
            }
        }
    }
    let mut crs_ok = 0usize;
    let mut crs_fail = 0usize;
    let mut crs_rnw = 0usize;
    let t_step = (catalog.courses.len() / n.max(1)).max(1);
    for id in catalog.courses.iter().step_by(t_step).take(n) {
        match load_course_asset(source, catalog, id) {
            Ok(c) => {
                crs_ok += 1;
                if !c.runway.road_tris.is_empty() {
                    crs_rnw += 1;
                }
            }
            Err(e) => {
                eprintln!("  COURSE FAIL {id}: {e}");
                crs_fail += 1;
            }
        }
    }
    println!(
        "Smoke catalog: cars={car_ok}/{} (avg {:.1} paints), courses={crs_ok}/{} (RNW4 collision={crs_rnw})",
        car_ok + car_fail,
        if car_ok > 0 { total_paints as f32 / car_ok as f32 } else { 0.0 },
        crs_ok + crs_fail
    );
    if car_fail > 0 || crs_fail > 0 {
        return Err(format!("smoke catalog had failures: cars={car_fail}, courses={crs_fail}"));
    }
    Ok(())
}

fn run_viewer(source: &AssetSource, catalog: &SimCatalog, cfg: &AppArgs) -> Result<(), String> {
    let (mut viewing_course, mut list_idx) = if let Some(cid) = &cfg.course {
        let pos = catalog
            .courses
            .iter()
            .position(|x| x == cid)
            .ok_or_else(|| format!("course '{cid}' not found"))?;
        (true, pos)
    } else if let Some(vid) = &cfg.car {
        let pos = catalog
            .cars
            .iter()
            .position(|x| x == vid)
            .ok_or_else(|| format!("car '{vid}' not found"))?;
        (false, pos)
    } else if !catalog.cars.is_empty() {
        (false, 0)
    } else if !catalog.courses.is_empty() {
        (true, 0)
    } else {
        return Err("no car or course assets found".to_string());
    };

    let scene = load_viewer_target(source, catalog, viewing_course, list_idx, cfg.prefer_lod, cfg.all_parts)?;
    if cfg.headless_stats {
        print_scene_stats(&scene);
        return Ok(());
    }

    let hidden = cfg.screenshot.is_some();
    let (mut win, gpu) = open_window_and_gfx(
        &format!("opengt4 — {}", scene.name),
        cfg.width,
        cfg.height,
        hidden,
        cfg.backend,
        cfg.vsync,
    )?;
    let mut renderer = Renderer::new(gpu)?;
    renderer.max_tex_dim = cfg.max_tex_dim;
    if let Some(m) = cfg.shading {
        renderer.shading = m;
    }
    let mut camera = ViewerCamera::default();
    camera.frame_bounds(scene.bounds, scene.is_course);
    if let Some((yaw, pitch, dist)) = cfg.orbit {
        camera.mode = CameraMode::Orbit;
        camera.yaw = yaw.to_radians();
        camera.pitch = pitch.to_radians().clamp(-1.48, 1.48);
        camera.distance = dist.max(0.5);
        camera.sync_position_from_orbit();
    }
    if let Some(spec) = &cfg.cam {
        camera.override_from_str(spec)?;
    }
    renderer.upload_scene(&scene);
    print_scene_stats(&scene);
    println!(
        "Uploaded: {} batched draw calls, {:.2} MiB decoded textures",
        renderer.draw_call_count(),
        renderer.vram_texture_bytes() as f64 / (1024.0 * 1024.0)
    );

    if let Some(out) = &cfg.screenshot {
        let aspect = cfg.width as f32 / cfg.height as f32;
        renderer.render_to_ppm(cfg.width, cfg.height, camera.view_matrix(), camera.proj_matrix(aspect), camera.eye(), out)?;
        println!("Saved screenshot to {}", out.display());
        return Ok(());
    }

    let mut keys = [false; 512];
    let mut dragging = false;
    let mut last_t = win.now_seconds();
    let mut running = true;
    let mut cur_name = scene.name.clone();
    let mut cur_bounds = scene.bounds;

    while running {
        let now = win.now_seconds();
        let dt = (now - last_t).clamp(0.0005, 0.1) as f32;
        last_t = now;
        let mut step_delta = 0i32;

        while let Some(ev) = win.poll_event() {
            match ev {
                SdlEvent::Quit => running = false,
                SdlEvent::KeyDown { scancode: sc, .. } => {
                    if sc < keys.len() {
                        let was = keys[sc];
                        keys[sc] = true;
                        if !was {
                            match sc {
                                SCANCODE_ESCAPE => running = false,
                                SCANCODE_F => camera.toggle_mode(),
                                SCANCODE_C => camera.frame_bounds(cur_bounds, viewing_course),
                                SCANCODE_T => {
                                    renderer.shading = renderer.shading.next();
                                    win.set_title(&format!("opengt4 — {} [{}]", cur_name, renderer.shading.label()));
                                }
                                SCANCODE_LEFTBRACKET => step_delta -= 1,
                                SCANCODE_RIGHTBRACKET => step_delta += 1,
                                _ => {}
                            }
                        }
                    }
                }
                SdlEvent::KeyUp { scancode: sc } => {
                    if sc < keys.len() {
                        keys[sc] = false;
                    }
                }
                SdlEvent::MouseButtonDown { button, .. } => dragging = button == 1 || dragging,
                SdlEvent::MouseButtonUp { button, .. } => if button == 1 { dragging = false; },
                SdlEvent::MouseMotion { xrel: dx, yrel: dy, state, .. } => {
                    if dragging || (state & 1) != 0 {
                        camera.orbit(-dx as f32 * 0.007, dy as f32 * 0.007);
                    }
                }
                SdlEvent::MouseWheel { y, .. } => {
                    if y > 0 { camera.zoom(0.86); } else if y < 0 { camera.zoom(1.16); }
                }
                SdlEvent::ControllerAdded { index } => win.open_controller(index),
                SdlEvent::ControllerRemoved { .. } => win.prune_detached_controllers(),
                _ => {}
            }
        }
        if step_delta != 0 {
            let len = if viewing_course { catalog.courses.len() } else { catalog.cars.len() };
            if len > 1 {
                let next = ((list_idx as i64 + step_delta as i64).rem_euclid(len as i64)) as usize;
                if let Ok(ns) = load_viewer_target(source, catalog, viewing_course, next, cfg.prefer_lod, cfg.all_parts) {
                    list_idx = next;
                    viewing_course = ns.is_course;
                    cur_name = ns.name.clone();
                    cur_bounds = ns.bounds;
                    camera.frame_bounds(cur_bounds, viewing_course);
                    renderer.upload_scene(&ns);
                    win.set_title(&format!("opengt4 — {}", cur_name));
                }
            }
        }
        let fwd = (if keys[SCANCODE_W] { 1.0 } else { 0.0 }) - (if keys[SCANCODE_S] { 1.0 } else { 0.0 });
        let right = (if keys[SCANCODE_D] { 1.0 } else { 0.0 }) - (if keys[SCANCODE_A] { 1.0 } else { 0.0 });
        if camera.mode == CameraMode::Orbit {
            if fwd != 0.0 { camera.zoom((1.0 - fwd * 1.6 * dt).clamp(0.5, 1.5)); }
            if right != 0.0 { camera.orbit(-right * 1.8 * dt, 0.0); }
        } else {
            let up = (if keys[SCANCODE_E] { 1.0 } else { 0.0 }) - (if keys[SCANCODE_Q] { 1.0 } else { 0.0 });
            let spd = (if viewing_course { 60.0 } else { 4.0 }) * if keys[SCANCODE_LSHIFT] { 3.5 } else { 1.0 };
            camera.move_free(fwd, right, up, spd * dt);
        }
        let (dw, dh) = win.drawable_size();
        renderer.render(dw, dh, camera.view_matrix(), camera.proj_matrix(dw as f32 / dh as f32), camera.eye());
        win.swap();
        win.delay_ms(1);
    }
    Ok(())
}

fn load_viewer_target(
    source: &AssetSource,
    catalog: &SimCatalog,
    is_course: bool,
    idx: usize,
    prefer_lod: bool,
    all_parts: bool,
) -> Result<SceneMesh, String> {
    let t0 = Instant::now();
    let scene = if is_course {
        let id = &catalog.courses[idx];
        let path = catalog.course_path(source, id).ok_or_else(|| format!("missing course: {id}"))?;
        let bytes = source.read_file(&path).map_err(|e| e.to_string())?;
        mdls::parse_course(&path, &bytes).map_err(|e| e.to_string())?
    } else {
        let id = &catalog.cars[idx];
        let path = catalog.car_path(source, id, prefer_lod).ok_or_else(|| format!("missing car: {id}"))?;
        let bytes = source.read_file(&path).map_err(|e| e.to_string())?;
        mdls::parse_car4(&path, &bytes, all_parts).map_err(|e| e.to_string())?
    };
    eprintln!("Loaded {} in {:.1} ms", scene.name, t0.elapsed().as_secs_f64() * 1000.0);
    Ok(scene)
}

fn print_scene_stats(scene: &SceneMesh) {
    let shapes: usize = scene.model_sets.iter().map(|m| m.shapes.len()).sum();
    let sz = scene.bounds.size();
    let c = scene.bounds.center();
    println!(
        "Scene: {} ({}) | model_sets={} shapes={} verts={} tris={} textures={}",
        scene.name,
        if scene.is_course { "course" } else { "car" },
        scene.model_sets.len(),
        shapes,
        scene.total_vertices(),
        scene.total_triangles(),
        scene.total_textures()
    );
    println!(
        "  bounds size=({:.2}, {:.2}, {:.2}) center=({:.2}, {:.2}, {:.2}) radius={:.2}",
        sz[0], sz[1], sz[2], c[0], c[1], c[2], scene.bounds.radius()
    );
}

fn print_info(source: &AssetSource, catalog: &SimCatalog, specdb: Option<&SpecDatabase>) {
    if let Some(d) = source.disc_info() {
        println!(
            "ISO: {} ({:.3} GiB, {} sectors)",
            d.path.display(),
            d.total_bytes as f64 / (1024.0 * 1024.0 * 1024.0),
            d.total_sectors
        );
        println!(
            "  volume_id={} serial={} ver={} vmode={} layer0={} layer1={}",
            d.volume_id,
            d.boot_serial.as_deref().unwrap_or("-"),
            d.disc_version.as_deref().unwrap_or("-"),
            d.video_mode.as_deref().unwrap_or("-"),
            d.layer0_sectors,
            d.layer1_sectors.map(|n| n.to_string()).unwrap_or_else(|| "none".to_string())
        );
    }
    if let Some(v) = source.volume_stats() {
        println!(
            "RoFS: v{}.{} obfuscated={} toc_rel={:#x} data_start={:#x} pages={} dirs={} files={} (compressed={})",
            v.version_major, v.version_minor, v.obfuscated_toc, v.toc_rel_sector,
            v.data_start_sector, v.toc_page_count, v.dir_count, v.file_count, v.compressed_file_count
        );
        println!(
            "  payload: {:.1} MiB stored / {:.1} MiB uncompressed",
            v.total_compressed_bytes as f64 / (1024.0 * 1024.0),
            v.total_uncompressed_bytes as f64 / (1024.0 * 1024.0)
        );
    }
    println!(
        "Catalog: {} car models ({} lod, {} open-top), {} courses, {} BGM tracks ({} race / {} menu)",
        catalog.cars.len(),
        catalog.car_lod.len(),
        catalog.open_top_cars.len(),
        catalog.courses.len(),
        catalog.bgm_tracks.len(),
        catalog.race_bgm_tracks.len(),
        catalog.menu_bgm_tracks.len()
    );
    let mut cam_summary = Vec::new();
    for cp in ["cameras/replay.cam", "cameras/start.cam", "cameras/attach.cam"] {
        if let Ok(bytes) = source.read_file(cp) {
            if let Ok(h) = parse_gtrc_header(&bytes) {
                let short = cp.strip_prefix("cameras/").unwrap_or(cp);
                cam_summary.push(format!("{short}:v{}/{}cam", h.version, h.camera_count));
            }
        }
    }
    if !cam_summary.is_empty() {
        println!("GTRC cameras: {}", cam_summary.join(", "));
    }
    let mut font_summary = Vec::new();
    for fp in ["font/race.fnt", "font/menu.fnt"] {
        if let Ok(b) = source.read_file(fp) {
            if let Ok(f) = Ft01Font::parse(&b) {
                let short = fp.strip_prefix("font/").unwrap_or(fp);
                font_summary.push(format!("{short}:{}f", f.faces.len()));
            }
        }
    }
    for kp in ["font/tw_menu.kf", "font/unicode.kf", "font/tw_race.kf"] {
        if let Ok(b) = source.read_file(kp) {
            if let Ok(k) = KnjiFont::parse(&b) {
                let short = kp.strip_prefix("font/").unwrap_or(kp);
                font_summary.push(format!("{short}:{}g", k.glyph_count()));
                break;
            }
        }
    }
    if !font_summary.is_empty() {
        println!("Disc fonts: {}", font_summary.join(", "));
    }
    let mut inst_summary = Vec::new();
    for ip in ["sound/gt4sys.ins", "sound/gt4count.ins", "sound/gt4race.ins"] {
        if let Ok(b) = source.read_file(ip) {
            if let Ok(bk) = InstBank::parse(&b, 22_050) {
                let short = ip.strip_prefix("sound/").unwrap_or(ip);
                inst_summary.push(format!("{short}:{}clips", bk.clips.len()));
            }
        }
    }
    if source.read_file("sound/roadnoiz.es").is_ok() {
        inst_summary.push("roadnoiz.es".to_string());
    }
    if !inst_summary.is_empty() {
        println!("Disc SFX banks: {}", inst_summary.join(", "));
    }
    if let Some(d) = source.disc_info() {
        let l0 = u64::from(d.layer0_sectors);
        if d.layer1_sectors.is_some() && d.total_sectors > l0 {
            let streams = scan_iso_pss_streams(&d.path, l0, d.total_sectors, 8);
            println!("PSS layer-1 scan: {} stream(s) detected", streams.len());
            for (i, st) in streams.iter().enumerate() {
                let res = match (st.width, st.height) {
                    (Some(w), Some(h)) => format!("{w}x{h}"),
                    _ => "unparsed-hdr".to_string(),
                };
                println!(
                    "  pss[{i}] sector={} off={:#x} video={} audio={} seq={}",
                    st.start_sector, st.byte_offset, st.has_video, st.has_audio, res
                );
            }
        }
    }
    if let Some(dir) = &catalog.specdb_dir {
        println!(
            "SpecDB: {} | GENERIC_CAR={} COURSE={} rtext={:?}",
            dir, catalog.specdb_cars.len(), catalog.specdb_courses.len(), catalog.rtext_files
        );
    }
    if let Some(db) = specdb {
        println!(
            "SpecDB decoded: {} cars, {} localized courses, {} events, {} licenses, {} missions, {} part catalogs",
            db.cars.len(),
            db.courses.len(),
            db.events.len(),
            db.licenses.len(),
            db.missions.len(),
            db.part_catalogs.len(),
        );
    }
    let mut by_top: BTreeMap<&str, (usize, u64, u64)> = BTreeMap::new();
    for p in source.list_paths() {
        let top = p.split('/').next().unwrap_or("");
        let (cs, us, _) = source.file_size(p).unwrap_or((0, 0, false));
        let e = by_top.entry(top).or_insert((0, 0, 0));
        e.0 += 1;
        e.1 += cs;
        e.2 += us;
    }
    println!("Top-level directories:");
    for (k, (cnt, cs, us)) in by_top {
        println!(
            "  {k:16} {cnt:6} files  {:7.1} MiB stored  {:7.1} MiB raw",
            cs as f64 / (1024.0 * 1024.0),
            us as f64 / (1024.0 * 1024.0)
        );
    }
}

fn run_test_career(catalog: &SimCatalog, specdb: Option<&SpecDatabase>) -> Result<(), String> {
    if catalog.cars.is_empty() {
        return Err("no cars in catalog".to_string());
    }
    let db = specdb.ok_or("SpecDB required for --test-career")?;
    let mut career = CareerState::default();
    assert_eq!(career.credits, 10_000, "starting credits should be 10,000");

    // 1. Verify weekly rotating used car lot has an affordable starter car.
    let lot_w0 = used_car_lot(career.day, Some(db), &catalog.cars);
    let lot_w1 = used_car_lot(career.day + 7, Some(db), &catalog.cars);
    if lot_w0.is_empty() || lot_w0[0].price_cr > 10_000 {
        return Err(format!("used car lot missing <=10,000 Cr starter: {:?}", lot_w0.first()));
    }
    if lot_w0[0].mileage_km == lot_w1[0].mileage_km && catalog.cars.len() > 3 {
        return Err("used car lot did not rotate across week boundary".to_string());
    }
    let starter = lot_w0[0].clone();
    career.buy_used_car(&starter).map_err(str::to_string)?;
    let starter_nm = car_display_name(Some(db), &starter.car_id, false, true);
    println!("Career step 1: bought {} for {} Cr ({} km), left {} Cr", starter_nm, starter.price_cr, starter.mileage_km, career.credits);

    // 2. GT Auto wash + oil change.
    career.gt_auto_wash().map_err(str::to_string)?;
    career.gt_auto_oil().map_err(str::to_string)?;

    // 3. Install aftermarket muffler or turbo from SpecDB and verify PS increases.
    career.credits += 15_000;
    let rec = db.car(&starter.car_id);
    let base_specs = resolve_car_specs(Some(db), &starter.car_id, Aabb::default(), WheelPlacement::default());
    let ps_before = base_specs
        .with_tuning(&career.active().unwrap().to_tuning_setup(rec, Some(db)))
        .horsepower_ps();
    let db_parts = rec.and_then(|r| db.part_catalogs.get(&r.label).map(Vec::as_slice));
    let turbo = resolve_part_offer(PartSlot::Turbo, 1, db_parts);
    let muf = resolve_part_offer(PartSlot::Muffler, 1, db_parts);
    career.buy_part(turbo).map_err(str::to_string)?;
    career.buy_part(muf).map_err(str::to_string)?;
    let ps_after = base_specs
        .with_tuning(&career.active().unwrap().to_tuning_setup(rec, Some(db)))
        .horsepower_ps();
    if ps_after <= ps_before {
        return Err(format!("expected tuned PS > base PS: {ps_before} -> {ps_after}"));
    }
    println!(
        "Career step 2-3: wash+oil+turbo({} Cr, db={})+muffler -> {} PS => {} PS",
        turbo.price_cr, turbo.from_db, ps_before, ps_after
    );

    // 4. Win first real SpecDB event in A-Spec, then second in B-Spec.
    let ev1 = db.events.first().ok_or("no SpecDB events decoded")?;
    let cr0 = career.credits;
    let pay1 = career.record_event_finish(ev1, 1, 6.2, 55, false, &catalog.cars, Some(db));
    if career.credits <= cr0 || career.aspec_points < 55 || career.event_trophies.get(&ev1.code) != Some(&1) {
        return Err("A-Spec event payout did not record properly".to_string());
    }
    println!(
        "Career step 4: A-Spec win {} -> +{} Cr (+{} bonus), A-Spec={}, prize={:?}",
        ev1.code, pay1.prize_cr, pay1.bonus_cr, career.aspec_points, pay1.prize_car_id
    );
    let ev2 = db.events.get(1).unwrap_or(ev1);
    let pay2 = career.record_event_finish(ev2, 1, 5.0, 0, true, &catalog.cars, Some(db));
    if pay2.bspec_gained <= 0.0 || career.bspec_skill <= 0.0 {
        return Err("B-Spec skill did not advance".to_string());
    }
    println!(
        "Career step 5: B-Spec win {} -> +{:.1} B-Spec skill (total {:.1}), garage={}, day={}",
        ev2.code, pay2.bspec_gained, career.bspec_skill, career.garage.len(), career.day
    );

    // 5. License + mission completion + save.json round-trip.
    if let Some(lic) = db.licenses.first() {
        let _ = career.record_license_finish(&lic.code, 1);
    }
    if let Some(mis) = db.missions.first() {
        let _ = career.record_mission_finish(&mis.code, true);
    }
    let mut sd = SaveData::default();
    sd.career = Some(career.clone());
    sd.keybinds.insert("nos".to_string(), "RSHIFT".to_string());
    let json = sd.to_json();
    let parsed = SaveData::from_json(&json).ok_or("save.json round-trip parse failed")?;
    if parsed.career.as_ref() != Some(&career) || parsed.keybinds.get("nos").map(String::as_str) != Some("RSHIFT") {
        return Err("save.json career/keybinds round-trip mismatch".to_string());
    }
    println!(
        "Career E2E PASSED! ({} events, {} licenses, {} missions, {} part catalogs, save JSON {} B)",
        db.events.len(),
        db.licenses.len(),
        db.missions.len(),
        db.part_catalogs.len(),
        json.len()
    );
    Ok(())
}

fn run_gtmode_shot(
    source: &AssetSource,
    pack_v2: Option<&PackV2Reader>,
    catalog: &SimCatalog,
    specdb: Option<&SpecDatabase>,
    cfg: &AppArgs,
    out_dir: &Path,
) -> Result<(), String> {
    if catalog.cars.is_empty() {
        return Err("no cars in catalog".to_string());
    }
    fs::create_dir_all(out_dir).map_err(|e| e.to_string())?;
    let w = cfg.width;
    let h = cfg.height;
    let zh = cfg.lang.unwrap_or(UiLang::Zh).resolve_zh();
    let aspect = w as f32 / h as f32;
    let (_win, gpu) = open_window_and_gfx("opengt4-gtshot", w, h, true, cfg.backend, Some(false))?;
    let font_cfg = resolve_font_config(cfg.font_path.as_deref());
    let mut renderer = Renderer::new_with_font(gpu, &font_cfg)?;
    load_disc_fonts_from_source(source, &mut renderer);
    renderer.render_scale = cfg
        .render_scale
        .unwrap_or_else(|| default_render_scale(renderer.gpu().caps().is_gles, w, h));

    let car_idx = cfg
        .car
        .as_ref()
        .and_then(|id| catalog.cars.iter().position(|c| c == id))
        .unwrap_or(0);
    let cid = catalog.cars[car_idx].clone();
    let sr_car = load_car_any(source, pack_v2, catalog, specdb, &cid, 0, cfg.prefer_lod)?;
    let sr_specs = resolve_car_specs(specdb, sr_car.name(), sr_car.bounds(), sr_car.wheels());
    let sr_h = sr_car.upload(&mut renderer, pack_v2);
    let (view, proj, eye, cars) = showroom_frame_params(sr_h, sr_car.bounds(), std::f32::consts::PI - 0.65, aspect);

    let mut career = CareerState::default();
    career.credits = 48_250;
    career.day = 12;
    career.aspec_points = 185;
    career.bspec_skill = 64.0;
    career.grant_prize_car(&cid);
    career.garage[0].mileage_km = 1_420.0;
    career.garage[0].oil_health = 0.85;
    career.garage[0].parts[PartSlot::Muffler as usize] = 1;
    if let Some(ev) = specdb.and_then(|d| d.events.first()) {
        career.event_trophies.insert(ev.code.clone(), 1);
    }
    let keybinds = KeyBindings::default();
    let mut ctrl = GtModeController::new(&catalog.cars, specdb, &career);
    let mut contour_cache = HashMap::new();
    let tag = if zh { "zh" } else { "en" };
    let mut ui_art = UiArt::load_from_source(source, &mut renderer, 640, 480);
    let mut world_map = WorldMapData::load_from_source(source, &mut renderer);
    println!(
        "UI gpb2 art loaded: has_any={} title_logo={} world_map_authentic={} buildings={}",
        ui_art.has_any(),
        ui_art.title_logo.is_some(),
        world_map.is_authentic,
        world_map.nodes.len()
    );

    // Capture Phase 3 Intro (PSS frame on ISO, disc splash on pack), Title Hub,
    // First-Time New-Player Guided World Map, and Prize Car Reveal!
    {
        let mut pss_sp = source.disc_info().and_then(|d| {
            if d.layer1_sectors.is_some() && d.total_sectors > u64::from(d.layer0_sectors) {
                let mut r = PssIntroReader::open_best_intro(&d.path, u64::from(d.layer0_sectors), d.total_sectors)?;
                let mut chosen = None;
                for step in 0..32 {
                    let f = r.next_iframe(if step == 0 { 4 } else { 1 })?;
                    let avg: u64 = f.rgba.chunks_exact(16).map(|p| (p[0] as u64 + p[1] as u64 + p[2] as u64) / 3).sum::<u64>()
                        / (f.rgba.len() / 16).max(1) as u64;
                    chosen = Some(f);
                    if avg >= 28 {
                        break;
                    }
                }
                let f = chosen?;
                let tex = renderer.create_ui_texture(f.width, f.height, &f.rgba, "pss_shot").ok()?;
                Some(UiSprite { tex, w: f.width, h: f.height })
            } else {
                None
            }
        });
        let out_intro = out_dir.join(format!("00_intro_{w}x{h}_{tag}.ppm"));
        renderer.render_race_to_ppm(w, h, view, proj, eye, &cars, &[], true, &out_intro, |hud| {
            draw_intro_screen(hud, w, h, pss_sp, &ui_art, 1.2, zh);
        })?;
        println!("Saved {}", out_intro.display());
        if let Some(sp) = pss_sp.take() {
            renderer.destroy_ui_texture(sp.tex);
        }

        let disc_serial = source
            .disc_info()
            .and_then(|d| d.boot_serial.clone())
            .unwrap_or_else(|| "LOCAL-PACK".to_string());
        let tst = TitleUiState {
            zh,
            selected: 0,
            pulse_t: 0.4,
            disc_serial: &disc_serial,
            car_count: catalog.cars.len(),
            course_count: catalog.courses.len(),
            muted: false,
            auto_tx: true,
            options_open: false,
            options_sel: 0,
        };
        let out_title = out_dir.join(format!("00_title_{w}x{h}_{tag}.ppm"));
        renderer.render_race_to_ppm(w, h, view, proj, eye, &cars, &[], true, &out_title, |hud| {
            draw_title_screen(hud, w, h, &ui_art, &tst);
        })?;
        println!("Saved {}", out_title.display());

        let sr_course = catalog.courses.first().cloned().unwrap_or_default();
        let sr_course_nm = course_display_name(specdb, &sr_course, zh);
        let sr_eng = specdb.and_then(|db| db.format_engine_summary(&cid));
        let sr_ui = ShowroomUiState {
            zh,
            selected_row: 2,
            mode: RaceMode::ArcadeRace,
            car_id: &cid,
            car_name: car_display_name(specdb, &cid, zh, false),
            car_short_name: car_display_name(specdb, &cid, zh, true),
            car_index: car_idx,
            car_count: catalog.cars.len(),
            paint_index: 0,
            paint_count: sr_car.paint_count(),
            paint_name: specdb.and_then(|db| db.paint_name(&cid, 0, zh)),
            paint_rgb: sr_car.paint_preview_rgb(),
            course_name: &sr_course_nm,
            course_index: 0,
            course_count: catalog.courses.len(),
            course_best_lap: None,
            laps: 3,
            auto_tx: true,
            difficulty: AiDifficulty::Normal,
            abs_enabled: true,
            tcs_enabled: true,
            specs: sr_specs,
            engine_summary: sr_eng.as_deref(),
            disc_serial: &disc_serial,
            status_msg: None,
            muted: false,
            gtmode_selected: false,
            car_filter_label: "ALL",
            course_filter_label: "ALL",
            course_contour: None,
        };
        let out_sr = out_dir.join(format!("00_showroom_{w}x{h}_{tag}.ppm"));
        renderer.render_race_to_ppm(w, h, view, proj, eye, &cars, &[], true, &out_sr, |hud| {
            draw_showroom_ui_with_art(hud, w, h, &sr_ui, Some(&ui_art));
        })?;
        println!("Saved {}", out_sr.display());

        let new_career = CareerState::default();
        let vw = logical_view_width(w, h);
        let mut new_ms = WorldMapState::default();
        if !new_ms.focus_by_id(&world_map, "UsedCarUSA", true, vw) {
            new_ms.focus_node(&world_map, 0, true, vw);
        }
        let new_hdr = WorldMapHeader {
            zh,
            credits: new_career.credits,
            day: new_career.day,
            active_car_label: "--",
            active_car_rgb: [0.15, 0.16, 0.18],
            has_active_car: false,
            garage_empty: true,
            toast: None,
        };
        let out_new = out_dir.join(format!("00_gt_map_newplayer_{w}x{h}_{tag}.ppm"));
        renderer.render_ui_to_ppm(w, h, &out_new, |hud| {
            draw_authentic_world_map(hud, w, h, &world_map, &new_ms, &ui_art, &new_hdr);
        })?;
        println!("Saved {}", out_new.display());

        let mut ext_ms = WorldMapState::default();
        if !ext_ms.focus_by_id(&world_map, "ExtremeHall", true, vw) {
            ext_ms.focus_node(&world_map, 0, true, vw);
        }
        let ext_hdr = WorldMapHeader {
            zh,
            credits: 100_000,
            day: 2,
            active_car_label: car_display_name(specdb, &cid, zh, true),
            active_car_rgb: sr_car.paint_preview_rgb(),
            has_active_car: true,
            garage_empty: false,
            toast: None,
        };
        let out_ext = out_dir.join(format!("00_gt_map_extreme_{w}x{h}_{tag}.ppm"));
        renderer.render_ui_to_ppm(w, h, &out_ext, |hud| {
            draw_authentic_world_map(hud, w, h, &world_map, &ext_ms, &ui_art, &ext_hdr);
        })?;
        println!("Saved {}", out_ext.display());

        let pst = PrizeRevealUiState {
            zh,
            car_name: car_display_name(specdb, &cid, zh, false),
            event_name: if zh { "星期日杯 — 冠军奖品车" } else { "Sunday Cup — Championship Prize" },
            specs: sr_specs,
            pulse_t: 0.4,
        };
        let out_prize = out_dir.join(format!("00_prize_reveal_{w}x{h}_{tag}.ppm"));
        renderer.render_race_to_ppm(w, h, view, proj, eye, &cars, &[], true, &out_prize, |hud| {
            draw_prize_reveal_screen(hud, w, h, &ui_art, &pst);
        })?;
        println!("Saved {}", out_prize.display());
    }

    let pages = [
        ("gt_home", GtSubPage::Home),
        ("gt_used", GtSubPage::UsedCars),
        ("gt_garage", GtSubPage::Garage),
        ("gt_tuning", GtSubPage::Tuning),
        ("gt_setup", GtSubPage::Setup),
        ("gt_events", GtSubPage::EventHall),
        ("gt_licenses", GtSubPage::Licenses),
    ];
    for (name, pg) in pages {
        ctrl.page = pg;
        ctrl.sel = 0;
        ctrl.tab = 0;
        ctrl.toast = None;
        let hi_c = ctrl.highlighted_course(specdb, &catalog.courses);
        let cpts = hi_c
            .as_deref()
            .map(|c| load_course_contour(&mut contour_cache, source, pack_v2, catalog, c))
            .unwrap_or_default();
        let mut buf = String::new();
        let frame = ctrl.build_frame(
            &career,
            &keybinds,
            &catalog.cars,
            &catalog.courses,
            specdb,
            Some(sr_specs),
            (!cpts.is_empty()).then_some(cpts.as_slice()),
            zh,
            &mut buf,
        );
        let out = out_dir.join(format!("{name}_{w}x{h}_{tag}.ppm"));
        if pg == GtSubPage::Home {
            let vw = logical_view_width(w, h);
            let mut home_ms = WorldMapState::default();
            if !home_ms.focus_by_id(&world_map, "Home", true, vw) {
                home_ms.focus_node(&world_map, 0, true, vw);
            }
            let hdr = WorldMapHeader {
                zh,
                credits: career.credits,
                day: career.day,
                active_car_label: car_display_name(specdb, &cid, zh, true),
                active_car_rgb: sr_car.paint_preview_rgb(),
                has_active_car: true,
                garage_empty: false,
                toast: None,
            };
            renderer.render_ui_to_ppm(w, h, &out, |hud| {
                draw_authentic_world_map(hud, w, h, &world_map, &home_ms, &ui_art, &hdr);
            })?;
        } else {
            renderer.render_race_to_ppm(w, h, view, proj, eye, &cars, &[], true, &out, |hud| {
                draw_gtmode_ui_with_art(hud, w, h, &frame, Some(&ui_art), false, 0.4);
            })?;
        }
        println!("Saved {}", out.display());
    }
    world_map.destroy(&mut renderer);
    ui_art.destroy(&mut renderer);

    // Also capture a B-Spec race frame on the first course (or --course).
    renderer.remove_car(sr_h);
    let course_idx = cfg
        .course
        .as_ref()
        .and_then(|id| catalog.courses.iter().position(|c| c == id))
        .unwrap_or(0);
    let course_id = &catalog.courses[course_idx];
    let (mut sess, handles) = build_race_session(
        source,
        pack_v2,
        catalog,
        specdb,
        &mut renderer,
        car_idx,
        0,
        course_id,
        RaceMode::ArcadeRace,
        AiDifficulty::Normal,
        3,
        true,
        true,
        true,
        zh,
        true,
        cfg.prefer_lod,
    )?;
    sess.bspec_order = Some((4, true));
    for _ in 0..90 {
        let _ = sess.update(1.0 / 60.0, DriveInput::default());
    }
    let (rcars, parts) = collect_race_render_ex(&sess, &handles, Some(&catalog.open_top_cars));
    let rview = sess.camera.view_matrix();
    let rproj = sess.camera.proj_matrix_with_far(aspect, renderer.draw_dist);
    let mut race_hud_art = RaceHudArt::load_from_source(source, &mut renderer);
    let extras = HudExtras {
        quality_label: renderer.quality.label(zh),
        race_hud: Some(&race_hud_art),
        ..Default::default()
    };
    let cur_scale = renderer.render_scale;
    let out_bs = out_dir.join(format!("gt_bspec_{w}x{h}_{tag}.ppm"));
    renderer.render_race_to_ppm(w, h, rview, rproj, sess.camera.eye, &rcars, &parts, false, &out_bs, |hud| {
        draw_race_hud_ex(hud, w, h, &sess, 0, true, None, cur_scale, zh, &extras);
        draw_bspec_hud(hud, w, h, 4, true, 2, zh);
    })?;
    race_hud_art.destroy(&mut renderer);
    println!("Saved {}", out_bs.display());
    Ok(())
}

/// Automated Phase 4 screenshot suite: pre-race grid flyover, interactive pit strategy popup,
/// authentic disc `REP4` replay TV camera, and upgraded tire-smoke / wet-spray VFX.
fn run_p4_shot(
    source: &AssetSource,
    pack_v2: Option<&PackV2Reader>,
    catalog: &SimCatalog,
    specdb: Option<&SpecDatabase>,
    cfg: &AppArgs,
    out_dir: &Path,
) -> Result<(), String> {
    if catalog.cars.is_empty() || catalog.courses.is_empty() {
        return Err("empty catalog".to_string());
    }
    fs::create_dir_all(out_dir).map_err(|e| e.to_string())?;
    let w = cfg.width;
    let h = cfg.height;
    let zh = cfg.lang.unwrap_or(UiLang::Zh).resolve_zh();
    let tag = if zh { "zh" } else { "en" };
    let aspect = w as f32 / h as f32;

    let (_win, gpu) = open_window_and_gfx("opengt4-p4shot", w, h, true, cfg.backend, Some(false))?;
    let font_cfg = resolve_font_config(cfg.font_path.as_deref());
    let mut renderer = Renderer::new_with_font(gpu, &font_cfg)?;
    load_disc_fonts_from_source(source, &mut renderer);
    if let Some(q) = cfg.quality {
        renderer.set_quality(q);
    }
    renderer.render_scale = cfg
        .render_scale
        .unwrap_or_else(|| default_render_scale(renderer.gpu().caps().is_gles, w, h));
    if let Some(dd) = cfg.draw_dist {
        renderer.draw_dist = dd;
    }
    let cur_scale = renderer.render_scale;
    let mut race_hud_art = RaceHudArt::load_from_source(source, &mut renderer);
    let extras = HudExtras {
        quality_label: renderer.quality.label(zh),
        race_hud: Some(&race_hud_art),
        ..Default::default()
    };

    let car_idx = cfg
        .car
        .as_ref()
        .and_then(|id| catalog.cars.iter().position(|c| c == id))
        .unwrap_or(0);
    let course_idx = cfg
        .course
        .as_ref()
        .and_then(|id| catalog.courses.iter().position(|c| c == id))
        .unwrap_or_else(|| find_default_course_idx(source, pack_v2, catalog));
    let course_id = catalog.courses[course_idx].clone();

    // 1. Pre-race Grid Flyover during Countdown (with Starting Grid Broadcast Card).
    let (mut sess, handles) = build_race_session(
        source,
        pack_v2,
        catalog,
        specdb,
        &mut renderer,
        car_idx,
        cfg.paint,
        &course_id,
        RaceMode::ArcadeRace,
        AiDifficulty::Normal,
        3,
        true,
        true,
        true,
        zh,
        false,
        cfg.prefer_lod,
    )?;
    sess.set_wear_fuel_enabled(true);
    for _ in 0..72 {
        let _ = sess.update(1.0 / 60.0, DriveInput { throttle: 0.6, ..Default::default() });
    }
    {
        let (rcars, parts) = collect_race_render_ex(&sess, &handles, Some(&catalog.open_top_cars));
        let rview = sess.camera.view_matrix();
        let rproj = sess.camera.proj_matrix_with_far(aspect, renderer.draw_dist);
        let out = out_dir.join(format!("p4_grid_flyover_{w}x{h}_{tag}.ppm"));
        renderer.render_race_to_ppm(w, h, rview, rproj, sess.camera.eye, &rcars, &parts, false, &out, |hud| {
            draw_race_hud_ex(hud, w, h, &sess, 0, true, None, cur_scale, zh, &extras);
        })?;
        println!("Saved {} (start_cam={})", out.display(), sess.start_cam.is_some());
    }

    // 2. Drive ~4.5 seconds (through GO! + hard acceleration + smoke/spray) to record replay & VFX.
    sess.bspec_order = Some((5, true));
    for step in 0..270 {
        let inp = DriveInput {
            throttle: 1.0,
            steer: if step > 180 && step < 225 { 0.85 } else { 0.0 },
            ..Default::default()
        };
        let _ = sess.update(1.0 / 60.0, inp);
    }
    sess.bspec_order = None;
    // Capture live driving VFX frame (wet spray on wet courses or tire smoke on dry).
    {
        renderer.tunnel_factor = sess.player_tunnel;
        renderer.exposure_boost = if renderer.env.sky_mode <= 1 {
            sess.tunnel_exposure
        } else {
            sess.tunnel_exposure * 0.25
        };
        let (rcars, parts) = collect_race_render_ex(&sess, &handles, Some(&catalog.open_top_cars));
        let rview = sess.camera.view_matrix();
        let rproj = sess.camera.proj_matrix_with_far(aspect, renderer.draw_dist);
        let vfx_extras = HudExtras {
            sun_screen: if renderer.env.sky_mode <= 1 && renderer.env.sun_intensity > 0.1 {
                project_sun_screen(rview, rproj, sess.camera.eye, renderer.env.sun_dir, w, h)
            } else {
                None
            },
            ..extras
        };
        let out = out_dir.join(format!("p4_vfx_{course_id}_{w}x{h}_{tag}.ppm"));
        renderer.render_race_to_ppm(w, h, rview, rproj, sess.camera.eye, &rcars, &parts, false, &out, |hud| {
            draw_race_hud_ex(hud, w, h, &sess, 0, true, None, cur_scale, zh, &vfx_extras);
        })?;
        println!(
            "Saved {} (particles={}, tunnel={:.2}, skids={})",
            out.display(),
            parts.len(),
            sess.player_tunnel,
            sess.skidmarks.len()
        );
    }
    // 2b. Bumper-camera live rearview mirror capture (works on Handheld via 160x48 alternating RT).
    {
        let prev_mode = sess.camera.mode;
        sess.camera.mode = RaceCameraMode::Bumper;
        let ps = sess.player().state;
        sess.camera.snap_to(&ps);
        let mirror_drawn = prepare_mirror_pose(&mut renderer, &sess);
        let (rcars, parts) = collect_race_render_ex(&sess, &handles, Some(&catalog.open_top_cars));
        let rview = sess.camera.view_matrix();
        let rproj = sess.camera.proj_matrix_with_far(aspect, renderer.draw_dist);
        let m_extras = HudExtras {
            mirror_on: renderer.mirror_enabled,
            mirror_rect: mirror_drawn.then(|| mirror_rect_px(w, h)),
            sun_screen: if renderer.env.sky_mode <= 1 && renderer.env.sun_intensity > 0.1 {
                project_sun_screen(rview, rproj, sess.camera.eye, renderer.env.sun_dir, w, h)
            } else {
                None
            },
            ..extras
        };
        let out = out_dir.join(format!("p4_mirror_{course_id}_{w}x{h}_{tag}.ppm"));
        renderer.render_race_to_ppm(w, h, rview, rproj, sess.camera.eye, &rcars, &parts, false, &out, |hud| {
            draw_race_hud_ex(hud, w, h, &sess, 0, true, None, cur_scale, zh, &m_extras);
        })?;
        println!("Saved {} (mirror_drawn={mirror_drawn})", out.display());
        sess.camera.mode = prev_mode;
        sess.camera.snap_to(&ps);
        renderer.mirror_pose = None;
    }

    // 3. Interactive Pit Strategy Popup (tire compound + fuel top-up selector).
    sess.racers[sess.player_idx].state.fuel = 0.42;
    sess.racers[sess.player_idx].state.tire_wear = [0.64, 0.58, 0.52, 0.55];
    sess.open_pit_menu();
    sess.pit_menu.tire_idx = 5; // Racing Medium
    sess.pit_menu.fuel_idx = 2; // +50%
    {
        let (rcars, parts) = collect_race_render_ex(&sess, &handles, Some(&catalog.open_top_cars));
        let rview = sess.camera.view_matrix();
        let rproj = sess.camera.proj_matrix_with_far(aspect, renderer.draw_dist);
        let out = out_dir.join(format!("p4_pit_popup_{w}x{h}_{tag}.ppm"));
        renderer.render_race_to_ppm(w, h, rview, rproj, sess.camera.eye, &rcars, &parts, false, &out, |hud| {
            draw_race_hud_ex(hud, w, h, &sess, 0, true, None, cur_scale, zh, &extras);
        })?;
        println!("Saved {}", out.display());
    }
    // Verify pit confirmation mutates compound + fuel + wear cleanly.
    let confirmed = sess.confirm_pit_menu(zh);
    println!(
        "Pit confirm={confirmed} compound={} fuel={:.2} service_t={:.1}s",
        sess.player().specs.tire_compound.label(false),
        sess.player().state.fuel,
        sess.pit_menu.service_timer
    );

    // 4. Authentic Disc REP4 Replay TV Broadcast Camera angle.
    let rep4_cnt = sess.rep4.as_ref().map_or(0, |b| b.cameras.len());
    let pi = sess.player_idx;
    let car_names: Vec<String> = sess.racers.iter().map(|r| r.display_name.clone()).collect();
    let gpu_slots: Vec<usize> = sess.racers.iter().map(|r| r.gpu_slot).collect();
    let open_flags: Vec<bool> = sess
        .racers
        .iter()
        .map(|r| is_open_top_car(&r.car_id, Some(&catalog.open_top_cars)))
        .collect();
    let cname = sess.course_name;
    let rw = sess.runway;
    let mut player = ReplayPlayer::new(sess.replay, pi).with_rep4(sess.rep4);
    player.cursor_t = (player.recording.duration() * 0.72).max(0.1);
    if let Some(fr) = player.recording.sample_at(player.cursor_t) {
        let tc = player.target_car.min(fr.cars.len().saturating_sub(1));
        let (eye, tgt, fov) = player.camera(&rw, &fr.cars[tc]);
        let view = GfxMat4::look_at(eye, tgt, [0.0, 1.0, 0.0]);
        let proj = GfxMat4::perspective(fov.to_radians(), aspect, 0.25, renderer.draw_dist);
        let rcars: Vec<CarRender> = fr
            .cars
            .iter()
            .enumerate()
            .filter_map(|(i, c)| {
                let &slot = gpu_slots.get(i)?;
                let &h_car = handles.get(slot)?;
                Some(CarRender {
                    handle: h_car,
                    body_matrix: c.body_matrix(),
                    shadow_matrix: c.shadow_matrix(),
                    steer_rad: -c.steer,
                    wheel_spin_rad: c.wheel_spin,
                    braking: c.braking,
                    reversing: c.gear < 0,
                    afterfire: c.afterfire,
                    brake_heat: if c.braking { 0.65 } else { 0.0 },
                    is_hero: i == tc,
                    pace_strobe: 0.0,
                    ghost: false,
                    show_driver: open_flags.get(i).copied().unwrap_or(false),
                    driver_lean: c.lat_g * 0.08,
                    hidden: false,
                })
            })
            .collect();
        let cam_lbl = if player.rep4.is_some() {
            format!("{} [REP4]", player.cam_mode.label(zh))
        } else {
            player.cam_mode.label(zh).to_string()
        };
        let out = out_dir.join(format!("p4_rep4_replay_{w}x{h}_{tag}.ppm"));
        let car_nm = car_names.get(tc).cloned().unwrap_or_default();
        renderer.render_race_to_ppm(w, h, view, proj, eye, &rcars, &[], false, &out, |hud| {
            draw_replay_hud(
                hud,
                w,
                h,
                &cname,
                &car_nm,
                tc,
                fr.cars.len(),
                &cam_lbl,
                player.cursor_t,
                player.recording.duration(),
                player.speed(),
                false,
                None,
                zh,
                Some(&race_hud_art),
            );
        })?;
        println!("Saved {} (rep4_cams={rep4_cnt}, fov={fov:.1})", out.display());
    }
    race_hud_art.destroy(&mut renderer);
    Ok(())
}
