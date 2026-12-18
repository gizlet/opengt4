//! Lightweight 3D math primitives (column-major matrices, right-handed Y-up).

pub type Vec2 = [f32; 2];
pub type Vec3 = [f32; 3];
pub type Vec4 = [f32; 4];

/// Column-major 4×4 matrix matching OpenGL / GLES layout.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Mat4(pub [f32; 16]);

impl Default for Mat4 {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Mat4 {
    pub const IDENTITY: Self = Self([
        1.0, 0.0, 0.0, 0.0, // col 0
        0.0, 1.0, 0.0, 0.0, // col 1
        0.0, 0.0, 1.0, 0.0, // col 2
        0.0, 0.0, 0.0, 1.0, // col 3
    ]);

    pub fn from_cols(c0: Vec4, c1: Vec4, c2: Vec4, c3: Vec4) -> Self {
        Self([
            c0[0], c0[1], c0[2], c0[3], c1[0], c1[1], c1[2], c1[3], c2[0], c2[1], c2[2], c2[3],
            c3[0], c3[1], c3[2], c3[3],
        ])
    }

    pub fn translation(t: Vec3) -> Self {
        Self([
            1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, t[0], t[1], t[2], 1.0,
        ])
    }

    pub fn scale(s: Vec3) -> Self {
        Self([
            s[0], 0.0, 0.0, 0.0, 0.0, s[1], 0.0, 0.0, 0.0, 0.0, s[2], 0.0, 0.0, 0.0, 0.0, 1.0,
        ])
    }

    pub fn rotation_x(rad: f32) -> Self {
        let (s, c) = rad.sin_cos();
        Self([
            1.0, 0.0, 0.0, 0.0, 0.0, c, s, 0.0, 0.0, -s, c, 0.0, 0.0, 0.0, 0.0, 1.0,
        ])
    }

    pub fn rotation_y(rad: f32) -> Self {
        let (s, c) = rad.sin_cos();
        Self([
            c, 0.0, -s, 0.0, 0.0, 1.0, 0.0, 0.0, s, 0.0, c, 0.0, 0.0, 0.0, 0.0, 1.0,
        ])
    }

    pub fn rotation_z(rad: f32) -> Self {
        let (s, c) = rad.sin_cos();
        Self([
            c, s, 0.0, 0.0, -s, c, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
        ])
    }

    pub fn mul(self, rhs: Self) -> Self {
        let a = &self.0;
        let b = &rhs.0;
        let mut out = [0.0f32; 16];
        for col in 0..4 {
            for row in 0..4 {
                out[col * 4 + row] = a[row] * b[col * 4]
                    + a[4 + row] * b[col * 4 + 1]
                    + a[8 + row] * b[col * 4 + 2]
                    + a[12 + row] * b[col * 4 + 3];
            }
        }
        Self(out)
    }

    pub fn transform_point(self, p: Vec3) -> Vec3 {
        let m = &self.0;
        [
            m[0] * p[0] + m[4] * p[1] + m[8] * p[2] + m[12],
            m[1] * p[0] + m[5] * p[1] + m[9] * p[2] + m[13],
            m[2] * p[0] + m[6] * p[1] + m[10] * p[2] + m[14],
        ]
    }

    pub fn transform_dir(self, d: Vec3) -> Vec3 {
        let m = &self.0;
        [
            m[0] * d[0] + m[4] * d[1] + m[8] * d[2],
            m[1] * d[0] + m[5] * d[1] + m[9] * d[2],
            m[2] * d[0] + m[6] * d[1] + m[10] * d[2],
        ]
    }

    pub fn perspective(fov_y_rad: f32, aspect: f32, near: f32, far: f32) -> Self {
        let f = 1.0 / (fov_y_rad * 0.5).tan();
        let nf = 1.0 / (near - far);
        Self([
            f / aspect.max(1e-4),
            0.0,
            0.0,
            0.0,
            0.0,
            f,
            0.0,
            0.0,
            0.0,
            0.0,
            (far + near) * nf,
            -1.0,
            0.0,
            0.0,
            (2.0 * far * near) * nf,
            0.0,
        ])
    }

