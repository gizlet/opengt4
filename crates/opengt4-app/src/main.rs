//! `opengt4` CLI entrypoint: disc inspection, local handheld asset packing,
//! headless stats, offscreen PPM capture, and interactive 3D viewer.

use std::collections::BTreeMap;
use std::env;
use std::path::{Path, PathBuf};
use std::process;
use std::time::Instant;

use opengt4_formats::mdls::{self, SceneMesh};
use opengt4_formats::AssetSource;
use opengt4_gfx::gl::Gl;
use opengt4_gfx::sdl::*;
use opengt4_gfx::{Renderer, ShadingMode};
use opengt4_pack::{self, PackMode, PackOptions};
use opengt4_sim::{CameraMode, SimCatalog, ViewerCamera};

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

VIEWER / INSPECT OPTIONS:
  --iso <FILE>              Read-only ISO9660/DVD-9 disc image
  --vol <FILE>              Read-only standalone RoFS v3.1 .VOL archive
  --data <DIR>              Unpacked or locally packed data directory
  --info                    Print disc, volume, directory, and SpecDB summary
  --list-cars               Print discovered car asset IDs
  --list-courses            Print discovered course asset IDs
  --car <ID>                Load a car model (default: first discovered car)
  --course <ID>             Load a course model
  --lod                     Prefer car/lod/<ID> over car/menu/<ID>
  --all-parts               Load all MDLS slots in a CAR4 file
  --shading <MODE>          textured | clay | normals | wireframe (default: textured)
  --width <PX>              Viewport width (default: 1280)
  --height <PX>             Viewport height (default: 720)
  --cam <X,Y,Z,YAW,PITCH>   Override free-fly camera (degrees)
  --orbit <YAW,PITCH,DIST>  Override orbit camera (degrees, meters)
  --headless-stats          Parse scene, print geometry/texture stats, and exit
  --screenshot <FILE.ppm>   Render one frame offscreen to binary PPM and exit

PACK OPTIONS:
  --input <FILE|DIR>        Source ISO, .VOL, or directory
  --output <DIR>            Output directory for personal handheld pack
  --mode <MODE>             standalone | subset (default: standalone)
  --car <ID>                Include only specified car(s) (repeatable; implies subset)
  --course <ID>             Include only specified course(s) (repeatable; implies subset)
  --include-bgm             Include bgm/ and music/ audio
  --include-narration       Include narration/ audio
  --no-sound                Exclude sound/ SFX
  --no-lod                  Exclude car/lod/
  --no-wheels               Exclude wheel/, tire/, wing/
  --no-ui                   Exclude UI/font/menu/project assets
  --max-tex <DIM>           Target max texture dimension recorded for M3 (default: 512)"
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
            "--mode" => {
                i += 1;
                let m = args.get(i).ok_or("--mode requires standalone|subset")?;
                opts.mode = match m.as_str() {
                    "standalone" => PackMode::Standalone,
                    "subset" => PackMode::Subset,
                    other => return Err(format!("unknown pack mode: {other}")),
                };
            }
            "--car" => {
                i += 1;
                opts.cars
                    .push(args.get(i).ok_or("--car requires an ID")?.clone());
            }
            "--course" => {
                i += 1;
                opts.courses
                    .push(args.get(i).ok_or("--course requires an ID")?.clone());
            }
            "--include-bgm" => opts.include_bgm = true,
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
                    .map_err(|_| "invalid --max-tex value")?;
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
        if total > 0 && (done % 500 == 0 || done == total) {
            println!("  [{done}/{total}] {rel}");
        }
    })
    .map_err(|e| e.to_string())?;

    println!(
        "Packed {} files ({:.2} MiB written, {} skipped) to {} in {:.2}s",
        report.files_written,
        report.output_bytes as f64 / (1024.0 * 1024.0),
        report.files_skipped,
        output.display(),
        t0.elapsed().as_secs_f64()
    );
    Ok(())
}

#[derive(Default)]
struct AppArgs {
    iso: Option<PathBuf>,
    vol: Option<PathBuf>,
    data: Option<PathBuf>,
    info: bool,
    list_cars: bool,
    list_courses: bool,
    car: Option<String>,
    course: Option<String>,
    prefer_lod: bool,
    all_parts: bool,
    shading: Option<ShadingMode>,
    width: i32,
    height: i32,
    cam: Option<String>,
    orbit: Option<(f32, f32, f32)>,
    headless_stats: bool,
    screenshot: Option<PathBuf>,
}

