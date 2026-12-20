//! `RNW4` (Runway4) course collision mesh, boundary ribbon, starting grid,
//! checkpoints, and guardrail polylines.

use std::collections::HashMap;

use crate::math::{cross, dot, length, normalize, sub, Aabb, Vec3};
use crate::{Error, Result};

const RNW4_MAGIC: &[u8; 4] = b"RNW4";
const GRID_CELL_SIZE: f32 = 16.0;

#[derive(Debug, Clone, Copy)]
pub struct GridSlot {
    pub pos: Vec3,
    /// Heading angle in radians (`forward = (sin(yaw), 0, cos(yaw))`).
    pub yaw: f32,
}

#[derive(Debug, Clone, Copy)]
pub struct RibbonPoint {
    pub left: Vec3,
    pub center: Vec3,
    pub right: Vec3,
    /// Cumulative distance from start/finish along track (meters).
    pub v_coord: f32,
    /// Approximate corridor half-width including runoff/gravel (meters).
    pub half_width: f32,
    /// Paved asphalt/curb half-width around `center` excluding gravel traps (meters).
    pub road_half_width: f32,
    /// Horizontal forward tangent `(tx, 0, tz)`.
    pub tangent: Vec3,
    /// Estimated unsigned curvature (`1/R`, rad/m) for AI cornering speed.
    pub curvature: f32,
    /// Signed curvature (`+` = right turn, `-` = left turn, rad/m).
    pub signed_curvature: f32,
    /// Suggested lateral racing-line offset along `rp_right` (meters, clamped inside tarmac).
    pub racing_offset: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SurfaceKind {
    Asphalt,
    Curb,
    Wet,
    Dirt,
    Snow,
    OffTrack,
}

impl SurfaceKind {
    #[inline]
    pub fn is_off_track(self) -> bool {
        matches!(self, Self::OffTrack)
    }

    #[inline]
    pub fn is_drivable(self) -> bool {
        !self.is_off_track()
    }
}

/// Course-wide weather / surface modifier applied to `RNW4` triangles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TrackCondition {
    #[default]
    Dry,
    Wet,
    Dirt,
    Snow,
}

impl TrackCondition {
    pub fn from_course_name(name: &str) -> Self {
        let low = name.to_ascii_lowercase();
        if low.contains("wet") || low.contains("rain") {
            Self::Wet
        } else if low.contains("snow")
            || low.contains("ice")
            || low.contains("chamonix")
        {
            Self::Snow
        } else if low.contains("dirt")
            || low.contains("canyon")
            || low.contains("maze")
            || low.contains("tahiti")
            || low.contains("swiss")
            || low.contains("cathedral")
            || low.contains("smoky")
            || low.contains("smtsouth")
            || low.contains("rally")
        {
            Self::Dirt
        } else {
            Self::Dry
        }
    }

