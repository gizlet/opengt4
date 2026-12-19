//! Pure-Rust real-time software audio mixer: authentic PS2 `ENGN` RPM-layered
//! VAG ADPCM dual-load (intake + exhaust) sampling with seamless procedural
//! fallback, gearbox/turbo whine, backfire & BOV SFX, per-surface tire/road/rain
//! ambience, lightweight tunnel reverb, Doppler pitch scaling, and streaming
//! `.ads` BGM with smooth fade-out/fade-in cross-transitions.

use opengt4_formats::ads::AdsStream;
use opengt4_formats::engn::{EngineBank, EngineSoundSet};
use opengt4_formats::inst::{InstBank, InstClip};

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
    Backfire,
    TurboBov,
    PitStop,
    Penalty,
}

struct SampleVoice {
    pcm: Vec<f32>,
    pos: f64,
    step: f64,
    gain: f32,
}

struct Tone {
    freq: f32,
    phase: f32,
    remaining: usize,
    total: usize,
    gain: f32,
    is_noise: bool,
    chirp_hz_per_sec: f32,
}

/// Real-time vehicle & acoustic state sampled once per audio buffer fill.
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
    /// `0=asphalt, 1=curb, 2=grass/gravel, 3=wet, 4=dirt/snow`.
    pub surface: u8,
    pub is_turbo: bool,
    pub is_raining: bool,
    pub in_tunnel: bool,
    /// Continuous tunnel acoustic wetness (`0.0..=1.0`, blended with `in_tunnel`).
    pub tunnel_wet: f32,
    /// Pass-by pitch ratio (`<= 0.0` treated as `1.0`).
    pub doppler: f32,
    /// Close passing-car wind/exhaust Doppler whoosh intensity (`0.0..=1.0`).
    pub passing_whoosh: f32,
    /// Stereo pan (`-1.0` = left, `+1.0` = right) for the passing-car whoosh.
    pub passing_pan: f32,
    pub gear: i8,
    pub braking: bool,
    pub afterfire: bool,
    /// Inertia-lagged manifold boost pressure in bar (`-0.55..+1.35`).
    pub boost_bar: f32,
    /// Linear belt-driven supercharger whine (mutually exclusive with turbo spool/BOV).
    pub is_supercharged: bool,
    /// Racing straight-cut transmission dual-harmonic whine.
    pub is_straight_cut: bool,
    /// Engine architecture (`0=Inline, 1=V, 2=Boxer/Flat, 3=Rotary`).
    pub layout_kind: u8,
    /// Stereo curb pan (`-1.0` = left wheels on curb, `+1.0` = right wheels on curb).
    pub curb_pan: f32,
    /// Aerodynamic slipstream wake strength (`0.0..=1.0`) for low-frequency wind buffet.
    pub slipstream: f32,
}

struct BankPlayer {
    bank: EngineBank,
    phases: Vec<f64>,
}

impl BankPlayer {
    fn new(bank: EngineBank) -> Self {
        let n = bank.layers.len();
        Self { bank, phases: vec![0.0; n] }
    }

    #[inline]
    fn sample(&mut self, rpm: f32, inv_out_sr: f64) -> f32 {
        let layers = &self.bank.layers;
        let n = layers.len();
        if n == 0 {
            return 0.0;
        }
        // Locate bracketing RPM layers (sorted ascending by base_rpm).
        let (i0, i1, t) = if n == 1 || rpm <= layers[0].base_rpm {
            (0, 0, 0.0f32)
        } else if rpm >= layers[n - 1].base_rpm {
            (n - 1, n - 1, 0.0f32)
        } else {
            let mut hi = 1;
            while hi + 1 < n && layers[hi].base_rpm < rpm {
                hi += 1;
            }
            let lo = hi - 1;
            let span = (layers[hi].base_rpm - layers[lo].base_rpm).max(1.0);
            let frac = ((rpm - layers[lo].base_rpm) / span).clamp(0.0, 1.0);
            (lo, hi, frac)
        };

        let s0 = sample_layer(&layers[i0], &mut self.phases[i0], rpm, inv_out_sr);
        if i0 == i1 {
            s0
        } else {
            let s1 = sample_layer(&layers[i1], &mut self.phases[i1], rpm, inv_out_sr);
            // Equal-power crossfade avoids a mid-zone loudness dip between RPM slices.
            let ang = t * std::f32::consts::FRAC_PI_2;
            s0 * ang.cos() + s1 * ang.sin()
        }
    }
}

#[inline]
fn sample_layer(
    layer: &opengt4_formats::engn::EngineSampleLayer,
    phase: &mut f64,
    rpm: f32,
    inv_out_sr: f64,
) -> f32 {
    let buf = &layer.samples;
    let len = buf.len();
    if len == 0 {
        return 0.0;
    }
    let ratio = (rpm / layer.base_rpm.max(100.0)).clamp(0.35, 2.8) as f64;
    let inc = layer.sample_rate as f64 * ratio * inv_out_sr;
    let idx = *phase as usize;
    let frac = (*phase - idx as f64) as f32;
    let a = buf[idx % len];
    let b = buf[(idx + 1) % len];
    let mut next = *phase + inc;
    let len_f = len as f64;
    if next >= len_f {
        next -= (next / len_f).floor() * len_f;
    }
    *phase = next;
    (a + (b - a) * frac) * layer.gain
}