fn parse_app_args(args: &[String]) -> Result<AppArgs, String> {
    let mut cfg = AppArgs {
        width: 1280,
        height: 720,
        ..Default::default()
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
            "--lod" => cfg.prefer_lod = true,
            "--all-parts" => cfg.all_parts = true,
            "--shading" => {
                i += 1;
                let s = args.get(i).ok_or("--shading requires a mode")?;
                cfg.shading = Some(match s.as_str() {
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
            other => return Err(format!("unknown argument: {other}")),
        }
        i += 1;
    }
    Ok(cfg)
}

fn run_app(args: &[String]) -> Result<(), String> {
    let cfg = parse_app_args(args)?;
    let source = if let Some(p) = &cfg.iso {
        AssetSource::open_iso(p).map_err(|e| e.to_string())?
    } else if let Some(p) = &cfg.vol {
        AssetSource::open_volume(p).map_err(|e| e.to_string())?
    } else if let Some(p) = &cfg.data {
        if opengt4_pack::is_packed_dir(p) {
            eprintln!("Detected packed dataset at {}", p.display());
        }
        AssetSource::open_dir(p).map_err(|e| e.to_string())?
    } else {
        return Err("provide one of --iso <FILE>, --vol <FILE>, or --data <DIR>".to_string());
    };

    let catalog = SimCatalog::from_source(&source).map_err(|e| e.to_string())?;

    if cfg.info {
        print_info(&source, &catalog);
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

    let (mut viewing_course, mut list_idx) = if let Some(cid) = &cfg.course {
        let pos = catalog
            .courses
            .iter()
            .position(|x| x == cid)
            .ok_or_else(|| format!("course '{cid}' not found (try --list-courses)"))?;
        (true, pos)
    } else if let Some(vid) = &cfg.car {
        let pos = catalog
            .cars
            .iter()
            .position(|x| x == vid)
            .ok_or_else(|| format!("car '{vid}' not found (try --list-cars)"))?;
        (false, pos)
    } else if !catalog.cars.is_empty() {
        (false, 0)
    } else if !catalog.courses.is_empty() {
        (true, 0)
    } else {
        return Err("no car or course assets found in source".to_string());
    };

    let scene = load_target(
        &source,
        &catalog,
        viewing_course,
        list_idx,
        cfg.prefer_lod,
        cfg.all_parts,
    )?;

    if cfg.headless_stats {
        print_scene_stats(&scene);
        return Ok(());
    }

    let hidden = cfg.screenshot.is_some();
    let title = format!("opengt4 — {}", scene.name);
    let mut win = SdlWindow::new(&title, cfg.width, cfg.height, hidden)?;
    let gl = Gl::load(&win)?;
    let mut renderer = Renderer::new(gl, win.is_gles)?;
    if let Some(m) = cfg.shading {
        renderer.shading = m;
    }

    let mut camera = ViewerCamera::default();
    camera.frame_bounds(scene.bounds, scene.is_course);
    apply_cam_overrides(&mut camera, &cfg)?;
    renderer.upload_scene(&scene);
    print_scene_stats(&scene);
    println!(
        "Uploaded: {} draw calls, {:.2} MiB decoded textures",
        renderer.draw_call_count(),
        renderer.vram_texture_bytes() as f64 / (1024.0 * 1024.0)
    );

    if let Some(out) = &cfg.screenshot {
        let aspect = cfg.width as f32 / cfg.height as f32;
        renderer.render_to_ppm(
            cfg.width,
            cfg.height,
            camera.view_matrix(),
            camera.proj_matrix(aspect),
            camera.eye(),
            out,
        )?;
        println!("Saved screenshot to {}", out.display());
        return Ok(());
    }

    let mut keys = [false; 512];
    let mut dragging = false;
    let mut last_t = win.now_sec();
    let mut running = true;
    let mut current_name = scene.name.clone();
    let mut current_bounds = scene.bounds;
    let mut prev_lb = false;
    let mut prev_rb = false;

    while running {
        let now = win.now_sec();
        let dt = (now - last_t).clamp(0.0005, 0.1) as f32;
        last_t = now;
        let mut step_delta: i32 = 0;

        while let Some(ev) = win.poll_event() {
            match ev.kind() {
                SDL_QUIT => running = false,
                SDL_WINDOWEVENT => {
                    let we = ev.window_event();
                    if we == SDL_WINDOWEVENT_RESIZED || we == SDL_WINDOWEVENT_SIZE_CHANGED {
                        let _ = ev.window_data();
                    }
                }
                SDL_KEYDOWN => {
                    let sc = ev.scancode();
                    if sc < keys.len() {
                        let was = keys[sc];
                        keys[sc] = true;
                        if !was {
                            match sc {
                                SCANCODE_ESCAPE => running = false,
                                SCANCODE_F => camera.toggle_mode(),
                                SCANCODE_C => camera.frame_bounds(current_bounds, viewing_course),
                                SCANCODE_T => {
                                    renderer.shading = renderer.shading.next();
                                    win.set_title(&format!(
                                        "opengt4 — {} [{}]",
                                        current_name,
                                        renderer.shading.label()
                                    ));
                                }
                                SCANCODE_LEFTBRACKET => step_delta -= 1,
                                SCANCODE_RIGHTBRACKET => step_delta += 1,
                                _ => {}
                            }
                        }
                    }
                }
                SDL_KEYUP => {
                    let sc = ev.scancode();
                    if sc < keys.len() {
                        keys[sc] = false;
                    }
                }
                SDL_MOUSEBUTTONDOWN => {
                    if ev.mouse_button() == 1 {
                        dragging = true;
                    }
                }
                SDL_MOUSEBUTTONUP => {
                    if ev.mouse_button() == 1 {
                        dragging = false;
                    }
                }
                SDL_MOUSEMOTION => {
                    if dragging || (ev.mouse_state() & 1) != 0 {
                        let (dx, dy) = ev.mouse_rel();
                        camera.orbit(-dx as f32 * 0.007, dy as f32 * 0.007);
                    }
                }
                SDL_MOUSEWHEEL => {
                    let wy = ev.wheel_y();
                    if wy > 0 {
                        camera.zoom(0.86);
                    } else if wy < 0 {
                        camera.zoom(1.16);
                    }
                }
                SDL_CONTROLLERDEVICEADDED => {
                    win.try_open_controller(ev.controller_which());
                }
                _ => {}
            }
        }

        if win.button(SDL_CONTROLLER_BUTTON_BACK) && win.button(SDL_CONTROLLER_BUTTON_START) {
            running = false;
        }
        let lb = win.button(SDL_CONTROLLER_BUTTON_LEFTSHOULDER);
        let rb = win.button(SDL_CONTROLLER_BUTTON_RIGHTSHOULDER);
        if lb && !prev_lb {
            step_delta -= 1;
        }
        if rb && !prev_rb {
            step_delta += 1;
        }
        prev_lb = lb;
        prev_rb = rb;

        if step_delta != 0 {
            let len = if viewing_course {
                catalog.courses.len()
            } else {
                catalog.cars.len()
            };
            if len > 1 {
                let next = ((list_idx as i64 + step_delta as i64).rem_euclid(len as i64)) as usize;
                if let Ok(next_scene) = load_target(
                    &source,
                    &catalog,
                    viewing_course,
                    next,
                    cfg.prefer_lod,
                    cfg.all_parts,
                ) {
                    list_idx = next;
                    viewing_course = next_scene.is_course;
                    current_name = next_scene.name.clone();
                    current_bounds = next_scene.bounds;
                    camera.frame_bounds(current_bounds, viewing_course);
                    renderer.upload_scene(&next_scene);
                    win.set_title(&format!(
                        "opengt4 — {} [{}]",
                        current_name,
                        renderer.shading.label()
                    ));
                }
            }
        }

        let rx = win.axis(SDL_CONTROLLER_AXIS_RIGHTX);
        let ry = win.axis(SDL_CONTROLLER_AXIS_RIGHTY);
        let lx = win.axis(SDL_CONTROLLER_AXIS_LEFTX);
        let ly = win.axis(SDL_CONTROLLER_AXIS_LEFTY);

        let yaw_in = (if keys[SCANCODE_LEFT] { 1.0 } else { 0.0 })
            - (if keys[SCANCODE_RIGHT] { 1.0 } else { 0.0 })
            - rx;
        let pitch_in = (if keys[SCANCODE_UP] { 1.0 } else { 0.0 })
            - (if keys[SCANCODE_DOWN] { 1.0 } else { 0.0 })
            - ry;
        if yaw_in != 0.0 || pitch_in != 0.0 {
            camera.orbit(yaw_in * 1.8 * dt, pitch_in * 1.5 * dt);
        }

        match camera.mode {
            CameraMode::Orbit => {
                let fwd = (if keys[SCANCODE_W] { 1.0 } else { 0.0 })
                    - (if keys[SCANCODE_S] { 1.0 } else { 0.0 })
                    - ly;
                if fwd != 0.0 {
                    camera.zoom((1.0 - fwd * 1.6 * dt).clamp(0.5, 1.5));
                }
                let strafe = (if keys[SCANCODE_A] { 1.0 } else { 0.0 })
                    - (if keys[SCANCODE_D] { 1.0 } else { 0.0 })
                    - lx;
                if strafe != 0.0 {
                    camera.orbit(strafe * 1.8 * dt, 0.0);
                }
            }
            CameraMode::FreeFly => {
                let fwd = (if keys[SCANCODE_W] { 1.0 } else { 0.0 })
                    - (if keys[SCANCODE_S] { 1.0 } else { 0.0 })
                    - ly;
                let right = (if keys[SCANCODE_D] { 1.0 } else { 0.0 })
                    - (if keys[SCANCODE_A] { 1.0 } else { 0.0 })
                    + lx;
                let up = (if keys[SCANCODE_E] { 1.0 } else { 0.0 })
                    - (if keys[SCANCODE_Q] { 1.0 } else { 0.0 });
                let base_speed = if viewing_course { 60.0 } else { 4.0 };
                let mult = if keys[SCANCODE_LSHIFT] { 3.5 } else { 1.0 };
                camera.move_free(fwd, right, up, base_speed * mult * dt);
            }
        }

        let (dw, dh) = win.drawable_size();
        let aspect = dw as f32 / dh as f32;
        renderer.render(dw, dh, camera.view_matrix(), camera.proj_matrix(aspect), camera.eye());
        win.swap();
        win.delay_ms(1);
    }

    Ok(())
}

fn apply_cam_overrides(camera: &mut ViewerCamera, cfg: &AppArgs) -> Result<(), String> {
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
    Ok(())
}

fn load_target(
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
        let path = catalog
            .course_path(source, id)
            .ok_or_else(|| format!("missing course asset: {id}"))?;
        let bytes = source.read_file(&path).map_err(|e| e.to_string())?;
        mdls::parse_course(&path, &bytes).map_err(|e| e.to_string())?
    } else {
        let id = &catalog.cars[idx];
        let path = catalog
            .car_path(source, id, prefer_lod)
            .ok_or_else(|| format!("missing car asset: {id}"))?;
        let bytes = source.read_file(&path).map_err(|e| e.to_string())?;
        mdls::parse_car4(&path, &bytes, all_parts).map_err(|e| e.to_string())?
    };
    eprintln!(
        "Loaded {} in {:.1} ms",
        scene.name,
        t0.elapsed().as_secs_f64() * 1000.0
    );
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
        sz[0],
        sz[1],
        sz[2],
        c[0],
        c[1],
        c[2],
        scene.bounds.radius()
    );
}

fn print_info(source: &AssetSource, catalog: &SimCatalog) {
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
            d.layer1_sectors
                .map(|n| n.to_string())
                .unwrap_or_else(|| "none".to_string())
        );
    }
    if let Some(v) = source.volume_stats() {
        println!(
            "RoFS: v{}.{} obfuscated={} toc_rel={:#x} data_start={:#x} pages={} dirs={} files={} (compressed={})",
            v.version_major,
            v.version_minor,
            v.obfuscated_toc,
            v.toc_rel_sector,
            v.data_start_sector,
            v.toc_page_count,
            v.dir_count,
            v.file_count,
            v.compressed_file_count
        );
        println!(
            "  payload: {:.1} MiB stored / {:.1} MiB uncompressed",
            v.total_compressed_bytes as f64 / (1024.0 * 1024.0),
            v.total_uncompressed_bytes as f64 / (1024.0 * 1024.0)
        );
    }
    println!(
        "Catalog: {} car models ({} lod), {} courses",
        catalog.cars.len(),
        catalog.car_lod.len(),
        catalog.courses.len()
    );
    if let Some(dir) = &catalog.specdb_dir {
        println!(
            "SpecDB: {} | GENERIC_CAR={} COURSE={} rtext={:?}",
            dir,
            catalog.specdb_cars.len(),
            catalog.specdb_courses.len(),
            catalog.rtext_files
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
