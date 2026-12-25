//! Impulse responses, and their decay as a landscape: pitch to the right, level up, and
//! time from the back to the front, so that the tail falls towards the viewer.

use std::f32::consts::{PI, TAU};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use super::decode::decode;
use super::folder;
use super::table::{Cycle, POINTS, lerp};
use super::view::Landscape;

/// Moments the decay is measured at.
const ROWS: usize = 65;
/// The floor of the landscape lies this far below its highest point.
const RANGE_DB: f32 = 72.0;
const LOWEST_HZ: f32 = 30.0;
const HIGHEST_HZ: f32 = 20_000.0;
const MAX_SAMPLES: usize = 1 << 26;
/// Presses of an arrow key from no length to all of it.
const STEPS: usize = 100;

/// The recording of a room, plate or any other space. Clones share the samples.
#[derive(Clone)]
pub struct ImpulseResponse {
    inner: Arc<Inner>,
    name: Arc<str>,
    group: Arc<str>,
}

struct Inner {
    channels: Vec<Vec<f32>>,
    rate: f32,
    rows: OnceLock<Vec<Cycle>>,
    fade: OnceLock<Cycle>,
}

impl ImpulseResponse {
    /// One list of samples per channel, all of the same length.
    pub fn new(
        name: impl Into<Arc<str>>,
        mut channels: Vec<Vec<f32>>,
        sample_rate: f32,
    ) -> Result<Self, String> {
        let length = channels.first().map_or(0, Vec::len);
        if length == 0 || channels.iter().any(|c| c.len() != length) {
            return Err("An impulse response needs channels of the same length.".into());
        }
        if length.saturating_mul(channels.len()) > MAX_SAMPLES {
            return Err("This impulse response is too long.".into());
        }
        if !(1_000.0..=1_000_000.0).contains(&sample_rate) {
            return Err("This impulse response has no usable sample rate.".into());
        }
        for x in channels.iter_mut().flatten() {
            if !x.is_finite() {
                *x = 0.0;
            }
        }
        Ok(Self {
            inner: Arc::new(Inner {
                channels,
                rate: sample_rate,
                rows: OnceLock::new(),
                fade: OnceLock::new(),
            }),
            name: name.into(),
            group: "".into(),
        })
    }

    /// Reads a `.wav` or `.aiff` file.
    pub fn decode(name: impl Into<Arc<str>>, bytes: &[u8]) -> Result<Self, String> {
        let audio = decode(bytes)?;
        let channels = (0..audio.channels)
            .map(|c| {
                let whole = audio.samples.chunks_exact(audio.channels);
                whole.map(|frame| frame[c]).collect()
            })
            .collect();
        Self::new(name, channels, audio.rate as f32)
    }

    /// The heading this response is listed under. Keep those of one group next to each other.
    pub fn group(mut self, group: impl Into<Arc<str>>) -> Self {
        self.group = group.into();
        self
    }

    /// Every response in `folder` and the folders in it. A folder is a group.
    /// Files that cannot be read are left out.
    pub fn load_folder(folder: &Path) -> Vec<Self> {
        folder::files(folder, &["wav", "aif", "aiff"])
            .filter_map(|file| {
                let response = Self::decode(file.name.as_str(), &file.read()?).ok()?;
                Some(response.group(file.group))
            })
            .collect()
    }

    /// What `scripts/install-sound-packs` put in this user's data folder, after the factory set.
    /// It reads files, so call it once and not while drawing.
    pub fn installed() -> Vec<Self> {
        let mut all = Self::factory();
        if let Some(folder) = Self::folder() {
            all.extend(Self::load_folder(&folder));
        }
        all
    }

    /// Where this user's impulse responses are kept. It may not exist.
    pub fn folder() -> Option<PathBuf> {
        folder::installed("impulses")
    }