/// Compact 4-comb Schroeder reverb (~28 KiB) for tunnels & underpasses.
struct TunnelReverb {
    bufs: [Vec<f32>; 4],
    pos: [usize; 4],
    lp: [f32; 4],
}

impl TunnelReverb {
    fn new() -> Self {
        Self {
            bufs: [vec![0.0; 1103], vec![0.0; 1487], vec![0.0; 1997], vec![0.0; 2503]],
            pos: [0; 4],
            lp: [0.0; 4],
        }
    }

    #[inline]
    fn process(&mut self, mono: f32) -> [f32; 2] {
        const FB: [f32; 4] = [0.58, 0.54, 0.50, 0.46];
        let mut out = [0.0f32; 4];
        for i in 0..4 {
            let p = self.pos[i];
            let d = self.bufs[i][p];
            self.lp[i] += 0.32 * (d - self.lp[i]);
            self.bufs[i][p] = mono + self.lp[i] * FB[i];
            self.pos[i] = if p + 1 >= self.bufs[i].len() { 0 } else { p + 1 };
            out[i] = d;
        }
        [(out[0] + out[2]) * 0.42, (out[1] + out[3]) * 0.42]
    }
}

pub struct AudioMixer {
    pub muted: bool,
    pub bgm_enabled: bool,
    pub bgm_volume: f32,
    pub sfx_volume: f32,
    bgm_fade: f32,
    bgm_fade_step: f32,
    bgm_next_fade_step: f32,
    bgm: Option<AdsStream>,
    bgm_pending: Option<AdsStream>,
    intake_player: Option<BankPlayer>,
    exhaust_player: Option<BankPlayer>,
    phase: f64,
    gear_phase: f64,
    turbo_phase: f64,
    curb_phase: f32,
    noise_state: u32,
    lp_tire: f32,
    hp_tire: f32,
    lp_gravel: f32,
    lp_wet: f32,
    lp_rain: f32,
    lp_eng: f32,
    lp_pass: f32,
    hp_pass: f32,
    pass_smooth: f32,
    rpm_smooth: f32,
    load_smooth: f32,
    boost_smooth: f32,
    prev_throttle: f32,
    prev_boost: f32,
    overrun_phase: f32,
    bov_flutter_rem: usize,
    bov_flutter_total: usize,
    bov_flutter_phase: f32,
    backfire_cd: usize,
    bov_cd: usize,
    limiter_phase: f32,
    reverb: TunnelReverb,
    reverb_mix: f32,
    tones: Vec<Tone>,
    voices: Vec<SampleVoice>,
    sys_bank: Option<InstBank>,
    count_bank: Option<InstBank>,
    race_bank: Option<InstBank>,
    road_player: Option<BankPlayer>,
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
            sfx_volume: 1.0,
            bgm_fade: 1.0,
            bgm_fade_step: 0.0,
            bgm_next_fade_step: 0.0,
            bgm: None,
            bgm_pending: None,
            intake_player: None,
            exhaust_player: None,
            phase: 0.0,
            gear_phase: 0.0,
            turbo_phase: 0.0,
            curb_phase: 0.0,
            noise_state: 0x1234_5678,
            lp_tire: 0.0,
            hp_tire: 0.0,
            lp_gravel: 0.0,
            lp_wet: 0.0,
            lp_rain: 0.0,
            lp_eng: 0.0,
            lp_pass: 0.0,
            hp_pass: 0.0,
            pass_smooth: 0.0,
            rpm_smooth: 900.0,
            load_smooth: 0.0,
            boost_smooth: -0.4,
            prev_throttle: 0.0,
            prev_boost: -0.4,
            overrun_phase: 0.0,
            bov_flutter_rem: 0,
            bov_flutter_total: 1,
            bov_flutter_phase: 0.0,
            backfire_cd: 0,
            bov_cd: 0,
            limiter_phase: 0.0,
            reverb: TunnelReverb::new(),
            reverb_mix: 0.0,
            tones: Vec::new(),
            voices: Vec::new(),
            sys_bank: None,
            count_bank: None,
            race_bank: None,
            road_player: None,
            scratch: Vec::with_capacity(8192),
        }
    }

    pub fn load_inst_banks(
        &mut self,
        sys: Option<InstBank>,
        count: Option<InstBank>,
        race: Option<InstBank>,
        road: Option<EngineBank>,
    ) {
        self.sys_bank = sys;
        self.count_bank = count;
        self.race_bank = race;
        self.road_player = road.map(BankPlayer::new);
    }

    pub fn has_disc_sfx(&self) -> bool {
        self.sys_bank.is_some() || self.count_bank.is_some() || self.race_bank.is_some()
    }

    fn push_clip(&mut self, clip: &InstClip, gain: f32, pitch: f32) {
        if self.voices.len() >= 12 || clip.pcm.is_empty() {
            return;
        }
        let step = (f64::from(clip.sample_rate) * f64::from(pitch.clamp(0.5, 2.0))) / f64::from(SAMPLE_RATE);
        self.voices.push(SampleVoice {
            pcm: clip.pcm.clone(),
            pos: 0.0,
            step,
            gain,
        });
    }

    pub fn set_engine_sound(&mut self, set: Option<EngineSoundSet>) {
        match set {
            Some(s) => {
                self.intake_player = s.intake.map(BankPlayer::new);
                self.exhaust_player = s.exhaust.map(BankPlayer::new);
            }
            None => {
                self.intake_player = None;
                self.exhaust_player = None;
            }
        }
        self.rpm_smooth = 900.0;
        self.load_smooth = 0.0;
    }

    pub fn has_engine_sound(&self) -> bool {
        self.intake_player.is_some() || self.exhaust_player.is_some()
    }

    pub fn set_bgm_stream(&mut self, stream: Option<AdsStream>) {
        self.bgm = stream;
        self.bgm_pending = None;
        self.bgm_fade = 1.0;
        self.bgm_fade_step = 0.0;
        self.bgm_next_fade_step = 0.0;
    }

    /// Transition to `stream` smoothly: if a track is already playing, fades it out over
    /// `0.25 s`, swaps in the new track, and fades it in over `fade_sec`.
    pub fn set_bgm_stream_fade(&mut self, stream: Option<AdsStream>, fade_sec: f32) {
        let in_step = if fade_sec > 0.005 {
            1.0 / (fade_sec * SAMPLE_RATE as f32)
        } else {
            1.0
        };
        if self.bgm.is_some() && self.bgm_fade > 0.02 && fade_sec > 0.005 {
            self.bgm_pending = stream;
            self.bgm_fade_step = -1.0 / (0.25 * SAMPLE_RATE as f32);
            self.bgm_next_fade_step = in_step;
        } else {
            self.bgm = stream;
            self.bgm_pending = None;
            self.bgm_fade = if fade_sec > 0.005 { 0.0 } else { 1.0 };
            self.bgm_fade_step = if fade_sec > 0.005 { in_step } else { 0.0 };
            self.bgm_next_fade_step = 0.0;
        }
    }

    pub fn is_bgm_finished(&self) -> bool {
        self.bgm_pending.is_none() && self.bgm.as_ref().is_some_and(|b| b.finished)
    }

    pub fn has_bgm(&self) -> bool {
        self.bgm.is_some() || self.bgm_pending.is_some()
    }

    pub fn trigger(&mut self, ev: SfxEvent) {
        if self.muted {
            return;
        }
        let sr = SAMPLE_RATE as f32;
        match ev {
            SfxEvent::CountdownLow => {
                if let Some(c) = self.count_bank.as_ref().and_then(|b| b.pick_by_duration(0.12, 0.70, 0, 0)).cloned() {
                    self.push_clip(&c, 0.36, 1.0);
                } else {
                    self.push_tone(440.0, (sr * 0.16) as usize, 0.28, false, 0.0);
                }
            }
            SfxEvent::CountdownGo => {
                if let Some(c) = self.count_bank.as_ref().and_then(|b| b.pick_by_duration(0.25, 1.20, 1, 1)).cloned() {
                    self.push_clip(&c, 0.42, 1.15);
                } else {
                    self.push_tone(880.0, (sr * 0.36) as usize, 0.34, false, 0.0);
                }
            }
            SfxEvent::LapChime => {
                if let Some(c) = self.count_bank.as_ref().and_then(|b| b.pick_by_duration(0.20, 1.0, 2, 2)).cloned() {
                    self.push_clip(&c, 0.34, 1.0);
                } else {
                    self.push_tone(660.0, (sr * 0.12) as usize, 0.22, false, 0.0);
                    self.push_tone(990.0, (sr * 0.24) as usize, 0.22, false, 0.0);
                }
            }
            SfxEvent::UiMove => {
                if let Some(c) = self.sys_bank.as_ref().and_then(|b| b.pick_by_duration(0.02, 0.18, 0, 2)).cloned() {
                    self.push_clip(&c, 0.28, 1.0);
                } else {
                    self.push_tone(520.0, (sr * 0.045) as usize, 0.14, false, 0.0);
                }
            }
            SfxEvent::UiConfirm => {
                if let Some(c) = self.sys_bank.as_ref().and_then(|b| b.pick_by_duration(0.15, 0.65, 0, 1)).cloned() {
                    self.push_clip(&c, 0.34, 1.0);
                } else {
                    self.push_tone(780.0, (sr * 0.09) as usize, 0.20, false, 0.0);
                }
            }
            SfxEvent::Shift => {
                if let Some(c) = self.race_bank.as_ref().and_then(|b| b.pick_by_duration(0.03, 0.25, 0, 2)).cloned() {
                    self.push_clip(&c, 0.24, 1.05);
                } else {
                    self.push_tone(140.0, (sr * 0.06) as usize, 0.16, true, 0.0);
                }
            }
            SfxEvent::Impact(strength) => {
                let g = (strength * 0.45).clamp(0.08, 0.48);
                if let Some(c) = self.race_bank.as_ref().and_then(|b| b.pick_by_duration(0.12, 0.70, 0, 1)).cloned() {
                    self.push_clip(&c, g * 0.95, 0.92 + strength * 0.14);
                } else {
                    self.push_tone(95.0, (sr * 0.22) as usize, g, true, 0.0);
                }
            }
            SfxEvent::Backfire => {
                // Crisp two-stage exhaust crackle + low chest resonance.
                self.push_tone(210.0, (sr * 0.065) as usize, 0.36, true, -900.0);
                self.push_tone(78.0, (sr * 0.13) as usize, 0.28, false, -290.0);
                self.push_tone(135.0, (sr * 0.095) as usize, 0.22, true, -420.0);
            }
            SfxEvent::TurboBov => {
                // Multi-pulse compressor surge / BOV flutter ("stututu-psshh").
                self.bov_flutter_total = (sr * 0.28) as usize;
                self.bov_flutter_rem = self.bov_flutter_total;
                self.bov_flutter_phase = 0.0;
                self.push_tone(2550.0, (sr * 0.14) as usize, 0.09, true, -8500.0);
            }
            SfxEvent::PitStop => {
                self.push_tone(520.0, (sr * 0.14) as usize, 0.18, false, 480.0);
                self.push_tone(740.0, (sr * 0.20) as usize, 0.18, false, 0.0);
            }
            SfxEvent::Penalty => {
                self.push_tone(310.0, (sr * 0.28) as usize, 0.24, false, -180.0);
            }
        }
    }

    fn push_tone(
        &mut self,
        freq: f32,
        total: usize,
        gain: f32,
        is_noise: bool,
        chirp_hz_per_sec: f32,
    ) {
        if self.tones.len() < 20 {
            self.tones.push(Tone {
                freq,
                phase: 0.0,
                remaining: total,
                total: total.max(1),
                gain,
                is_noise,
                chirp_hz_per_sec,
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
        let inv_sr_f = 1.0 / SAMPLE_RATE as f32;
        let cyl = eng.cylinders.clamp(4, 12) as f64;
        let target_rpm = eng.rpm.clamp(600.0, 12_000.0);
        let redline = eng.redline.max(5000.0);
        let target_load = eng.throttle.clamp(0.0, 1.0);
        let slip = eng.tire_slip.clamp(0.0, 1.0);
        let speed_norm = (eng.speed_mps / 65.0).clamp(0.0, 1.2);
        let doppler = if eng.doppler > 0.01 { eng.doppler.clamp(0.65, 1.45) } else { 1.0 };
        let sfx_vol = self.sfx_volume.clamp(0.0, 1.5);
        let surface = if eng.surface != 0 {
            eng.surface
        } else if eng.off_track {
            2
        } else {
            0
        };

        // Detect sharp throttle-lift events for boost-gated turbo BOV flutter & exhaust afterfire pop.
        let target_boost = eng.boost_bar.clamp(-0.6, 1.5);
        if eng.active {
            let lift = self.prev_throttle - target_load;
            let peak_boost = self.prev_boost.max(target_boost);
            let boost_ready = if eng.boost_bar != 0.0 || self.prev_boost > 0.0 {
                peak_boost > 0.32
            } else {
                target_rpm > 3800.0
            };
            if eng.is_turbo
                && !eng.is_supercharged
                && lift > 0.40
                && boost_ready
                && target_rpm > 3200.0
                && self.bov_cd == 0
            {
                self.trigger(SfxEvent::TurboBov);
                self.bov_cd = (SAMPLE_RATE as usize) / 2;
            }
            if (eng.afterfire || (lift > 0.55 && target_rpm > redline * 0.74))
                && self.backfire_cd == 0
            {
                self.trigger(SfxEvent::Backfire);
                self.backfire_cd = (SAMPLE_RATE as usize) * 3 / 5;
            }
        }
        self.prev_throttle = target_load;
        self.prev_boost = target_boost;
        self.bov_cd = self.bov_cd.saturating_sub(frames);
        self.backfire_cd = self.backfire_cd.saturating_sub(frames);

        let use_sampled = self.intake_player.is_some() || self.exhaust_player.is_some();
        let rev_target = if eng.in_tunnel {
            0.48f32.max(eng.tunnel_wet.clamp(0.0, 1.0) * 0.54)
        } else {
            eng.tunnel_wet.clamp(0.0, 1.0) * 0.54
        };
        let target_pass = eng.passing_whoosh.clamp(0.0, 1.0);
        let pan = eng.passing_pan.clamp(-1.0, 1.0);
        let pass_gain_l = (1.0 - pan * 0.68) * 0.65;
        let pass_gain_r = (1.0 + pan * 0.68) * 0.65;
        let curb_pan = eng.curb_pan.clamp(-1.0, 1.0);
        let curb_gain_l = (1.0 - curb_pan * 0.68).clamp(0.25, 1.45);
        let curb_gain_r = (1.0 + curb_pan * 0.68).clamp(0.25, 1.45);
        let slipstream = eng.slipstream.clamp(0.0, 1.0);

        for i in 0..frames {
            let mut l = 0.0f32;
            let mut r = 0.0f32;
            let n = self.next_noise();

            // Smooth RPM/load/boost & tunnel reverb wet mix to eliminate block-boundary zippering.
            self.rpm_smooth += 0.008 * (target_rpm - self.rpm_smooth);
            self.load_smooth += 0.006 * (target_load - self.load_smooth);
            self.boost_smooth += 0.004 * (target_boost - self.boost_smooth);
            self.reverb_mix += 0.0008 * (rev_target - self.reverb_mix);
            let rpm_s = self.rpm_smooth;
            let load_s = self.load_smooth;
            let rpm_norm = ((rpm_s - 800.0) / (redline - 800.0)).clamp(0.0, 1.15);

            if eng.active {
                let mut e_raw = if use_sampled {
                    let pitch_rpm = rpm_s * doppler;
                    let intake = self
                        .intake_player
                        .as_mut()
                        .map_or(0.0, |p| p.sample(pitch_rpm, inv_sr));
                    let exhaust = self
                        .exhaust_player
                        .as_mut()
                        .map_or(0.0, |p| p.sample(pitch_rpm, inv_sr));
                    let sig = match (self.intake_player.is_some(), self.exhaust_player.is_some()) {
                        (true, true) => {
                            intake * (0.58 - 0.16 * load_s) + exhaust * (0.36 + 0.64 * load_s)
                        }
                        (true, false) => intake,
                        (false, true) => exhaust,
                        (false, false) => 0.0,
                    };
                    // Gentle load-reactive low-pass filter so off-throttle feels warm & enclosed.
                    let cutoff = (0.14 + rpm_norm * 0.24 + load_s * 0.34).clamp(0.10, 0.85);
                    self.lp_eng += cutoff * (sig - self.lp_eng);
                    self.lp_eng * (0.28 + load_s * 0.18 + rpm_norm * 0.08)
                } else {
                    let firing_hz = if eng.layout_kind == 3 {
                        // Rotary 2-rotor fires 2x per eccentric shaft rev with bright 3-lobe buzz.
                        ((rpm_s * doppler) as f64 / 60.0) * 3.0
                    } else {
                        ((rpm_s * doppler) as f64 / 60.0) * (cyl * 0.5)
                    };
                    self.phase = (self.phase + firing_hz * inv_sr) % 1.0;
                    let p = (self.phase * std::f64::consts::TAU) as f32;
                    let raw = match eng.layout_kind {
                        3 => {
                            // Rotary: buzzy high-harmonic 3-lobe saw/triangle timbre.
                            let tri = (self.phase as f32 * 4.0 - 2.0).abs() - 1.0;
                            p.sin() * 0.44
                                + (p * 2.0).sin() * (0.34 + 0.24 * load_s)
                                + (p * 3.0).sin() * (0.26 + 0.22 * load_s)
                                + (p * 5.0).sin() * (0.12 + 0.14 * load_s * rpm_norm)
                                + tri * (0.18 + 0.16 * load_s)
                        }
                        2 => {
                            // Boxer/Flat: deep uneven-header sub-harmonic rumble.
                            (p * 0.5).sin() * (0.48 + 0.18 * load_s)
                                + p.sin() * 0.46
                                + (p * 1.5).sin() * (0.28 + 0.18 * load_s)
                                + (p * 2.0).sin() * (0.22 + 0.20 * load_s)
                                + (p * 3.0).sin() * (0.10 + 0.14 * load_s)
                                + (self.phase as f32 * 2.0 - 1.0) * (0.09 + 0.12 * load_s)
                        }
                        1 => {
                            // V6/V8/V10/V12: crisp cross-plane/flat-plane upper harmonic sheen.
                            (p * 0.5).sin() * 0.34
                                + p.sin() * 0.48
                                + (p * 1.5).sin() * (0.20 + 0.16 * load_s)
                                + (p * 2.0).sin() * (0.30 + 0.28 * load_s)
                                + (p * 3.0).sin() * (0.18 + 0.24 * load_s)
                                + (p * 4.0).sin() * (0.10 + 0.18 * load_s * rpm_norm)
                                + (self.phase as f32 * 2.0 - 1.0) * (0.10 + 0.15 * load_s)
                        }
                        _ => {
                            // Inline: smooth balanced firing harmonics.
                            (p * 0.5).sin() * 0.28
                                + p.sin() * 0.50
                                + (p * 1.5).sin() * (0.14 + 0.14 * load_s)
                                + (p * 2.0).sin() * (0.28 + 0.26 * load_s)
                                + (p * 3.0).sin() * (0.12 + 0.20 * load_s)
                                + (p * 4.0).sin() * (0.06 + 0.12 * load_s * rpm_norm)
                                + (self.phase as f32 * 2.0 - 1.0) * (0.10 + 0.14 * load_s)
                        }
                    };
                    let cutoff = (0.06 + rpm_norm * 0.19 + load_s * 0.17).clamp(0.04, 0.52);
                    self.lp_eng += cutoff * (raw - self.lp_eng);
                    self.lp_eng * (0.09 + load_s * 0.09 + rpm_norm * 0.05).min(0.24)
                };

                // Off-throttle overrun / deceleration exhaust burble when lifting at mid-high RPM.
                if load_s < 0.14 && rpm_norm > 0.28 && eng.speed_mps > 6.0 {
                    let decel = ((0.14 - load_s) / 0.14) * ((rpm_norm - 0.28) / 0.72).min(1.0);
                    let ov_hz = (24.0 + rpm_norm * 46.0) * doppler;
                    self.overrun_phase = (self.overrun_phase + ov_hz * inv_sr_f) % 1.0;
                    let pulse = (self.overrun_phase * std::f32::consts::TAU).sin();
                    let burble = (pulse * 0.65 + n * 0.35) * decel * 0.036;
                    e_raw += burble;
                }

                // Soft rev-limiter stutter near redline.
                if rpm_s >= redline * 0.985 && load_s > 0.3 {
                    self.limiter_phase = (self.limiter_phase + 22.0 * inv_sr_f) % 1.0;
                    if self.limiter_phase > 0.55 {
                        e_raw *= 0.2;
                    }
                }

                // Transmission whine: gear-stepped dual-harmonic straight-cut racing whine vs
                // subtle street helical hum.
                if eng.speed_mps > 3.0 && eng.gear != 0 {
                    let rev_boost = if eng.gear < 0 { 2.4 } else { 1.0 };
                    let gear_step = match eng.gear.unsigned_abs() {
                        1 => 1.32,
                        2 => 1.18,
                        3 => 1.06,
                        4 => 0.96,
                        5 => 0.88,
                        _ => 0.82,
                    };
                    if eng.is_straight_cut {
                        let g_hz =
                            (440.0 + eng.speed_mps as f64 * 34.0 * gear_step) * doppler as f64;
                        self.gear_phase = (self.gear_phase + g_hz * inv_sr) % 1.0;
                        let p1 = (self.gear_phase * std::f64::consts::TAU) as f32;
                        let tri = (self.gear_phase as f32 * 4.0 - 2.0).abs() - 1.0;
                        let whine = (tri * 0.62 + (p1 * 2.0).sin() * 0.38) * 0.028 * rev_boost;
                        // Straight-cut gears whine loudly both under power and on engine braking!
                        let load_env = 0.45 + 0.55 * load_s.max(if eng.braking { 0.4 } else { 0.0 });
                        e_raw += whine * load_env * speed_norm.min(1.0);
                    } else {
                        let g_hz = (360.0 + eng.speed_mps as f64 * 26.0) * doppler as f64;
                        self.gear_phase = (self.gear_phase + g_hz * inv_sr) % 1.0;
                        let tri =
                            ((self.gear_phase as f32 * 4.0 - 2.0).abs() - 1.0) * 0.011 * rev_boost;
                        e_raw += tri * (0.25 + 0.75 * load_s) * speed_norm.min(1.0);
                    }
                }

                // Forced induction acoustics: belt-driven linear supercharger whine OR
                // inertia-lagged boost-pressure turbocharger spool whistle.
                if eng.is_supercharged && rpm_s > 1500.0 {
                    let sc_norm = ((rpm_s - 1500.0) / (redline - 1500.0).max(1500.0)).clamp(0.0, 1.0);
                    let sc_hz = (1150.0 + sc_norm as f64 * 3900.0) * doppler as f64;
                    self.turbo_phase = (self.turbo_phase + sc_hz * inv_sr) % 1.0;
                    let p_sc = (self.turbo_phase * std::f64::consts::TAU) as f32;
                    let whine = p_sc.sin() * 0.68 + (p_sc * 2.0).sin() * 0.32;
                    e_raw += whine * sc_norm * (0.012 + load_s * 0.020);
                } else if eng.is_turbo {
                    let boost_pos = if self.boost_smooth > 0.02 {
                        (self.boost_smooth / 1.15).clamp(0.0, 1.15)
                    } else if eng.boost_bar == 0.0 && load_s > 0.30 && rpm_s > 2500.0 {
                        ((rpm_s - 2500.0) / (redline - 2500.0).max(1500.0)).clamp(0.0, 1.0)
                            * ((load_s - 0.30) / 0.70)
                    } else {
                        0.0
                    };
                    if boost_pos > 0.02 {
                        let t_hz = (1750.0 + boost_pos as f64 * 3650.0) * doppler as f64;
                        self.turbo_phase = (self.turbo_phase + t_hz * inv_sr) % 1.0;
                        let whistle = (self.turbo_phase * std::f64::consts::TAU).sin() as f32;
                        e_raw += whistle * boost_pos * 0.022;
                    }
                }

                // Multi-pulse turbo BOV compressor flutter envelope.
                if self.bov_flutter_rem > 0 {
                    self.bov_flutter_rem -= 1;
                    let frac = 1.0 - self.bov_flutter_rem as f32 / self.bov_flutter_total.max(1) as f32;
                    let flutter_hz = 13.5 - frac * 3.5;
                    self.bov_flutter_phase = (self.bov_flutter_phase + flutter_hz * inv_sr_f) % 1.0;
                    let gate = ((self.bov_flutter_phase * std::f32::consts::TAU).sin().max(0.0)).powf(1.4);
                    let decay = (1.0 - frac).powf(1.3);
                    let tone_hz = 2900.0 - frac * 1500.0;
                    let flutter = ((frac * tone_hz * 0.28 * std::f32::consts::TAU).sin() * 0.45 + n * 0.55)
                        * gate
                        * decay
                        * 0.095;
                    e_raw += flutter;
                }

                let e_sig = e_raw.clamp(-0.44, 0.44) * sfx_vol;
                l += e_sig;
                r += e_sig;

                // Aerodynamic wind rush + slipstream turbulent wake buffet.
                if speed_norm > 0.14 {
                    let buffet = if slipstream > 0.12 {
                        let mod_wave = 0.65 + 0.35 * ((self.overrun_phase * 1.7 + i as f32 * 0.002).sin());
                        1.0 + slipstream * 0.55 * mod_wave
                    } else {
                        1.0
                    };
                    let wind = n * (speed_norm - 0.14) * 0.048 * buffet * sfx_vol;
                    l += wind;
                    r += wind;
                }

                // Per-surface tire & road sound.
                match surface {
                    1 if eng.speed_mps > 3.0 => {
                        // Stereo wheel-panned rumble strip thump + suspension knock.
                        let hz = (15.0 + eng.speed_mps * 1.20).clamp(15.0, 62.0);
                        self.curb_phase = (self.curb_phase + hz * inv_sr_f) % 1.0;
                        let pulse = if self.curb_phase < 0.42 { 1.0 } else { -0.45 };
                        let thump = (self.curb_phase * std::f32::consts::TAU).sin() * 0.40;
                        self.lp_gravel += 0.10 * (pulse * 0.48 + thump + n * 0.34 - self.lp_gravel);
                        let cg = (eng.speed_mps / 26.0).clamp(0.20, 1.0) * 0.25 * sfx_vol;
                        l += self.lp_gravel * cg * curb_gain_l;
                        r += self.lp_gravel * cg * curb_gain_r;
                    }
                    2 if eng.speed_mps > 2.0 => {
                        // Grass / gravel low rumble.
                        self.lp_gravel += 0.045 * (n - self.lp_gravel);
                        let gg = (eng.speed_mps / 25.0).clamp(0.1, 1.0) * 0.25 * sfx_vol;
                        l += self.lp_gravel * gg;
                        r += self.lp_gravel * gg;
                    }
                    3 if eng.speed_mps > 3.0 => {
                        // Wet asphalt continuous spray hiss + muted lower-pitched tire slip.
                        self.lp_wet += 0.28 * (n - self.lp_wet);
                        let spray = (speed_norm * speed_norm).min(1.0) * 0.14 * sfx_vol;
                        l += self.lp_wet * spray;
                        r += self.lp_wet * spray * 0.96;
                        if slip > 0.22 {
                            self.lp_tire += 0.14 * (n - self.lp_tire);
                            self.hp_tire += 0.04 * (self.lp_tire - self.hp_tire);
                            let sg = ((slip - 0.22) / 0.78) * 0.14 * sfx_vol;
                            l += (self.lp_tire - self.hp_tire) * sg;
                            r += (self.lp_tire - self.hp_tire) * sg;
                        }
                    }
                    4 if eng.speed_mps > 2.0 => {
                        // Dirt / snow crunchy wide-band slide noise.
                        self.lp_gravel += 0.11 * (n - self.lp_gravel);
                        let dg = (eng.speed_mps / 26.0).clamp(0.12, 1.0)
                            * (0.14 + slip * 0.20)
                            * sfx_vol;
                        l += self.lp_gravel * dg;
                        r += self.lp_gravel * dg;
                    }
                    _ => {
                        // Dry asphalt band-passed tire screech under slip.
                        if slip > 0.18 && eng.speed_mps > 4.0 {
                            self.lp_tire += 0.22 * (n - self.lp_tire);
                            self.hp_tire += 0.06 * (self.lp_tire - self.hp_tire);
                            let bp = self.lp_tire - self.hp_tire;
                            let sg = ((slip - 0.18) / 0.82)
                                * 0.26
                                * (eng.speed_mps / 18.0).clamp(0.2, 1.0)
                                * sfx_vol;
                            l += bp * sg;
                            r += bp * sg * 0.92;
                        }
                    }
                }

                // Ambient road rolling bed (`sound/roadnoiz.es` ENGN bank when loaded).
                if eng.speed_mps > 3.0 {
                    if let Some(ref mut rp) = self.road_player {
                        let road_rpm = (600.0 + eng.speed_mps * 75.0).clamp(600.0, 6000.0);
                        let rs = rp.sample(road_rpm, inv_sr) * 0.065 * speed_norm.min(1.0) * sfx_vol;
                        l += rs;
                        r += rs;
                    }
                }

                // Ambient rainfall hiss.
                if eng.is_raining {
                    self.lp_rain += 0.36 * (n - self.lp_rain);
                    let rain = (n - self.lp_rain) * 0.032 * sfx_vol;
                    l += rain;
                    r += rain;
                }

                // Close passing-car stereo Doppler wind & exhaust whoosh.
                self.pass_smooth += 0.0025 * (target_pass - self.pass_smooth);
                if self.pass_smooth > 0.004 {
                    let cut = 0.05 + self.pass_smooth * 0.16;
                    self.lp_pass += cut * (n - self.lp_pass);
                    self.hp_pass += 0.018 * (self.lp_pass - self.hp_pass);
                    let whoosh = (self.lp_pass - self.hp_pass) * self.pass_smooth * 0.34 * sfx_vol;
                    l += whoosh * pass_gain_l;
                    r += whoosh * pass_gain_r;
                }
            }

            // Sampled PS2 `INST` VAG SFX clips (UI clicks, countdown, impacts, shifts).
            for v in &mut self.voices {
                let idx = v.pos as usize;
                if idx >= v.pcm.len() {
                    continue;
                }
                let a = v.pcm[idx];
                let b = v.pcm.get(idx + 1).copied().unwrap_or(0.0);
                let frac = (v.pos - idx as f64) as f32;
                let s = (a + (b - a) * frac) * v.gain * sfx_vol;
                l += s;
                r += s;
                v.pos += v.step;
            }

            // One-shot SFX tones (countdown, UI, shift, impact, backfire, BOV, pit, penalty).
            for t in &mut self.tones {
                if t.remaining == 0 {
                    continue;
                }
                let env = t.remaining as f32 / t.total as f32;
                t.freq = (t.freq + t.chirp_hz_per_sec * inv_sr_f).clamp(40.0, 14_000.0);
                let s = if t.is_noise {
                    let c = (t.freq * inv_sr_f * 6.0).clamp(0.01, 0.55);
                    t.phase += c * (n - t.phase);
                    t.phase * t.gain * env * 2.4 * sfx_vol
                } else {
                    t.phase += t.freq * inv_sr_f;
                    (t.phase * std::f32::consts::TAU).sin() * t.gain * env * sfx_vol
                };
                l += s;
                r += s;
                t.remaining -= 1;
            }

            // Apply compact tunnel reverb to vehicle + SFX bus (never to BGM).
            if self.reverb_mix > 0.002 {
                let wet = self.reverb.process((l + r) * 0.5);
                l += wet[0] * self.reverb_mix;
                r += wet[1] * self.reverb_mix;
            }

            // Streaming `.ads` BGM with smooth fade-out -> swap -> fade-in transition.
            if self.bgm_enabled {
                if self.bgm_fade_step != 0.0 {
                    self.bgm_fade += self.bgm_fade_step;
                    if self.bgm_fade <= 0.0 && self.bgm_fade_step < 0.0 {
                        self.bgm_fade = 0.0;
                        self.bgm = self.bgm_pending.take();
                        if self.bgm.is_some() {
                            self.bgm_fade_step = self.bgm_next_fade_step.max(1e-4);
                        } else {
                            self.bgm_fade_step = 0.0;
                        }
                    } else if self.bgm_fade >= 1.0 && self.bgm_fade_step > 0.0 {
                        self.bgm_fade = 1.0;
                        self.bgm_fade_step = 0.0;
                    }
                }
                if let Some(bgm) = &mut self.bgm {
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
        self.voices.retain(|v| (v.pos as usize) < v.pcm.len());
        &self.scratch
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use opengt4_formats::engn::EngineSampleLayer;

    #[test]
    fn mixer_renders_sampled_engn_with_fx_and_reverb() {
        let wave: Vec<f32> = (0..512).map(|i| (i as f32 * 0.25).sin() * 0.5).collect();
        let bank = EngineBank {
            layers: vec![
                EngineSampleLayer { base_rpm: 1000.0, sample_rate: 8000.0, gain: 1.0, samples: wave.clone() },
                EngineSampleLayer { base_rpm: 6000.0, sample_rate: 14000.0, gain: 1.0, samples: wave },
            ],
        };
        let mut mixer = AudioMixer::new();
        mixer.set_engine_sound(Some(EngineSoundSet {
            sound_id: 1,
            intake: Some(bank.clone()),
            exhaust: Some(bank),
        }));
        assert!(mixer.has_engine_sound());
        mixer.trigger(SfxEvent::Backfire);
        mixer.trigger(SfxEvent::TurboBov);

        let st = EngineAudioState {
            active: true,
            rpm: 4200.0,
            redline: 8000.0,
            throttle: 0.85,
            speed_mps: 38.0,
            tire_slip: 0.4,
            surface: 3,
            is_turbo: true,
            is_raining: true,
            in_tunnel: true,
            doppler: 1.08,
            gear: 3,
            ..Default::default()
        };
        let pcm = mixer.render_frames(1024, st);
        assert_eq!(pcm.len(), 2048);
        let peak = pcm.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
        assert!(peak > 500, "expected audible sampled output, got peak={peak}");
        assert!(peak < 32767, "unexpected hard clip");

        // Verify stereo passing-car Doppler whoosh produces distinct right-panned energy.
        let mut m2 = AudioMixer::new();
        let st_pass = EngineAudioState {
            active: true,
            rpm: 2000.0,
            redline: 8000.0,
            speed_mps: 50.0,
            tunnel_wet: 0.65,
            passing_whoosh: 0.95,
            passing_pan: 1.0,
            ..Default::default()
        };
        let pcm2 = m2.render_frames(2048, st_pass);
        let mut sum_l = 0u64;
        let mut sum_r = 0u64;
        for ch in pcm2.chunks_exact(2) {
            sum_l += ch[0].unsigned_abs() as u64;
            sum_r += ch[1].unsigned_abs() as u64;
        }
        assert!(sum_r > sum_l, "expected right-panned whoosh sum_r={sum_r} > sum_l={sum_l}");
    }

    #[test]
    fn stereo_curb_panning_turbo_bov_supercharger_and_straight_cut_render_cleanly() {
        let mut m = AudioMixer::new();
        // Left-side curb hit pans clearly louder to Left channel.
        let pcm_l = m.render_frames(
            2048,
            EngineAudioState {
                active: true,
                rpm: 5200.0,
                redline: 8000.0,
                throttle: 0.1,
                speed_mps: 36.0,
                surface: 1,
                curb_pan: -1.0,
                is_straight_cut: true,
                is_supercharged: true,
                layout_kind: 3,
                slipstream: 0.8,
                gear: 3,
                ..Default::default()
            },
        );
        let (mut sl, mut sr) = (0u64, 0u64);
        for ch in pcm_l.chunks_exact(2) {
            sl += ch[0].unsigned_abs() as u64;
            sr += ch[1].unsigned_abs() as u64;
        }
        assert!(sl > sr, "expected left curb pan sl={sl} > sr={sr}");

        // High-boost throttle lift triggers multi-pulse BOV flutter without clipping.
        let mut m_bov = AudioMixer::new();
        let _ = m_bov.render_frames(
            512,
            EngineAudioState {
                active: true,
                rpm: 6200.0,
                redline: 8000.0,
                throttle: 1.0,
                boost_bar: 1.1,
                is_turbo: true,
                layout_kind: 2,
                speed_mps: 45.0,
                gear: 4,
                ..Default::default()
            },
        );
        let pcm_bov = m_bov.render_frames(
            2048,
            EngineAudioState {
                active: true,
                rpm: 5800.0,
                redline: 8000.0,
                throttle: 0.0,
                boost_bar: 0.2,
                is_turbo: true,
                layout_kind: 2,
                speed_mps: 44.0,
                gear: 4,
                ..Default::default()
            },
        );
        let peak = pcm_bov.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
        assert!(peak > 300 && peak < 32767, "unexpected BOV peak={peak}");
    }
}
