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

/// Precomputed linear-interpolation endpoints into the cumulative power prefix table `below`.
#[derive(Clone, Copy)]
struct BandEdge {
    lo_idx: usize,
    lo_frac: f64,
    hi_idx: usize,
    hi_frac: f64,
}

/// A sixth of an octave (`2^(1/12)`), about what the ear groups together.
const HALF_BAND: f32 = 1.0594631;

/// Threshold well below the `-RANGE_DB` (`-72 dB`, `10^-7.2 ≈ 6.31e-8`) display floor.
/// Any normalized power ratio `<= 1e-8` produces `db <= -80 dB`, which always clamps to `-1.0`
/// (`1.0 + 2.0 * (-80.0) / 72.0 = -1.222 < -1.0`), skipping `log10` without changing a bit.
const FLOOR_RATIO_SKIP: f32 = 1e-8;

/// The spectrum at evenly spaced moments, the last one first, in decibels below the loudest, scaled to -1 to 1.
fn decay(response: &Inner) -> Vec<Cycle> {
    let length = response.channels[0].len();
    let size = ((response.rate * 0.085) as usize).next_power_of_two();
    let half_n = size / 2;
    let bin = response.rate / size as f32;
    let bits = size.trailing_zeros();

    // Precompute the half-cosine² window, bit-reversal permutation, flat SoA FFT twiddles,
    // and 129 log-frequency band edges once across all 65 decay slices.
    let window: Vec<f32> = (0..size)
        .map(|i| (PI * 0.5 * i as f32 / size as f32).cos().powi(2))
        .collect();
    let bitrev: Vec<u32> = (0..size)
        .map(|i| (i.reverse_bits() >> (usize::BITS - bits)) as u32)
        .collect();

    // Precompute flat SoA FFT twiddles once. Because `size` is a power of two,
    // `(-TAU * k / (2 * half))` for smaller stages equals `(-TAU * (k * stride) / size)`
    // bit-for-bit (`stride` is a power of two, shifting only the binary exponent).
    let mut tw_re = vec![0.0_f32; size - 1];
    let mut tw_im = vec![0.0_f32; size - 1];
    {
        let last_off = half_n - 1;
        let denom = size as f32;
        for k in 0..half_n {
            let (sin, cos) = (-TAU * k as f32 / denom).sin_cos();
            tw_re[last_off + k] = cos;
            tw_im[last_off + k] = sin;
        }
        let mut half = half_n / 2;
        while half >= 1 {
            let dst_off = half - 1;
            let src_off = 2 * half - 1;
            for k in 0..half {
                tw_re[dst_off + k] = tw_re[src_off + 2 * k];
                tw_im[dst_off + k] = tw_im[src_off + 2 * k];
            }
            half /= 2;
        }
    }

    let span_octaves = (HIGHEST_HZ / LOWEST_HZ).log2();
    let band_edge = |hz: f32| -> (usize, f64) {
        // Bin k covers half a bin to each side of its frequency.
        let at = (hz / bin + 0.5).clamp(0.0, half_n as f32);
        let idx = (at as usize).min(half_n - 1);
        (idx, f64::from(at - idx as f32))
    };
    let bands: Vec<BandEdge> = (0..POINTS)
        .map(|i| {
            let octaves = span_octaves * i as f32 / (POINTS - 1) as f32;
            let hz = LOWEST_HZ * octaves.exp2();
            let (hi_idx, hi_frac) = band_edge(hz * HALF_BAND);
            let (lo_idx, lo_frac) = band_edge(hz / HALF_BAND);
            BandEdge {
                lo_idx,
                lo_frac,
                hi_idx,
                hi_frac,
            }
        })
        .collect();

    let mut rows = Vec::with_capacity(ROWS);
    let mut re = vec![0.0_f32; size];
    let mut im = vec![0.0_f32; size];
    // Power up to each bin. A band is then one difference, however narrow it is.
    let mut below = vec![0.0_f64; half_n + 1];

    let ch0 = &response.channels[0];
    let ch1 = response.channels.get(1);
    #[cfg(target_arch = "x86_64")]
    let use_avx2 = std::is_x86_feature_detected!("avx2");

    for row in (0..ROWS).rev() {
        let from = (row as f32 / (ROWS - 1) as f32 * length as f32) as usize;
        let start = from.min(length);
        let avail = (length - start).min(size);
        if avail == 0 {
            rows.push([0.0; POINTS]);
            continue;
        }

        // Fuse window multiplication and bit-reversal scatter directly into split SoA buffers,
        // reading `window` and `bitrev` once per stereo frame.
        if let Some(right) = ch1 {
            if avail < size {
                re.fill(0.0);
                im.fill(0.0);
            }
            scatter_windowed_stereo(
                &ch0[start..start + avail],
                &right[start..start + avail],
                &window[..avail],
                &bitrev[..avail],
                &mut re,
                &mut im,
            );
        } else {
            if avail < size {
                re.fill(0.0);
            }
            im.fill(0.0);
            scatter_windowed(
                &ch0[start..start + avail],
                &window[..avail],
                &bitrev[..avail],
                &mut re,
            );
        }

        // Two real signals fit in one complex transform. The two mirrored bins hold the power
        // of both.
        #[cfg(target_arch = "x86_64")]
        if use_avx2 {
            // SAFETY: AVX2 support was verified above via `is_x86_feature_detected!("avx2")`.
            unsafe {
                fft_soa_avx2(&mut re, &mut im, &tw_re, &tw_im);
            }
        } else {
            fft_soa_portable(&mut re, &mut im, &tw_re, &tw_im);
        }
        #[cfg(not(target_arch = "x86_64"))]
        fft_soa_portable(&mut re, &mut im, &tw_re, &tw_im);

        mirrored_power_prefix(&re, &im, &mut below);

        rows.push(std::array::from_fn(|i| {
            let b = bands[i];
            let hi = below[b.hi_idx] + (below[b.hi_idx + 1] - below[b.hi_idx]) * b.hi_frac;
            let lo = below[b.lo_idx] + (below[b.lo_idx + 1] - below[b.lo_idx]) * b.lo_frac;
            (hi - lo).max(0.0) as f32
        }));
    }

    let top = rows.iter().flatten().copied().fold(1e-20, f32::max);
    for y in rows.iter_mut().flat_map(|row: &mut Cycle| row.iter_mut()) {
        let ratio = *y / top;
        if ratio <= FLOOR_RATIO_SKIP {
            *y = -1.0;
        } else {
            let db = 10.0 * ratio.max(1e-20).log10();
            *y = (1.0 + 2.0 * db / RANGE_DB).max(-1.0);
        }
    }
    rows
}