    /// Three spaces that are computed here, to have something without files.
    pub fn factory() -> Vec<Self> {
        let space = |name: &str, seconds: f32, damping: f32| {
            const RATE: f32 = 48_000.0;
            let channel = |seed: u32| {
                let (mut state, mut low) = (seed, 0.0);
                let length = (seconds * RATE) as usize;
                let decay = |i: usize| {
                    state ^= state << 13;
                    state ^= state >> 17;
                    state ^= state << 5;
                    let noise = state as i32 as f32 / 2_147_483_648.0;
                    // High notes die first: the filter closes as the tail goes on.
                    let t = i as f32 / length as f32;
                    low += (noise - low) * (-damping * t).exp();
                    low * 10_f32.powf(-3.5 * t) * (1.0 - t)
                };
                (0..length).map(decay).collect()
            };
            Self::new(name, vec![channel(0x9e37_79b9), channel(0x2545_f491)], RATE)
                .expect("equal channels")
                .group("Computed")
        };
        vec![
            space("Small Room", 0.6, 2.0),
            space("Bright Plate", 1.8, 1.0),
            space("Dark Hall", 3.5, 5.0),
        ]
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn group_name(&self) -> &str {
        &self.group
    }

    pub fn sample_rate(&self) -> f32 {
        self.inner.rate
    }

    pub fn channels(&self) -> usize {
        self.inner.channels.len()
    }

    /// The original samples of one channel.
    pub fn channel(&self, index: usize) -> &[f32] {
        &self.inner.channels[index.min(self.channels() - 1)]
    }

    pub fn duration(&self) -> Duration {
        Duration::from_secs_f32(self.channel(0).len() as f32 / self.inner.rate)
    }
}

impl Landscape for ImpulseResponse {
    const EMPTY: &'static str = "No impulse responses";
    const CONTROL: &'static str = "length";
    const HOME: f32 = 1.0;
    const GROUND: f32 = -1.0;
    const ENDS: bool = true;

    fn name(&self) -> &str {
        &self.name
    }

    fn group_name(&self) -> &str {
        &self.group
    }

    fn same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }

    fn rows(&self) -> &[Cycle] {
        self.inner.rows.get_or_init(|| decay(&self.inner))
    }

    fn cycle(&self, position: f32) -> Cycle {
        let rows = self.rows();
        let at = (1.0 - position.clamp(0.0, 1.0)) * (rows.len() - 1) as f32;
        let i = (at as usize).min(rows.len() - 2);
        lerp(&rows[i], &rows[i + 1], at - i as f32)
    }

    fn steps(&self) -> usize {
        STEPS
    }

    fn sweep(&self) -> Duration {
        // At the pace it sounds, as far as the eye can follow that.
        self.duration()
            .clamp(Duration::from_millis(1500), Duration::from_secs(12))
    }

    /// The level over time, which tells spaces apart better than a moment of their sound.
    fn thumbnail(&self) -> Cycle {
        *self.inner.fade.get_or_init(|| {
            let length = self.channel(0).len();
            let mut levels = [0.0_f32; POINTS];
            for (i, level) in levels.iter_mut().enumerate() {
                let part = i * length / POINTS..((i + 1) * length / POINTS).min(length);
                let channels = self.inner.channels.iter();
                *level = channels
                    .flat_map(|c| &c[part.clone()])
                    .fold(0.0, |a, x| a.max(x.abs()));
            }
            let top = levels.iter().copied().fold(1e-9, f32::max);
            levels.map(|x| (1.0 + 40.0 * (x / top).max(1e-9).log10() / RANGE_DB).max(-1.0))
        })
    }

    fn detail(&self) -> Option<String> {
        Some(format!("{:.1} s", self.duration().as_secs_f32()))
    }

    fn readout(&self, position: f32) -> String {
        format!("{:.2} s", self.duration().as_secs_f32() * position)
    }

    fn numeric(&self, position: f32) -> [f64; 4] {
        let all = self.duration().as_secs_f64();
        [all * f64::from(position), 0.0, all, all / STEPS as f64]
    }
}

