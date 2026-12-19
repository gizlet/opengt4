//! Pure-Rust real-time software audio mixer: procedural multi-harmonic engine
//! synthesis, tire screech, off-track gravel rumble, one-shot SFX, and optional
//! decoded PS2 `.ads` BGM playback via SDL2 audio queue.

use opengt4_formats::ads::AdsStream;

pub const SAMPLE_RATE: u32 = 44_100;

#[derive(Debug, Clone, Copy)]
pub enum SfxEvent {
    CountdownLow,
    CountdownGo,
    LapChime,
    UiMove,
    UiConfirm,
    Shift,
    Impact(f32),
}

struct Tone {
    freq: f32,
    phase: f32,
    remaining: usize,
    total: usize,
    gain: f32,
    is_noise: bool,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct EngineAudioState {
    pub active: bool,
    pub rpm: f32,
    pub redline: f32,
    pub throttle: f32,
    pub speed_mps: f32,
    pub tire_slip: f32,
    pub off_track: bool,
    pub cylinders: u8,
}

pub struct AudioMixer {
    pub muted: bool,
    pub bgm_enabled: bool,
    pub bgm_volume: f32,
    bgm_fade: f32,
    bgm_fade_step: f32,
    phase: f64,
    noise_state: u32,
    lp_tire: f32,
    hp_tire: f32,
    lp_gravel: f32,
    lp_eng: f32,
    limiter_phase: f32,
    tones: Vec<Tone>,
    bgm: Option<AdsStream>,
    scratch: Vec<i16>,
}

impl Default for AudioMixer {
    fn default() -> Self {
        Self::new()
    }
}

impl AudioMixer {
    pub fn new() -> Self {
        Self {
            muted: false,
            bgm_enabled: true,
            bgm_volume: 0.26,
            bgm_fade: 1.0,
            bgm_fade_step: 0.0,
            phase: 0.0,
            noise_state: 0x1234_5678,
            lp_tire: 0.0,
            hp_tire: 0.0,
            lp_gravel: 0.0,
            lp_eng: 0.0,
            limiter_phase: 0.0,
            tones: Vec::new(),
            bgm: None,
            scratch: Vec::with_capacity(8192),
        }
    }

    pub fn set_bgm_stream(&mut self, stream: Option<AdsStream>) {
        self.bgm = stream;
        self.bgm_fade = 1.0;
        self.bgm_fade_step = 0.0;
    }

    pub fn set_bgm_stream_fade(&mut self, stream: Option<AdsStream>, fade_sec: f32) {
        self.bgm = stream;
        if fade_sec > 0.005 {
            self.bgm_fade = 0.0;
            self.bgm_fade_step = 1.0 / (fade_sec * SAMPLE_RATE as f32);
        } else {
            self.bgm_fade = 1.0;
            self.bgm_fade_step = 0.0;
        }
    }

    pub fn is_bgm_finished(&self) -> bool {
        self.bgm.as_ref().is_some_and(|b| b.finished)
    }

    pub fn has_bgm(&self) -> bool {
        self.bgm.is_some()
    }

    pub fn trigger(&mut self, ev: SfxEvent) {
        if self.muted {
            return;
        }
        let sr = SAMPLE_RATE as f32;
        match ev {
            SfxEvent::CountdownLow => self.push_tone(440.0, (sr * 0.16) as usize, 0.28, false),
            SfxEvent::CountdownGo => self.push_tone(880.0, (sr * 0.36) as usize, 0.34, false),
            SfxEvent::LapChime => {
                self.push_tone(660.0, (sr * 0.12) as usize, 0.22, false);
                self.push_tone(990.0, (sr * 0.24) as usize, 0.22, false);
            }
            SfxEvent::UiMove => self.push_tone(520.0, (sr * 0.045) as usize, 0.14, false),
            SfxEvent::UiConfirm => self.push_tone(780.0, (sr * 0.09) as usize, 0.20, false),
            SfxEvent::Shift => self.push_tone(120.0, (sr * 0.06) as usize, 0.16, true),
            SfxEvent::Impact(strength) => {
                let g = (strength * 0.45).clamp(0.08, 0.48);
                self.push_tone(95.0, (sr * 0.22) as usize, g, true);
            }
        }
    }

    fn push_tone(&mut self, freq: f32, total: usize, gain: f32, is_noise: bool) {
        if self.tones.len() < 16 {
            self.tones.push(Tone {
                freq,
                phase: 0.0,
                remaining: total,
                total: total.max(1),
                gain,
                is_noise,
            });
        }
    }

    #[inline]
    fn next_noise(&mut self) -> f32 {
        let mut x = self.noise_state;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.noise_state = x;
        (x as f32 / u32::MAX as f32) * 2.0 - 1.0
    }