/// Fused window multiplication and bit-reversal scatter into a power-of-two destination slice.
#[inline(always)]
fn scatter_windowed(src: &[f32], window: &[f32], bitrev: &[u32], dst: &mut [f32]) {
    let mask = dst.len() - 1;
    debug_assert!(dst.len().is_power_of_two());
    for ((&x, &w), &idx) in src.iter().zip(window).zip(bitrev) {
        dst[(idx as usize) & mask] = x * w;
    }
}

/// Fused stereo window multiplication and bit-reversal scatter, reading `window` and `bitrev` once.
#[inline(always)]
fn scatter_windowed_stereo(
    left: &[f32],
    right: &[f32],
    window: &[f32],
    bitrev: &[u32],
    re: &mut [f32],
    im: &mut [f32],
) {
    let mask = re.len() - 1;
    debug_assert_eq!(re.len(), im.len());
    debug_assert!(re.len().is_power_of_two());
    for (((&l, &r), &w), &idx) in left.iter().zip(right).zip(window).zip(bitrev) {
        let j = (idx as usize) & mask;
        re[j] = l * w;
        im[j] = r * w;
    }
}

/// Portable in-place radix-2 DIT FFT over pre-bit-reversed split SoA `(re, im)` slices,
/// using flat precomputed twiddle tables (`stage half` at `half - 1 .. 2*half - 1`).
fn fft_soa_portable(re: &mut [f32], im: &mut [f32], tw_re: &[f32], tw_im: &[f32]) {
    let n = re.len();
    debug_assert_eq!(n, im.len());
    debug_assert!(n.is_power_of_two() && n >= 8);

    fft_stages_124(re, im, tw_re, tw_im);

    let mut half = 8usize;
    while half < n {
        let off = half - 1;
        let tr = &tw_re[off..off + half];
        let ti = &tw_im[off..off + half];
        fft_stage_wide_portable(re, im, tr, ti, half);
        half *= 2;
    }
}

