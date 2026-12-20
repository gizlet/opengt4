//! Data-driven simulation state, asset catalog, 4-wheel physics, AI racing,
//! and viewer/camera logic.
//!
//! Contains zero hardcoded vehicles, courses, or progression rows; everything is
//! populated from the user-supplied [`AssetSource`].

pub mod career;
pub mod ghost;
mod guide;
pub mod physics;
pub mod race;
pub mod replay;

use std::collections::BTreeSet;

use opengt4_formats::math::{add, cross, normalize, scale_v3, sub, Aabb, Mat4, Vec3};
use opengt4_formats::specdb::{self, IdIndexEntry, SpecDbSummary};
use opengt4_formats::{AssetSource, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BgmKind {
    Jingle,
    Menu,
    Race,
}

/// Classify a disc `.ads` path into jingle, menu/showroom, or race BGM by filename stem.
pub fn classify_bgm_path(path: &str) -> BgmKind {
    let base = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();
    if base.starts_with("demo_") || base.starts_with("gt4jg-") {
        BgmKind::Jingle
    } else if base.starts_with("photo_")
        || base.starts_with("gt4qm")
        || base.starts_with("gt4jglf")
        || base.starts_with("str")
        || base.starts_with("spu_")
    {
        BgmKind::Menu
    } else {
        BgmKind::Race
    }
}

#[derive(Debug, Clone, Default)]
pub struct SimCatalog {
    pub cars: Vec<String>,
    pub car_lod: Vec<String>,
    pub open_top_cars: BTreeSet<String>,
    pub courses: Vec<String>,
    pub bgm_tracks: Vec<String>,
    pub menu_bgm_tracks: Vec<String>,
    pub race_bgm_tracks: Vec<String>,
    pub specdb_dir: Option<String>,
    pub specdb_cars: Vec<IdIndexEntry>,
    pub specdb_courses: Vec<IdIndexEntry>,
    pub rtext_files: Vec<String>,
}

impl SimCatalog {
    pub fn empty() -> Self {
        Self::default()
    }

    pub fn from_source(source: &AssetSource) -> Result<Self> {
        let mut car_set = BTreeSet::new();
        let mut car_lod_set = BTreeSet::new();
        let mut open_top_cars = BTreeSet::new();
        let mut course_set = BTreeSet::new();
        let mut bgm_candidates: Vec<(String, u64, BgmKind)> = Vec::new();

        for path in source.list_paths() {
            if let Some(rest) = path.strip_prefix("car/menu/") {
                if !rest.contains('/') && !rest.contains('.') && !rest.is_empty() {
                    car_set.insert(rest.to_string());
                }
            } else if let Some(rest) = path.strip_prefix("car/lod/") {
                if !rest.contains('/') && !rest.contains('.') && !rest.is_empty() {
                    car_lod_set.insert(rest.to_string());
                }
            } else if let Some(rest) = path.strip_prefix("car/open/") {
                if !rest.contains('/') && !rest.contains('.') && !rest.is_empty() {
                    open_top_cars.insert(rest.to_string());
                }
            } else if let Some(rest) = path.strip_prefix("crs/") {
                if !rest.contains('/') && !rest.contains('.') && !rest.is_empty() {
                    course_set.insert(rest.to_string());
                }
            } else if path.starts_with("bgm/") && path.ends_with(".ads") {
                if let Some((sz, _, _)) = source.file_size(path) {
                    if sz >= 128 * 1024 {
                        bgm_candidates.push((path.clone(), sz, classify_bgm_path(path)));
                    }
                }
            }
        }

        // Prefer full-length tracks (>= 1 MiB, non-jingle); gracefully fall back for tiny packs.
        let has_full = bgm_candidates
            .iter()
            .any(|(_, sz, k)| *sz >= 1024 * 1024 && *k != BgmKind::Jingle);
        let has_non_jingle = bgm_candidates.iter().any(|(_, _, k)| *k != BgmKind::Jingle);
        let mut menu_bgm_tracks = Vec::new();
        let mut race_bgm_tracks = Vec::new();
        for (p, sz, kind) in bgm_candidates {
            if has_full && (sz < 1024 * 1024 || kind == BgmKind::Jingle) {
                continue;
            }
            if !has_full && has_non_jingle && kind == BgmKind::Jingle {
                continue;
            }
            match kind {
                BgmKind::Menu => menu_bgm_tracks.push(p),
                BgmKind::Race | BgmKind::Jingle => race_bgm_tracks.push(p),
            }
        }
        fn rank(p: &str) -> (u8, &str) {
            let b = p.rsplit('/').next().unwrap_or(p);
            let prio = if b.starts_with("race_") || b.starts_with("photo_") || b.starts_with("gt4qm") {
                0
            } else if b.starts_with("gt4jglf") {
                1
            } else {
                2
            };
            (prio, b)
        }
        menu_bgm_tracks.sort_by(|a, b| rank(a).cmp(&rank(b)));
        race_bgm_tracks.sort_by(|a, b| rank(a).cmp(&rank(b)));
        let mut bgm_tracks = Vec::with_capacity(race_bgm_tracks.len() + menu_bgm_tracks.len());
        bgm_tracks.extend(race_bgm_tracks.iter().cloned());
        bgm_tracks.extend(menu_bgm_tracks.iter().cloned());

        // If a dataset only contains car/lod (e.g. a lightweight pack), surface those too.
        for id in &car_lod_set {
            car_set.insert(id.clone());
        }

        let summary: Option<SpecDbSummary> = specdb::load_specdb_summary(source)?;
        let (specdb_dir, specdb_cars, specdb_courses, rtext_files) = match summary {
            Some(s) => (Some(s.db_dir), s.generic_cars, s.courses, s.rtext_files),
            None => (None, Vec::new(), Vec::new(), Vec::new()),
        };

        Ok(Self {
            cars: car_set.into_iter().collect(),
            car_lod: car_lod_set.into_iter().collect(),
            open_top_cars,
            courses: course_set.into_iter().collect(),
            bgm_tracks,
            menu_bgm_tracks,
            race_bgm_tracks,
            specdb_dir,
            specdb_cars,
            specdb_courses,
            rtext_files,
        })
    }

    /// Resolve the best VFS path for a car ID (prefers high-detail `car/menu/<id>`,
    /// falls back to `car/lod/<id>`).
    pub fn car_path(&self, source: &AssetSource, id: &str, prefer_lod: bool) -> Option<String> {
        let menu = format!("car/menu/{id}");
        let lod = format!("car/lod/{id}");
        if prefer_lod {
            if source.exists(&lod) {
                return Some(lod);
            }
            if source.exists(&menu) {
                return Some(menu);
            }
        } else {
            if source.exists(&menu) {
                return Some(menu);
            }
            if source.exists(&lod) {
                return Some(lod);
            }
        }
        None
    }

    /// Return the context-appropriate BGM playlist (falling back to all tracks if empty).
    pub fn bgm_playlist(&self, in_race: bool) -> &[String] {
        if in_race && !self.race_bgm_tracks.is_empty() {
            &self.race_bgm_tracks
        } else if !in_race && !self.menu_bgm_tracks.is_empty() {
            &self.menu_bgm_tracks
        } else {
            &self.bgm_tracks
        }
    }

    pub fn course_path(&self, source: &AssetSource, id: &str) -> Option<String> {
        let p = format!("crs/{id}");
        source.exists(&p).then_some(p)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CameraMode {
    Orbit,
    FreeFly,
}

#[derive(Debug, Clone, Copy)]
pub struct ViewerCamera {
    pub mode: CameraMode,
    pub target: Vec3,
    pub distance: f32,
    pub yaw: f32,
    pub pitch: f32,
    pub position: Vec3,
    pub fov_deg: f32,
    pub near: f32,
    pub far: f32,
}

impl Default for ViewerCamera {
    fn default() -> Self {
        Self {
            mode: CameraMode::Orbit,
            target: [0.0, 0.5, 0.0],
            distance: 5.5,
            yaw: 0.72,
            pitch: 0.28,
            position: [3.6, 2.0, 4.0],
            fov_deg: 48.0,
            near: 0.05,
            far: 4000.0,
        }
    }
}

impl ViewerCamera {
    pub fn frame_bounds(&mut self, bounds: Aabb, is_course: bool) {
        if !bounds.is_valid() {
            *self = Self::default();
            return;
        }
        let center = bounds.center();
        let radius = bounds.radius().max(0.5);
        self.target = center;
        if is_course {
            self.mode = CameraMode::Orbit;
            self.distance = (radius * 0.68).clamp(20.0, 950.0);
            self.yaw = 0.65;
            self.pitch = 0.60;
            self.near = (radius * 0.001).clamp(0.2, 2.0);
            self.far = (radius * 6.0).max(2500.0);
        } else {
            self.mode = CameraMode::Orbit;
            self.distance = (radius * 2.05).clamp(1.5, 25.0);
            self.yaw = std::f32::consts::PI - 0.62;
            self.pitch = 0.24;
            self.near = 0.04;
            self.far = 500.0;
        }
        self.sync_position_from_orbit();
    }

    pub fn sync_position_from_orbit(&mut self) {
        let cp = self.pitch.cos();
        let sp = self.pitch.sin();
        let sy = self.yaw.sin();
        let cy = self.yaw.cos();
        let offset = [sy * cp * self.distance, sp * self.distance, cy * cp * self.distance];
        self.position = add(self.target, offset);
    }

    pub fn toggle_mode(&mut self) {
        match self.mode {
            CameraMode::Orbit => {
                self.sync_position_from_orbit();
                let dir = normalize(sub(self.target, self.position));
                self.yaw = dir[0].atan2(dir[2]);
                self.pitch = dir[1].clamp(-0.99, 0.99).asin();
                self.mode = CameraMode::FreeFly;
            }
            CameraMode::FreeFly => {
                let fwd = self.forward();
                self.target = add(self.position, scale_v3(fwd, self.distance.max(2.0)));
                let back = normalize(sub(self.position, self.target));
                self.yaw = back[0].atan2(back[2]);
                self.pitch = back[1].clamp(-0.99, 0.99).asin();
                self.mode = CameraMode::Orbit;
            }
        }
    }

    pub fn orbit(&mut self, dyaw: f32, dpitch: f32) {
        self.yaw += dyaw;
        self.pitch = (self.pitch + dpitch).clamp(-1.48, 1.48);
        if self.mode == CameraMode::Orbit {
            self.sync_position_from_orbit();
        }
    }

    pub fn zoom(&mut self, factor: f32) {
        self.distance = (self.distance * factor).clamp(0.6, self.far * 0.45);
        if self.mode == CameraMode::Orbit {
            self.sync_position_from_orbit();
        }
    }

    pub fn forward(&self) -> Vec3 {
        let cp = self.pitch.cos();
        normalize([self.yaw.sin() * cp, self.pitch.sin(), self.yaw.cos() * cp])
    }

    pub fn move_free(&mut self, forward_amt: f32, right_amt: f32, up_amt: f32, speed: f32) {
        let fwd = self.forward();
        let right = normalize(cross(fwd, [0.0, 1.0, 0.0]));
        self.position = add(self.position, scale_v3(fwd, forward_amt * speed));
        self.position = add(self.position, scale_v3(right, right_amt * speed));
        self.position[1] += up_amt * speed;
    }

    pub fn eye(&self) -> Vec3 {
        if self.mode == CameraMode::Orbit {
            let cp = self.pitch.cos();
            add(
                self.target,
                [
                    self.yaw.sin() * cp * self.distance,
                    self.pitch.sin() * self.distance,
                    self.yaw.cos() * cp * self.distance,
                ],
            )
        } else {
            self.position
        }
    }

    pub fn view_matrix(&self) -> Mat4 {
        match self.mode {
            CameraMode::Orbit => Mat4::look_at(self.eye(), self.target, [0.0, 1.0, 0.0]),
            CameraMode::FreeFly => {
                let target = add(self.position, self.forward());
                Mat4::look_at(self.position, target, [0.0, 1.0, 0.0])
            }
        }
    }

    pub fn proj_matrix(&self, aspect: f32) -> Mat4 {
        Mat4::perspective(self.fov_deg.to_radians(), aspect, self.near, self.far)
    }

    pub fn override_from_str(&mut self, spec: &str) -> std::result::Result<(), String> {
        let parts: Vec<f32> = spec
            .split(',')
            .map(|s| s.trim().parse::<f32>())
            .collect::<std::result::Result<_, _>>()
            .map_err(|_| "expected --cam X,Y,Z,YAW_DEG,PITCH_DEG".to_string())?;
        if parts.len() != 5 {
            return Err("expected 5 values for --cam X,Y,Z,YAW_DEG,PITCH_DEG".to_string());
        }
        self.mode = CameraMode::FreeFly;
        self.position = [parts[0], parts[1], parts[2]];
        self.yaw = parts[3].to_radians();
        self.pitch = parts[4].to_radians().clamp(-1.48, 1.48);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_bgm_stems() {
        assert_eq!(classify_bgm_path("bgm/tw/gt4jg-02.ads"), BgmKind::Jingle);
        assert_eq!(classify_bgm_path("bgm/tw/demo_j01.ads"), BgmKind::Jingle);
        assert_eq!(classify_bgm_path("bgm/tw/photo_01.ads"), BgmKind::Menu);
        assert_eq!(classify_bgm_path("bgm/tw/gt4qm-01.ads"), BgmKind::Menu);
        assert_eq!(classify_bgm_path("bgm/tw/gt4jglf.ads"), BgmKind::Menu);
        assert_eq!(classify_bgm_path("bgm/tw/race_00.ads"), BgmKind::Race);
        assert_eq!(classify_bgm_path("bgm/tw/i_race_j01.ads"), BgmKind::Race);
    }
}
