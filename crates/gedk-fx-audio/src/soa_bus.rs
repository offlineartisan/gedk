//! 32 KiB L1d-resident rotating ping-pong planar SoA audio bus (Backport B3).
//!
//! Ported from Track 1's verified zero-copy Stage 2 planar bus:
//! - Two 64-byte-aligned ping-pong planar buffers (`soa_a` and `soa_b`) totalling
//!   `2 × 16 KiB = 32 KiB` for the default 128-frame × 16-voice `Stage2SoaBus`, fitting
//!   entirely within L1d cache on Zen 4/5 and Apple Silicon.
//! - Zero-copy rotation (`rotate()` + `read_write_split()`) so chained SIMD stages read
//!   one half while writing the other with zero buffer copies and zero heap allocations.
//! - Alias-free hoisted-scale `fanout_mono_to_soa16` and stereo downmix `fold_soa_to_stereo`.
//! - Analytical state-norm range check `biquad_output_within_half` proving when intermediate
//!   range conditioning between cascaded filter stages can be safely elided.

/// Default real-time block length (frames) for [`Stage2SoaBus`].
pub const STAGE2_FRAMES: usize = 128;

/// Default polyphonic SoA voice width for [`Stage2SoaBus`].
pub const STAGE2_VOICES: usize = 16;

/// Element count per planar half for [`Stage2SoaBus`]: `128 * 16 = 2048` `f64` samples (16 KiB).
pub const STAGE2_SOA_LEN: usize = STAGE2_FRAMES * STAGE2_VOICES;

/// 32 KiB L1d-resident 128-frame × 16-voice ping-pong planar SoA bus.
pub type Stage2SoaBus = RotatingSoaBus<STAGE2_SOA_LEN>;

/// 64-byte-aligned rotating ping-pong planar Structure-of-Arrays (SoA) audio bus.
///
/// Holds two contiguous buffers `soa_a` and `soa_b`. At any instant one half is the active
/// read buffer and the other is the writable destination buffer. Calling [`Self::rotate`]
/// flips the two halves in `O(1)` without copying a single sample.
#[repr(C, align(64))]
#[derive(Debug, Clone)]
pub struct RotatingSoaBus<const LEN: usize> {
    soa_a: [f64; LEN],
    soa_b: [f64; LEN],
    active_is_a: bool,
}

impl<const LEN: usize> RotatingSoaBus<LEN> {
    /// Creates a zero-initialized rotating SoA bus with `soa_a` as the initial active read half.
    #[inline]
    pub const fn new() -> Self {
        Self {
            soa_a: [0.0; LEN],
            soa_b: [0.0; LEN],
            active_is_a: true,
        }
    }

    /// Allocates a zero-initialized bus directly on the heap (useful when `LEN` is large).
    pub fn new_boxed() -> Box<Self> {
        Box::new(Self::new())
    }

    /// Combined byte size of the two planar halves (`2 * LEN * 8` bytes).
    #[inline]
    pub const fn buffer_bytes() -> usize {
        2 * LEN * core::mem::size_of::<f64>()
    }

    /// Returns `true` when `soa_a` is currently the active read half (`soa_b` is the write half).
    #[inline(always)]
    pub const fn active_is_a(&self) -> bool {
        self.active_is_a
    }

    /// Zero-copy rotation: swaps which half is the active read buffer and which is the write buffer.
    #[inline(always)]
    pub fn rotate(&mut self) {
        self.active_is_a = !self.active_is_a;
    }

    /// Returns an immutable reference to the active read buffer.
    #[inline(always)]
    pub fn active_read(&self) -> &[f64; LEN] {
        if self.active_is_a {
            &self.soa_a
        } else {
            &self.soa_b
        }
    }

    /// Returns a mutable reference to the inactive write buffer.
    #[inline(always)]
    pub fn active_write(&mut self) -> &mut [f64; LEN] {
        if self.active_is_a {
            &mut self.soa_b
        } else {
            &mut self.soa_a
        }
    }

