//! Automatic 3D resolution. The HUD and the output surface remain at native size.

/// A frame window avoids switching on a single two-vblank frame. Require more
/// headroom and a longer hold before growing a target than before shrinking it.
#[derive(Default)]
pub struct RaceResolution {
    elapsed_ms: f32,
    frames: u32,
    fast_windows: u8,
}

impl RaceResolution {
    pub fn sample(&mut self, scale: &mut f32, frame_ms: f32) {
        if !(1.0..120.0).contains(&frame_ms) {
            return;
        }
        self.elapsed_ms += frame_ms;
        self.frames += 1;
        if self.frames < 30 {
            return;
        }
        let mean = self.elapsed_ms / self.frames as f32;
        self.elapsed_ms = 0.0;
        self.frames = 0;
        // Leave some margin above the 45 Hz target. The 30-frame average keeps
        // an isolated stall from repeatedly reallocating the render target.
        if mean > 1000.0 / 46.0 && *scale > 0.505 {
            *scale = (*scale - 0.05).max(0.50);
        }
        if mean < 18.0 && *scale < 0.795 {
            self.fast_windows += 1;
            if self.fast_windows == 3 {
                *scale = (*scale + 0.05).min(0.80);
                self.fast_windows = 0;
            }
        } else {
            self.fast_windows = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slow_frames_reduce_resolution_and_recovery_requires_sustained_headroom() {
        let mut controller = RaceResolution::default();
        let mut scale = 0.70;
        for _ in 0..30 {
            controller.sample(&mut scale, f32::NAN);
            controller.sample(&mut scale, 500.0);
        }
        controller.sample(&mut scale, 33.3);
        for _ in 0..29 {
            controller.sample(&mut scale, 20.0);
        }
        assert_eq!(scale, 0.70);
        for _ in 0..120 {
            controller.sample(&mut scale, 25.0);
        }
        assert_eq!(scale, 0.50);
        for _ in 0..89 {
            controller.sample(&mut scale, 16.7);
        }
        assert_eq!(scale, 0.50);
        controller.sample(&mut scale, 16.7);
        assert!((scale - 0.55).abs() < 0.0001);
        for _ in 0..600 {
            controller.sample(&mut scale, 16.7);
        }
        assert_eq!(scale, 0.80);
    }
}