/// Fused L1-register radix-2 DIT pass for stages `half = 1, 2, 4` on each 8-point block.
#[inline(always)]
fn fft_stages_124(re: &mut [f32], im: &mut [f32], tw_re: &[f32], tw_im: &[f32]) {
    let (w10r, w10i) = (tw_re[0], tw_im[0]);
    let (w20r, w20i) = (tw_re[1], tw_im[1]);
    let (w21r, w21i) = (tw_re[2], tw_im[2]);
    let (w40r, w40i) = (tw_re[3], tw_im[3]);
    let (w41r, w41i) = (tw_re[4], tw_im[4]);
    let (w42r, w42i) = (tw_re[5], tw_im[5]);
    let (w43r, w43i) = (tw_re[6], tw_im[6]);

    let (re_chunks, _) = re.as_chunks_mut::<8>();
    let (im_chunks, _) = im.as_chunks_mut::<8>();
    for (rb, ib) in re_chunks.iter_mut().zip(im_chunks.iter_mut()) {
        // Stage half = 1
        let t01r = rb[1] * w10r - ib[1] * w10i;
        let t01i = rb[1] * w10i + ib[1] * w10r;
        let (s1_0r, s1_0i) = (rb[0] + t01r, ib[0] + t01i);
        let (s1_1r, s1_1i) = (rb[0] - t01r, ib[0] - t01i);

        let t23r = rb[3] * w10r - ib[3] * w10i;
        let t23i = rb[3] * w10i + ib[3] * w10r;
        let (s1_2r, s1_2i) = (rb[2] + t23r, ib[2] + t23i);
        let (s1_3r, s1_3i) = (rb[2] - t23r, ib[2] - t23i);

        let t45r = rb[5] * w10r - ib[5] * w10i;
        let t45i = rb[5] * w10i + ib[5] * w10r;
        let (s1_4r, s1_4i) = (rb[4] + t45r, ib[4] + t45i);
        let (s1_5r, s1_5i) = (rb[4] - t45r, ib[4] - t45i);

        let t67r = rb[7] * w10r - ib[7] * w10i;
        let t67i = rb[7] * w10i + ib[7] * w10r;
        let (s1_6r, s1_6i) = (rb[6] + t67r, ib[6] + t67i);
        let (s1_7r, s1_7i) = (rb[6] - t67r, ib[6] - t67i);

        // Stage half = 2
        let u0r = s1_2r * w20r - s1_2i * w20i;
        let u0i = s1_2r * w20i + s1_2i * w20r;
        let (s2_0r, s2_0i) = (s1_0r + u0r, s1_0i + u0i);
        let (s2_2r, s2_2i) = (s1_0r - u0r, s1_0i - u0i);

        let u1r = s1_3r * w21r - s1_3i * w21i;
        let u1i = s1_3r * w21i + s1_3i * w21r;
        let (s2_1r, s2_1i) = (s1_1r + u1r, s1_1i + u1i);
        let (s2_3r, s2_3i) = (s1_1r - u1r, s1_1i - u1i);

        let u2r = s1_6r * w20r - s1_6i * w20i;
        let u2i = s1_6r * w20i + s1_6i * w20r;
        let (s2_4r, s2_4i) = (s1_4r + u2r, s1_4i + u2i);
        let (s2_6r, s2_6i) = (s1_4r - u2r, s1_4i - u2i);

        let u3r = s1_7r * w21r - s1_7i * w21i;
        let u3i = s1_7r * w21i + s1_7i * w21r;
        let (s2_5r, s2_5i) = (s1_5r + u3r, s1_5i + u3i);
        let (s2_7r, s2_7i) = (s1_5r - u3r, s1_5i - u3i);

        // Stage half = 4
        let v0r = s2_4r * w40r - s2_4i * w40i;
        let v0i = s2_4r * w40i + s2_4i * w40r;
        rb[0] = s2_0r + v0r;
        ib[0] = s2_0i + v0i;
        rb[4] = s2_0r - v0r;
        ib[4] = s2_0i - v0i;

        let v1r = s2_5r * w41r - s2_5i * w41i;
        let v1i = s2_5r * w41i + s2_5i * w41r;
        rb[1] = s2_1r + v1r;
        ib[1] = s2_1i + v1i;
        rb[5] = s2_1r - v1r;
        ib[5] = s2_1i - v1i;

        let v2r = s2_6r * w42r - s2_6i * w42i;
        let v2i = s2_6r * w42i + s2_6i * w42r;
        rb[2] = s2_2r + v2r;
        ib[2] = s2_2i + v2i;
        rb[6] = s2_2r - v2r;
        ib[6] = s2_2i - v2i;

        let v3r = s2_7r * w43r - s2_7i * w43i;
        let v3i = s2_7r * w43i + s2_7i * w43r;
        rb[3] = s2_3r + v3r;
        ib[3] = s2_3i + v3i;
        rb[7] = s2_3r - v3r;
        ib[7] = s2_3i - v3i;
    }
}