/// The spectrum at evenly spaced moments, the last one first, in decibels below the loudest, scaled to -1 to 1.
fn decay(response: &Inner) -> Vec<Cycle> {
    let length = response.channels[0].len();
    let size = ((response.rate * 0.085) as usize).next_power_of_two();
    let bin = response.rate / size as f32;
    let mut rows = Vec::with_capacity(ROWS);
    let mut wave = vec![[0.0_f32; 2]; size];
    // Power up to each bin. A band is then one difference, however narrow it is.
    let mut below = vec![0.0_f64; size / 2 + 1];
    for row in (0..ROWS).rev() {
        wave.fill([0.0; 2]);
        let from = (row as f32 / (ROWS - 1) as f32 * length as f32) as usize;
        for (side, channel) in response.channels.iter().take(2).enumerate() {
            for (i, x) in channel[from.min(length)..].iter().take(size).enumerate() {
                // Falls from the first sample on, so that an impulse at the start counts fully.
                let window = (PI * 0.5 * i as f32 / size as f32).cos().powi(2);
                wave[i][side] = x * window;
            }
        }
        // Two real signals fit in one complex transform. The two mirrored bins hold the power
        // of both.
        fft(&mut wave);
        let power = |k: usize| {
            let [a, b] = [wave[k], wave[(size - k) % size]];
            f64::from(a[0] * a[0] + a[1] * a[1] + b[0] * b[0] + b[1] * b[1])
        };
        for k in 0..size / 2 {
            below[k + 1] = below[k] + power(k);
        }
        let up_to = |hz: f32| {
            // Bin k covers half a bin to each side of its frequency.
            let at = (hz / bin + 0.5).clamp(0.0, (size / 2) as f32);
            let i = (at as usize).min(size / 2 - 1);
            below[i] + (below[i + 1] - below[i]) * f64::from(at - i as f32)
        };
        rows.push(std::array::from_fn(|i| {
            let octaves = (HIGHEST_HZ / LOWEST_HZ).log2() * i as f32 / (POINTS - 1) as f32;
            let hz = LOWEST_HZ * octaves.exp2();
            // A sixth of an octave, about what the ear groups together.
            const HALF_BAND: f32 = 1.0594631;
            (up_to(hz * HALF_BAND) - up_to(hz / HALF_BAND)).max(0.0) as f32
        }));
    }
    let top = rows.iter().flatten().copied().fold(1e-20, f32::max);
    for y in rows.iter_mut().flat_map(|row: &mut Cycle| row.iter_mut()) {
        let db = 10.0 * (*y / top).max(1e-20).log10();
        *y = (1.0 + 2.0 * db / RANGE_DB).max(-1.0);
    }
    rows
}

