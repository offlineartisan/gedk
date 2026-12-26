use std::f64::consts::TAU;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::wav::WavClip;

/// Built-in test and live input sources routed into an audio processor.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SignalSource {
    #[default]
    Silence,
    Sine {
        frequency_hz: f64,
        #[serde(default)]
        gain_db: f32,
    },
    #[serde(alias = "sweep")]
    LogSweep {
        start_hz: f64,
        end_hz: f64,
        duration_secs: f64,
        #[serde(default)]
        gain_db: f32,
    },
    #[serde(alias = "white")]
    WhiteNoise {
        #[serde(default)]
        gain_db: f32,
    },
    #[serde(alias = "pink")]
    PinkNoise {
        #[serde(default)]
        gain_db: f32,
    },
    Impulse {
        interval_secs: f64,
        #[serde(default)]
        gain_db: f32,
    },
    #[serde(alias = "wav")]
    WavLoop,
    #[serde(alias = "live")]
    LiveInput,
}

/// Host-side gain staging, wet/dry monitor mix, and glitch-free bypass settings.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct RouterControls {
    pub input_gain_db: f32,
    pub output_trim_db: f32,
    /// Monitor mix from `0.0` (dry only) to `1.0` (wet only).
    pub wet_dry_mix: f32,
    pub bypass: bool,
}

impl Default for RouterControls {
    fn default() -> Self {
        Self {
            input_gain_db: 0.0,
            output_trim_db: 0.0,
            wet_dry_mix: 1.0,
            bypass: false,
        }
    }
}

/// Converts decibels to a linear gain scalar, preserving exact unity at `0.0 dB`.
#[inline]
pub fn db_to_linear(db: f32) -> f32 {
    if db == 0.0 {
        1.0
    } else if db <= -120.0 {
        0.0
    } else {
        10.0f32.powf(db / 20.0)
    }
}

/// Allocation-free audio-thread signal generator and wet/dry/bypass router.
pub struct SignalRouter {
    sample_rate: f64,
    source: SignalSource,
    controls: RouterControls,
    wav_clip: Option<Arc<WavClip>>,
    wav_pos: usize,
    sine_phase: f64,
    sweep_sample: u64,
    sweep_phase: f64,
    impulse_sample: u64,
    rng_state: u64,
    pink_b: [f64; 7],
    bypass_mix: f32,
    bypass_step: f32,
}

impl SignalRouter {
    pub fn new(sample_rate: f64) -> Self {
        let sr = sample_rate.max(1.0);
        // 5 ms linear crossfade for glitch-free bypass toggles.
        let fade_samples = (sr * 0.005).round().max(1.0) as f32;
        Self {
            sample_rate: sr,
            source: SignalSource::Silence,
            controls: RouterControls::default(),
            wav_clip: None,
            wav_pos: 0,
            sine_phase: 0.0,
            sweep_sample: 0,
            sweep_phase: 0.0,
            impulse_sample: 0,
            rng_state: 0x9E37_79B9_7F4A_7C15,
            pink_b: [0.0; 7],
            bypass_mix: 0.0,
            bypass_step: 1.0 / fade_samples,
        }
    }

    pub fn set_source(&mut self, source: SignalSource) {
        self.source = source;
        self.sine_phase = 0.0;
        self.sweep_sample = 0;
        self.sweep_phase = 0.0;
        self.impulse_sample = 0;
        self.wav_pos = 0;
    }

    pub fn set_controls(&mut self, controls: RouterControls) {
        self.controls = RouterControls {
            input_gain_db: controls.input_gain_db,
            output_trim_db: controls.output_trim_db,
            wet_dry_mix: controls.wet_dry_mix.clamp(0.0, 1.0),
            bypass: controls.bypass,
        };
    }

    pub fn replace_wav_clip(&mut self, clip: Option<Arc<WavClip>>) -> Option<Arc<WavClip>> {
        self.wav_pos = 0;
        std::mem::replace(&mut self.wav_clip, clip)
    }