/// Portable unit-stride SoA radix-2 DIT butterfly stage for `half >= 8`.
fn fft_stage_wide_portable(
    re: &mut [f32],
    im: &mut [f32],
    tw_re: &[f32],
    tw_im: &[f32],
    half: usize,
) {
    let step = 2 * half;
    let (tw_r_chunks, _) = tw_re.as_chunks::<8>();
    let (tw_i_chunks, _) = tw_im.as_chunks::<8>();
    for (blk_re, blk_im) in re.chunks_exact_mut(step).zip(im.chunks_exact_mut(step)) {
        let (lo_re, hi_re) = blk_re.split_at_mut(half);
        let (lo_im, hi_im) = blk_im.split_at_mut(half);
        let (lr_chunks, _) = lo_re.as_chunks_mut::<8>();
        let (li_chunks, _) = lo_im.as_chunks_mut::<8>();
        let (hr_chunks, _) = hi_re.as_chunks_mut::<8>();
        let (hi_chunks, _) = hi_im.as_chunks_mut::<8>();
        for (((((lr, li), hr), hi), wr), wi) in lr_chunks
            .iter_mut()
            .zip(li_chunks.iter_mut())
            .zip(hr_chunks.iter_mut())
            .zip(hi_chunks.iter_mut())
            .zip(tw_r_chunks.iter())
            .zip(tw_i_chunks.iter())
        {
            for k in 0..8 {
                let tr = hr[k] * wr[k] - hi[k] * wi[k];
                let ti = hr[k] * wi[k] + hi[k] * wr[k];
                let ar = lr[k];
                let ai = li[k];
                hr[k] = ar - tr;
                hi[k] = ai - ti;
                lr[k] = ar + tr;
                li[k] = ai + ti;
            }
        }
    }
}