    /// Simultaneously borrows the active input half (immutable) and inactive output half (mutable)
    /// with zero copies and zero `unsafe`.
    #[inline(always)]
    pub fn read_write_split(&mut self) -> (&[f64; LEN], &mut [f64; LEN]) {
        if self.active_is_a {
            (&self.soa_a, &mut self.soa_b)
        } else {
            (&self.soa_b, &mut self.soa_a)
        }
    }

    /// Runs `f(read_half, write_half)` and then rotates the bus so the written output becomes the
    /// next stage's active read buffer.
    #[inline(always)]
    pub fn process_and_rotate<R>(&mut self, f: impl FnOnce(&[f64; LEN], &mut [f64; LEN]) -> R) -> R {
        let result = {
            let (src, dst) = self.read_write_split();
            f(src, dst)
        };
        self.rotate();
        result
    }

    /// Writes into the current write half and rotates so it becomes the active read half.
    #[inline(always)]
    pub fn write_and_rotate<R>(&mut self, f: impl FnOnce(&mut [f64; LEN]) -> R) -> R {
        let result = f(self.active_write());
        self.rotate();
        result
    }

    /// Direct immutable access to `soa_a`.
    #[inline(always)]
    pub fn soa_a(&self) -> &[f64; LEN] {
        &self.soa_a
    }

    /// Direct immutable access to `soa_b`.
    #[inline(always)]
    pub fn soa_b(&self) -> &[f64; LEN] {
        &self.soa_b
    }

    /// Direct mutable access to `soa_a`.
    #[inline(always)]
    pub fn soa_a_mut(&mut self) -> &mut [f64; LEN] {
        &mut self.soa_a
    }

    /// Direct mutable access to `soa_b`.
    #[inline(always)]
    pub fn soa_b_mut(&mut self) -> &mut [f64; LEN] {
        &mut self.soa_b
    }

    /// Zeroes both halves and resets `active_is_a = true`.
    #[inline]
    pub fn clear(&mut self) {
        self.soa_a.fill(0.0);
        self.soa_b.fill(0.0);
        self.active_is_a = true;
    }
}

impl<const LEN: usize> Default for RotatingSoaBus<LEN> {
    fn default() -> Self {
        Self::new()
    }
}

/// Clamps a sample into `[-0.5, 0.5]`, sanitizing NaN and infinities to `0.0`.
#[inline(always)]
pub fn clamp_half_f64(x: f64) -> f64 {
    if x.is_finite() {
        x.clamp(-0.5, 0.5)
    } else {
        0.0
    }
}

/// Fans a mono input block into 16 polyphonic SoA lanes (`mono.len() * 16` samples).
///
/// Key optimizations ported from Track 1:
/// 1. Clamps `mono[t]` into `[-0.5, 0.5]` (sanitizing non-finite values to `0.0`) **once per
///    frame** outside the 16-voice inner loop instead of 16 times per frame.
/// 2. Hoists `let sc = *scales;` by value into registers before the loop so LLVM can emit
///    branchless SIMD multiplies with zero runtime pointer-aliasing checks against `out`.
///
/// # Panics
/// Panics if `out.len() < mono.len() * 16`.
#[inline]
pub fn fanout_mono_to_soa16(mono: &[f64], scales: &[f64; 16], out: &mut [f64]) {
    let required = mono.len().checked_mul(16).expect("mono length overflow");
    assert!(
        out.len() >= required,
        "fanout_mono_to_soa16: output len {} < required {}",
        out.len(),
        required
    );

    let sc = *scales;
    let (frames_out, _) = out[..required].as_chunks_mut::<16>();
    for (&sample, frame_out) in mono.iter().zip(frames_out.iter_mut()) {
        let x = clamp_half_f64(sample);
        for (dst, &gain) in frame_out.iter_mut().zip(sc.iter()) {
            *dst = x * gain;
        }
    }
}

