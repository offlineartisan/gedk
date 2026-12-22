//! Zero-allocation real-time equal-power crossfade, 12-slot bitmask pending updates, and
//! packed FFI call context backported from Rattle Track 3 (`rf_native_host_core`).
//!
//! Design properties:
//! - **Zero RT allocations & zero RT trig calls**: [`CrossfadeTable`] precomputes all 64
//!   `cos`/`sin` equal-power weights once off the audio thread with exact endpoint pinning
//!   (`g_old[63] = 0.0`, `g_new[63] = 1.0`, `g_old[k]^2 + g_new[k]^2 == 1.0` within `1e-15`).
//! - **Finite-output sanitization**: [`mix_crossfade_planar`] and [`copy_sanitized_planar`]
//!   sanitize `NaN`/`±Inf` samples to `0.0` and combine via fused `f64::mul_add`.
//! - **O(1) bounded parameter drain**: [`PendingSlotUpdates`] stores up to 12 staged `f64`
//!   values paired with a 12-bit dirty mask (`mask & 0x0FFF`) aligned with IFC-26's `K = 12`
//!   [`StableSlotTable`](gedk_fx_spec::StableSlotTable).
//! - **Single-pointer packed FFI context**: [`PackedPluginCallCtx`] packs planar audio pointers
//!   and frame count into one `#[repr(C)]` struct for low-overhead FFI trampolines.

use core::ffi::c_void;

/// Fixed 64-sample equal-power crossfade length (~1.33 ms at 48 kHz).
pub const CROSSFADE_SAMPLES: usize = 64;

/// Fixed slot count for [`PendingSlotUpdates`], matching IFC-26's `K = 12` stable slot table.
pub const PENDING_SLOT_COUNT: usize = 12;

/// 12-bit mask (`0x0FFF`) restricting [`PendingSlotUpdates`] dirty bits to slots `0..12`.
pub const PENDING_SLOT_MASK: u16 = 0x0FFF;

/// Sanitizes non-finite `f64` samples (`NaN`, `+Inf`, `-Inf`) to `0.0`.
#[inline(always)]
pub fn finite_or_zero(x: f64) -> f64 {
    if x.is_finite() { x } else { 0.0 }
}

/// Sanitizes non-finite `f32` samples (`NaN`, `+Inf`, `-Inf`) to `0.0`.
#[inline(always)]
pub fn finite_or_zero_f32(x: f32) -> f32 {
    if x.is_finite() { x } else { 0.0 }
}

#[inline(always)]
fn clamp_gain_unit(x: f64) -> f64 {
    finite_or_zero(x).clamp(0.0, 1.0)
}

/// Precomputed 64-sample equal-power crossfade lookup table:
/// - `g_old[k] = cos(((k + 1) / 64) * pi / 2)`
/// - `g_new[k] = sin(((k + 1) / 64) * pi / 2)`
///
/// Exact endpoint pinning sets `g_old[63] = 0.0` and `g_new[63] = 1.0`.
/// Constant-power identity `g_old[k]^2 + g_new[k]^2 == 1.0` holds within `1e-15` for all `k`,
/// with zero `sin`/`cos` calls on the real-time audio thread.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CrossfadeTable {
    pub g_old: [f64; CROSSFADE_SAMPLES],
    pub g_new: [f64; CROSSFADE_SAMPLES],
}

impl Default for CrossfadeTable {
    fn default() -> Self {
        Self::new()
    }
}

impl CrossfadeTable {
    /// Builds the 64-sample equal-power lookup table once off the real-time thread.
    pub fn new() -> Self {
        let mut g_old = [0.0f64; CROSSFADE_SAMPLES];
        let mut g_new = [1.0f64; CROSSFADE_SAMPLES];
        // (pi / 2) / 64
        let step = core::f64::consts::FRAC_PI_2 / (CROSSFADE_SAMPLES as f64);
        let mut k = 0usize;
        while k < CROSSFADE_SAMPLES {
            let theta = ((k + 1) as f64) * step;
            g_old[k] = clamp_gain_unit(theta.cos());
            g_new[k] = clamp_gain_unit(theta.sin());
            k += 1;
        }
        // Pin exact endpoint at k = 63 so outgoing audio reaches exact 0.0 and incoming reaches 1.0.
        g_old[CROSSFADE_SAMPLES - 1] = 0.0;
        g_new[CROSSFADE_SAMPLES - 1] = 1.0;
        Self { g_old, g_new }
    }