/// In place, for a power of two.
fn fft(x: &mut [[f32; 2]]) {
    let n = x.len();
    let bits = n.trailing_zeros();
    for i in 0..n {
        let j = i.reverse_bits() >> (usize::BITS - bits);
        if i < j {
            x.swap(i, j);
        }
    }
    let mut half = 1;
    while half < n {
        let turn: Vec<[f32; 2]> = (0..half)
            .map(|k| {
                let (sin, cos) = (-TAU * k as f32 / (2 * half) as f32).sin_cos();
                [cos, sin]
            })
            .collect();
        for block in x.chunks_mut(2 * half) {
            let (low, high) = block.split_at_mut(half);
            for ((a, b), w) in low.iter_mut().zip(high).zip(&turn) {
                let t = [b[0] * w[0] - b[1] * w[1], b[0] * w[1] + b[1] * w[0]];
                *b = [a[0] - t[0], a[1] - t[1]];
                *a = [a[0] + t[0], a[1] + t[1]];
            }
        }
        half *= 2;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: f32 = 48_000.0;

    fn index_of(hz: f32) -> usize {
        ((hz / LOWEST_HZ).log2() / (HIGHEST_HZ / LOWEST_HZ).log2() * (POINTS - 1) as f32) as usize
    }

    #[test]
    fn a_decaying_tone_peaks_at_its_pitch_and_falls_at_its_rate() {
        // 1 kHz on the right channel only, falling 60 dB per second.
        let tone = |i: usize| {
            let t = i as f32 / RATE;
            (TAU * 1000.0 * t).sin() * 10_f32.powf(-3.0 * t)
        };
        let right: Vec<f32> = (0..48_000).map(tone).collect();
        let response = ImpulseResponse::new("t", vec![vec![0.0; 48_000], right], RATE).unwrap();
        let rows = response.rows();
        let rows: Vec<_> = rows.iter().rev().collect();
        let peak = |row: &Cycle| {
            (0..POINTS)
                .max_by(|a, b| row[*a].total_cmp(&row[*b]))
                .unwrap()
        };
        assert!(peak(rows[0]).abs_diff(index_of(1000.0)) <= 2);
        let level = |row: usize| (rows[row][index_of(1000.0)] - 1.0) * RANGE_DB / 2.0;
        let fall = level(16) - level(32);
        assert!(
            (fall - 15.0).abs() < 0.5,
            "{fall} dB in a quarter of a second"
        );
        assert!(rows[0][index_of(100.0)] < 0.0);
    }

    #[test]
    fn a_click_is_louder_with_every_octave_and_gone_at_once() {
        let mut click = vec![0.0; 48_000];
        click[0] = 1.0;
        let response = ImpulseResponse::new("t", vec![click], RATE).unwrap();
        let rows = response.rows();
        let rows: Vec<_> = rows.iter().rev().collect();
        let db = |hz| (rows[0][index_of(hz)] - 1.0) * RANGE_DB / 2.0;
        // Equal power per hertz makes a band one octave up twice as strong.
        assert!((db(8000.0) - db(1000.0) - 9.0).abs() < 0.7);
        assert!(rows[1].iter().all(|y| *y == -1.0));
    }

    #[test]
    fn unusable_responses_are_refused_and_odd_ones_survive() {
        let new = ImpulseResponse::new;
        assert!(new("t", vec![], RATE).is_err());
        assert!(new("t", vec![vec![]], RATE).is_err());
        assert!(new("t", vec![vec![0.0; 2], vec![0.0; 3]], RATE).is_err());
        assert!(new("t", vec![vec![0.0; 2]], f32::NAN).is_err());
        for channel in [vec![0.0; 1], vec![f32::NAN; 9], vec![0.0; 20_000]] {
            let response = new("t", vec![channel], 44_100.0).unwrap();
            let thumbnail = response.thumbnail();
            let all = response.rows().iter().chain([&thumbnail]);
            assert!(all.flatten().all(|y| (-1.0..=1.0).contains(y)));
        }
    }

    #[test]
    fn aiff_and_wav_hold_the_same_response() {
        let wave = [0.5_f32, -0.25, 0.125, -1.0];
        let int = wave.map(|x| (x * 8_388_608.0) as i32);
        let chunk = |id: &[u8], body: &[u8], big: bool| {
            let size = body.len() as u32;
            let size = if big {
                size.to_be_bytes()
            } else {
                size.to_le_bytes()
            };
            [id, &size, body].concat()
        };
        // Stereo, two frames, 24 bits, 44100 Hz.
        let comm = [
            0, 2, 0, 0, 0, 2, 0, 24, 0x40, 0x0e, 0xac, 0x44, 0, 0, 0, 0, 0, 0,
        ];
        let big: Vec<u8> = int
            .iter()
            .flat_map(|x| x.to_be_bytes()[1..].to_vec())
            .collect();
        let little: Vec<u8> = int
            .iter()
            .flat_map(|x| x.to_le_bytes()[..3].to_vec())
            .collect();
        let aiff = [
            &b"FORM\0\0\0\0AIFF"[..],
            &chunk(b"COMM", &comm, true),
            &chunk(b"SSND", &[&[0; 8][..], &big].concat(), true),
        ]
        .concat();
        let mut format = vec![1, 0, 2, 0];
        format.extend(44_100_u32.to_le_bytes());
        format.extend([0, 0, 0, 0, 6, 0, 24, 0]);
        let wav = [
            &b"RIFF\0\0\0\0WAVE"[..],
            &chunk(b"fmt ", &format, false),
            &chunk(b"data", &little, false),
        ]
        .concat();
        for file in [&aiff, &wav] {
            let response = ImpulseResponse::decode("t", file).unwrap();
            assert_eq!(response.sample_rate(), 44_100.0);
            assert_eq!(response.channel(0), [0.5, 0.125]);
            assert_eq!(response.channel(1), [-0.25, -1.0]);
            for cut in 0..file.len() {
                let _ = ImpulseResponse::decode("t", &file[..cut]);
                let mut bad = file.clone();
                bad[cut] ^= 0xff;
                let _ = ImpulseResponse::decode("t", &bad);
            }
        }
    }
}
