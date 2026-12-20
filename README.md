# opengt4

Clean-room, pure-Rust reimplementation of the PS2-era `RoFS` / `MDLS` / `Tex1` / `SpecDB` racing engine architecture, targeting Gizlet ARM64 handhelds (RK3326 / H700 / A133P with OpenGL ES 3.0 + KMSDRM via Gizlet OS Runtime 1) and macOS desktop (OpenGL 3.3 Core).

> **Disclaimer**: `opengt4` is an independent, unofficial open-source project and is **not** affiliated with, endorsed by, or sponsored by Sony Interactive Entertainment, Polyphony Digital, or any automotive manufacturer.

## Clean-Room & IP Policy

- **100% pure Rust clean-room implementation**: no PS2 console emulation, no PS2 BIOS, no execution or static recompilation of original disc executables (e.g. ELF bootloaders or `CORE.GT4`), and no proprietary or copied third-party code.
- **Zero copyrighted assets in this repository**: no `.iso`, `.vol`, `.gt4`, `.img`, `.irx`, `.elf`, `.car`, `.crs`, `.dbt`, `.idi`, `.sdb`, `.rt2`, `.ads`, `.pss`, `.ad`, packed artifacts, or screenshots of copyrighted assets are stored here (enforced by `.gitignore` and `cargo test --test repo_hygiene`).
- **Bring your own disc**: users must supply their own legally owned disc image at runtime via `--iso` (or an unpacked/locally packed directory via `--data`). This project distributes **only** original engine source/binaries — never game assets or pre-baked packs.

## Architecture