    /// Returns `(g_old, g_new)` at sample index `index`, or `(0.0, 1.0)` when `index >= 64`.
    #[inline(always)]
    pub fn gains(&self, index: usize) -> (f64, f64) {
        if index < CROSSFADE_SAMPLES {
            (self.g_old[index], self.g_new[index])
        } else {
            (0.0, 1.0)
        }
    }
}

/// Pure step transition for the 64-sample equal-power crossfade cursor (`pos <= 64`).
///
/// Returns `(mixed_samples, next_pos, completed)` where:
/// - `mixed_samples = min(frames, 64 - min(pos, 64))`
/// - `next_pos = min(pos, 64) + mixed_samples <= 64`
/// - `completed = (next_pos == 64)`
#[inline(always)]
pub fn advance_fade(pos: usize, frames: usize) -> (usize, usize, bool) {
    let clamped_pos = pos.min(CROSSFADE_SAMPLES);
    let remaining = CROSSFADE_SAMPLES - clamped_pos;
    let mixed = frames.min(remaining);
    let next_pos = clamped_pos + mixed;
    let completed = next_pos == CROSSFADE_SAMPLES;
    (mixed, next_pos, completed)
}

/// Zero-allocation planar stereo equal-power crossfade mixer (`f64`).
///
/// Mixes `min(64 - fade_pos, frames)` samples using `table` via `f64::mul_add` with
/// [`finite_or_zero`] sanitization, then copies any remaining post-fade samples from
/// `(new_l, new_r)` into `(out_l, out_r)`. Returns `(mixed_samples, next_pos, completed)`.
#[allow(clippy::too_many_arguments)]
pub fn mix_crossfade_planar(
    table: &CrossfadeTable,
    fade_pos: usize,
    old_l: &[f64],
    old_r: &[f64],
    new_l: &[f64],
    new_r: &[f64],
    out_l: &mut [f64],
    out_r: &mut [f64],
    frames: usize,
) -> (usize, usize, bool) {
    let n = frames
        .min(old_l.len())
        .min(old_r.len())
        .min(new_l.len())
        .min(new_r.len())
        .min(out_l.len())
        .min(out_r.len());
    let base_pos = fade_pos.min(CROSSFADE_SAMPLES);
    let (mixed, next_pos, completed) = advance_fade(base_pos, n);

    for i in 0..mixed {
        let tidx = base_pos + i;
        let go = table.g_old[tidx];
        let gn = table.g_new[tidx];
        let ol = finite_or_zero(old_l[i]);
        let or = finite_or_zero(old_r[i]);
        let nl = finite_or_zero(new_l[i]);
        let nr = finite_or_zero(new_r[i]);
        out_l[i] = gn.mul_add(nl, go * ol);
        out_r[i] = gn.mul_add(nr, go * or);
    }
    for i in mixed..n {
        out_l[i] = finite_or_zero(new_l[i]);
        out_r[i] = finite_or_zero(new_r[i]);
    }
    (mixed, next_pos, completed)
}

/// Zero-allocation planar stereo equal-power crossfade mixer for `f32` host buffers.
///
/// Performs equal-power gain accumulation in `f64` via `mul_add` with [`finite_or_zero_f32`]
/// sanitization and converts back to `f32`.
#[allow(clippy::too_many_arguments)]
pub fn mix_crossfade_planar_f32(
    table: &CrossfadeTable,
    fade_pos: usize,
    old_l: &[f32],
    old_r: &[f32],
    new_l: &[f32],
    new_r: &[f32],
    out_l: &mut [f32],
    out_r: &mut [f32],
    frames: usize,
) -> (usize, usize, bool) {
    let n = frames
        .min(old_l.len())
        .min(old_r.len())
        .min(new_l.len())
        .min(new_r.len())
        .min(out_l.len())
        .min(out_r.len());
    let base_pos = fade_pos.min(CROSSFADE_SAMPLES);
    let (mixed, next_pos, completed) = advance_fade(base_pos, n);

    for i in 0..mixed {
        let tidx = base_pos + i;
        let go = table.g_old[tidx];
        let gn = table.g_new[tidx];
        let ol = f64::from(finite_or_zero_f32(old_l[i]));
        let or = f64::from(finite_or_zero_f32(old_r[i]));
        let nl = f64::from(finite_or_zero_f32(new_l[i]));
        let nr = f64::from(finite_or_zero_f32(new_r[i]));
        out_l[i] = gn.mul_add(nl, go * ol) as f32;
        out_r[i] = gn.mul_add(nr, go * or) as f32;
    }
    for i in mixed..n {
        out_l[i] = finite_or_zero_f32(new_l[i]);
        out_r[i] = finite_or_zero_f32(new_r[i]);
    }
    (mixed, next_pos, completed)
}