/// Folds a planar interleaved-frame SoA buffer (`frames × voices`) into stereo `(out_l, out_r)`.
///
/// Even voices (`0, 2, 4, ...`) are averaged into `out_l`; odd voices (`1, 3, 5, ...`) are
/// averaged into `out_r`. When `voices == 1`, the single mono voice is copied to both channels.
/// Includes an unrolled fast path for `voices == 16` (the [`Stage2SoaBus`] layout).
///
/// # Panics
/// Panics if `voices == 0`, `out_l.len() != out_r.len()`, or `soa.len() < out_l.len() * voices`.
#[inline]
pub fn fold_soa_to_stereo(soa: &[f64], voices: usize, out_l: &mut [f64], out_r: &mut [f64]) {
    assert!(voices > 0, "fold_soa_to_stereo: voices must be > 0");
    assert_eq!(
        out_l.len(),
        out_r.len(),
        "fold_soa_to_stereo: stereo output lengths differ ({} vs {})",
        out_l.len(),
        out_r.len()
    );
    let frames = out_l.len();
    let required = frames.checked_mul(voices).expect("frame * voices overflow");
    assert!(
        soa.len() >= required,
        "fold_soa_to_stereo: soa len {} < required {}",
        soa.len(),
        required
    );

    if voices == 16 {
        let (frames_in, _) = soa[..required].as_chunks::<16>();
        for (frame, (l, r)) in frames_in.iter().zip(out_l.iter_mut().zip(out_r.iter_mut())) {
            let l0 = (frame[0] + frame[2]) + (frame[4] + frame[6]);
            let l1 = (frame[8] + frame[10]) + (frame[12] + frame[14]);
            let r0 = (frame[1] + frame[3]) + (frame[5] + frame[7]);
            let r1 = (frame[9] + frame[11]) + (frame[13] + frame[15]);
            *l = (l0 + l1) * 0.125;
            *r = (r0 + r1) * 0.125;
        }
        return;
    }

    if voices == 1 {
        for (&sample, (l, r)) in soa[..frames]
            .iter()
            .zip(out_l.iter_mut().zip(out_r.iter_mut()))
        {
            *l = sample;
            *r = sample;
        }
        return;
    }

    let left_count = voices.div_ceil(2) as f64;
    let right_count = (voices / 2) as f64;
    let inv_l = 1.0 / left_count;
    let inv_r = 1.0 / right_count;

    for (frame, (l, r)) in soa[..required]
        .chunks_exact(voices)
        .zip(out_l.iter_mut().zip(out_r.iter_mut()))
    {
        let mut sum_l = 0.0;
        let mut sum_r = 0.0;
        let mut v = 0;
        while v + 1 < voices {
            sum_l += frame[v];
            sum_r += frame[v + 1];
            v += 2;
        }
        if v < voices {
            sum_l += frame[v];
        }
        *l = sum_l * inv_l;
        *r = sum_r * inv_r;
    }
}

/// Analytical DF2T biquad output range bound check: returns `true` iff
/// `|y| = |b0 * x + s1| <= 0.5` is guaranteed for all `|x| <= max_abs_x` and `|s1| <= max_abs_s1`.
///
/// Checks both fused (`mul_add`) and unfused (`*` then `+`) IEEE-754 monotonic upper bounds,
/// allowing cascaded DSP stages (such as DF2T biquad -> 1-pole smoother -> cubic waveshaper)
/// to safely elide intermediate clamping/conditioning passes when this returns `true`.
#[inline]
pub fn biquad_output_within_half(b0: f64, max_abs_x: f64, max_abs_s1: f64) -> bool {
    if !b0.is_finite()
        || !max_abs_x.is_finite()
        || !max_abs_s1.is_finite()
        || max_abs_x < 0.0
        || max_abs_s1 < 0.0
    {
        return false;
    }
    let ab0 = b0.abs();
    let fma_bound = ab0.mul_add(max_abs_x, max_abs_s1);
    let mul_add_bound = ab0 * max_abs_x + max_abs_s1;
    fma_bound <= 0.5 && mul_add_bound <= 0.5
}