/// AVX2 non-FMA (0 ULP exact) in-place radix-2 DIT FFT over pre-bit-reversed split SoA buffers.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn fft_soa_avx2(re: &mut [f32], im: &mut [f32], tw_re: &[f32], tw_im: &[f32]) {
    use std::arch::x86_64::*;

    let n = re.len();
    debug_assert_eq!(n, im.len());
    debug_assert!(n.is_power_of_two() && n >= 8);

    fft_stages_124(re, im, tw_re, tw_im);

    let mut half = 8usize;
    while half < n {
        let off = half - 1;
        let step = 2 * half;
        let tw_r = &tw_re[off..off + half];
        let tw_i = &tw_im[off..off + half];
        let mut blk = 0usize;
        while blk < n {
            let mut k = 0usize;
            while k < half {
                let lo = blk + k;
                let hi = lo + half;
                // SAFETY: `blk + 2 * half <= n`, `k + 8 <= half`, and `tw_r`/`tw_i` have length `half`.
                unsafe {
                    let ar = _mm256_loadu_ps(re.as_ptr().add(lo));
                    let ai = _mm256_loadu_ps(im.as_ptr().add(lo));
                    let br = _mm256_loadu_ps(re.as_ptr().add(hi));
                    let bi = _mm256_loadu_ps(im.as_ptr().add(hi));
                    let wr = _mm256_loadu_ps(tw_r.as_ptr().add(k));
                    let wi = _mm256_loadu_ps(tw_i.as_ptr().add(k));

                    // Non-FMA complex multiply matching exact IEEE-754 binary32 order.
                    let tr = _mm256_sub_ps(_mm256_mul_ps(br, wr), _mm256_mul_ps(bi, wi));
                    let ti = _mm256_add_ps(_mm256_mul_ps(br, wi), _mm256_mul_ps(bi, wr));

                    _mm256_storeu_ps(re.as_mut_ptr().add(lo), _mm256_add_ps(ar, tr));
                    _mm256_storeu_ps(im.as_mut_ptr().add(lo), _mm256_add_ps(ai, ti));
                    _mm256_storeu_ps(re.as_mut_ptr().add(hi), _mm256_sub_ps(ar, tr));
                    _mm256_storeu_ps(im.as_mut_ptr().add(hi), _mm256_sub_ps(ai, ti));
                }
                k += 8;
            }
            blk += step;
        }
        half *= 2;
    }
}