| Crate | Responsibility |
| --- | --- |
| `opengt4-formats` | Pure-Rust parsers and math: ISO9660/DVD-9 reader, `RoFS` v3.1 B-tree volume VFS (`PS2ZIP` raw deflate), `SpecDB` (`GTID` / `GTST` / `GTDB` index) & `RText` (`RT03`), PS2 GS virtual-VRAM `Tex1` decoder (`PSMCT32` transfer + `PSMT8` / `PSMT4` CLUT unswizzle + translucent alpha classification), `MDLS` + `VIF` (incl. `STMOD` offset/difference modes & strip unpacking), `CAR4` + `Pat0` factory paint variations & wheel-arch estimation, `RNW4` track collision/ribbon/walls, and PS2 `SShd`/`SSbd` (`.ads`) VAG ADPCM decoder |
| `opengt4-sim` | Data-driven catalog/state (zero hardcoded content glue), fixed-substep 4-wheel/bicycle vehicle physics (`AT`/`MT` 6-speed gearbox, slip/drift, surface grip, `RNW4` ground & wall collision), 6-car race session state machine (`ArcadeRace` / `TimeTrial` / `FreeRun`), curvature-based AI opponents, spring-damped chase/hood/bumper cameras, and tire smoke/dust particles |
| `opengt4-pack` | Offline local handheld asset packer (`opengt4 pack`): v1 produces standalone or subset directories with `.opengt4/pack.json` (omitting FMVs and optional bulky BGM/narration) for direct `--data` playback; v2 adds ETC2/EAC textures (`.og4tex`), pre-decoded meshes (`.og4msh`), and compact indexes (`.og4idx`) |
| `opengt4-gfx` | Backend-agnostic `game-kit-gfx` RHI renderer (OpenGL 3.3 Core / GLES 3.0 / Vulkan 1.3 via `GAME_KIT_GFX_BACKEND=vk\|gl`, shaders authored once in WGSL under `shaders/`) and `game-kit-host` SDL2 window/input/audio layer (from [`gizlet/game-kit`](https://github.com/gizlet/game-kit), linked on macOS, `dlopen("libSDL2-2.0.so.0")` on Linux), batched renderer (horizon sky gradient, glossy car clearcoat/Fresnel, procedural 4-wheel rig, contact shadows, brake-light glow, translucent course decals), single-draw-call batched 2D HUD renderer with embedded 5×7 font, and 44.1 kHz pure-Rust stereo software mixer (RPM engine synth, wind/tire/gravel SFX, looping `.ads` BGM) |
| `opengt4-app` | `opengt4` CLI binary (`--iso`, `--vol`, `--data`, `--race`, `--time-trial`, `--free-run`, `--viewer`, `--car`, `--course`, `--paint`, `--laps`, `--mt`, `--info`, `--list-cars`, `--list-courses`, `--smoke-catalog`, `--test-drive`, `--screenshot`), interactive Showroom & Arcade Race loop, and automated hygiene/architecture tests |

## Roadmap

- **M0**: Repository bootstrap, 5-crate workspace, `.gitignore` + `repo_hygiene` + `zero_glue_architecture_audit`.
- **M1**: ISO/RoFS VFS, `SpecDB` index, `Tex1` PS2 GS texture decoding, `MDLS`/`VIF` car & course mesh loading, dual GL 3.3 / GLES 3.0 renderer, interactive viewer & `--screenshot`, ARM64 cross-compilation.
- **M2**: Full `MDLS` render command bytecode (exact texture/material binding, LOD, brake discs, `Pat0` paint variations, `Vls0` culling), course collision, `SpecDB`-driven 4-wheel vehicle physics, HUD & gamepad controls.
- **M3**: Data-driven Arcade mode UI, AI opponents, PS2 ADPCM audio & engine synthesis, `opengt4 pack` offline handheld optimizer, Gizlet Schema 5 local ISO slot integration.
- **M4**: `Adhoc` bytecode VM for career/GT mode, tuning/garage/saves, multi-region disc & mod compatibility.
- **M5**: Extended visual effects (reflections, mirrors, shadows, smoke, `.pss` playback) and optional compatibility hooks for sibling `RoFS` titles.

## Building & Running

### macOS (Apple Silicon / Intel)

Install SDL2 (`brew install sdl2`), then:

```bash
cargo test --workspace
# Open the interactive 3D Showroom (pick mode, car, Pat0 paint, course, laps, AT/MT)
cargo run --release -p opengt4-app -- --iso /path/to/disc.iso
# Jump straight into a 6-car arcade race
cargo run --release -p opengt4-app -- --iso /path/to/disc.iso --race --car <CAR_ID> --course <COURSE_ID>
# Inspect disc catalog or single-asset 3D viewer
cargo run --release -p opengt4-app -- --iso /path/to/disc.iso --info
cargo run --release -p opengt4-app -- --iso /path/to/disc.iso --list-cars
cargo run --release -p opengt4-app -- --iso /path/to/disc.iso --viewer --car <CAR_ID>
```

### Verify the license catalog

Run `opengt4 --data <PACK> --test-licenses` or `opengt4 --iso <DISC> --test-licenses` without a display or a saved career. The check traverses seven tabs, launches each test from the menu, drives the first second, then verifies the restart. On the matching braking courses it also accelerates and stops inside the box. For a matching guide lap it checks that the lead car is scheduled to cross the finish before the gold limit. The report counts exact car and course matches separately so that a subset pack can be audited for substitutions.

The lead car follows a generated route on the collision mesh. Its speed varies with curvature, acceleration and braking, and the schedule keeps an 18 m head start at the gold time. Retries reuse the route. Passing the guide or making contact still disqualifies the player. When the engine cannot construct a connected path it falls back to ordinary opponent driving, which the check flags on matching courses.

The reader combines the three minute/second pairs with their millisecond fields. Two-target challenges treat a clean finish as bronze. Rolling starts use the recorded speed at the timed gate. If an interpolated gate falls outside the road mesh, a supported, aligned section slot can replace it. The finish gate stays fixed. The license check verifies that each matching start has a drivable surface. Missing course sections fall back to a matching driving line or an estimated distance. Unmarked cone fields use a stop bay beyond the last obstacle. The check does not certify complete laps or visual fidelity.

### Build a full personal pack

```bash
cargo run --locked --release -p opengt4-app -- pack --input /path/to/disc.iso --output /path/to/new-directory --preset full --bgm-limit 8
```

This v2 preset includes every available car and all license courses referenced by the disc, including short practice pads and braking lanes. Explicit `--car` or `--course` selections take priority. The music limit is optional. Use the resulting directory with `--data`, or as the mounted data directory for your own handheld. Keep the pack private.

On compact open practice pads with incomplete routing data the engine can construct a circular reference path for AI and recovery. It checks the lane against the existing surface and barriers first. License challenges retain their original starting positions, cone placements and objectives.

### Check wall recovery and full-lap progress

Set `OPENGT4_TORTURE_PACK` to a local v2 pack and run `cargo test --release -p opengt4-app --test collision_torture -- --nocapture`. Use `OPENGT4_TORTURE_ONLY` with a comma-separated list of course identifiers to repeat specific runs. Without a pack the test exits immediately.

The test applies 60 seconds of deliberate impacts in a six-car field and runs a separate single-car cruise. Circuits must meet the 90-second progress check and complete a lap within a bounded time. Point-to-point cruises stop at 80% of the route to leave room for braking. Each sampled car center needs a road surface throughout the run.

### Handheld frame timing

Panfrost GLES can submit completed scene and bloom passes while the CPU prepares later work. Automatic 3D resolution ranges from 0.50 to 0.80 on these devices, uses 30-frame timing windows, and waits for three fast windows before increasing the render scale. The HUD remains at the output resolution. A saved manual scale or an explicit `--render-scale` disables automatic adjustment during play.

Use `--bench 600` with a fixed `--car`, `--course`, output size and pack to compare builds. On Panfrost the benchmark follows the automatic policy unless you supply `--render-scale`, for example `--render-scale 0.70` for a fixed-scale comparison. `scale_min` and `scale_max` report the observed range. `c_draws` and `c_tris` count course geometry. `p1_fps` is the reciprocal of the 99th percentile frame duration. The time spent in the swap includes presentation waits and cannot isolate GPU execution time.

### Linux AArch64 (Gizlet OS Runtime 1)

Linux builds load `libSDL2-2.0.so.0` dynamically at runtime via `dlopen`, requiring zero Linux SDL2 development headers or link-time `.so` files:

```bash
cargo zigbuild --target aarch64-unknown-linux-gnu.2.38 --release -p opengt4-app
```

### Offline Handheld Asset Packing (`opengt4 pack`)

Users can pack their own disc image locally into a compact standalone directory for a handheld (never redistribute packed output):

```bash
# Full standalone pack (skips Layer-1 FMVs and defaults to omitting BGM/narration)
opengt4 pack --input /path/to/disc.iso --output /path/to/PackedData --mode standalone

# Include BGM audio
opengt4 pack --input /path/to/disc.iso --output /path/to/PackedData --include-bgm

# Lightweight subset pack with selected cars and courses only
opengt4 pack --input /path/to/disc.iso --output /path/to/PackedData --car <CAR_ID> --course <COURSE_ID>

# Run directly from the packed directory (.opengt4/pack.json is auto-detected)
opengt4 --data /path/to/PackedData --car <CAR_ID>
```

## Controls

### Showroom & Menus
| Input (Keyboard / Gamepad) | Action |
| --- | --- |
| `W`/`S`, `Up`/`Down`, D-Pad Up/Down | Select option |
| `A`/`D`, `Left`/`Right`, D-Pad Left/Right, `L1`/`R1` | Change value (hold `Shift` for ±10) |
| `Enter` / `Space` / `A` | Start race / confirm |
| `M` | Mute / unmute audio |
| `N` | Next BGM track (`.ads` when present) |
| `Esc` / `Start` | Quit |

### Driving
| Input (Keyboard / Gamepad) | Action |
| --- | --- |
| `W` / `Up` / `R2` / `A` | Throttle |
| `S` / `Down` / `L2` / `X` | Brake (auto-reverses at standstill in AT) |
| `A` `D` / `Left` `Right` / Left Stick | Steer |
| `Space` / `B` | Handbrake / drift |
| `E` or `X` / `R1` | Shift up (MT) |
| `Q` or `Z` / `L1` | Shift down (MT) |
| `C` / `Tab` / `Y` / `Select` | Cycle camera (`CHASE` / `CHASE FAR` / `HOOD` / `BUMPER`) |
| `R` | Reset car onto track centerline |
| `T` | Cycle shading mode (`textured` / `clay` / `normals` / `wireframe`) |
| `M` / `N` | Mute audio / next `.ads` BGM track |
| `Esc` / `P` / `Start` | Pause menu |
| `Select + Start` | Instant quit |