    pub fn grip_multiplier(self) -> f32 {
        match self {
            Self::Dry => 1.0,
            Self::Wet => 0.78,
            Self::Dirt => 0.74,
            Self::Snow => 0.58,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct RoadTri {
    pub v: [u16; 3],
    pub surface: u8,
    pub flags: u8,
    pub normal: Vec3,
}

#[derive(Debug, Clone, Copy)]
pub struct WallSegment {
    pub a: [f32; 2],
    pub b: [f32; 2],
    pub y_a: f32,
    pub y_b: f32,
    /// Authoritative unit inward normal pointing toward the drivable track surface
    /// (`normalize(b.z - a.z, -(b.x - a.x))` from RNW4 wall loop winding).
    pub normal: [f32; 2],
}

#[derive(Debug, Clone, Copy)]
pub struct GroundHit {
    pub y: f32,
    pub normal: Vec3,
    pub surface: SurfaceKind,
}

/// Placed course objects. The cone trials use kinds 0, 1 and 2.
#[derive(Debug, Clone, Copy)]
pub struct CourseMarker {
    pub kind: u32,
    pub pos: Vec3,
}

fn course_markers(data: &[u8]) -> Vec<CourseMarker> {
    if data.len() < 0xa0 {
        return Vec::new();
    }
    let count = r_u16(data, 0x44) as usize;
    let offset = r_u32(data, 0x70) as usize;
    if offset < 0xa0 || data.len().saturating_sub(offset) < count * 32 {
        return Vec::new();
    }
    data[offset..offset + count * 32]
        .chunks_exact(32)
        .filter_map(|b| {
            let pos = [r_f32(b, 8), r_f32(b, 12), r_f32(b, 16)];
            pos.iter().all(|c| c.is_finite()).then_some(CourseMarker {
                kind: r_u32(b, 0),
                pos,
            })
        })
        .collect()
}

/// Timed gates in ribbon meters, plus the course's standing-start slot if present.
#[derive(Debug, Clone, Copy)]
pub struct LicenseSection {
    pub start_m: f32,
    pub finish_m: f32,
    pub grid: Option<GridSlot>,
}

impl LicenseSection {
    pub fn distance(&self, length: f32) -> f32 {
        let span = self.finish_m - self.start_m;
        if span < 0.0 {
            span + length
        } else {
            span
        }
    }
}

// Preserve empty slots so that RACE section selectors cannot silently change indices.
fn license_sections(data: &[u8], length: f32) -> Vec<Option<LicenseSection>> {
    if data.len() < 0xa0 || !length.is_finite() || length <= 0.0 {
        return Vec::new();
    }
    let count = r_u16(data, 0x54) as usize;
    let offset = r_u32(data, 0x9c) as usize;
    if count > 255 || offset < 0xa0 || data.len().saturating_sub(offset) < count * 32 {
        return Vec::new();
    }
    let table_end = offset + count * 32;
    data[offset..table_end]
        .chunks_exact(32)
        .map(|record| {
            let start_m = r_f32(record, 0);
            let finish_m = r_f32(record, 4);
            if !(0.0..=length).contains(&start_m) || !(0.0..=length).contains(&finish_m) {
                return None;
            }
            let offset = r_u32(record, 20) as usize;
            let grid = if r_u16(record, 10) > 0
                && offset >= table_end
                && data.len().saturating_sub(offset) >= 16
            {
                let pos = [
                    r_f32(data, offset),
                    r_f32(data, offset + 4),
                    r_f32(data, offset + 8),
                ];
                let yaw = r_f32(data, offset + 12);
                (pos.iter().all(|c| c.is_finite()) && yaw.is_finite())
                    .then_some(GridSlot { pos, yaw })
            } else {
                None
            };
            let section = LicenseSection {
                start_m,
                finish_m,
                grid,
            };
            (section.distance(length) > 0.0).then_some(section)
        })
        .collect()
}

#[derive(Debug, Clone)]
pub struct Runway {
    pub track_length: f32,
    pub bounds: Aabb,
    pub grid: Vec<GridSlot>,
    pub checkpoints: Vec<f32>,
    pub license_sections: Vec<Option<LicenseSection>>,
    pub markers: Vec<CourseMarker>,
    practice_pad: bool,
    /// Ordered ribbon points from start/finish around the track.
    pub ribbon: Vec<RibbonPoint>,
    pub road_verts: Vec<Vec3>,
    pub road_tris: Vec<RoadTri>,
    pub wall_segments: Vec<WallSegment>,
    pub is_circuit: bool,
    pub condition: TrackCondition,
    tri_grid: HashMap<(i32, i32), Vec<u32>>,
    wall_grid: HashMap<(i32, i32), Vec<u32>>,
    ribbon_grid: HashMap<(i32, i32), Vec<u32>>,
}

const RIBBON_CELL_SIZE: f32 = 64.0;

#[inline]
fn ribbon_cell_of(x: f32, z: f32) -> (i32, i32) {
    ((x / RIBBON_CELL_SIZE).floor() as i32, (z / RIBBON_CELL_SIZE).floor() as i32)
}

#[inline]
fn r_u16(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes(b[o..o + 2].try_into().unwrap())
}
#[inline]
fn r_i16(b: &[u8], o: usize) -> i16 {
    i16::from_le_bytes(b[o..o + 2].try_into().unwrap())
}
#[inline]
fn r_u32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
#[inline]
fn r_f32(b: &[u8], o: usize) -> f32 {
    f32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
#[inline]
fn cell_of(x: f32, z: f32) -> (i32, i32) {
    ((x / GRID_CELL_SIZE).floor() as i32, (z / GRID_CELL_SIZE).floor() as i32)
}

impl Runway {
    pub fn parse(data: &[u8]) -> Result<Self> {
        if data.len() < 0xA0 || &data[0..4] != RNW4_MAGIC {
            return Err(Error::Format("invalid RNW4 header".to_string()));
        }
        let size = r_u32(data, 0x08) as usize;
        let bound = size.min(data.len());
        let flags = r_u32(data, 0x10);
        let raw_len = r_f32(data, 0x14);
        let bounds = Aabb {
            min: [r_f32(data, 0x20), r_f32(data, 0x24), r_f32(data, 0x28)],
            max: [r_f32(data, 0x2C), r_f32(data, 0x30), r_f32(data, 0x34)],
        };

        let grid_count = r_u16(data, 0x3A) as usize;
        let ribbon_count = r_u16(data, 0x3C) as usize;
        let road_vert_count = r_u16(data, 0x46) as usize;
        let road_tri_count = r_u16(data, 0x48) as usize;
        let wall_vert_count = r_u16(data, 0x4E) as usize;

        let cp_hdr_off = r_u32(data, 0x58) as usize;
        let grid_off = r_u32(data, 0x5C) as usize;
        let ribbon_off = r_u32(data, 0x60) as usize;
        let road_verts_off = r_u32(data, 0x74) as usize;
        let road_tris_off = r_u32(data, 0x78) as usize;
        let wall_verts_off = r_u32(data, 0x84) as usize;

        // Checkpoints
        let mut checkpoints = Vec::new();
        if cp_hdr_off > 0 && cp_hdr_off + 8 <= bound {
            let cp_cnt = r_u32(data, cp_hdr_off) as usize;
            let cp_list = r_u32(data, cp_hdr_off + 4) as usize;
            if cp_cnt <= 64 && cp_list > 0 && cp_list + cp_cnt * 4 <= bound {
                for i in 0..cp_cnt {
                    let v = r_f32(data, cp_list + i * 4);
                    if v.is_finite() && v > 0.0 {
                        checkpoints.push(v);
                    }
                }
            }
        }

        // Starting grid
        let mut grid = Vec::new();
        if grid_off > 0 && grid_count <= 32 && grid_off + grid_count * 16 <= bound {
            for i in 0..grid_count {
                let o = grid_off + i * 16;
                let x = r_f32(data, o);
                let y = r_f32(data, o + 4);
                let z = r_f32(data, o + 8);
                let yaw = r_f32(data, o + 12);
                if x.is_finite() && y.is_finite() && z.is_finite() && yaw.is_finite() {
                    grid.push(GridSlot { pos: [x, y, z], yaw });
                }
            }
        }

        // Road collision vertices & triangles
        let mut road_verts = Vec::with_capacity(road_vert_count);
        if road_verts_off > 0 && road_verts_off + road_vert_count * 16 <= bound {
            for i in 0..road_vert_count {
                let o = road_verts_off + i * 16;
                road_verts.push([r_f32(data, o), r_f32(data, o + 4), r_f32(data, o + 8)]);
            }
        }

        let mut road_tris = Vec::with_capacity(road_tri_count);
        let mut tri_grid: HashMap<(i32, i32), Vec<u32>> = HashMap::new();
        if road_tris_off > 0 && road_tris_off + road_tri_count * 12 <= bound && !road_verts.is_empty()
        {
            for i in 0..road_tri_count {
                let o = road_tris_off + i * 12;
                let i0 = r_u16(data, o);
                let i1 = r_u16(data, o + 2);
                let i2 = r_u16(data, o + 4);
                let surface = data[o + 6];
                let tflags = data[o + 7];
                if (i0 as usize) >= road_verts.len()
                    || (i1 as usize) >= road_verts.len()
                    || (i2 as usize) >= road_verts.len()
                {
                    continue;
                }
                let p0 = road_verts[i0 as usize];
                let p1 = road_verts[i1 as usize];
                let p2 = road_verts[i2 as usize];
                let mut n = cross(sub(p1, p0), sub(p2, p0));
                let l = length(n);
                if l < 1e-5 {
                    continue;
                }
                n = [n[0] / l, n[1] / l, n[2] / l];
                if n[1] < 0.0 {
                    n = [-n[0], -n[1], -n[2]];
                }
                // Skip near-vertical triangles in the ground surface grid.
                if n[1] < 0.35 {
                    continue;
                }
                let tid = road_tris.len() as u32;
                road_tris.push(RoadTri {
                    v: [i0, i1, i2],
                    surface,
                    flags: tflags,
                    normal: n,
                });
                let min_x = p0[0].min(p1[0]).min(p2[0]);
                let max_x = p0[0].max(p1[0]).max(p2[0]);
                let min_z = p0[2].min(p1[2]).min(p2[2]);
                let max_z = p0[2].max(p1[2]).max(p2[2]);
                let (cx0, cz0) = cell_of(min_x, min_z);
                let (cx1, cz1) = cell_of(max_x, max_z);
                if (cx1 - cx0) < 64 && (cz1 - cz0) < 64 {
                    for cz in cz0..=cz1 {
                        for cx in cx0..=cx1 {
                            tri_grid.entry((cx, cz)).or_default().push(tid);
                        }
                    }
                }
            }
        }

        // Wall / guardrail polylines (stored as contiguous closed loops delimited by signed i16 span in w).
        let mut wall_segments = Vec::new();
        let mut wall_grid: HashMap<(i32, i32), Vec<u32>> = HashMap::new();
        if wall_verts_off > 0 && wall_verts_off + wall_vert_count * 16 <= bound && wall_vert_count >= 2
        {
            let mut loop_start = 0usize;
            for i in 0..wall_vert_count {
                let o = wall_verts_off + i * 16;
                let span = r_i16(data, o + 12);
                if span > 1 && i > loop_start {
                    loop_start = i;
                }
                let is_loop_end = span < -1 || i + 1 == wall_vert_count;
                let next_idx = if is_loop_end { loop_start } else { i + 1 };
                if next_idx < wall_vert_count && next_idx != i {
                    let a = [r_f32(data, o), r_f32(data, o + 8)];
                    let ay = r_f32(data, o + 4);
                    let no = wall_verts_off + next_idx * 16;
                    let b = [r_f32(data, no), r_f32(data, no + 8)];
                    let by = r_f32(data, no + 4);
                    let dx = b[0] - a[0];
                    let dz = b[1] - a[1];
                    let seg_len = (dx * dx + dz * dz).sqrt();
                    if seg_len > 0.1 && seg_len < 150.0 {
                        let wid = wall_segments.len() as u32;
                        let normal = [dz / seg_len, -dx / seg_len];
                        wall_segments.push(WallSegment {
                            a,
                            b,
                            y_a: ay,
                            y_b: by,
                            normal,
                        });
                        let (cx0, cz0) = cell_of(a[0].min(b[0]) - 2.0, a[1].min(b[1]) - 2.0);
                        let (cx1, cz1) = cell_of(a[0].max(b[0]) + 2.0, a[1].max(b[1]) + 2.0);
                        if (cx1 - cx0) < 32 && (cz1 - cz0) < 32 {
                            for cz in cz0..=cz1 {
                                for cx in cx0..=cx1 {
                                    wall_grid.entry((cx, cz)).or_default().push(wid);
                                }
                            }
                        }
                    }
                }
                if span < -1 {
                    loop_start = i + 1;
                }
            }
        }

        // Ribbon (40-byte entries: left vec3, center vec3, right vec3, vCoord f32).
        let mut raw_ribbon: Vec<RibbonPoint> = Vec::with_capacity(ribbon_count);
        if ribbon_off > 0 && ribbon_count <= 16384 && ribbon_off + ribbon_count * 40 <= bound {
            for i in 0..ribbon_count {
                let o = ribbon_off + i * 40;
                let left = [r_f32(data, o), r_f32(data, o + 4), r_f32(data, o + 8)];
                let center = [r_f32(data, o + 12), r_f32(data, o + 16), r_f32(data, o + 20)];
                let right = [r_f32(data, o + 24), r_f32(data, o + 28), r_f32(data, o + 32)];
                let v_coord = r_f32(data, o + 36);
                if !v_coord.is_finite()
                    || !center[0].is_finite()
                    || !center[2].is_finite()
                    || v_coord.abs() > 100_000.0
                {
                    continue;
                }
                let hw = 0.5
                    * ((right[0] - left[0]).powi(2) + (right[2] - left[2]).powi(2)).sqrt();
                raw_ribbon.push(RibbonPoint {
                    left,
                    center,
                    right,
                    v_coord,
                    half_width: hw.clamp(3.5, 45.0),
                    road_half_width: hw.clamp(3.5, 9.0),
                    tangent: [1.0, 0.0, 0.0],
                    curvature: 0.0,
                    signed_curvature: 0.0,
                    racing_offset: 0.0,
                });
            }
        }
        raw_ribbon.sort_by(|a, b| a.v_coord.total_cmp(&b.v_coord));
        // Deduplicate near-identical v_coord points.
        let mut ribbon: Vec<RibbonPoint> = Vec::with_capacity(raw_ribbon.len());
        for pt in raw_ribbon {
            if let Some(last) = ribbon.last() {
                if (pt.v_coord - last.v_coord).abs() < 1.0 {
                    continue;
                }
            }
            ribbon.push(pt);
        }

        let track_length = if raw_len.is_finite() && raw_len > 50.0 {
            raw_len
        } else {
            ribbon.last().map_or(1000.0, |p| p.v_coord + 25.0)
        };
        // Straight stages can carry the loop flag, yet their first point is
        // hundreds of meters behind the starting line. The header includes
        // that run-in. Closing those endpoints creates a second lane going
        // backwards over the first one. Keep the signed grid coordinates.
        let signed_stage = ribbon.first().zip(ribbon.last()).is_some_and(|(a, b)| {
            a.v_coord < 0.0
                && b.v_coord > 0.0
                && (b.v_coord - a.v_coord - track_length).abs() < track_length * 0.01
                && (b.center[0] - a.center[0]).hypot(b.center[2] - a.center[2]) > track_length * 0.8
        });
        if !signed_stage {
            ribbon.retain(|p| p.v_coord >= -10.0);
        }
        let is_circuit = !signed_stage && ((flags & 0x04) != 0 || is_ribbon_closed(&ribbon));
        // Open cone pads use the full span to size their practice guide.
        let track_length = if signed_stage && track_length > 300.0 {
            ribbon.last().unwrap().v_coord
        } else {
            track_length
        };

        let mut runway = Self {
            track_length,
            bounds,
            grid,
            checkpoints,
            license_sections: license_sections(&data[..bound], track_length),
            markers: course_markers(&data[..bound]),
            practice_pad: false,
            ribbon,
            road_verts,
            road_tris,
            wall_segments,
            is_circuit,
            condition: TrackCondition::Dry,
            tri_grid,
            wall_grid,
            ribbon_grid: HashMap::new(),
        };
        runway.finalize_ribbon();

        // Ensure grid positions sit squarely on the road collision surface.
        for i in 0..runway.grid.len() {
            let g = runway.grid[i];
            if let Some(hit) = runway.sample_ground(g.pos[0], g.pos[2], g.pos[1] + 2.0) {
                runway.grid[i].pos[1] = hit.y;
            }
        }
        // Synthesize starting grid from ribbon if missing.
        if runway.grid.is_empty() && runway.ribbon.len() >= 2 {
            let p0 = runway.ribbon[0];
            let yaw = p0.tangent[0].atan2(p0.tangent[2]);
            let right = [-p0.tangent[2], 0.0, p0.tangent[0]];
            for i in 0..6 {
                let back = (i as f32) * 7.5 + 8.0;
                let side = if i % 2 == 0 { -2.8 } else { 2.8 };
                let x = p0.center[0] - p0.tangent[0] * back + right[0] * side;
                let z = p0.center[2] - p0.tangent[2] * back + right[2] * side;
                let y = runway
                    .sample_ground(x, z, p0.center[1] + 20.0)
                    .map_or(p0.center[1], |h| h.y);
                runway.grid.push(GridSlot { pos: [x, y, z], yaw });
            }
        }

        Ok(runway)
    }

    /// Apply a course-level surface condition (`Wet`/`Dirt`/`Snow`/`Dry`).
    pub fn set_condition(&mut self, cond: TrackCondition) {
        self.condition = cond;
    }

    /// Infer and apply `TrackCondition` from course identifier keywords plus `RNW4` loose-surface
    /// triangle density (so dirt/snow/wet courses behave identically in `og4-v2` and raw ISO).
    pub fn infer_condition(&mut self, course_name: &str) {
        let mut cond = TrackCondition::from_course_name(course_name);
        if cond == TrackCondition::Dry && !self.road_tris.is_empty() {
            let loose = self
                .road_tris
                .iter()
                .filter(|t| matches!(t.surface, 5 | 8))
                .count();
            if loose * 5 >= self.road_tris.len() * 2 {
                cond = TrackCondition::Dirt;
            }
        }
        self.condition = cond;
    }

    /// Append an oriented guardrail segment (`a -> b`, inward right normal) and register it in
    /// the spatial wall hash grid.
    pub fn push_wall_segment(&mut self, a: [f32; 2], b: [f32; 2], y_a: f32, y_b: f32) {
        let dx = b[0] - a[0];
        let dz = b[1] - a[1];
        let seg_len = (dx * dx + dz * dz).sqrt();
        if seg_len <= 1e-4 {
            return;
        }
        let wid = self.wall_segments.len() as u32;
        self.wall_segments.push(WallSegment {
            a,
            b,
            y_a,
            y_b,
            normal: [dz / seg_len, -dx / seg_len],
        });
        let (cx0, cz0) = cell_of(a[0].min(b[0]) - 2.0, a[1].min(b[1]) - 2.0);
        let (cx1, cz1) = cell_of(a[0].max(b[0]) + 2.0, a[1].max(b[1]) + 2.0);
        for cz in cz0..=cz1 {
            for cx in cx0..=cx1 {
                self.wall_grid.entry((cx, cz)).or_default().push(wid);
            }
        }
    }

    /// A divided straight can have two paved lanes. Start from the actual grid
    /// and follow the continuous lane until it rejoins the course. Preserve
    /// the original distance parameter for timing gates and progress tracking.
    fn follow_grid_lane(
        &self,
        centers: &mut [Vec3],
        widths: &mut [f32],
        rough_tan: &[Vec3],
        is_paved: impl Fn(f32, f32, f32) -> Option<f32>,
        center_on_paved: impl Fn(Vec3, f32, f32, f32) -> (Vec3, f32),
    ) {
        let n = centers.len();
        let slot = self.grid[0];
        let f = [slot.yaw.sin(), 0.0, slot.yaw.cos()];
        let right = [-f[2], 0.0, f[0]];
        let mean = self
            .grid
            .iter()
            .take(6)
            .map(|g| dot(sub(g.pos, slot.pos), right))
            .sum::<f32>()
            / self.grid.len().min(6) as f32;
        let anchor = [
            slot.pos[0] + mean * right[0],
            slot.pos[1],
            slot.pos[2] + mean * right[2],
        ];
        let dist2 = |p: Vec3| (anchor[0] - p[0]).powi(2) + (anchor[2] - p[2]).powi(2);
        let nearest = (0..n)
            .filter(|&i| dot(rough_tan[i], f) > 0.8 && (centers[i][1] - anchor[1]).abs() < 4.0)
            .min_by(|&i, &j| dist2(centers[i]).total_cmp(&dist2(centers[j])));
        let Some(k) = nearest else {
            return;
        };
        let delta = sub(centers[k], anchor);
        let lateral = dot(delta, right).abs();
        if lateral <= widths[k] + 2.0 || lateral >= 40.0 || dot(delta, f).abs() >= 24.0 {
            return;
        }
        for direction in [1isize, -1] {
            let mut pos = anchor;
            let mut heading = f;
            let mut distance = 0.0;
            for step in 0..n.min(80) {
                let i = (k as isize + direction * step as isize).rem_euclid(n as isize) as usize;
                let t = rough_tan[i];
                if dot(t, heading) < 0.65 {
                    break;
                }
                let ahead = dot(sub(centers[i], pos), heading);
                distance += ahead.abs();
                if distance > 550.0 || ahead.abs() > 95.0 {
                    break;
                }
                let x = pos[0] + ahead * heading[0];
                let z = pos[2] + ahead * heading[2];
                let Some(y) = is_paved(x, z, pos[1]) else {
                    break;
                };
                if self.resolve_walls(x, z, y, 1.0).is_some() {
                    break;
                }
                let (next, width) = center_on_paved([x, y, z], -t[2], t[0], 16.0);
                let offset = length(sub(next, centers[i]));
                if step > 0 && offset < 2.0 {
                    break;
                }
                if offset > 42.0
                    || self
                        .resolve_walls_swept(pos[0], pos[2], next[0], next[2], y, 0.9)
                        .is_some()
                {
                    break;
                }
                let course = normalize([next[0] - pos[0], 0.0, next[2] - pos[2]]);
                if ahead.abs() > 3.0 {
                    let sign = ahead.signum();
                    heading = normalize([
                        heading[0] + sign * course[0],
                        0.0,
                        heading[2] + sign * course[2],
                    ]);
                }
                pos = next;
                centers[i] = next;
                widths[i] = width;
            }
        }
    }

    /// Two distant timing stations can snap to the same curb, followed by
    /// a short excursion back onto a service lane. Only reconnect a fold
    /// when it returns to the incoming direction on continuous open pavement.
    fn repair_folds(&self, centers: &mut [Vec3], widths: &mut [f32]) {
        let n = centers.len();
        for i in 1..n.saturating_sub(2) {
            let a = centers[i];
            if length(sub(centers[i + 1], a)) >= 1.0 {
                continue;
            }
            let incoming = normalize(sub(a, centers[i - 1]));
            let outgoing = normalize(sub(centers[i + 2], centers[i + 1]));
            if dot(incoming, outgoing) >= -0.5 {
                continue;
            }
            for end in i + 3..(i + 9).min(n) {
                let b = centers[end];
                let delta = sub(b, a);
                let len = length(delta);
                if !(10.0..=60.0).contains(&len)
                    || dot(incoming, delta) < 0.8 * len
                    || (b[1] - a[1]).abs() > 3.0
                {
                    continue;
                }
                let span = self.ribbon[end].v_coord - self.ribbon[i].v_coord;
                if span <= 0.0 {
                    continue;
                }
                let sample = |t: f32| {
                    let x = a[0] + t * delta[0];
                    let y = a[1] + t * delta[1];
                    let z = a[2] + t * delta[2];
                    let hit = self.sample_ground(x, z, y)?;
                    (hit.surface.is_drivable()
                        && (hit.y - y).abs() < 1.0
                        && self.resolve_walls(x, z, hit.y, 1.5).is_none())
                    .then_some([x, hit.y, z])
                };
                let steps = len.ceil() as usize;
                if !(0..=steps).all(|j| sample(j as f32 / steps as f32).is_some()) {
                    continue;
                }
                let replacements: Option<Vec<_>> = self.ribbon[i + 1..end]
                    .iter()
                    .map(|r| sample((r.v_coord - self.ribbon[i].v_coord) / span))
                    .collect();
                if let Some(points) = replacements {
                    centers[i + 1..end].copy_from_slice(&points);
                    let width = widths[i].min(widths[end]);
                    widths[i + 1..end].fill(width);
                    break;
                }
            }
        }
    }

    fn finalize_ribbon(&mut self) {
        let n = self.ribbon.len();
        if n < 2 {
            return;
        }
        // Probe at the recorded elevation. Looking down from above the entire
        // track can send an underpass onto a bridge tens of meters overhead.
        let heights: Vec<_> = self
            .ribbon
            .iter()
            .map(|p| {
                let [x, y, z] = p.center;
                self.sample_ground(x, z, y).map(|h| h.y)
            })
            .collect();
        for i in 0..n {
            // A coarse point outside the collision mesh may use a different
            // vertical datum. Interpolate between supported neighbours before
            // the lateral search, without changing the deck of a known point.
            let height = heights[i].or_else(|| {
                let neighbour = |dir: isize| {
                    (1..n.min(16)).find_map(|step| {
                        let idx = i as isize + dir * step as isize;
                        if !self.is_circuit && !(0..n as isize).contains(&idx) {
                            return None;
                        }
                        let j = idx.rem_euclid(n as isize) as usize;
                        let y = heights[j]?;
                        let dv = (self.ribbon[j].v_coord - self.ribbon[i].v_coord) * dir as f32;
                        let d = if dv < 0. { dv + self.track_length } else { dv };
                        Some((d, y))
                    })
                };
                let (before, a) = neighbour(-1)?;
                let (after, b) = neighbour(1)?;
                let gap = before + after;
                (gap > 0. && gap < 300. && (a - b).abs() < gap * 0.35)
                    .then(|| a + (b - a) * before / gap)
            });
            if let Some(y) = height {
                self.ribbon[i].center[1] = y;
                self.ribbon[i].left[1] = y;
                self.ribbon[i].right[1] = y;
            }
        }
        // 1. Subdivide coarse ribbon segments (> 18 m, common on 50-100 m sector ribbons) so
        //    hairpins track the actual paved tarmac rather than cutting straight across gravel.
        if !self.road_tris.is_empty() && n >= 3 {
            let mut dense = Vec::with_capacity(n * 3);
            let track_len = self.track_length.max(100.0);
            let segs = if self.is_circuit { n } else { n - 1 };
            for i in 0..segs {
                let a = self.ribbon[i];
                let b = self.ribbon[(i + 1) % n];
                let dist = length([b.center[0] - a.center[0], 0.0, b.center[2] - a.center[2]]);
                let parts = ((dist / 15.0).ceil() as usize).clamp(1, 10);
                let mut dv = b.v_coord - a.v_coord;
                if self.is_circuit && dv < 0.0 {
                    dv += track_len;
                }
                for p in 0..parts {
                    let t = p as f32 / parts as f32;
                    let lerp3 = |u: Vec3, v: Vec3| {
                        [u[0] + (v[0] - u[0]) * t, u[1] + (v[1] - u[1]) * t, u[2] + (v[2] - u[2]) * t]
                    };
                    let mut rp = a;
                    rp.left = lerp3(a.left, b.left);
                    rp.center = lerp3(a.center, b.center);
                    rp.right = lerp3(a.right, b.right);
                    rp.v_coord = if self.is_circuit {
                        (a.v_coord + dv * t).rem_euclid(track_len)
                    } else {
                        a.v_coord + dv * t
                    };
                    rp.half_width = a.half_width + (b.half_width - a.half_width) * t;
                    if dense.len() < 8192 {
                        dense.push(rp);
                    }
                }
            }
            if !self.is_circuit {
                dense.push(self.ribbon[n - 1]);
            } else {
                dense.sort_by(|a, b| a.v_coord.total_cmp(&b.v_coord));
                dense.dedup_by(|a, b| (a.v_coord - b.v_coord).abs() < 0.5);
            }
            if dense.len() > n {
                self.ribbon = dense;
            }
        }
        let n = self.ribbon.len();

        // 2. Snap & center every ribbon point onto actual wall-free paved asphalt.
        //    Stopping outward probes at BOTH `OffTrack` and `resolve_walls` guarantees we center
        //    strictly on the main track between curbs/pit walls without ever crossing into pits.
        if !self.road_tris.is_empty() {
            let mut rough_tan = vec![[0.0f32, 0.0, 1.0]; n];
            for (i, rt) in rough_tan.iter_mut().enumerate() {
                let prev = if i == 0 {
                    if self.is_circuit { n - 1 } else { 0 }
                } else {
                    i - 1
                };
                let next = if i + 1 == n {
                    if self.is_circuit { 0 } else { n - 1 }
                } else {
                    i + 1
                };
                let p_prev = self.ribbon[prev].center;
                let p_next = self.ribbon[next].center;
                *rt = normalize([p_next[0] - p_prev[0], 0.0, p_next[2] - p_prev[2]]);
            }
            let loose_tris = self
                .road_tris
                .iter()
                .filter(|t| matches!(t.surface, 5 | 8))
                .count();
            let paved_tris = self
                .road_tris
                .iter()
                .filter(|t| matches!(t.surface, 0 | 1 | 7))
                .count();
            let track_is_loose = loose_tris > paved_tris;
            let is_paved = |x: f32, z: f32, y_ref: f32| -> Option<f32> {
                let h = self.sample_ground(x, z, y_ref + 4.0)?;
                let ok = if track_is_loose {
                    h.surface.is_drivable()
                } else {
                    matches!(h.surface, SurfaceKind::Asphalt | SurfaceKind::Curb | SurfaceKind::Wet)
                };
                if (h.y - y_ref).abs() < 6.0 && ok {
                    Some(h.y)
                } else {
                    None
                }
            };
            let center_on_paved = |seed: Vec3, rx: f32, rz: f32, max_d: f32| -> (Vec3, f32) {
                let probe = |dir: f32| -> f32 {
                    let mut reach = 0.0f32;
                    let mut d = 0.75f32;
                    while d <= max_d {
                        let px = seed[0] + rx * dir * d;
                        let pz = seed[2] + rz * dir * d;
                        if self.resolve_walls(px, pz, seed[1], 0.85).is_some()
                            || is_paved(px, pz, seed[1]).is_none()
                        {
                            break;
                        }
                        reach = d;
                        d += 0.75;
                    }
                    reach
                };
                let left_r = probe(-1.0);
                let right_r = probe(1.0);
                let mid = 0.5 * (right_r - left_r);
                let nx = seed[0] + rx * mid;
                let nz = seed[2] + rz * mid;
                let half_w = (0.5 * (left_r + right_r)).clamp(2.5, 8.5);
                if let Some(ny) = is_paved(nx, nz, seed[1]) {
                    ([nx, ny, nz], half_w)
                } else {
                    (seed, left_r.min(right_r).clamp(2.5, 8.5))
                }
            };
            let mut centers: Vec<Vec3> = self.ribbon.iter().map(|r| r.center).collect();
            let mut widths: Vec<f32> = self.ribbon.iter().map(|r| r.road_half_width).collect();
            for (i, t) in rough_tan.iter().enumerate() {
                let c = centers[i];
                let rx = -t[2];
                let rz = t[0];
                let max_d = self.ribbon[i].half_width.clamp(4.0, 16.0);
                if let Some(cy) = is_paved(c[0], c[2], c[1]) {
                    let (nc, rhw) = center_on_paved([c[0], cy, c[2]], rx, rz, max_d);
                    centers[i] = nc;
                    widths[i] = rhw;
                } else {
                    // Stranded in gravel trap (e.g. coarse outer hairpin apex): search an expanding
                    // ring up to 96 m for the nearest wall-free asphalt point, then center across it.
                    let mut found: Option<Vec3> = None;
                    let mut best_d2 = f32::INFINITY;
                    let prev_c = if i > 0 { centers[i - 1] } else { c };
                    let mut ring = 4.0f32;
                    while ring <= 96.0 && found.is_none() {
                        let dirs = 24usize;
                        for k in 0..dirs {
                            let a = (k as f32) * std::f32::consts::TAU / dirs as f32;
                            let px = c[0] + a.cos() * ring;
                            let pz = c[2] + a.sin() * ring;
                            if self.resolve_walls(px, pz, c[1], 1.2).is_some() {
                                continue;
                            }
                            if let Some(py) = is_paved(px, pz, c[1]) {
                                let dc = (px - c[0]).powi(2) + (pz - c[2]).powi(2);
                                let dp = (px - prev_c[0]).powi(2) + (pz - prev_c[2]).powi(2);
                                // Strongly prefer continuity with the preceding ribbon node so
                                // hairpins never jump across gravel onto an outer service road.
                                let jump_pen = if dp > 28.0 * 28.0 { 2500.0 } else { 0.0 };
                                let score = dc * 0.45 + dp * 1.15 + jump_pen;
                                if score < best_d2 {
                                    best_d2 = score;
                                    found = Some([px, py, pz]);
                                }
                            }
                        }
                        ring += 4.0;
                    }
                    if let Some(seed) = found {
                        let (nc, rhw) = center_on_paved(seed, rx, rz, 14.0);
                        centers[i] = nc;
                        widths[i] = rhw;
                    } else {
                        widths[i] = max_d.min(6.5);
                    }
                }
            }
            // A wide hairpin can have a coarse seed entirely outside the playable
            // surface. A narrow strip beyond the wall may be geometrically closer
            // than the actual lane. Check the opposing side before accepting it.
            for i in 0..n {
                let src = self.ribbon[i].center;
                let c = centers[i];
                if widths[i] > 3.1 || length(sub(src, c)) < 20.0 {
                    continue;
                }
                let t = rough_tan[i];
                let (rx, rz) = (-t[2], t[0]);
                for sign in [-1.0, 1.0] {
                    for d in [5.0, 9.0, 13.0, 17.0] {
                        let (x, z) = (c[0] + rx * sign * d, c[2] + rz * sign * d);
                        let Some(y) = is_paved(x, z, c[1]) else {
                            continue;
                        };
                        if self.resolve_walls(x, z, y, 1.3).is_some() {
                            continue;
                        }
                        let (candidate, width) = center_on_paved([x, y, z], rx, rz, 14.0);
                        if width > widths[i] + 1.5 && width >= 4.5 {
                            centers[i] = candidate;
                            widths[i] = width;
                        }
                    }
                }
            }
            if self.is_circuit && self.grid.len() >= 2 && self.track_length > 500.0 {
                self.follow_grid_lane(
                    &mut centers,
                    &mut widths,
                    &rough_tan,
                    is_paved,
                    center_on_paved,
                );
            }
            // Despike isolated nodes that jumped off onto an adjacent access road across gravel.
            for _ in 0..2 {
                let snap = centers.clone();
                for i in 0..n {
                    if !self.is_circuit && (i == 0 || i + 1 == n) {
                        continue;
                    }
                    let pa = snap[(i + n - 1) % n];
                    let pb = snap[i];
                    let pc = snap[(i + 1) % n];
                    let mx = (pa[0] + pc[0]) * 0.5;
                    let my = (pa[1] + pc[1]) * 0.5;
                    let mz = (pa[2] + pc[2]) * 0.5;
                    let dm = length([pb[0] - mx, 0.0, pb[2] - mz]);
                    let d_ac = length([pc[0] - pa[0], 0.0, pc[2] - pa[2]]);
                    let d_ab = length([pb[0] - pa[0], 0.0, pb[2] - pa[2]]);
                    let d_bc = length([pc[0] - pb[0], 0.0, pc[2] - pb[2]]);
                    if dm > 9.0 && d_ab + d_bc > d_ac + 10.0 {
                        if let Some(sy) = is_paved(mx, mz, my) {
                            centers[i] = [mx, sy, mz];
                            widths[i] = widths[i].max(4.5);
                        } else {
                            // Pull back halfway along the spike toward the midpoint.
                            let gx = mx * 0.75 + pb[0] * 0.25;
                            let gz = mz * 0.75 + pb[2] * 0.25;
                            let gy = self
                                .sample_ground(gx, gz, my + 4.0)
                                .map_or(my, |h| h.y);
                            centers[i] = [gx, gy, gz];
                        }
                    }
                }
            }
            // Gentle 2-pass smoothing of snapped centers, accepting only moves that stay paved.
            for _ in 0..2 {
                let prev_pts = centers.clone();
                for (i, out) in centers.iter_mut().enumerate() {
                    if !self.is_circuit && (i == 0 || i + 1 == n) {
                        continue;
                    }
                    let pa = prev_pts[(i + n - 1) % n];
                    let pb = prev_pts[i];
                    let pc = prev_pts[(i + 1) % n];
                    let sx = pb[0] * 0.5 + (pa[0] + pc[0]) * 0.25;
                    let sz = pb[2] * 0.5 + (pa[2] + pc[2]) * 0.25;
                    if let Some(sy) = is_paved(sx, sz, pb[1]) {
                        if self.resolve_walls(sx, sz, sy, 1.5).is_none() {
                            *out = [sx, sy, sz];
                        }
                    }
                }
            }
            self.repair_folds(&mut centers, &mut widths);
            for i in 0..n {
                self.ribbon[i].center = centers[i];
                self.ribbon[i].road_half_width = widths[i];
            }
        }
        // Compute tangents & curvatures.
        for i in 0..n {
            let prev = if i == 0 {
                if self.is_circuit { n - 1 } else { 0 }
            } else {
                i - 1
            };
            let next = if i + 1 == n {
                if self.is_circuit { 0 } else { n - 1 }
            } else {
                i + 1
            };
            let p_prev = self.ribbon[prev].center;
            let p_cur = self.ribbon[i].center;
            let p_next = self.ribbon[next].center;
            let t = normalize([p_next[0] - p_prev[0], 0.0, p_next[2] - p_prev[2]]);
            self.ribbon[i].tangent = t;

            let v1 = [p_cur[0] - p_prev[0], 0.0, p_cur[2] - p_prev[2]];
            let v2 = [p_next[0] - p_cur[0], 0.0, p_next[2] - p_cur[2]];
            let l1 = length(v1).max(1e-3);
            let l2 = length(v2).max(1e-3);
            let d = (dot(v1, v2) / (l1 * l2)).clamp(-1.0, 1.0);
            let ang = d.acos();
            let seg_len = 0.5 * (l1 + l2);
            // Coarse ribbons (50-90 m spacing) flatten sharp hairpins; boost apex curvature slightly.
            let coarse_boost = if ang > 0.45 && seg_len > 36.0 {
                1.0 + ((seg_len - 36.0) / 70.0).clamp(0.0, 0.65)
            } else {
                1.0
            };
            // Signed 2D turn rate: positive = right turn (along rp_right = (-tz, 0, tx)).
            // For v1=(0,0,1) -> v2=(-1,0,0) (right), v1.x*v2.z - v1.z*v2.x = +1 > 0.
            let cross_y = v1[0] * v2[2] - v1[2] * v2[0];
            let k_mag = (ang / seg_len * coarse_boost).min(0.14);
            self.ribbon[i].curvature = k_mag;
            self.ribbon[i].signed_curvature = if cross_y > 0.0 { k_mag } else { -k_mag };
        }
        // Compute a smooth outside-inside-outside racing-line offset from signed curvature.
        let mut raw_off = vec![0.0f32; n];
        for i in 0..n {
            let mut k_sum = 0.0f32;
            for d in -2isize..=2 {
                let j = if self.is_circuit {
                    ((i as isize + d).rem_euclid(n as isize)) as usize
                } else {
                    (i as isize + d).clamp(0, n as isize - 1) as usize
                };
                let w = match d.abs() {
                    0 => 0.34,
                    1 => 0.23,
                    _ => 0.10,
                };
                k_sum += self.ribbon[j].signed_curvature * w;
            }
            let rhw = self.ribbon[i].road_half_width;
            let margin = if rhw < 4.2 { 0.0 } else { (rhw - 1.9).clamp(0.0, 3.6) };
            // Positive signed_curvature turns right; hug right (+margin) at apex.
            let frac = (k_sum / 0.018).clamp(-1.0, 1.0);
            raw_off[i] = frac * margin;
        }
        for _ in 0..3 {
            let prev = raw_off.clone();
            for i in 0..n {
                let a = prev[(i + n - 1) % n];
                let b = prev[i];
                let c = prev[(i + 1) % n];
                raw_off[i] = b * 0.5 + (a + c) * 0.25;
            }
        }
        for i in 0..n {
            let lim = (self.ribbon[i].road_half_width - 1.8).clamp(0.0, 3.6);
            self.ribbon[i].racing_offset = raw_off[i].clamp(-lim, lim);
        }
        self.rebuild_ribbon_grid();
    }

    fn rebuild_ribbon_grid(&mut self) {
        self.ribbon_grid.clear();
        let n = self.ribbon.len();
        if n < 2 {
            return;
        }
        let seg_count = if self.is_circuit { n } else { n - 1 };
        for i in 0..seg_count {
            let a = self.ribbon[i].center;
            let b = self.ribbon[(i + 1) % n].center;
            let (cx0, cz0) = ribbon_cell_of(a[0].min(b[0]) - 8.0, a[2].min(b[2]) - 8.0);
            let (cx1, cz1) = ribbon_cell_of(a[0].max(b[0]) + 8.0, a[2].max(b[2]) + 8.0);
            if (cx1 - cx0) > 32 || (cz1 - cz0) > 32 {
                continue;
            }
            for cz in cz0..=cz1 {
                for cx in cx0..=cx1 {
                    self.ribbon_grid.entry((cx, cz)).or_default().push(i as u32);
                }
            }
        }
    }

    /// Sample ground elevation, normal, and surface type directly beneath `(x, ref_y, z)`.
    /// Picks the highest triangle at or below `ref_y + 1.5`, falling back to the nearest above.
    pub fn sample_ground(&self, x: f32, z: f32, ref_y: f32) -> Option<GroundHit> {
        let cell = cell_of(x, z);
        let list = self.tri_grid.get(&cell)?;
        let mut best_below: Option<GroundHit> = None;
        let mut best_above: Option<(f32, GroundHit)> = None;

        for &tid in list {
            let tri = self.road_tris[tid as usize];
            let a = self.road_verts[tri.v[0] as usize];
            let b = self.road_verts[tri.v[1] as usize];
            let c = self.road_verts[tri.v[2] as usize];
            if let Some(y) = barycentric_y(x, z, a, b, c) {
                let surf = match tri.surface {
                    // Surface 7 is the paved street material under the official
                    // grid on several city courses, including their reverse layouts.
                    0 | 7 => match self.condition {
                        TrackCondition::Wet => SurfaceKind::Wet,
                        TrackCondition::Snow => SurfaceKind::Snow,
                        TrackCondition::Dirt => SurfaceKind::Dirt,
                        TrackCondition::Dry => SurfaceKind::Asphalt,
                    },
                    1 => match self.condition {
                        TrackCondition::Snow => SurfaceKind::Snow,
                        TrackCondition::Dirt => SurfaceKind::Dirt,
                        _ => SurfaceKind::Curb,
                    },
                    // Material 8 spans the entire road between the parapets
                    // on rally bridges. Excluding it breaks route continuity.
                    5 | 8 => match self.condition {
                        TrackCondition::Snow => SurfaceKind::Snow,
                        _ => SurfaceKind::Dirt,
                    },
                    _ => SurfaceKind::OffTrack,
                };
                let hit = GroundHit {
                    y,
                    normal: tri.normal,
                    surface: surf,
                };
                if y <= ref_y + 1.5 {
                    if best_below.is_none_or(|prev| y > prev.y) {
                        best_below = Some(hit);
                    }
                } else {
                    let dy = y - ref_y;
                    if best_above.is_none_or(|(pd, _)| dy < pd) {
                        best_above = Some((dy, hit));
                    }
                }
            }
        }
        best_below.or_else(|| best_above.map(|(_, h)| h))
    }

    /// Static point-vs-wall probe used by ribbon centering (symmetric distance test with
    /// deduplicated segments and overpass-safe vertical filtering).
    pub fn resolve_walls(&self, x: f32, z: f32, y: f32, radius: f32) -> Option<([f32; 2], [f32; 2])> {
        let cell = cell_of(x, z);
        let mut wids: Vec<u32> = Vec::with_capacity(32);
        for dz in -1..=1 {
            for dx in -1..=1 {
                if let Some(list) = self.wall_grid.get(&(cell.0 + dx, cell.1 + dz)) {
                    wids.extend_from_slice(list);
                }
            }
        }
        if wids.is_empty() {
            return None;
        }
        wids.sort_unstable();
        wids.dedup();

        let mut push = [0.0f32; 2];
        let mut n_sum = [0.0f32; 2];
        let mut hit = false;
        let r2 = radius * radius;
        for wid in wids {
            let seg = self.wall_segments[wid as usize];
            let abx = seg.b[0] - seg.a[0];
            let abz = seg.b[1] - seg.a[1];
            let denom = (abx * abx + abz * abz).max(1e-6);
            let t = (((x + push[0] - seg.a[0]) * abx + (z + push[1] - seg.a[1]) * abz) / denom)
                .clamp(0.0, 1.0);
            let seg_y = seg.y_a + (seg.y_b - seg.y_a) * t;
            if (seg_y - y).abs() > 3.2 {
                continue;
            }
            let cx = seg.a[0] + abx * t;
            let cz = seg.a[1] + abz * t;
            let px = x + push[0] - cx;
            let pz = z + push[1] - cz;
            let d2 = px * px + pz * pz;
            if d2 < r2 && d2 > 1e-8 {
                let d = d2.sqrt();
                let pen = radius - d;
                let nx = px / d;
                let nz = pz / d;
                push[0] += nx * pen;
                push[1] += nz * pen;
                n_sum[0] += nx * pen;
                n_sum[1] += nz * pen;
                hit = true;
            }
        }
        if !hit {
            return None;
        }
        let nl = (n_sum[0] * n_sum[0] + n_sum[1] * n_sum[1]).sqrt().max(1e-6);
        Some((push, [n_sum[0] / nl, n_sum[1] / nl]))
    }

    /// Swept one-sided oriented guardrail collision solver for moving vehicle body spheres:
    /// - Deduplicates wall segments across grid cells so multi-cell barriers are never double-pushed.
    /// - Uses interpolated segment elevation (`±3.2 m` window) so overpasses never block lower decks.
    /// - Runs earliest-hit swept segment crossing CCD (`(prev -> cur)` crossing `a -> b` from the
    ///   drivable side) so high-speed impacts or multi-car shoves can never tunnel through a wall.
    /// - Iterates 3 one-sided Gauss-Seidel passes pushing strictly onto the authoritative inward
    ///   `seg.normal` side and returns the weighted average normal.
    pub fn resolve_walls_swept(
        &self,
        prev_x: f32,
        prev_z: f32,
        x: f32,
        z: f32,
        y: f32,
        radius: f32,
    ) -> Option<([f32; 2], [f32; 2])> {
        let cell_cur = cell_of(x, z);
        let cell_prev = cell_of(prev_x, prev_z);
        let mut wids: Vec<u32> = Vec::with_capacity(48);
        for dz in -1..=1 {
            for dx in -1..=1 {
                if let Some(list) = self.wall_grid.get(&(cell_cur.0 + dx, cell_cur.1 + dz)) {
                    wids.extend_from_slice(list);
                }
            }
        }
        if cell_prev != cell_cur {
            for dz in -1..=1 {
                for dx in -1..=1 {
                    if let Some(list) = self.wall_grid.get(&(cell_prev.0 + dx, cell_prev.1 + dz)) {
                        wids.extend_from_slice(list);
                    }
                }
            }
        }
        if wids.is_empty() {
            return None;
        }
        wids.sort_unstable();
        wids.dedup();

        let mut cur_x = x;
        let mut cur_z = z;
        let mut n_sum = [0.0f32; 2];
        let mut hit = false;

        // 1. Earliest-hit swept crossing CCD: if `(prev -> cur)` crossed any drivable-facing wall
        //    segment, clamp immediately back onto its drivable side before penetration iterations.
        let mv_x = cur_x - prev_x;
        let mv_z = cur_z - prev_z;
        if mv_x * mv_x + mv_z * mv_z > 1e-6 {
            let mut best_u = f32::INFINITY;
            let mut best_seg: Option<(WallSegment, f32)> = None;
            for &wid in &wids {
                let seg = self.wall_segments[wid as usize];
                let s_prev = (prev_x - seg.a[0]) * seg.normal[0] + (prev_z - seg.a[1]) * seg.normal[1];
                if s_prev < -0.15 {
                    continue;
                }
                let s_cur = (cur_x - seg.a[0]) * seg.normal[0] + (cur_z - seg.a[1]) * seg.normal[1];
                if s_cur >= radius {
                    continue;
                }
                if let Some((u, seg_t)) = segment_intersect_2d(
                    [prev_x, prev_z],
                    [cur_x, cur_z],
                    seg.a,
                    seg.b,
                    0.06,
                ) {
                    let seg_y = seg.y_a + (seg.y_b - seg.y_a) * seg_t;
                    if (seg_y - y).abs() > 3.2 {
                        continue;
                    }
                    if u < best_u {
                        best_u = u;
                        best_seg = Some((seg, seg_t));
                    }
                }
            }
            if let Some((seg, seg_t)) = best_seg {
                let abx = seg.b[0] - seg.a[0];
                let abz = seg.b[1] - seg.a[1];
                let denom = (abx * abx + abz * abz).max(1e-6);
                let t = (((cur_x - seg.a[0]) * abx + (cur_z - seg.a[1]) * abz) / denom)
                    .clamp(0.0, 1.0);
                let _ = seg_t;
                let cx = seg.a[0] + abx * t;
                let cz = seg.a[1] + abz * t;
                let target_x = cx + seg.normal[0] * (radius + 0.02);
                let target_z = cz + seg.normal[1] * (radius + 0.02);
                let moved = ((target_x - cur_x).powi(2) + (target_z - cur_z).powi(2)).sqrt().max(0.1);
                cur_x = target_x;
                cur_z = target_z;
                n_sum[0] += seg.normal[0] * moved;
                n_sum[1] += seg.normal[1] * moved;
                hit = true;
            }
        }

        // 2. 3-pass one-sided Gauss-Seidel solver so corners & joined segments settle cleanly
        //    without ever pushing a vehicle out the backside of a guardrail.
        let r2 = radius * radius;
        for _iter in 0..3 {
            let mut iter_hit = false;
            for &wid in &wids {
                let seg = self.wall_segments[wid as usize];
                let abx = seg.b[0] - seg.a[0];
                let abz = seg.b[1] - seg.a[1];
                let denom = (abx * abx + abz * abz).max(1e-6);
                let raw_t = ((cur_x - seg.a[0]) * abx + (cur_z - seg.a[1]) * abz) / denom;
                let t = raw_t.clamp(0.0, 1.0);
                let seg_y = seg.y_a + (seg.y_b - seg.y_a) * t;
                if (seg_y - y).abs() > 3.2 {
                    continue;
                }
                let cx = seg.a[0] + abx * t;
                let cz = seg.a[1] + abz * t;
                let px = cur_x - cx;
                let pz = cur_z - cz;
                let d2 = px * px + pz * pz;
                if d2 >= r2 {
                    continue;
                }
                let s_cur = px * seg.normal[0] + pz * seg.normal[1];
                let s_prev =
                    (prev_x - seg.a[0]) * seg.normal[0] + (prev_z - seg.a[1]) * seg.normal[1];
                // Ignore unrelated back-facing walls (e.g. far side of a thin pit divider island)
                // when the vehicle was already strictly behind that wall before this step.
                if s_prev < -0.15 && s_cur < -0.05 {
                    continue;
                }
                if raw_t > 0.0 && raw_t < 1.0 {
                    // Interior of wall edge: push strictly along authoritative inward normal.
                    if s_cur < radius && s_cur > -radius {
                        let pen = radius - s_cur;
                        cur_x += seg.normal[0] * pen;
                        cur_z += seg.normal[1] * pen;
                        n_sum[0] += seg.normal[0] * pen;
                        n_sum[1] += seg.normal[1] * pen;
                        hit = true;
                        iter_hit = true;
                    }
                } else {
                    // Wall vertex / convex corner tip: smooth radial slide on drivable side,
                    // authoritative inward push if embedded behind vertex.
                    let d = d2.sqrt();
                    let (nx, nz, pen) = if d > 1e-5 && s_cur >= -0.35 * d {
                        (px / d, pz / d, radius - d)
                    } else if s_cur > -radius {
                        (seg.normal[0], seg.normal[1], (radius - s_cur).max(0.0))
                    } else {
                        continue;
                    };
                    if pen > 1e-5 {
                        cur_x += nx * pen;
                        cur_z += nz * pen;
                        n_sum[0] += nx * pen;
                        n_sum[1] += nz * pen;
                        hit = true;
                        iter_hit = true;
                    }
                }
            }
            if !iter_hit {
                break;
            }
        }

        if !hit {
            return None;
        }
        let nl = (n_sum[0] * n_sum[0] + n_sum[1] * n_sum[1]).sqrt();
        let norm = if nl > 1e-6 {
            [n_sum[0] / nl, n_sum[1] / nl]
        } else {
            let px = cur_x - x;
            let pz = cur_z - z;
            let pl = (px * px + pz * pz).sqrt().max(1e-6);
            [px / pl, pz / pl]
        };
        Some(([cur_x - x, cur_z - z], norm))
    }

    /// Project a world position onto the closest ribbon segment and return
    /// `(ribbon_index, v_coord_meters, signed_lateral_offset, closest_center)`.
    /// Uses a 64 m spatial hash grid for O(1) local lookup (crucial for 20 km+ endurance circuits),
    /// falling back to a full scan whenever the query point is far from the track corridor.
    pub fn project_onto_ribbon(&self, x: f32, z: f32) -> Option<(usize, f32, f32, Vec3)> {
        self.project_scored(x, z, |_, _| 0.0)
    }

    /// Continuity-aware projection for tracking a moving car: prefers ribbon segments whose
    /// `v` lies near `hint_v` (the car's previous projection) and whose centerline height is
    /// close to `y`, so self-overlapping slalom layouts, hairpin stacks and overpasses never make
    /// progress jump hundreds of meters between unrelated segments.
    pub fn project_onto_ribbon_hint(
        &self,
        x: f32,
        y: f32,
        z: f32,
        hint_v: f32,
    ) -> Option<(usize, f32, f32, Vec3)> {
        if !hint_v.is_finite() || !y.is_finite() {
            return self.project_onto_ribbon(x, z);
        }
        let len = self.track_length.max(1.0);
        let circuit = self.is_circuit;
        self.project_scored(x, z, move |v, cy| {
            let mut dv = (v - hint_v).abs();
            if circuit {
                dv = dv.min(len - dv);
            }
            // A car advances < 1.5 m per 60 Hz tick, so anything beyond ~15 m from the previous
            // projection is almost certainly a neighbouring branch of a self-overlapping layout.
            let v_pen = ((dv - 15.0).max(0.0) * 0.8).powi(2);
            let y_pen = ((cy - y).abs() - 3.0).max(0.0) * 6.0;
            v_pen + y_pen * y_pen
        })
    }

    fn project_scored(
        &self,
        x: f32,
        z: f32,
        penalty: impl Fn(f32, f32) -> f32,
    ) -> Option<(usize, f32, f32, Vec3)> {
        let n = self.ribbon.len();
        if n < 2 {
            return None;
        }
        let seg_count = if self.is_circuit { n } else { n - 1 };
        let eval_seg = |i: usize, best_d2: &mut f32, best_raw: &mut f32, best: &mut (usize, f32, f32, Vec3)| {
            let j = (i + 1) % n;
            let a = self.ribbon[i];
            let b = self.ribbon[j];
            let abx = b.center[0] - a.center[0];
            let abz = b.center[2] - a.center[2];
            let denom = (abx * abx + abz * abz).max(1e-6);
            let t = (((x - a.center[0]) * abx + (z - a.center[2]) * abz) / denom).clamp(0.0, 1.0);
            let cx = a.center[0] + abx * t;
            let cy = a.center[1] + (b.center[1] - a.center[1]) * t;
            let cz = a.center[2] + abz * t;
            let dx = x - cx;
            let dz = z - cz;
            let d2 = dx * dx + dz * dz;
            if d2 >= *best_d2 {
                return;
            }
            let mut dv = b.v_coord - a.v_coord;
            if dv < 0.0 && self.is_circuit {
                dv += self.track_length;
            }
            let v = a.v_coord + dv * t;
            let v = if self.is_circuit {
                v.rem_euclid(self.track_length.max(1.0))
            } else {
                v
            };
            let score = d2 + penalty(v, cy);
            if score < *best_d2 {
                *best_d2 = score;
                *best_raw = d2;
                let len = denom.sqrt();
                let rx = -abz / len;
                let rz = abx / len;
                let lat = dx * rx + dz * rz;
                *best = (i, v, lat, [cx, cy, cz]);
            }
        };

        let mut best_d2 = f32::INFINITY;
        let mut best_raw = f32::INFINITY;
        let mut best = (0usize, 0.0f32, 0.0f32, self.ribbon[0].center);

        if !self.ribbon_grid.is_empty() && seg_count > 64 {
            let (cx, cz) = ribbon_cell_of(x, z);
            for dz in -1..=1 {
                for dx in -1..=1 {
                    if let Some(list) = self.ribbon_grid.get(&(cx + dx, cz + dz)) {
                        for &idx in list {
                            eval_seg(idx as usize, &mut best_d2, &mut best_raw, &mut best);
                        }
                    }
                }
            }
            // Guaranteed globally exact whenever closest segment is within one cell radius (64 m).
            if best_raw <= RIBBON_CELL_SIZE * RIBBON_CELL_SIZE {
                return Some(best);
            }
            best_d2 = f32::INFINITY;
            best_raw = f32::INFINITY;
        }

        for i in 0..seg_count {
            eval_seg(i, &mut best_d2, &mut best_raw, &mut best);
        }
        Some(best)
    }

    /// Sample an interpolated `(center, tangent, half_width, curvature)` at `v_coord` meters.
    pub fn sample_ribbon_at(&self, v_coord: f32) -> Option<RibbonPoint> {
        let n = self.ribbon.len();
        if n == 0 {
            return None;
        }
        if n == 1 {
            return Some(self.ribbon[0]);
        }
        let len = self.track_length.max(1.0);
        let v = if self.is_circuit {
            v_coord.rem_euclid(len)
        } else {
            v_coord.clamp(self.ribbon[0].v_coord, self.ribbon[n - 1].v_coord)
        };
        // Finalized ribbons are sorted by distance. Use the last point at or before v,
        // including the closing interval before a circuit's first vertex.
        let next_point = self.ribbon.partition_point(|p| p.v_coord <= v);
        let idx = next_point
            .checked_sub(1)
            .unwrap_or(if self.is_circuit { n - 1 } else { 0 });
        let next = (idx + 1) % n;
        let a = self.ribbon[idx];
        let b = self.ribbon[next];
        let mut span = b.v_coord - a.v_coord;
        if span <= 0.0 {
            span += len;
        }
        let mut dv = v - a.v_coord;
        if dv < 0.0 {
            dv += len;
        }
        let t = (dv / span.max(1e-3)).clamp(0.0, 1.0);
        let lerp3 = |p: Vec3, q: Vec3| [p[0] + (q[0] - p[0]) * t, p[1] + (q[1] - p[1]) * t, p[2] + (q[2] - p[2]) * t];
        Some(RibbonPoint {
            left: lerp3(a.left, b.left),
            center: lerp3(a.center, b.center),
            right: lerp3(a.right, b.right),
            v_coord: v,
            half_width: a.half_width + (b.half_width - a.half_width) * t,
            road_half_width: a.road_half_width + (b.road_half_width - a.road_half_width) * t,
            tangent: normalize(lerp3(a.tangent, b.tangent)),
            curvature: a.curvature + (b.curvature - a.curvature) * t,
            signed_curvature: a.signed_curvature + (b.signed_curvature - a.signed_curvature) * t,
            racing_offset: a.racing_offset + (b.racing_offset - a.racing_offset) * t,
        })
    }

    /// Keep the steering target in the current lane on divided sprint stages.
    /// A common guide can cross the median even when both strips run straight.
    pub fn driving_target(&self, pos: Vec3, target: Vec3) -> Vec3 {
        if self.is_circuit
            || self
                .resolve_walls_swept(pos[0], pos[2], target[0], target[2], pos[1], 1.0)
                .is_none()
        {
            return target;
        }
        let Some(slot) = self.grid.first() else {
            return target;
        };
        let (fx, fz) = slot.yaw.sin_cos();
        let ahead = (target[0] - pos[0]) * fx + (target[2] - pos[2]) * fz;
        let x = pos[0] + ahead * fx;
        let z = pos[2] + ahead * fz;
        if ahead > 1.0
            && self
                .resolve_walls_swept(pos[0], pos[2], x, z, pos[1], 1.0)
                .is_none()
        {
            if let Some(hit) = self.sample_ground(x, z, pos[1]) {
                if hit.surface.is_drivable() && (hit.y - pos[1]).abs() < 2.0 {
                    return [x, hit.y, z];
                }
            }
        }
        target
    }

    /// A practice pad is bounded by walls, independently of its AI guide.
    pub fn is_practice_pad(&self) -> bool {
        self.practice_pad
    }

    /// Some open practice pads provide just one point or a straight reference
    /// through an enclosed area. Build a guide for recovery and AI cruising using
    /// the actual paved surface. Keep the native start for cone challenges.
    pub fn prepare_practice_pad(&mut self, preserve_grid: bool) {
        if self.track_length > 300.0
            || !self.checkpoints.is_empty()
            || self.license_sections.iter().any(Option::is_some)
            || self.grid.len() > 2
            || self.markers.len() < 3
            || self.road_tris.is_empty()
        {
            return;
        }
        let Some(grid) = self.grid.first().copied() else {
            return;
        };
        let mut field = Aabb::EMPTY;
        for marker in self.markers.iter().filter(|m| m.kind <= 2) {
            field.expand(marker.pos);
        }
        if !field.is_valid() || field.max[1] - field.min[1] > 2.0 {
            return;
        }
        // A license with a usable native guide must keep its original reset route.
        if preserve_grid && self.ribbon.len() >= 2 {
            self.practice_pad = true;
            return;
        }
        let radius = self.track_length / std::f32::consts::TAU;
        if !(20.0..=50.0).contains(&radius) {
            return;
        }
        let mut center = field.center();
        center[1] = grid.pos[1];
        let size = sub(self.bounds.max, self.bounds.min);
        let mid = self.bounds.center();
        let mut candidates = vec![center];
        // Interior barriers sometimes divide the lot into separate practice areas.
        // Only look outside the cone field in ordinary races without cone objectives.
        if !preserve_grid {
            for fz in [0.0, -0.10, -0.20, -0.28, 0.12] {
                for fx in [0.0, 0.18, -0.18, 0.28, -0.28] {
                    candidates.push([mid[0] + size[0] * fx, center[1], mid[2] + size[2] * fz]);
                }
            }
        }
        let Some((center, radius)) = [radius, radius * 0.8, radius * 0.6, radius * 0.5]
            .into_iter()
            .filter(|&r| r >= 16.0)
            .find_map(|r| {
                candidates
                    .iter()
                    .copied()
                    .find(|&c| self.clear_practice_lane(c, r))
                    .map(|c| (c, r))
            })
        else {
            return;
        };
        // In a narrow enclosure, shrinking the turns need not halve the lap
        // length or force six cars onto a tiny circle. Keep the original length
        // with two straights when the whole oval clears the pavement and walls.
        let straight = (self.track_length - radius * std::f32::consts::TAU) * 0.5;
        let (mut ring, length) =
            if !preserve_grid && straight >= 8.0 && self.clear_oval(center, radius, straight) {
                let samples = (self.track_length / 4.0).ceil() as usize;
                let points = (0..samples)
                    .map(|i| {
                        oval_point(
                            center,
                            radius,
                            straight,
                            self.track_length * i as f32 / samples as f32,
                        )
                    })
                    .collect();
                (points, self.track_length)
            } else {
                circle_ribbon(center, grid.pos[1], radius)
            };
        for point in &mut ring {
            for pos in [&mut point.center, &mut point.left, &mut point.right] {
                let Some(hit) = self.sample_ground(pos[0], pos[2], pos[1] + 2.0) else {
                    return;
                };
                pos[1] = hit.y;
            }
        }
        if !preserve_grid {
            let mut slots = Vec::with_capacity(6);
            let stride = (7.0 * ring.len() as f32 / length).ceil() as usize;
            for i in 0..6 {
                let p = ring[ring.len() - 1 - (i * stride) % ring.len()];
                let lane = if i % 2 == 0 { 2.0 } else { -2.0 };
                let x = p.center[0] - p.tangent[2] * lane;
                let z = p.center[2] + p.tangent[0] * lane;
                let Some(hit) = self.sample_ground(x, z, p.center[1] + 2.0) else {
                    return;
                };
                slots.push(GridSlot {
                    pos: [x, hit.y, z],
                    yaw: p.tangent[0].atan2(p.tangent[2]),
                });
            }
            self.grid = slots;
        }
        self.practice_pad = true;
        self.ribbon = ring;
        self.track_length = length;
        self.is_circuit = true;
        self.rebuild_ribbon_grid();
    }

    fn clear_practice_lane(&self, center: Vec3, radius: f32) -> bool {
        self.clear_oval(center, radius, 0.)
    }

    fn clear_oval(&self, center: Vec3, radius: f32, straight: f32) -> bool {
        // Reject dividers, gaps and grade changes before mutating the course.
        let length = radius * std::f32::consts::TAU + straight * 2.0;
        let samples = (length * (1.0 + 6.0 / radius)).ceil() as usize;
        for i in 0..samples {
            let p = oval_point(center, radius, straight, length * i as f32 / samples as f32);
            for offset in [-6.0, 0.0, 6.0] {
                let x = p.center[0] + offset * p.tangent[2];
                let z = p.center[2] - offset * p.tangent[0];
                let Some(hit) = self.sample_ground(x, z, center[1] + 2.0) else {
                    return false;
                };
                if !hit.surface.is_drivable()
                    || (hit.y - center[1]).abs() > 1.0
                    || self.resolve_walls(x, z, hit.y, 3.6).is_some()
                {
                    return false;
                }
            }
        }
        true
    }

    /// Synthesize a flat fallback runway when a course lacks an `RNW4` chunk.
    pub fn fallback_from_bounds(bounds: Aabb) -> Self {
        let c = bounds.center();
        let y = bounds.min[1].is_finite().then_some(bounds.min[1] + 0.5).unwrap_or(0.0);
        let r = (bounds.radius() * 0.25).clamp(25.0, 120.0);
        let (ribbon, acc) = circle_ribbon(c, y, r);
        let mut rw = Self {
            track_length: acc,
            bounds,
            grid: Vec::new(),
            checkpoints: vec![acc * 0.33, acc * 0.66],
            license_sections: Vec::new(),
            markers: Vec::new(),
            practice_pad: false,
            ribbon,
            road_verts: Vec::new(),
            road_tris: Vec::new(),
            wall_segments: Vec::new(),
            is_circuit: true,
            condition: TrackCondition::Dry,
            tri_grid: HashMap::new(),
            wall_grid: HashMap::new(),
            ribbon_grid: HashMap::new(),
        };
        rw.rebuild_ribbon_grid();
        let p0 = rw.ribbon[0];
        let yaw = p0.tangent[0].atan2(p0.tangent[2]);
        for i in 0..6 {
            let back = i as f32 * 7.0;
            let side = if i % 2 == 0 { -2.5 } else { 2.5 };
            rw.grid.push(GridSlot {
                pos: [
                    p0.center[0] - p0.tangent[0] * back + p0.tangent[2] * side,
                    y,
                    p0.center[2] - p0.tangent[2] * back - p0.tangent[0] * side,
                ],
                yaw,
            });
        }
        rw
    }
}

/// Equal-distance sample on two semicircles joined by parallel straights.
fn oval_point(c: Vec3, radius: f32, straight: f32, distance: f32) -> RibbonPoint {
    let arc = std::f32::consts::PI * radius;
    let half = arc + straight;
    let (d, sign) = if distance < half {
        (distance, 1.0)
    } else {
        (distance - half, -1.0)
    };
    let a = (d / radius).min(std::f32::consts::PI) - std::f32::consts::FRAC_PI_2;
    let (sin, cos) = a.sin_cos();
    let cx = straight * 0.5 - (d - arc).max(0.0);
    let point = |r| [c[0] + sign * (cx + cos * r), c[1], c[2] + sign * sin * r];
    let curvature = if d < arc { radius.recip() } else { 0.0 };
    RibbonPoint {
        left: point(radius + 8.0),
        center: point(radius),
        right: point(radius - 8.0),
        v_coord: distance,
        half_width: 8.0,
        road_half_width: 8.0,
        tangent: [-sign * sin, 0.0, sign * cos],
        curvature,
        signed_curvature: curvature,
        racing_offset: 0.0,
    }
}

fn circle_ribbon(c: Vec3, y: f32, r: f32) -> (Vec<RibbonPoint>, f32) {
    let mut ribbon = Vec::new();
    let segs = 32;
    let mut acc = 0.0f32;
    for i in 0..segs {
        let a = (i as f32) * std::f32::consts::TAU / segs as f32;
        let cx = c[0] + a.cos() * r;
        let cz = c[2] + a.sin() * r;
        let lx = c[0] + a.cos() * (r - 8.0);
        let lz = c[2] + a.sin() * (r - 8.0);
        let rx = c[0] + a.cos() * (r + 8.0);
        let rz = c[2] + a.sin() * (r + 8.0);
        ribbon.push(RibbonPoint {
            left: [lx, y, lz],
            center: [cx, y, cz],
            right: [rx, y, rz],
            v_coord: acc,
            half_width: 8.0,
            road_half_width: 8.0,
            tangent: [-a.sin(), 0.0, a.cos()],
            curvature: 1.0 / r,
            signed_curvature: -1.0 / r,
            racing_offset: 0.0,
        });
        acc += std::f32::consts::TAU * r / segs as f32;
    }
    (ribbon, acc)
}

fn is_ribbon_closed(ribbon: &[RibbonPoint]) -> bool {
    if ribbon.len() < 4 {
        return false;
    }
    let a = ribbon[0].center;
    let b = ribbon[ribbon.len() - 1].center;
    let dx = b[0] - a[0];
    let dz = b[2] - a[2];
    (dx * dx + dz * dz).sqrt() < 120.0
}

#[inline]
fn barycentric_y(px: f32, pz: f32, a: Vec3, b: Vec3, c: Vec3) -> Option<f32> {
    let v0x = c[0] - a[0];
    let v0z = c[2] - a[2];
    let v1x = b[0] - a[0];
    let v1z = b[2] - a[2];
    let v2x = px - a[0];
    let v2z = pz - a[2];

    let dot00 = v0x * v0x + v0z * v0z;
    let dot01 = v0x * v1x + v0z * v1z;
    let dot02 = v0x * v2x + v0z * v2z;
    let dot11 = v1x * v1x + v1z * v1z;
    let dot12 = v1x * v2x + v1z * v2z;

    let denom = dot00 * dot11 - dot01 * dot01;
    if denom.abs() < 1e-8 {
        return None;
    }
    let inv = 1.0 / denom;
    let u = (dot11 * dot02 - dot01 * dot12) * inv;
    let v = (dot00 * dot12 - dot01 * dot02) * inv;
    if u >= -1e-4 && v >= -1e-4 && (u + v) <= 1.0 + 1e-4 {
        Some(a[1] + u * (c[1] - a[1]) + v * (b[1] - a[1]))
    } else {
        None
    }
}

#[inline]
fn segment_intersect_2d(
    p0: [f32; 2],
    p1: [f32; 2],
    a: [f32; 2],
    b: [f32; 2],
    seg_pad: f32,
) -> Option<(f32, f32)> {
    let rx = p1[0] - p0[0];
    let rz = p1[1] - p0[1];
    let sx = b[0] - a[0];
    let sz = b[1] - a[1];
    let denom = rx * sz - rz * sx;
    if denom.abs() < 1e-7 {
        return None;
    }
    let qpx = a[0] - p0[0];
    let qpz = a[1] - p0[1];
    let u = (qpx * sz - qpz * sx) / denom;
    let t = (qpx * rz - qpz * rx) / denom;
    if (-0.02..=1.02).contains(&u) && (-seg_pad..=(1.0 + seg_pad)).contains(&t) {
        Some((u.clamp(0.0, 1.0), t.clamp(0.0, 1.0)))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oval_joins_straights_without_skipping_distance() {
        let r = 18.0;
        let straight = 50.0;
        let length = std::f32::consts::TAU * r + 2.0 * straight;
        let mut p = oval_point([0.; 3], r, straight, 0.0);
        for i in 1..=256 {
            let next = oval_point([0.; 3], r, straight, length * i as f32 / 256.0);
            let delta = sub(next.center, p.center);
            assert!((dot(delta, p.tangent) - length / 256.0).abs() < 0.005);
            assert!(dot(p.tangent, next.tangent) > 0.99);
            p = next;
        }
        assert!(p.center[0] > 24.99 && (p.center[2] + r).abs() < 0.01);
    }

    #[test]
    fn signed_straight_keeps_the_run_in_without_a_return_lane() {
        let mut data = vec![0u8; 0xa0 + 5 * 40];
        data[..4].copy_from_slice(RNW4_MAGIC);
        let size = data.len() as u32;
        data[8..12].copy_from_slice(&size.to_le_bytes());
        data[0x10..0x14].copy_from_slice(&4u32.to_le_bytes());
        data[0x14..0x18].copy_from_slice(&800f32.to_le_bytes());
        data[0x3c..0x3e].copy_from_slice(&5u16.to_le_bytes());
        data[0x60..0x64].copy_from_slice(&0xa0u32.to_le_bytes());
        for (i, v) in [-200f32, -50., 0., 200., 600.].into_iter().enumerate() {
            let base = 0xa0 + i * 40;
            for offset in [0, 12, 24, 36] {
                data[base + offset..base + offset + 4].copy_from_slice(&v.to_le_bytes());
            }
        }
        let rw = Runway::parse(&data).unwrap();
        assert!(!rw.is_circuit);
        assert_eq!(rw.track_length, 600.0);
        for v in [-175., -20., 0., 20., 600.] {
            let p = rw.sample_ribbon_at(v).unwrap();
            assert!(p.tangent[0] > 0.99);
            assert!((p.center[0] - v).abs() < 0.001);
            assert!((rw.project_onto_ribbon(v, 0.).unwrap().1 - v).abs() < 0.001);
        }
    }

    #[test]
    fn practice_guide_checks_pavement_and_preserves_the_recorded_exam_slot() {
        let mut pad = Runway::fallback_from_bounds(Aabb {
            min: [-70.0, 0., -70.0],
            max: [70.0, 0., 70.0],
        });
        pad.grid.truncate(1);
        pad.ribbon.truncate(1);
        pad.checkpoints.clear();
        pad.is_circuit = false;
        for (x, z) in [(-10., -10.), (10., -10.), (0., 10.)] {
            pad.markers.push(CourseMarker {
                kind: 0,
                pos: [x, 0., z],
            });
        }
        pad.road_verts = vec![
            [-60., 0., -60.],
            [60., 0., -60.],
            [-60., 0., 60.],
            [60., 0., 60.],
        ];
        for v in [[0, 1, 2], [2, 1, 3]] {
            pad.road_tris.push(RoadTri {
                v,
                surface: 0,
                flags: 0,
                normal: [0., 1., 0.],
            });
        }
        // No triangle lookup entries yet. A missing surface must not create a shortcut.
        pad.prepare_practice_pad(false);
        assert!(!pad.is_practice_pad());
        assert_eq!(pad.ribbon.len(), 1);
        for x in -4..=3 {
            for z in -4..=3 {
                pad.tri_grid.insert((x, z), vec![0, 1]);
            }
        }
        let slot = pad.grid[0];
        let mut exam = pad.clone();
        exam.prepare_practice_pad(true);
        assert!(exam.is_practice_pad());
        assert_eq!(exam.grid.len(), 1);
        assert_eq!(exam.grid[0].pos, slot.pos);
        assert_eq!(exam.grid[0].yaw, slot.yaw);
        assert!(exam.project_onto_ribbon(0., 0.).is_some());
        let mut blocked = pad.clone();
        blocked.push_wall_segment([-60., 0.], [60., 0.], 0., 0.);
        assert!(!blocked.clear_practice_lane([0.; 3], 25.0));
        assert!(!blocked.clear_oval([0.; 3], 18.0, 40.0));
        let mut divided = pad.clone();
        divided.grid[0].yaw = 0.0;
        divided.push_wall_segment([0., -40.], [0., 40.], 0., 0.);
        let pos = [5., 0., 0.];
        assert_eq!(divided.driving_target(pos, [-5., 0., 15.]), [5., 0., 15.]);
        assert_eq!(divided.driving_target(pos, [4., 0., 15.]), [4., 0., 15.]);
        pad.prepare_practice_pad(false);
        assert!(pad.is_circuit);
        assert_eq!(pad.grid.len(), 6);
        for (i, g) in pad.grid.iter().enumerate() {
            assert!(pad.sample_ground(g.pos[0], g.pos[2], 2.).is_some());
            assert!(pad.grid[..i]
                .iter()
                .all(|o| length(sub(g.pos, o.pos)) > 5.0));
        }
    }

    #[test]
    fn folded_stations_rejoin_in_order_only_when_the_entire_lane_is_clear() {
        let mut rw = Runway::fallback_from_bounds(Aabb {
            min: [0., 0., -8.],
            max: [40., 1., 8.],
        });
        rw.road_verts = vec![[0., 0., -8.], [40., 0., -8.], [0., 0., 8.], [40., 0., 8.]];
        for v in [[0, 1, 2], [2, 1, 3]] {
            rw.road_tris.push(RoadTri {
                v,
                surface: 0,
                flags: 0,
                normal: [0., 1., 0.],
            });
        }
        for x in 0..=2 {
            rw.tri_grid.insert((x, 0), vec![0, 1]);
        }
        let original = [0., 8., 8.1, 2., 6., 32.].map(|x| [x, 0., 0.]);
        let mut lane = original;
        let mut widths = [5.; 6];
        rw.repair_folds(&mut lane, &mut widths);
        assert!(lane.windows(2).all(|w| w[0][0] < w[1][0]));
        assert_eq!(lane[1], original[1]);
        assert_eq!(lane[5], original[5]);
        rw.push_wall_segment([20., -8.], [20., 8.], 0., 0.);
        let mut blocked = original;
        rw.repair_folds(&mut blocked, &mut widths);
        assert_eq!(blocked, original);
    }

    #[test]
    fn missing_seed_height_is_interpolated_before_searching_for_the_lane() {
        let mut rw = Runway::fallback_from_bounds(Aabb {
            min: [0., 0., -6.],
            max: [120., 1., 6.],
        });
        rw.grid.clear();
        rw.is_circuit = false;
        rw.track_length = 110.;
        rw.ribbon.truncate(3);
        for (point, center) in
            rw.ribbon
                .iter_mut()
                .zip([[5., 0., 0.], [55., 35., 18.], [105., 0., 0.]])
        {
            point.center = center;
            point.v_coord = center[0];
        }
        rw.road_verts = vec![[0., 0., -6.], [120., 0., -6.], [0., 0., 6.], [120., 0., 6.]];
        for v in [[0, 1, 2], [2, 1, 3]] {
            rw.road_tris.push(RoadTri {
                v,
                surface: 0,
                flags: 0,
                normal: [0., 1., 0.],
            });
        }
        for x in 0..8 {
            for z in -1..=0 {
                rw.tri_grid.insert((x, z), vec![0, 1]);
            }
        }
        rw.finalize_ribbon();
        for p in &rw.ribbon {
            assert!(p.center[1].abs() < 0.01 && p.center[2].abs() < 6.);
        }
    }

    #[test]
    fn underpass_samples_stay_on_the_recorded_lower_deck() {
        let mut rw = Runway::fallback_from_bounds(Aabb {
            min: [-80., 0., -80.],
            max: [80., 5., 80.],
        });
        rw.is_circuit = false;
        rw.grid.clear();
        rw.ribbon.truncate(2);
        for (i, point) in rw.ribbon.iter_mut().enumerate() {
            let z = 1.0 + 2.0 * i as f32;
            point.center = [1., 0.4, z];
            point.left = [0., 0.4, z];
            point.right = [2., 0.4, z];
        }
        for deck in [0., 24.] {
            let base = rw.road_verts.len() as u16;
            rw.road_verts
                .extend([[0., deck, 0.], [8., deck, 0.], [0., deck, 8.]]);
            rw.road_tris.push(RoadTri {
                v: [base, base + 1, base + 2],
                surface: 0,
                flags: 0,
                normal: [0., 1., 0.],
            });
        }
        rw.tri_grid.insert((0, 0), vec![0, 1]);
        rw.finalize_ribbon();
        assert!(rw.ribbon.iter().all(|p| p.center[1].abs() < 0.001));
    }

    #[test]
    fn grid_lane_follows_the_near_side_of_a_parallel_divider() {
        let mut rw = Runway::fallback_from_bounds(Aabb {
            min: [-100.0, 0.0, -100.0],
            max: [100.0, 0.0, 100.0],
        });
        rw.grid = vec![
            GridSlot {
                pos: [2., 0., 0.],
                yaw: 0.,
            },
            GridSlot {
                pos: [-2., 0., -8.],
                yaw: 0.,
            },
        ];
        rw.push_wall_segment([6., -60.], [6., 80.], 0., 0.);
        let mut centers = [
            [15., 0., -40.],
            [15., 0., 0.],
            [15., 0., 40.],
            [15., 0., 110.],
        ];
        let mut widths = [4.; 4];
        rw.follow_grid_lane(
            &mut centers,
            &mut widths,
            &[[0., 0., 1.]; 4],
            |x, z, _| (x < 6. && z < 80.).then_some(0.),
            |p, _, _, _| (p, 5.),
        );
        for p in &centers[..3] {
            assert!(p[0].abs() < 0.01);
        }
        assert_eq!(centers[3][0], 15.);
    }

    #[test]
    fn street_grid_material_is_driveable_and_respects_wet_weather() {
        let mut rw = Runway::fallback_from_bounds(Aabb {
            min: [-50.0, 0.0, -50.0],
            max: [50.0, 0.0, 50.0],
        });
        rw.road_verts = vec![[0.; 3], [4., 0., 0.], [0., 0., 4.]];
        rw.road_tris.push(RoadTri {
            v: [0, 1, 2],
            surface: 7,
            flags: 0,
            normal: [0., 1., 0.],
        });
        rw.tri_grid.insert((0, 0), vec![0]);
        assert_eq!(
            rw.sample_ground(1., 1., 0.).unwrap().surface,
            SurfaceKind::Asphalt
        );
        rw.set_condition(TrackCondition::Wet);
        assert_eq!(
            rw.sample_ground(1., 1., 0.).unwrap().surface,
            SurfaceKind::Wet
        );
        rw.road_tris[0].surface = 8;
        rw.set_condition(TrackCondition::Dirt);
        assert_eq!(
            rw.sample_ground(1., 1., 0.).unwrap().surface,
            SurfaceKind::Dirt
        );
        rw.road_tris[0].surface = 3;
        assert_eq!(
            rw.sample_ground(1., 1., 0.).unwrap().surface,
            SurfaceKind::OffTrack
        );
    }

    #[test]
    fn timed_sections_keep_indices_wrap_and_validate_grid_offsets() {
        let mut data = [0u8; 0x110];
        data[0x54] = 3;
        data[0x9c] = 0xa0;
        data[0xc0..0xc4].copy_from_slice(&975f32.to_le_bytes());
        data[0xc4..0xc8].copy_from_slice(&125f32.to_le_bytes());
        data[0xca] = 1;
        data[0xd4..0xd8].copy_from_slice(&0x100u32.to_le_bytes());
        data[0x100..0x104].copy_from_slice(&3.5f32.to_le_bytes());
        data[0xe0..0xe4].copy_from_slice(&f32::NAN.to_le_bytes());
        let slots = license_sections(&data, 1000.0);
        assert_eq!(slots.len(), 3);
        assert!(slots[0].is_none() && slots[2].is_none());
        assert_eq!(slots[1].unwrap().distance(1000.0), 150.0);
        assert_eq!(slots[1].unwrap().grid.unwrap().pos[0], 3.5);
        data[0xd4..0xd8].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(license_sections(&data, 1000.0)[1].unwrap().grid.is_none());
        assert!(license_sections(&data[..0xff], 1000.0).is_empty());
        data[0x9c..0xa0].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(license_sections(&data, 1000.0).is_empty());
    }

    #[test]
    fn fallback_runway_projection_works() {
        let rw = Runway::fallback_from_bounds(Aabb {
            min: [-100.0, 0.0, -100.0],
            max: [100.0, 10.0, 100.0],
        });
        assert_eq!(rw.grid.len(), 6);
        let p = rw.sample_ribbon_at(rw.track_length * 0.25).unwrap();
        let proj = rw.project_onto_ribbon(p.center[0], p.center[2]).unwrap();
        assert!((proj.1 - rw.track_length * 0.25).abs() < 5.0);
    }

    #[test]
    fn sampling_covers_the_closing_interval_and_open_ends() {
        let mut rw = Runway::fallback_from_bounds(Aabb {
            min: [-100.0, 0.0, -100.0], max: [100.0, 0.0, 100.0],
        });
        rw.ribbon.truncate(3);
        rw.track_length = 100.0;
        for (point, v) in rw.ribbon.iter_mut().zip([10.0, 40.0, 90.0]) {
            point.v_coord = v;
            point.center[0] = v;
        }
        let sample = |rw: &Runway, d| rw.sample_ribbon_at(d).unwrap().center[0];
        assert_eq!(sample(&rw, 0.0), 50.0);
        assert_eq!(sample(&rw, -5.0), 70.0);
        assert_eq!(sample(&rw, 40.0), 40.0);
        assert_eq!(sample(&rw, 165.0), 65.0);
        rw.is_circuit = false;
        assert_eq!(sample(&rw, 0.0), 10.0);
        assert_eq!(sample(&rw, 102.0), 90.0);
    }

    #[test]
    fn swept_wall_prevents_tunneling_and_ignores_overpass() {
        let mut rw = Runway::fallback_from_bounds(Aabb {
            min: [-100.0, 0.0, -100.0],
            max: [100.0, 10.0, 100.0],
        });
        // Segment along x = 5.0 from z = -20 to z = +20: right normal = (+1, 0) (wait: dz=+40, -dx=0 -> (+1,0)).
        // Reverse order (z=+20 -> z=-20) gives right normal (-1, 0) pointing into x < 5.0!
        let seg = WallSegment {
            a: [5.0, 20.0],
            b: [5.0, -20.0],
            y_a: 0.0,
            y_b: 0.0,
            normal: [-1.0, 0.0],
        };
        // Overpass wall 6.2 m overhead directly across x = 0.0 (should NOT collide at y = 0.0).
        let over = WallSegment {
            a: [0.0, 20.0],
            b: [0.0, -20.0],
            y_a: 6.2,
            y_b: 6.2,
            normal: [-1.0, 0.0],
        };
        rw.wall_segments.push(seg);
        rw.wall_segments.push(over);
        for (wid, s) in rw.wall_segments.iter().enumerate() {
            let (cx0, cz0) = cell_of(s.a[0].min(s.b[0]) - 2.0, s.a[1].min(s.b[1]) - 2.0);
            let (cx1, cz1) = cell_of(s.a[0].max(s.b[0]) + 2.0, s.a[1].max(s.b[1]) + 2.0);
            for cz in cz0..=cz1 {
                for cx in cx0..=cx1 {
                    rw.wall_grid.entry((cx, cz)).or_default().push(wid as u32);
                }
            }
        }
        // Driving straight under 6.2 m overpass at y = 0.0 must NOT hit overpass wall.
        assert!(rw.resolve_walls_swept(-1.0, 0.0, 1.0, 0.0, 0.0, 1.0).is_none());
        // High-speed tunneling from x = 3.5 to x = 8.0 straight across x = 5.0 MUST snap back to x <= 4.0!
        let (push, wn) = rw
            .resolve_walls_swept(3.5, 0.0, 8.0, 0.0, 0.0, 1.0)
            .expect("must catch swept crossing");
        assert!(8.0 + push[0] <= 4.05, "tunnel escaped: final_x={}", 8.0 + push[0]);
        assert!(wn[0] < -0.9, "normal must point inward: wn={wn:?}");

        // Thin 0.05 m double-sided pit-divider wall at x = -10.0 / x = -9.95:
        // approaching from x < -10.0 (normal (-1, 0)) must NEVER be sucked through onto x > -9.95!
        let pit_l = WallSegment {
            a: [-10.0, 20.0],
            b: [-10.0, -20.0],
            y_a: 0.0,
            y_b: 0.0,
            normal: [-1.0, 0.0],
        };
        let pit_r = WallSegment {
            a: [-9.95, -20.0],
            b: [-9.95, 20.0],
            y_a: 0.0,
            y_b: 0.0,
            normal: [1.0, 0.0],
        };
        for s in [pit_l, pit_r] {
            let wid = rw.wall_segments.len() as u32;
            rw.wall_segments.push(s);
            let (cx0, cz0) = cell_of(s.a[0].min(s.b[0]) - 2.0, s.a[1].min(s.b[1]) - 2.0);
            let (cx1, cz1) = cell_of(s.a[0].max(s.b[0]) + 2.0, s.a[1].max(s.b[1]) + 2.0);
            for cz in cz0..=cz1 {
                for cx in cx0..=cx1 {
                    rw.wall_grid.entry((cx, cz)).or_default().push(wid);
                }
            }
        }
        let (push_pit, wn_pit) = rw
            .resolve_walls_swept(-10.4, 0.0, -10.35, 0.0, 0.0, 1.0)
            .expect("must resolve thin pit divider");
        assert!(
            -10.35 + push_pit[0] <= -10.95,
            "thin pit wall teleported car to wrong side: final_x={}",
            -10.35 + push_pit[0]
        );
        assert!(wn_pit[0] < -0.9, "thin pit normal wrong: {wn_pit:?}");
    }

    #[test]
    fn spatial_ribbon_grid_matches_endurance_scale_circuit() {
        // Synthesize a 256-segment 20.8 km closed circuit to exercise the O(1) ribbon_grid path.
        let r = 3310.0f32;
        let segs = 256usize;
        let mut ribbon = Vec::with_capacity(segs);
        let mut acc = 0.0f32;
        for i in 0..segs {
            let a = (i as f32) * std::f32::consts::TAU / segs as f32;
            let cx = a.cos() * r;
            let cz = a.sin() * r;
            ribbon.push(RibbonPoint {
                left: [a.cos() * (r - 6.0), 0.0, a.sin() * (r - 6.0)],
                center: [cx, 0.0, cz],
                right: [a.cos() * (r + 6.0), 0.0, a.sin() * (r + 6.0)],
                v_coord: acc,
                half_width: 6.0,
                road_half_width: 6.0,
                tangent: [-a.sin(), 0.0, a.cos()],
                curvature: 1.0 / r,
                signed_curvature: -1.0 / r,
                racing_offset: 0.0,
            });
            acc += std::f32::consts::TAU * r / segs as f32;
        }
        let mut rw = Runway {
            track_length: acc,
            bounds: Aabb {
                min: [-r - 20.0, -5.0, -r - 20.0],
                max: [r + 20.0, 15.0, r + 20.0],
            },
            grid: Vec::new(),
            checkpoints: vec![acc * 0.33, acc * 0.66],
            license_sections: Vec::new(),
            markers: Vec::new(),
            practice_pad: false,
            ribbon,
            road_verts: Vec::new(),
            road_tris: Vec::new(),
            wall_segments: Vec::new(),
            is_circuit: true,
            condition: TrackCondition::Dry,
            tri_grid: HashMap::new(),
            wall_grid: HashMap::new(),
            ribbon_grid: HashMap::new(),
        };
        rw.rebuild_ribbon_grid();
        assert!(!rw.ribbon_grid.is_empty());
        for k in 0..16 {
            let v_exp = (k as f32 + 0.37) * acc / 16.0;
            let p = rw.sample_ribbon_at(v_exp).unwrap();
            let rx = -p.tangent[2];
            let rz = p.tangent[0];
            let (_, v_got, lat_got, _) = rw
                .project_onto_ribbon(p.center[0] + rx * 3.5, p.center[2] + rz * 3.5)
                .unwrap();
            let mut dv = (v_got - v_exp).abs();
            if dv > acc * 0.5 {
                dv = acc - dv;
            }
            assert!(dv < 12.0, "ribbon_grid v mismatch: exp={v_exp} got={v_got}");
            assert!((lat_got - 3.5).abs() < 0.8, "ribbon_grid lat mismatch: got={lat_got}");
        }
    }

    #[test]
    fn rally_condition_inference_maps_dirt_and_snow_surfaces() {
        assert_eq!(TrackCondition::from_course_name("grandcanyon"), TrackCondition::Dirt);
        assert_eq!(TrackCondition::from_course_name("tahiti_maze"), TrackCondition::Dirt);
        assert_eq!(TrackCondition::from_course_name("smtsouth"), TrackCondition::Dirt);
        assert_eq!(TrackCondition::from_course_name("nursnow"), TrackCondition::Snow);
        assert_eq!(TrackCondition::from_course_name("icerace"), TrackCondition::Snow);
        assert_eq!(TrackCondition::from_course_name("rain_circuit"), TrackCondition::Wet);
    }
}
