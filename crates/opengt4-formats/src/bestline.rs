//! License "best line" overlays (`crs/bestline/<region>l0<tier>NNNN`).
//!
//! Each file is a single-shape `MDLS` triangle strip laid along the demo driving line of one
//! license test. Consecutive vertex pairs straddle the line, so their midpoints trace the test
//! from its start pose to its finish point in course coordinates.

use crate::math::Vec3;
use crate::mdls::parse_mdls;

/// Centerline of a license best-line overlay, ordered from start to finish.
#[derive(Debug, Clone)]
pub struct BestLine {
    pub points: Vec<Vec3>,
}

impl BestLine {
    /// Decode the best-line strip from raw `MDLS` bytes.
    pub fn parse(data: &[u8]) -> Option<Self> {
        let ms = parse_mdls(data, false).ok()?;
        let verts: Vec<Vec3> = ms
            .shapes
            .iter()
            .flat_map(|s| s.packets.iter())
            .flat_map(|p| p.vertices.iter().map(|v| v.pos))
            .collect();
        Self::from_strip(&verts)
    }

    /// Build the centerline from strip vertices (pairs straddling the line).
    pub fn from_strip(verts: &[Vec3]) -> Option<Self> {
        let mut points: Vec<Vec3> = Vec::with_capacity(verts.len() / 2);
        for pair in verts.chunks_exact(2) {
            let m = [
                (pair[0][0] + pair[1][0]) * 0.5,
                (pair[0][1] + pair[1][1]) * 0.5,
                (pair[0][2] + pair[1][2]) * 0.5,
            ];
            if points.last().is_none_or(|l| planar_dist(*l, m) > 0.05) {
                points.push(m);
            }
        }
        (points.len() >= 2 && points.iter().all(|p| p.iter().all(|c| c.is_finite())))
            .then_some(Self { points })
    }

    pub fn start(&self) -> Vec3 {
        self.points[0]
    }

    pub fn finish(&self) -> Vec3 {
        self.points[self.points.len() - 1]
    }

    /// Start heading (`forward = (sin(yaw), 0, cos(yaw))`), measured over the first few meters.
    pub fn start_yaw(&self) -> f32 {
        let s = self.start();
        let ahead = self
            .points
            .iter()
            .find(|p| planar_dist(s, **p) >= 4.0)
            .unwrap_or(&self.points[1]);
        (ahead[0] - s[0]).atan2(ahead[2] - s[2])
    }

    /// Planar length of the driving line in meters.
    pub fn length(&self) -> f32 {
        self.points
            .windows(2)
            .map(|w| planar_dist(w[0], w[1]))
            .sum()
    }
}

fn planar_dist(a: Vec3, b: Vec3) -> f32 {
    (b[0] - a[0]).hypot(b[2] - a[2])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_midpoints_give_start_heading_and_length() {
        let mut verts = Vec::new();
        for i in 0..=10 {
            let z = i as f32 * 10.0;
            verts.push([-0.4, 0.0, z]);
            verts.push([0.4, 0.0, z]);
        }
        let line = BestLine::from_strip(&verts).unwrap();
        assert_eq!(line.points.len(), 11);
        assert!((line.length() - 100.0).abs() < 1e-3);
        assert!(line.start_yaw().abs() < 1e-4);
        assert_eq!(line.finish(), [0.0, 0.0, 100.0]);
        assert!(BestLine::from_strip(&verts[..2]).is_none());
    }
}