    /// Populates `in_left[..frames]` and `in_right[..frames]` from the active source
    /// and applies input gain without allocating.
    pub fn fill_input(
        &mut self,
        live_in: Option<(&[f32], &[f32])>,
        in_left: &mut [f32],
        in_right: &mut [f32],
        frames: usize,
    ) {
        let n = frames.min(in_left.len()).min(in_right.len());
        match self.source {
            SignalSource::Silence => {
                in_left[..n].fill(0.0);
                in_right[..n].fill(0.0);
            }
            SignalSource::Sine {
                frequency_hz,
                gain_db,
            } => {
                let amp = db_to_linear(gain_db);
                let inc = TAU * frequency_hz.max(0.0) / self.sample_rate;
                for i in 0..n {
                    let s = (self.sine_phase.sin() as f32) * amp;
                    in_left[i] = s;
                    in_right[i] = s;
                    self.sine_phase = (self.sine_phase + inc) % TAU;
                }
            }
            SignalSource::LogSweep {
                start_hz,
                end_hz,
                duration_secs,
                gain_db,
            } => {
                let amp = db_to_linear(gain_db);
                let f0 = start_hz.max(1.0);
                let f1 = end_hz.max(f0);
                let total = (duration_secs.max(0.01) * self.sample_rate)
                    .round()
                    .max(1.0) as u64;
                let ratio = f1 / f0;
                let step = ratio.powf(1.0 / (total as f64));
                let mut freq = f0 * ratio.powf((self.sweep_sample as f64) / (total as f64));
                let inv_sr_tau = TAU / self.sample_rate;
                for i in 0..n {
                    let s = (self.sweep_phase.sin() as f32) * amp;
                    in_left[i] = s;
                    in_right[i] = s;
                    self.sweep_phase = (self.sweep_phase + freq * inv_sr_tau) % TAU;
                    self.sweep_sample += 1;
                    if self.sweep_sample >= total {
                        self.sweep_sample = 0;
                        freq = f0;
                    } else {
                        freq *= step;
                    }
                }
            }
            SignalSource::WhiteNoise { gain_db } => {
                let amp = db_to_linear(gain_db);
                for i in 0..n {
                    let l = (self.next_white() as f32) * amp;
                    let r = (self.next_white() as f32) * amp;
                    in_left[i] = l;
                    in_right[i] = r;
                }
            }
            SignalSource::PinkNoise { gain_db } => {
                let amp = db_to_linear(gain_db);
                for i in 0..n {
                    let p = (self.next_pink() as f32) * amp;
                    in_left[i] = p;
                    in_right[i] = p;
                }
            }
            SignalSource::Impulse {
                interval_secs,
                gain_db,
            } => {
                let amp = db_to_linear(gain_db);
                let period = (interval_secs.max(1.0 / self.sample_rate) * self.sample_rate)
                    .round()
                    .max(1.0) as u64;
                for i in 0..n {
                    let s = if self.impulse_sample == 0 { amp } else { 0.0 };
                    in_left[i] = s;
                    in_right[i] = s;
                    self.impulse_sample += 1;
                    if self.impulse_sample == period {
                        self.impulse_sample = 0;
                    }
                }
            }
            SignalSource::WavLoop => {
                if let Some(clip) = &self.wav_clip
                    && !clip.is_empty()
                {
                    copy_loop(clip.left(), self.wav_pos, &mut in_left[..n]);
                    copy_loop(clip.right(), self.wav_pos, &mut in_right[..n]);
                    self.wav_pos = (self.wav_pos + n) % clip.frames();
                } else {
                    in_left[..n].fill(0.0);
                    in_right[..n].fill(0.0);
                }
            }
            SignalSource::LiveInput => {
                if let Some((src_l, src_r)) = live_in {
                    let copy_l = n.min(src_l.len());
                    let copy_r = n.min(src_r.len());
                    in_left[..copy_l].copy_from_slice(&src_l[..copy_l]);
                    in_left[copy_l..n].fill(0.0);
                    in_right[..copy_r].copy_from_slice(&src_r[..copy_r]);
                    in_right[copy_r..n].fill(0.0);
                } else {
                    in_left[..n].fill(0.0);
                    in_right[..n].fill(0.0);
                }
            }
        }

        let in_gain = db_to_linear(self.controls.input_gain_db);
        if in_gain != 1.0 {
            for i in 0..n {
                in_left[i] *= in_gain;
                in_right[i] *= in_gain;
            }
        }
    }