/// Zero-allocation planar stereo pass-through copy (`f64`) with non-finite sanitization.
pub fn copy_sanitized_planar(
    src_l: &[f64],
    src_r: &[f64],
    out_l: &mut [f64],
    out_r: &mut [f64],
    frames: usize,
) {
    let n = frames
        .min(src_l.len())
        .min(src_r.len())
        .min(out_l.len())
        .min(out_r.len());
    for i in 0..n {
        out_l[i] = finite_or_zero(src_l[i]);
        out_r[i] = finite_or_zero(src_r[i]);
    }
}

/// Zero-allocation planar stereo pass-through copy (`f32`) with non-finite sanitization.
pub fn copy_sanitized_planar_f32(
    src_l: &[f32],
    src_r: &[f32],
    out_l: &mut [f32],
    out_r: &mut [f32],
    frames: usize,
) {
    let n = frames
        .min(src_l.len())
        .min(src_r.len())
        .min(out_l.len())
        .min(out_r.len());
    for i in 0..n {
        out_l[i] = finite_or_zero_f32(src_l[i]);
        out_r[i] = finite_or_zero_f32(src_r[i]);
    }
}

/// Bounded monotonic 64-sample crossfade cursor (`fade_pos <= 64`) tracking an optional retiring
/// plug-in generation across arbitrarily sized real-time audio blocks (`< 64` or `>= 64`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CrossfadeState {
    fade_pos: usize,
    fading_gen: Option<u64>,
}

impl Default for CrossfadeState {
    fn default() -> Self {
        Self::idle()
    }
}

impl CrossfadeState {
    /// Creates an idle crossfade state (`fade_pos == 64`, no active retiring generation).
    pub const fn idle() -> Self {
        Self {
            fade_pos: CROSSFADE_SAMPLES,
            fading_gen: None,
        }
    }

    /// Starts a fresh 64-sample equal-power crossfade retiring `retiring_gen`.
    #[inline]
    pub fn begin(&mut self, retiring_gen: u64) {
        self.fade_pos = 0;
        self.fading_gen = Some(retiring_gen);
    }

    /// Current crossfade sample cursor (invariant: `<= CROSSFADE_SAMPLES`).
    #[inline(always)]
    pub const fn fade_pos(&self) -> usize {
        self.fade_pos
    }

    /// Retiring generation currently fading out, if a crossfade is in progress.
    #[inline(always)]
    pub const fn fading_gen(&self) -> Option<u64> {
        self.fading_gen
    }

    /// Returns `true` while `fade_pos < 64`.
    #[inline(always)]
    pub const fn is_fading(&self) -> bool {
        self.fade_pos < CROSSFADE_SAMPLES
    }

    /// Remaining samples until crossfade completion (`0..=64`).
    #[inline(always)]
    pub const fn remaining_samples(&self) -> usize {
        CROSSFADE_SAMPLES - self.fade_pos
    }

    /// Advances the fade cursor by `frames` samples without performing audio mixing.
    ///
    /// Returns `(mixed_samples, next_pos, completed)` and clears `fading_gen` upon completion.
    #[inline]
    pub fn advance_fade(&mut self, frames: usize) -> (usize, usize, bool) {
        let (mixed, next_pos, completed) = advance_fade(self.fade_pos, frames);
        self.fade_pos = next_pos;
        if completed {
            self.fading_gen = None;
        }
        (mixed, next_pos, completed)
    }