    /// Synthesize `frames` stereo frames (44.1 kHz) and return interleaved `i16` slice.
    pub fn render_frames(&mut self, frames: usize, eng: EngineAudioState) -> &[i16] {
        self.scratch.clear();
        self.scratch.resize(frames * 2, 0);
        if self.muted || frames == 0 {
            return &self.scratch;
        }

        let inv_sr = 1.0 / SAMPLE_RATE as f64;
        let cyl = eng.cylinders.clamp(4, 10) as f64;
        let firing_hz = (eng.rpm.clamp(650.0, 9500.0) as f64 / 60.0) * (cyl * 0.5);
        let load = eng.throttle.clamp(0.0, 1.0);
        let rpm_norm = ((eng.rpm - 800.0) / (eng.redline.max(5000.0) - 800.0)).clamp(0.0, 1.1);
        let slip = eng.tire_slip.clamp(0.0, 1.0);
        let speed_norm = (eng.speed_mps / 65.0).clamp(0.0, 1.0);

        for i in 0..frames {
            let mut l = 0.0f32;
            let mut r = 0.0f32;
            let n = self.next_noise();

            if eng.active {
                self.phase = (self.phase + firing_hz * inv_sr) % 1.0;
                let p = (self.phase * std::f64::consts::TAU) as f32;

                // Firing fundamental + crank/exhaust harmonics + subtle growl.
                let mut raw = (p * 0.5).sin() * 0.28
                    + p.sin() * 0.50
                    + (p * 1.5).sin() * (0.14 + 0.14 * load)
                    + (p * 2.0).sin() * (0.28 + 0.26 * load)
                    + (p * 3.0).sin() * (0.12 + 0.20 * load)
                    + (p * 4.0).sin() * (0.06 + 0.12 * load * rpm_norm)
                    + (self.phase as f32 * 2.0 - 1.0) * (0.10 + 0.14 * load);

                // Soft rev-limiter stutter near redline.
                if eng.rpm >= eng.redline * 0.985 && load > 0.3 {
                    self.limiter_phase = (self.limiter_phase + 22.0 / SAMPLE_RATE as f32) % 1.0;
                    if self.limiter_phase > 0.55 {
                        raw *= 0.2;
                    }
                }

                // Dynamic low-pass filter opening with RPM & throttle load.
                let cutoff = (0.06 + rpm_norm * 0.18 + load * 0.16).clamp(0.04, 0.48);
                self.lp_eng += cutoff * (raw - self.lp_eng);
                let eng_gain = (0.09 + load * 0.09 + rpm_norm * 0.05).min(0.24);
                let e_sig = (self.lp_eng * eng_gain).clamp(-0.35, 0.35);
                l += e_sig;
                r += e_sig;

                // Wind noise at speed.
                if speed_norm > 0.15 {
                    let wind = n * (speed_norm - 0.15) * 0.045;
                    l += wind;
                    r += wind;
                }

                // Band-passed tire screech when slipping on asphalt.
                if slip > 0.18 && !eng.off_track && eng.speed_mps > 4.0 {
                    self.lp_tire += 0.22 * (n - self.lp_tire);
                    self.hp_tire += 0.06 * (self.lp_tire - self.hp_tire);
                    let bp = self.lp_tire - self.hp_tire;
                    let sg = ((slip - 0.18) / 0.82) * 0.26 * (eng.speed_mps / 18.0).clamp(0.2, 1.0);
                    l += bp * sg;
                    r += bp * sg * 0.92;
                }

                // Low rumble on grass / gravel.
                if eng.off_track && eng.speed_mps > 2.0 {
                    self.lp_gravel += 0.04 * (n - self.lp_gravel);
                    let gg = (eng.speed_mps / 25.0).clamp(0.1, 1.0) * 0.24;
                    l += self.lp_gravel * gg;
                    r += self.lp_gravel * gg;
                }
            }

            // One-shot SFX tones.
            for t in &mut self.tones {
                if t.remaining == 0 {
                    continue;
                }
                let env = t.remaining as f32 / t.total as f32;
                let s = if t.is_noise {
                    let c = (t.freq / SAMPLE_RATE as f32 * 6.0).clamp(0.01, 0.4);
                    t.phase += c * (n - t.phase);
                    t.phase * t.gain * env * 2.4
                } else {
                    t.phase += t.freq / SAMPLE_RATE as f32;
                    (t.phase * std::f32::consts::TAU).sin() * t.gain * env
                };
                l += s;
                r += s;
                t.remaining -= 1;
            }

            // Optional streaming `.ads` BGM (chunk-decoded on demand, with smooth fade-in).
            if self.bgm_enabled {
                if let Some(bgm) = &mut self.bgm {
                    if self.bgm_fade < 1.0 && self.bgm_fade_step > 0.0 {
                        self.bgm_fade = (self.bgm_fade + self.bgm_fade_step).min(1.0);
                    }
                    let g = self.bgm_volume.clamp(0.0, 1.0) * self.bgm_fade;
                    let [bl, br] = bgm.next_stereo_frame(SAMPLE_RATE);
                    l += bl * g;
                    r += br * g;
                }
            }

            self.scratch[i * 2] = (l.clamp(-0.98, 0.98) * 32767.0) as i16;
            self.scratch[i * 2 + 1] = (r.clamp(-0.98, 0.98) * 32767.0) as i16;
        }

        self.tones.retain(|t| t.remaining > 0);
        &self.scratch
    }
}