    /// Mixes dry input and wet processor output with output trim and glitch-free bypass crossfade.
    #[allow(clippy::too_many_arguments)]
    pub fn apply_post_mix(
        &mut self,
        dry_l: &[f32],
        dry_r: &[f32],
        wet_l: &[f32],
        wet_r: &[f32],
        out_l: &mut [f32],
        out_r: &mut [f32],
        frames: usize,
    ) {
        let n = frames
            .min(dry_l.len())
            .min(dry_r.len())
            .min(wet_l.len())
            .min(wet_r.len())
            .min(out_l.len())
            .min(out_r.len());

        let target_bypass = if self.controls.bypass { 1.0f32 } else { 0.0f32 };
        let wet_mix = self.controls.wet_dry_mix;
        let trim = db_to_linear(self.controls.output_trim_db);

        // Fast bit-exact unity wet path when active and settled.
        if self.bypass_mix == 0.0 && target_bypass == 0.0 && wet_mix == 1.0 && trim == 1.0 {
            out_l[..n].copy_from_slice(&wet_l[..n]);
            out_r[..n].copy_from_slice(&wet_r[..n]);
            return;
        }

        let dry_mix = 1.0 - wet_mix;
        let mix = |dry: f32, wet: f32, bypass: f32| {
            let active = (dry * dry_mix + wet * wet_mix) * trim;
            active * (1.0 - bypass) + dry * bypass
        };

        // Only the fade depends on the preceding frame. Keep the settled
        // loop independent, including the original IEEE operations at 0 and 1.
        let mut i = 0;
        while i < n && self.bypass_mix != target_bypass {
            if self.bypass_mix < target_bypass {
                self.bypass_mix = (self.bypass_mix + self.bypass_step).min(target_bypass);
            } else {
                self.bypass_mix = (self.bypass_mix - self.bypass_step).max(target_bypass);
            }
            out_l[i] = mix(dry_l[i], wet_l[i], self.bypass_mix);
            out_r[i] = mix(dry_r[i], wet_r[i], self.bypass_mix);
            i += 1;
        }
        for j in i..n {
            out_l[j] = mix(dry_l[j], wet_l[j], target_bypass);
            out_r[j] = mix(dry_r[j], wet_r[j], target_bypass);
        }
    }

    #[inline]
    fn next_white(&mut self) -> f64 {
        let mut x = self.rng_state;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.rng_state = x;
        let bits = x.wrapping_mul(0x2545_F491_4F6C_DD1D);
        let unit = ((bits >> 11) as f64) * (1.0 / ((1u64 << 53) as f64));
        unit * 2.0 - 1.0
    }

    #[inline]
    fn next_pink(&mut self) -> f64 {
        // Paul Kellet's 7-pole pink noise filter normalized near [-1, 1].
        let w = self.next_white();
        self.pink_b[0] = 0.99886 * self.pink_b[0] + w * 0.0555179;
        self.pink_b[1] = 0.99332 * self.pink_b[1] + w * 0.0750759;
        self.pink_b[2] = 0.96900 * self.pink_b[2] + w * 0.1538520;
        self.pink_b[3] = 0.86650 * self.pink_b[3] + w * 0.3104856;
        self.pink_b[4] = 0.55000 * self.pink_b[4] + w * 0.5329522;
        self.pink_b[5] = -0.7616 * self.pink_b[5] - w * 0.0168980;
        let out = self.pink_b[0]
            + self.pink_b[1]
            + self.pink_b[2]
            + self.pink_b[3]
            + self.pink_b[4]
            + self.pink_b[5]
            + self.pink_b[6]
            + w * 0.5362;
        self.pink_b[6] = w * 0.115926;
        out * 0.11
    }
}

// Copy one period starting at the playback cursor, then double the
// rendered prefix for short loops. Both channels use the same cursor.
fn copy_loop(src: &[f32], pos: usize, dst: &mut [f32]) {
    let mut filled = dst.len().min(src.len());
    let first = filled.min(src.len() - pos);
    dst[..first].copy_from_slice(&src[pos..pos + first]);
    dst[first..filled].copy_from_slice(&src[..filled - first]);
    while filled < dst.len() {
        let count = filled.min(dst.len() - filled);
        dst.copy_within(..count, filled);
        filled += count;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_sweep_matches_closed_form_across_wrap() {
        let sr = 48_000.0_f64;
        let f0 = 200.0_f64;
        let f1 = 2000.0_f64;
        let dur = 0.01_f64; // 480 samples
        let total = (dur * sr).round() as u64;
        let mut router = SignalRouter::new(sr);
        router.set_source(SignalSource::LogSweep {
            start_hz: f0,
            end_hz: f1,
            duration_secs: dur,
            gain_db: 0.0,
        });

        let mut l = vec![0.0_f32; 600];
        let mut r = vec![0.0_f32; 600];
        // Split across two uneven blocks spanning the wrap boundary.
        router.fill_input(None, &mut l[..250], &mut r[..250], 250);
        router.fill_input(None, &mut l[250..], &mut r[250..], 350);

        let ratio = f1 / f0;
        let mut phase = 0.0_f64;
        let mut max_err = 0.0_f32;
        for i in 0..600 {
            let idx = (i as u64) % total;
            let freq = f0 * ratio.powf((idx as f64) / (total as f64));
            let expected = phase.sin() as f32;
            max_err = max_err.max((l[i] - expected).abs());
            assert_eq!(l[i], r[i]);
            phase = (phase + TAU * freq / sr) % TAU;
        }
        assert!(max_err < 1e-4, "log_sweep max_err = {max_err:e}");
    }
}