    /// Zero-allocation RT planar stereo mixing step (`f64`).
    ///
    /// When a crossfade is active, mixes `(old_l, old_r)` into `(new_l, new_r)` using `table`
    /// and advances `fade_pos`. Returns `Some(retired_gen)` on the exact block where `fade_pos`
    /// reaches 64 so the host can reclaim the retired generation off the audio thread.
    #[allow(clippy::too_many_arguments)]
    pub fn mix_crossfade_planar(
        &mut self,
        table: &CrossfadeTable,
        old_l: &[f64],
        old_r: &[f64],
        new_l: &[f64],
        new_r: &[f64],
        out_l: &mut [f64],
        out_r: &mut [f64],
        frames: usize,
    ) -> Option<u64> {
        if self.is_fading() {
            let (_, next_pos, completed) = mix_crossfade_planar(
                table,
                self.fade_pos,
                old_l,
                old_r,
                new_l,
                new_r,
                out_l,
                out_r,
                frames,
            );
            self.fade_pos = next_pos;
            if completed {
                self.fading_gen.take()
            } else {
                None
            }
        } else {
            copy_sanitized_planar(new_l, new_r, out_l, out_r, frames);
            None
        }
    }

    /// Zero-allocation RT planar stereo mixing step for `f32` host audio buffers.
    #[allow(clippy::too_many_arguments)]
    pub fn mix_crossfade_planar_f32(
        &mut self,
        table: &CrossfadeTable,
        old_l: &[f32],
        old_r: &[f32],
        new_l: &[f32],
        new_r: &[f32],
        out_l: &mut [f32],
        out_r: &mut [f32],
        frames: usize,
    ) -> Option<u64> {
        if self.is_fading() {
            let (_, next_pos, completed) = mix_crossfade_planar_f32(
                table,
                self.fade_pos,
                old_l,
                old_r,
                new_l,
                new_r,
                out_l,
                out_r,
                frames,
            );
            self.fade_pos = next_pos;
            if completed {
                self.fading_gen.take()
            } else {
                None
            }
        } else {
            copy_sanitized_planar_f32(new_l, new_r, out_l, out_r, frames);
            None
        }
    }
}

/// Fixed-size 12-slot zero-allocation bitmask queue (`[f64; 12]` + `mask: u16 & 0x0FFF`) for
/// O(1) real-time parameter update draining paired with IFC-26's `K = 12`
/// [`StableSlotTable`](gedk_fx_spec::StableSlotTable).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PendingSlotUpdates {
    values: [f64; PENDING_SLOT_COUNT],
    mask: u16,
}

impl Default for PendingSlotUpdates {
    fn default() -> Self {
        Self::new()
    }
}

impl PendingSlotUpdates {
    /// Creates an empty 12-slot pending update queue.
    pub const fn new() -> Self {
        Self {
            values: [0.0; PENDING_SLOT_COUNT],
            mask: 0,
        }
    }

    /// Fixed slot capacity (`12`).
    #[inline(always)]
    pub const fn capacity() -> usize {
        PENDING_SLOT_COUNT
    }

    /// Current 12-bit pending slot mask (`mask & 0x0FFF`).
    #[inline(always)]
    pub const fn mask(&self) -> u16 {
        self.mask & PENDING_SLOT_MASK
    }

    /// Returns `true` when no slot has a pending update.
    #[inline(always)]
    pub const fn is_empty(&self) -> bool {
        self.mask() == 0
    }

    /// Number of dirty slots currently queued (`0..=12`).
    #[inline(always)]
    pub const fn pending_count(&self) -> usize {
        self.mask().count_ones() as usize
    }

    /// Queues a pending `f64` value for `slot` (`0..12`), coalescing repeated writes in O(1).
    ///
    /// Returns `true` if `slot < 12`, or `false` (no-op) if out of range.
    #[inline(always)]
    pub fn queue(&mut self, slot: usize, value: f64) -> bool {
        if slot < PENDING_SLOT_COUNT {
            self.values[slot] = value;
            self.mask = (self.mask | (1u16 << slot)) & PENDING_SLOT_MASK;
            true
        } else {
            false
        }
    }

    /// Reads the last staged value for `slot` (`0..12`), or `None` if `slot >= 12`.
    #[inline(always)]
    pub fn value(&self, slot: usize) -> Option<f64> {
        self.values.get(slot).copied()
    }