/// Cumulative dual-real mirrored power prefix sum (`below[k + 1] = below[k] + power(k)`),
/// peeling `k = 0` (`m = 0`) so `1..half` indexes `m = n - k` with zero modulo division.
fn mirrored_power_prefix(re: &[f32], im: &[f32], below: &mut [f64]) {
    let n = re.len();
    let half = n / 2;
    let mut acc = 0.0_f64;
    below[0] = acc;

    let r0 = re[0];
    let i0 = im[0];
    acc += f64::from(r0 * r0 + i0 * i0 + r0 * r0 + i0 * i0);
    below[1] = acc;

    for ((((dst, &a0), &a1), &b0), &b1) in below[2..=half]
        .iter_mut()
        .zip(&re[1..half])
        .zip(&im[1..half])
        .zip(re[half + 1..].iter().rev())
        .zip(im[half + 1..].iter().rev())
    {
        acc += f64::from(a0 * a0 + a1 * a1 + b0 * b0 + b1 * b1);
        *dst = acc;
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

    fn fft_reference(x: &mut [[f32; 2]]) {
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

    fn decay_reference(channels: &[Vec<f32>], rate: f32) -> Vec<Cycle> {
        let length = channels[0].len();
        let size = ((rate * 0.085) as usize).next_power_of_two();
        let bin = rate / size as f32;
        let mut rows = Vec::with_capacity(ROWS);
        let mut wave = vec![[0.0_f32; 2]; size];
        let mut below = vec![0.0_f64; size / 2 + 1];
        for row in (0..ROWS).rev() {
            wave.fill([0.0; 2]);
            let from = (row as f32 / (ROWS - 1) as f32 * length as f32) as usize;
            for (side, channel) in channels.iter().take(2).enumerate() {
                for (i, x) in channel[from.min(length)..].iter().take(size).enumerate() {
                    let window = (PI * 0.5 * i as f32 / size as f32).cos().powi(2);
                    wave[i][side] = x * window;
                }
            }
            fft_reference(&mut wave);
            let power = |k: usize| {
                let [a, b] = [wave[k], wave[(size - k) % size]];
                f64::from(a[0] * a[0] + a[1] * a[1] + b[0] * b[0] + b[1] * b[1])
            };
            for k in 0..size / 2 {
                below[k + 1] = below[k] + power(k);
            }
            let up_to = |hz: f32| {
                let at = (hz / bin + 0.5).clamp(0.0, (size / 2) as f32);
                let i = (at as usize).min(size / 2 - 1);
                below[i] + (below[i + 1] - below[i]) * f64::from(at - i as f32)
            };
            rows.push(std::array::from_fn(|i| {
                const REF_HALF_BAND: f32 = 1.0594631;
                let octaves = (HIGHEST_HZ / LOWEST_HZ).log2() * i as f32 / (POINTS - 1) as f32;
                let hz = LOWEST_HZ * octaves.exp2();
                (up_to(hz * REF_HALF_BAND) - up_to(hz / REF_HALF_BAND)).max(0.0) as f32
            }));
        }
        let top = rows.iter().flatten().copied().fold(1e-20, f32::max);
        for y in rows.iter_mut().flat_map(|row: &mut Cycle| row.iter_mut()) {
            let db = 10.0 * (*y / top).max(1e-20).log10();
            *y = (1.0 + 2.0 * db / RANGE_DB).max(-1.0);
        }
        rows
    }

    #[test]
    fn optimized_decay_is_bit_exact_with_reference_across_modes_and_edges() {
        let len = 512usize;
        let ch_l: Vec<f32> = (0..len)
            .map(|i| {
                let t = i as f32 / 1_000.0;
                ((TAU * 110.0 * t).sin() + 0.5 * (TAU * 330.0 * t).cos()) * (-3.0 * t).exp()
            })
            .collect();
        let ch_r: Vec<f32> = (0..len)
            .map(|i| {
                let t = i as f32 / 1_000.0;
                (0.7 * (TAU * 220.0 * t).sin() - 0.3 * (TAU * 410.0 * t).sin()) * (-2.0 * t).exp()
            })
            .collect();
        // Near-floor signal straddling -72 dB (`10^-7.2 ≈ 6.31e-8`) to guard `FLOOR_RATIO_SKIP`.
        let mut floor_probe = vec![0.0_f32; 512];
        floor_probe[0] = 1.0;
        for (i, x) in floor_probe.iter_mut().enumerate().skip(160) {
            *x = 4e-4 * (TAU * 250.0 * i as f32 / 1_000.0).sin();
        }
        let cases: &[(&str, Vec<Vec<f32>>, f32)] = &[
            ("stereo_1k", vec![ch_l.clone(), ch_r.clone()], 1_000.0),
            ("mono_1k", vec![ch_l.clone()], 1_000.0),
            (
                "short_stereo",
                vec![
                    vec![1.0, -0.5, 0.25, -0.125, 0.0625, 0.0, -0.5, 0.25, 0.1],
                    vec![-0.8, 0.4, -0.2, 0.1, -0.05, 0.025, 0.0, 0.5, -0.25],
                ],
                1_000.0,
            ),
            ("one_sample", vec![vec![0.75]], 1_000.0),
            ("silence", vec![vec![0.0; 256], vec![0.0; 256]], 1_000.0),
            ("floor_probe", vec![floor_probe], 1_000.0),
        ];
        for (label, channels, rate) in cases {
            let expected = decay_reference(channels, *rate);
            let ir = ImpulseResponse::new(*label, channels.clone(), *rate).unwrap();
            let got = ir.rows();
            assert_eq!(got.len(), expected.len(), "{label} row count");
            for (r, (g_row, e_row)) in got.iter().zip(expected.iter()).enumerate() {
                for (c, (&g, &e)) in g_row.iter().zip(e_row.iter()).enumerate() {
                    assert_eq!(
                        g.to_bits(),
                        e.to_bits(),
                        "{label} mismatch at row {r} col {c}: got={g:?} expected={e:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn fft_portable_and_avx2_match_reference_bit_for_bit() {
        for size in [16usize, 128, 4096] {
            let half_n = size / 2;
            let bits = size.trailing_zeros();
            let mut aos = vec![[0.0_f32; 2]; size];
            let mut re_base = vec![0.0_f32; size];
            let mut im_base = vec![0.0_f32; size];
            for (i, slot) in aos.iter_mut().enumerate() {
                let re = ((i as f32 * 0.37).sin() * 1.3) - ((i as f32 * 0.11).cos() * 0.4);
                let im = ((i as f32 * 0.23).cos() * 0.9) + ((i as f32 * 0.07).sin() * 0.6);
                *slot = [re, im];
                let j = i.reverse_bits() >> (usize::BITS - bits);
                re_base[j] = re;
                im_base[j] = im;
            }
            fft_reference(&mut aos);

            let mut tw_re = vec![0.0_f32; size - 1];
            let mut tw_im = vec![0.0_f32; size - 1];
            for k in 0..half_n {
                let (sin, cos) = (-TAU * k as f32 / size as f32).sin_cos();
                tw_re[half_n - 1 + k] = cos;
                tw_im[half_n - 1 + k] = sin;
            }
            let mut h = half_n / 2;
            while h >= 1 {
                for k in 0..h {
                    tw_re[h - 1 + k] = tw_re[2 * h - 1 + 2 * k];
                    tw_im[h - 1 + k] = tw_im[2 * h - 1 + 2 * k];
                }
                h /= 2;
            }

            let mut re_p = re_base.clone();
            let mut im_p = im_base.clone();
            fft_soa_portable(&mut re_p, &mut im_p, &tw_re, &tw_im);
            for k in 0..size {
                assert_eq!(
                    re_p[k].to_bits(),
                    aos[k][0].to_bits(),
                    "portable re[{k}] n={size}"
                );
                assert_eq!(
                    im_p[k].to_bits(),
                    aos[k][1].to_bits(),
                    "portable im[{k}] n={size}"
                );
            }

            #[cfg(target_arch = "x86_64")]
            if std::is_x86_feature_detected!("avx2") {
                let mut re_a = re_base.clone();
                let mut im_a = im_base.clone();
                unsafe {
                    fft_soa_avx2(&mut re_a, &mut im_a, &tw_re, &tw_im);
                }
                for k in 0..size {
                    assert_eq!(
                        re_a[k].to_bits(),
                        aos[k][0].to_bits(),
                        "avx2 re[{k}] n={size}"
                    );
                    assert_eq!(
                        im_a[k].to_bits(),
                        aos[k][1].to_bits(),
                        "avx2 im[{k}] n={size}"
                    );
                }
            }

            let mut below = vec![0.0_f64; half_n + 1];
            mirrored_power_prefix(&re_p, &im_p, &mut below);
            let mut acc = 0.0_f64;
            assert_eq!(below[0].to_bits(), 0.0_f64.to_bits());
            for k in 0..half_n {
                let [a, b] = [aos[k], aos[(size - k) % size]];
                acc += f64::from(a[0] * a[0] + a[1] * a[1] + b[0] * b[0] + b[1] * b[1]);
                assert_eq!(
                    below[k + 1].to_bits(),
                    acc.to_bits(),
                    "below[{}] n={size}",
                    k + 1
                );
            }
        }
    }
}