    pub fn look_at(eye: Vec3, target: Vec3, up: Vec3) -> Self {
        let f = normalize(sub(target, eye));
        let s = normalize(cross(f, up));
        let u = cross(s, f);
        Self([
            s[0],
            u[0],
            -f[0],
            0.0,
            s[1],
            u[1],
            -f[1],
            0.0,
            s[2],
            u[2],
            -f[2],
            0.0,
            -dot(s, eye),
            -dot(u, eye),
            dot(f, eye),
            1.0,
        ])
    }
}

pub fn add(a: Vec3, b: Vec3) -> Vec3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

pub fn sub(a: Vec3, b: Vec3) -> Vec3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

pub fn scale_v3(a: Vec3, s: f32) -> Vec3 {
    [a[0] * s, a[1] * s, a[2] * s]
}

pub fn dot(a: Vec3, b: Vec3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

pub fn cross(a: Vec3, b: Vec3) -> Vec3 {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

pub fn length(a: Vec3) -> f32 {
    dot(a, a).sqrt()
}

pub fn normalize(a: Vec3) -> Vec3 {
    let l = length(a);
    if l > 1e-8 {
        [a[0] / l, a[1] / l, a[2] / l]
    } else {
        [0.0, 1.0, 0.0]
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Aabb {
    pub min: Vec3,
    pub max: Vec3,
}

impl Default for Aabb {
    fn default() -> Self {
        Self::EMPTY
    }
}

impl Aabb {
    pub const EMPTY: Self = Self {
        min: [f32::INFINITY; 3],
        max: [f32::NEG_INFINITY; 3],
    };

    pub fn is_valid(&self) -> bool {
        self.min[0] <= self.max[0] && self.min[1] <= self.max[1] && self.min[2] <= self.max[2]
    }

    pub fn expand(&mut self, p: Vec3) {
        if !p[0].is_finite() || !p[1].is_finite() || !p[2].is_finite() {
            return;
        }
        for i in 0..3 {
            if p[i] < self.min[i] {
                self.min[i] = p[i];
            }
            if p[i] > self.max[i] {
                self.max[i] = p[i];
            }
        }
    }

    pub fn merge(&mut self, other: Aabb) {
        if other.is_valid() {
            self.expand(other.min);
            self.expand(other.max);
        }
    }

    pub fn center(&self) -> Vec3 {
        if !self.is_valid() {
            return [0.0; 3];
        }
        [
            0.5 * (self.min[0] + self.max[0]),
            0.5 * (self.min[1] + self.max[1]),
            0.5 * (self.min[2] + self.max[2]),
        ]
    }

    pub fn size(&self) -> Vec3 {
        if !self.is_valid() {
            return [0.0; 3];
        }
        sub(self.max, self.min)
    }

    pub fn radius(&self) -> f32 {
        0.5 * length(self.size())
    }
}

/// Six normalized inward-facing clip planes `(nx, ny, nz, d)` extracted from a
/// column-major OpenGL-style (`z in [-1, 1]`) view-projection matrix via the
/// Gribb-Hartmann method.
#[derive(Debug, Clone, Copy)]
pub struct Frustum {
    pub planes: [Vec4; 6],
}

impl Frustum {
    pub fn from_view_proj(vp: Mat4) -> Self {
        let m = &vp.0;
        let row = |r: usize| -> Vec4 { [m[r], m[4 + r], m[8 + r], m[12 + r]] };
        let r0 = row(0);
        let r1 = row(1);
        let r2 = row(2);
        let r3 = row(3);
        let norm = |p: Vec4| -> Vec4 {
            let l = (p[0] * p[0] + p[1] * p[1] + p[2] * p[2]).sqrt();
            if l > 1e-8 {
                [p[0] / l, p[1] / l, p[2] / l, p[3] / l]
            } else {
                p
            }
        };
        let add4 = |a: Vec4, b: Vec4| [a[0] + b[0], a[1] + b[1], a[2] + b[2], a[3] + b[3]];
        let sub4 = |a: Vec4, b: Vec4| [a[0] - b[0], a[1] - b[1], a[2] - b[2], a[3] - b[3]];
        Self {
            planes: [
                norm(add4(r3, r0)), // left
                norm(sub4(r3, r0)), // right
                norm(add4(r3, r1)), // bottom
                norm(sub4(r3, r1)), // top
                norm(add4(r3, r2)), // near (z >= -w)
                norm(sub4(r3, r2)), // far  (z <= w)
            ],
        }
    }

    /// Returns `true` if `aabb` is invalid or overlaps/lies inside the frustum.
    #[inline]
    pub fn intersects_aabb(&self, aabb: Aabb) -> bool {
        if !aabb.is_valid() {
            return true;
        }
        for p in &self.planes {
            let px = if p[0] >= 0.0 { aabb.max[0] } else { aabb.min[0] };
            let py = if p[1] >= 0.0 { aabb.max[1] } else { aabb.min[1] };
            let pz = if p[2] >= 0.0 { aabb.max[2] } else { aabb.min[2] };
            if p[0] * px + p[1] * py + p[2] * pz + p[3] < 0.0 {
                return false;
            }
        }
        true
    }

    /// Returns `true` if the sphere `(center, radius)` overlaps/lies inside the frustum.
    #[inline]
    pub fn intersects_sphere(&self, center: Vec3, radius: f32) -> bool {
        for p in &self.planes {
            let d = p[0] * center[0] + p[1] * center[1] + p[2] * center[2] + p[3];
            if d < -radius {
                return false;
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frustum_culls_behind_side_and_far_boxes() {
        let view = Mat4::look_at([0.0, 2.0, 0.0], [0.0, 2.0, -10.0], [0.0, 1.0, 0.0]);
        let proj = Mat4::perspective(60.0f32.to_radians(), 16.0 / 9.0, 0.5, 200.0);
        let f = Frustum::from_view_proj(proj.mul(view));

        let box_at = |c: Vec3, r: f32| Aabb {
            min: [c[0] - r, c[1] - r, c[2] - r],
            max: [c[0] + r, c[1] + r, c[2] + r],
        };
        assert!(f.intersects_aabb(box_at([0.0, 2.0, -20.0], 2.0)));
        assert!(f.intersects_aabb(box_at([0.0, 2.0, -0.4], 0.5))); // straddles near
        assert!(!f.intersects_aabb(box_at([0.0, 2.0, 10.0], 2.0))); // behind camera
        assert!(!f.intersects_aabb(box_at([120.0, 2.0, -20.0], 2.0))); // far right
        assert!(!f.intersects_aabb(box_at([0.0, 2.0, -260.0], 5.0))); // beyond far
        assert!(f.intersects_sphere([0.0, 2.0, -50.0], 3.0));
        assert!(!f.intersects_sphere([0.0, 2.0, 20.0], 3.0));
    }
}