    /// Returns `true` if `slot` (`0..12`) currently has its dirty bit set.
    #[inline(always)]
    pub const fn is_slot_pending(&self, slot: usize) -> bool {
        slot < PENDING_SLOT_COUNT && (self.mask() & (1u16 << slot)) != 0
    }

    /// Atomically reads and clears the 12-bit dirty mask.
    #[inline(always)]
    pub fn take_mask(&mut self) -> u16 {
        let m = self.mask & PENDING_SLOT_MASK;
        self.mask = 0;
        m
    }

    /// Clears all pending dirty bits without deallocating.
    #[inline(always)]
    pub fn clear(&mut self) {
        self.mask = 0;
    }

    /// Drains all dirty slots in ascending slot order (`0..12`) using bit-scanning (`TZCNT`/`BSF`),
    /// invoking `apply(slot, value)` once per dirty slot with zero heap allocations.
    ///
    /// Returns the number of drained slot updates (`<= 12`).
    #[inline]
    pub fn drain<F>(&mut self, mut apply: F) -> usize
    where
        F: FnMut(usize, f64),
    {
        let mut bits = self.take_mask();
        let mut drained = 0usize;
        while bits != 0 {
            let slot = bits.trailing_zeros() as usize;
            apply(slot, self.values[slot]);
            bits &= bits - 1;
            drained += 1;
        }
        drained
    }
}

/// Single-pointer `#[repr(C)]` packed planar stereo audio call context for low-overhead FFI /
/// plug-in processing trampolines (passes 1 pointer register instead of 6 arguments).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct PackedPluginCallCtx {
    pub handle: *mut c_void,
    pub in_l: *const f64,
    pub in_r: *const f64,
    pub out_l: *mut f64,
    pub out_r: *mut f64,
    pub frames: usize,
}

impl PackedPluginCallCtx {
    /// Builds a packed planar call context from Rust audio slices, clamping `frames` to the
    /// shortest slice so all four audio pointers are valid for `frames` contiguous `f64` samples.
    #[inline]
    pub fn from_planar_slices(
        handle: *mut c_void,
        in_l: &[f64],
        in_r: &[f64],
        out_l: &mut [f64],
        out_r: &mut [f64],
        frames: usize,
    ) -> Self {
        let clamped_frames = frames
            .min(in_l.len())
            .min(in_r.len())
            .min(out_l.len())
            .min(out_r.len());
        Self {
            handle,
            in_l: in_l.as_ptr(),
            in_r: in_r.as_ptr(),
            out_l: out_l.as_mut_ptr(),
            out_r: out_r.as_mut_ptr(),
            frames: clamped_frames,
        }
    }

    /// Returns `true` when all audio buffer pointers are non-null (or `frames == 0`).
    #[inline(always)]
    pub fn is_valid(&self) -> bool {
        self.frames == 0
            || (!self.in_l.is_null()
                && !self.in_r.is_null()
                && !self.out_l.is_null()
                && !self.out_r.is_null())
    }
}

const _: () = {
    assert!(core::mem::size_of::<PackedPluginCallCtx>() == 6 * core::mem::size_of::<usize>());
    assert!(core::mem::align_of::<PackedPluginCallCtx>() == core::mem::align_of::<usize>());
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crossfade_table_conserves_energy_and_pins_endpoints() {
        let table = CrossfadeTable::new();
        assert_eq!(table.g_old[CROSSFADE_SAMPLES - 1], 0.0);
        assert_eq!(table.g_new[CROSSFADE_SAMPLES - 1], 1.0);
        for k in 0..CROSSFADE_SAMPLES {
            let go = table.g_old[k];
            let gn = table.g_new[k];
            assert!((0.0..=1.0).contains(&go), "g_old[{k}] out of unit range: {go}");
            assert!((0.0..=1.0).contains(&gn), "g_new[{k}] out of unit range: {gn}");
            let power = go * go + gn * gn;
            assert!(
                (power - 1.0).abs() < 1e-15,
                "constant-power violated at k={k}: {power}"
            );
            if k > 0 {
                assert!(table.g_old[k] <= table.g_old[k - 1]);
                assert!(table.g_new[k] >= table.g_new[k - 1]);
            }
        }
        assert_eq!(table.gains(CROSSFADE_SAMPLES), (0.0, 1.0));
    }

    #[test]
    fn crossfade_state_completes_exactly_across_split_blocks_and_sanitizes() {
        let table = CrossfadeTable::new();
        let mut state = CrossfadeState::idle();
        assert!(!state.is_fading());
        assert_eq!(state.fade_pos(), CROSSFADE_SAMPLES);

        state.begin(7);
        assert!(state.is_fading());
        assert_eq!(state.fading_gen(), Some(7));

        let mut old_l = [1.0f64; 32];
        let mut old_r = [0.5f64; 32];
        let mut new_l = [0.25f64; 32];
        let mut new_r = [-0.75f64; 32];
        old_l[3] = f64::NAN;
        old_r[5] = f64::INFINITY;
        new_l[7] = f64::NEG_INFINITY;
        new_r[9] = f64::NAN;

        let mut out_l = [0.0f64; 32];
        let mut out_r = [0.0f64; 32];

        // 16 + 32 + 32 = 64 fade samples + 16 passthrough samples.
        assert_eq!(
            state.mix_crossfade_planar(&table, &old_l, &old_r, &new_l, &new_r, &mut out_l, &mut out_r, 16),
            None
        );
        assert_eq!(state.fade_pos(), 16);
        assert!(out_l[..16].iter().all(|v| v.is_finite()));
        assert!(out_r[..16].iter().all(|v| v.is_finite()));

        assert_eq!(
            state.mix_crossfade_planar(&table, &old_l, &old_r, &new_l, &new_r, &mut out_l, &mut out_r, 32),
            None
        );
        assert_eq!(state.fade_pos(), 48);

        assert_eq!(
            state.mix_crossfade_planar(&table, &old_l, &old_r, &new_l, &new_r, &mut out_l, &mut out_r, 32),
            Some(7)
        );
        assert_eq!(state.fade_pos(), CROSSFADE_SAMPLES);
        assert!(!state.is_fading());
        assert_eq!(state.fading_gen(), None);
        // Sample 15 is fade index 63 (g_old=0, g_new=1), samples 16..32 are clean passthrough.
        assert_eq!(out_l[15], 0.25);
        assert_eq!(out_r[15], -0.75);
        for i in 16..32 {
            assert_eq!(out_l[i], 0.25);
            assert_eq!(out_r[i], -0.75);
        }
    }

    #[test]
    fn pending_slot_updates_bitmask_coalesces_and_drains_in_order() {
        let mut pending = PendingSlotUpdates::new();
        assert!(pending.is_empty());
        assert_eq!(pending.mask(), 0);

        assert!(pending.queue(11, 0.99));
        assert!(pending.queue(0, 0.25));
        assert!(pending.queue(5, 0.50));
        assert!(pending.queue(5, 0.75)); // coalesces in-place
        assert!(!pending.queue(12, 1.0)); // out-of-range rejected

        assert_eq!(pending.pending_count(), 3);
        assert_eq!(pending.mask(), (1 << 0) | (1 << 5) | (1 << 11));
        assert_eq!(pending.mask() & !PENDING_SLOT_MASK, 0);

        let mut seen = Vec::new();
        let count = pending.drain(|slot, val| seen.push((slot, val)));
        assert_eq!(count, 3);
        assert_eq!(seen, vec![(0, 0.25), (5, 0.75), (11, 0.99)]);
        assert!(pending.is_empty());
        assert_eq!(pending.mask(), 0);
    }

    #[test]
    fn packed_plugin_call_ctx_clamps_frames_and_preserves_pointers() {
        let in_l = [1.0f64; 16];
        let in_r = [2.0f64; 8];
        let mut out_l = [0.0f64; 16];
        let mut out_r = [0.0f64; 12];
        let ctx = PackedPluginCallCtx::from_planar_slices(
            core::ptr::null_mut(),
            &in_l,
            &in_r,
            &mut out_l,
            &mut out_r,
            64,
        );
        assert!(ctx.is_valid());
        assert_eq!(ctx.frames, 8);
        assert_eq!(ctx.in_l, in_l.as_ptr());
        assert_eq!(ctx.in_r, in_r.as_ptr());
        assert_eq!(ctx.out_l, out_l.as_mut_ptr());
        assert_eq!(ctx.out_r, out_r.as_mut_ptr());
    }
}
