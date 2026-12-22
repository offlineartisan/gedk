//! Paged spatial R-tree for minimal non-overlapping `DrawOrder` assignment.
//!
//! Adapted from Zed's `gpui::BoundsTree` for `gedk_platform::Rect` and
//! `gedk_platform::scene::PrimitiveKind`, with runtime-dispatched
//! 8-lane SIMD (`std::arch` AVX2/SSE2 on x86_64, NEON on aarch64, and portable
//! scalar fallback) hoisted across whole `PageTree::search` and `insert` loops.

use std::cmp::{self, Ordering};

use crate::scene::{DrawOrder, PrimitiveKind};
use crate::types::Rect;

/// Maximum entries per page. Eight lanes of each coordinate fit in one 32-byte
/// AVX2 vector or two 16-byte SSE2/NEON vectors.
const PAGE_CAPACITY: usize = 8;

/// When a full page receives a ninth entry, this many entries stay in the
/// original page and the rest move to a new sibling page.
const SPLIT_LEFT_LEN: usize = 4;

/// Bounds are stored in separate trees by size relative to everything inserted
/// so far, so that large bounds don't inflate the pages holding small ones.
const TIER_COUNT: usize = 3;
const LARGE_TIER_MIN_FRACTION: f32 = 0.25;
const MEDIUM_TIER_MIN_FRACTION: f32 = 0.0625;

/// Maps between `f32` bits and integers ordered exactly like `f32::total_cmp`.
/// The mapping is its own inverse.
#[inline]
fn total_order_bits(bits: i32) -> i32 {
    bits ^ (((bits >> 31) as u32 >> 1) as i32)
}

#[inline]
fn encode_f32(value: f32) -> i32 {
    total_order_bits(value.to_bits() as i32)
}

#[inline]
fn decode_f32(key: i32) -> f32 {
    f32::from_bits(total_order_bits(key) as u32)
}

#[inline]
fn clamped_extent(min: f32, max: f32) -> f32 {
    let extent = max - min;
    if extent > 0.0 { extent } else { 0.0 }
}

/// Approximate length from `min` to `max`, or zero if `max` isn't greater.
/// Only used to decide where bounds are stored.
#[inline]
fn heuristic_extent(min: i32, max: i32) -> f32 {
    clamped_extent(decode_f32(min), decode_f32(max))
}

/// Approximate midpoint of `min` and `max`. Only used to decide where bounds are stored.
#[inline]
fn heuristic_center(min: i32, max: i32) -> f32 {
    decode_f32(min) * 0.5 + decode_f32(max) * 0.5
}

mod simd {
    #[cfg(not(target_arch = "aarch64"))]
    use super::decode_f32;
    use std::cmp::Ordering;

    #[cfg(target_arch = "x86_64")]
    static AVX2_STATE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

    #[cfg(target_arch = "x86_64")]
    #[inline(always)]
    pub(super) fn has_avx2() -> bool {
        let state = AVX2_STATE.load(std::sync::atomic::Ordering::Relaxed);
        if state != 0 {
            return state == 2;
        }
        has_avx2_init()
    }

    #[cfg(target_arch = "x86_64")]
    #[cold]
    fn has_avx2_init() -> bool {
        let detected = std::is_x86_feature_detected!("avx2");
        AVX2_STATE.store(
            if detected { 2 } else { 1 },
            std::sync::atomic::Ordering::Relaxed,
        );
        detected
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub(super) unsafe fn intersection_mask_avx2(
        min_x: &[i32; 8],
        min_y: &[i32; 8],
        max_x: &[i32; 8],
        max_y: &[i32; 8],
        q_min_x: i32,
        q_min_y: i32,
        q_max_x: i32,
        q_max_y: i32,
    ) -> u8 {
        use std::arch::x86_64::*;
        unsafe {
            let vx0 = _mm256_load_si256(min_x.as_ptr() as *const __m256i);
            let vy0 = _mm256_load_si256(min_y.as_ptr() as *const __m256i);
            let vx1 = _mm256_load_si256(max_x.as_ptr() as *const __m256i);
            let vy1 = _mm256_load_si256(max_y.as_ptr() as *const __m256i);
            let c0 = _mm256_cmpgt_epi32(_mm256_set1_epi32(q_max_x), vx0);
            let c1 = _mm256_cmpgt_epi32(vx1, _mm256_set1_epi32(q_min_x));
            let c2 = _mm256_cmpgt_epi32(_mm256_set1_epi32(q_max_y), vy0);
            let c3 = _mm256_cmpgt_epi32(vy1, _mm256_set1_epi32(q_min_y));
            let hit = _mm256_and_si256(_mm256_and_si256(c0, c1), _mm256_and_si256(c2, c3));
            _mm256_movemask_ps(_mm256_castsi256_ps(hit)) as u8
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub(super) unsafe fn contained_by_mask_avx2(
        min_x: &[i32; 8],
        min_y: &[i32; 8],
        max_x: &[i32; 8],
        max_y: &[i32; 8],
        o_min_x: i32,
        o_min_y: i32,
        o_max_x: i32,
        o_max_y: i32,
    ) -> u8 {
        use std::arch::x86_64::*;
        unsafe {
            let vx0 = _mm256_load_si256(min_x.as_ptr() as *const __m256i);
            let vy0 = _mm256_load_si256(min_y.as_ptr() as *const __m256i);
            let vx1 = _mm256_load_si256(max_x.as_ptr() as *const __m256i);
            let vy1 = _mm256_load_si256(max_y.as_ptr() as *const __m256i);
            let out0 = _mm256_cmpgt_epi32(_mm256_set1_epi32(o_min_x), vx0);
            let out1 = _mm256_cmpgt_epi32(vx1, _mm256_set1_epi32(o_max_x));
            let out2 = _mm256_cmpgt_epi32(_mm256_set1_epi32(o_min_y), vy0);
            let out3 = _mm256_cmpgt_epi32(vy1, _mm256_set1_epi32(o_max_y));
            let outside = _mm256_or_si256(_mm256_or_si256(out0, out1), _mm256_or_si256(out2, out3));
            (!_mm256_movemask_ps(_mm256_castsi256_ps(outside))) as u8
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    #[inline]
    unsafe fn decode_f32_avx2(k: std::arch::x86_64::__m256i) -> std::arch::x86_64::__m256 {
        use std::arch::x86_64::*;
        let sign = _mm256_srai_epi32::<31>(k);
        let shifted = _mm256_srli_epi32::<1>(sign);
        _mm256_castsi256_ps(_mm256_xor_si256(k, shifted))
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub(super) unsafe fn choose_subtree_avx2(
        min_x: &[i32; 8],
        min_y: &[i32; 8],
        max_x: &[i32; 8],
        max_y: &[i32; 8],
        len: usize,
        b_min_x: i32,
        b_min_y: i32,
        b_max_x: i32,
        b_max_y: i32,
    ) -> usize {
        use std::arch::x86_64::*;
        let mut hp_arr = [0.0f32; 8];
        let mut enl_arr = [0.0f32; 8];
        unsafe {
            let z = _mm256_setzero_ps();
            let vx0 = _mm256_load_si256(min_x.as_ptr() as *const __m256i);
            let vy0 = _mm256_load_si256(min_y.as_ptr() as *const __m256i);
            let vx1 = _mm256_load_si256(max_x.as_ptr() as *const __m256i);
            let vy1 = _mm256_load_si256(max_y.as_ptr() as *const __m256i);

            let hp = _mm256_add_ps(
                _mm256_max_ps(_mm256_sub_ps(decode_f32_avx2(vx1), decode_f32_avx2(vx0)), z),
                _mm256_max_ps(_mm256_sub_ps(decode_f32_avx2(vy1), decode_f32_avx2(vy0)), z),
            );
            let ux0 = _mm256_min_epi32(vx0, _mm256_set1_epi32(b_min_x));
            let ux1 = _mm256_max_epi32(vx1, _mm256_set1_epi32(b_max_x));
            let uy0 = _mm256_min_epi32(vy0, _mm256_set1_epi32(b_min_y));
            let uy1 = _mm256_max_epi32(vy1, _mm256_set1_epi32(b_max_y));
            let u_hp = _mm256_add_ps(
                _mm256_max_ps(_mm256_sub_ps(decode_f32_avx2(ux1), decode_f32_avx2(ux0)), z),
                _mm256_max_ps(_mm256_sub_ps(decode_f32_avx2(uy1), decode_f32_avx2(uy0)), z),
            );
            let enl = _mm256_sub_ps(u_hp, hp);
            _mm256_storeu_ps(hp_arr.as_mut_ptr(), hp);
            _mm256_storeu_ps(enl_arr.as_mut_ptr(), enl);
        }
        pick_best_subtree(&hp_arr, &enl_arr, len)
    }

    #[cfg(target_arch = "x86_64")]
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn intersection_mask_sse2(
        min_x: &[i32; 8],
        min_y: &[i32; 8],
        max_x: &[i32; 8],
        max_y: &[i32; 8],
        q_min_x: i32,
        q_min_y: i32,
        q_max_x: i32,
        q_max_y: i32,
    ) -> u8 {
        use std::arch::x86_64::*;
        unsafe {
            let qx0 = _mm_set1_epi32(q_min_x);
            let qy0 = _mm_set1_epi32(q_min_y);
            let qx1 = _mm_set1_epi32(q_max_x);
            let qy1 = _mm_set1_epi32(q_max_y);
            let hit_lo = _mm_and_si128(
                _mm_and_si128(
                    _mm_cmpgt_epi32(qx1, _mm_load_si128(min_x.as_ptr() as *const __m128i)),
                    _mm_cmpgt_epi32(_mm_load_si128(max_x.as_ptr() as *const __m128i), qx0),
                ),
                _mm_and_si128(
                    _mm_cmpgt_epi32(qy1, _mm_load_si128(min_y.as_ptr() as *const __m128i)),
                    _mm_cmpgt_epi32(_mm_load_si128(max_y.as_ptr() as *const __m128i), qy0),
                ),
            );
            let hit_hi = _mm_and_si128(
                _mm_and_si128(
                    _mm_cmpgt_epi32(qx1, _mm_load_si128(min_x.as_ptr().add(4) as *const __m128i)),
                    _mm_cmpgt_epi32(_mm_load_si128(max_x.as_ptr().add(4) as *const __m128i), qx0),
                ),
                _mm_and_si128(
                    _mm_cmpgt_epi32(qy1, _mm_load_si128(min_y.as_ptr().add(4) as *const __m128i)),
                    _mm_cmpgt_epi32(_mm_load_si128(max_y.as_ptr().add(4) as *const __m128i), qy0),
                ),
            );
            let lo = _mm_movemask_ps(_mm_castsi128_ps(hit_lo)) as u8;
            let hi = _mm_movemask_ps(_mm_castsi128_ps(hit_hi)) as u8;
            lo | (hi << 4)
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn contained_by_mask_sse2(
        min_x: &[i32; 8],
        min_y: &[i32; 8],
        max_x: &[i32; 8],
        max_y: &[i32; 8],
        o_min_x: i32,
        o_min_y: i32,
        o_max_x: i32,
        o_max_y: i32,
    ) -> u8 {
        use std::arch::x86_64::*;
        unsafe {
            let ox0 = _mm_set1_epi32(o_min_x);
            let oy0 = _mm_set1_epi32(o_min_y);
            let ox1 = _mm_set1_epi32(o_max_x);
            let oy1 = _mm_set1_epi32(o_max_y);
            let out_lo = _mm_or_si128(
                _mm_or_si128(
                    _mm_cmpgt_epi32(ox0, _mm_load_si128(min_x.as_ptr() as *const __m128i)),
                    _mm_cmpgt_epi32(_mm_load_si128(max_x.as_ptr() as *const __m128i), ox1),
                ),
                _mm_or_si128(
                    _mm_cmpgt_epi32(oy0, _mm_load_si128(min_y.as_ptr() as *const __m128i)),
                    _mm_cmpgt_epi32(_mm_load_si128(max_y.as_ptr() as *const __m128i), oy1),
                ),
            );
            let out_hi = _mm_or_si128(
                _mm_or_si128(
                    _mm_cmpgt_epi32(ox0, _mm_load_si128(min_x.as_ptr().add(4) as *const __m128i)),
                    _mm_cmpgt_epi32(_mm_load_si128(max_x.as_ptr().add(4) as *const __m128i), ox1),
                ),
                _mm_or_si128(
                    _mm_cmpgt_epi32(oy0, _mm_load_si128(min_y.as_ptr().add(4) as *const __m128i)),
                    _mm_cmpgt_epi32(_mm_load_si128(max_y.as_ptr().add(4) as *const __m128i), oy1),
                ),
            );
            let lo = _mm_movemask_ps(_mm_castsi128_ps(out_lo)) as u8;
            let hi = _mm_movemask_ps(_mm_castsi128_ps(out_hi)) as u8;
            !(lo | (hi << 4))
        }
    }

    #[cfg(target_arch = "aarch64")]
    #[target_feature(enable = "neon")]
    #[inline]
    unsafe fn neon_movemask_u32x4(m: std::arch::aarch64::uint32x4_t) -> u32 {
        use std::arch::aarch64::*;
        const BITS: [u32; 4] = [1, 2, 4, 8];
        unsafe { vaddvq_u32(vandq_u32(m, vld1q_u32(BITS.as_ptr()))) }
    }

    #[cfg(target_arch = "aarch64")]
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn intersection_mask_neon(
        min_x: &[i32; 8],
        min_y: &[i32; 8],
        max_x: &[i32; 8],
        max_y: &[i32; 8],
        q_min_x: i32,
        q_min_y: i32,
        q_max_x: i32,
        q_max_y: i32,
    ) -> u8 {
        use std::arch::aarch64::*;
        unsafe {
            let qx0 = vdupq_n_s32(q_min_x);
            let qy0 = vdupq_n_s32(q_min_y);
            let qx1 = vdupq_n_s32(q_max_x);
            let qy1 = vdupq_n_s32(q_max_y);
            let hit_lo = vandq_u32(
                vandq_u32(
                    vcgtq_s32(qx1, vld1q_s32(min_x.as_ptr())),
                    vcgtq_s32(vld1q_s32(max_x.as_ptr()), qx0),
                ),
                vandq_u32(
                    vcgtq_s32(qy1, vld1q_s32(min_y.as_ptr())),
                    vcgtq_s32(vld1q_s32(max_y.as_ptr()), qy0),
                ),
            );
            let hit_hi = vandq_u32(
                vandq_u32(
                    vcgtq_s32(qx1, vld1q_s32(min_x.as_ptr().add(4))),
                    vcgtq_s32(vld1q_s32(max_x.as_ptr().add(4)), qx0),
                ),
                vandq_u32(
                    vcgtq_s32(qy1, vld1q_s32(min_y.as_ptr().add(4))),
                    vcgtq_s32(vld1q_s32(max_y.as_ptr().add(4)), qy0),
                ),
            );
            let lo = neon_movemask_u32x4(hit_lo) as u8;
            let hi = neon_movemask_u32x4(hit_hi) as u8;
            lo | (hi << 4)
        }
    }

    #[cfg(target_arch = "aarch64")]
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn contained_by_mask_neon(
        min_x: &[i32; 8],
        min_y: &[i32; 8],
        max_x: &[i32; 8],
        max_y: &[i32; 8],
        o_min_x: i32,
        o_min_y: i32,
        o_max_x: i32,
        o_max_y: i32,
    ) -> u8 {
        use std::arch::aarch64::*;
        unsafe {
            let ox0 = vdupq_n_s32(o_min_x);
            let oy0 = vdupq_n_s32(o_min_y);
            let ox1 = vdupq_n_s32(o_max_x);
            let oy1 = vdupq_n_s32(o_max_y);
            let out_lo = vorrq_u32(
                vorrq_u32(
                    vcgtq_s32(ox0, vld1q_s32(min_x.as_ptr())),
                    vcgtq_s32(vld1q_s32(max_x.as_ptr()), ox1),
                ),
                vorrq_u32(
                    vcgtq_s32(oy0, vld1q_s32(min_y.as_ptr())),
                    vcgtq_s32(vld1q_s32(max_y.as_ptr()), oy1),
                ),
            );
            let out_hi = vorrq_u32(
                vorrq_u32(
                    vcgtq_s32(ox0, vld1q_s32(min_x.as_ptr().add(4))),
                    vcgtq_s32(vld1q_s32(max_x.as_ptr().add(4)), ox1),
                ),
                vorrq_u32(
                    vcgtq_s32(oy0, vld1q_s32(min_y.as_ptr().add(4))),
                    vcgtq_s32(vld1q_s32(max_y.as_ptr().add(4)), oy1),
                ),
            );
            let lo = neon_movemask_u32x4(out_lo) as u8;
            let hi = neon_movemask_u32x4(out_hi) as u8;
            !(lo | (hi << 4))
        }
    }

    #[cfg(target_arch = "aarch64")]
    #[target_feature(enable = "neon")]
    #[inline]
    unsafe fn decode_f32_neon(k: std::arch::aarch64::int32x4_t) -> std::arch::aarch64::float32x4_t {
        use std::arch::aarch64::*;
        let sign = vreinterpretq_u32_s32(vshrq_n_s32::<31>(k));
        let shifted = vreinterpretq_s32_u32(vshrq_n_u32::<1>(sign));
        vreinterpretq_f32_s32(veorq_s32(k, shifted))
    }

    #[cfg(target_arch = "aarch64")]
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn choose_subtree_neon(
        min_x: &[i32; 8],
        min_y: &[i32; 8],
        max_x: &[i32; 8],
        max_y: &[i32; 8],
        len: usize,
        b_min_x: i32,
        b_min_y: i32,
        b_max_x: i32,
        b_max_y: i32,
    ) -> usize {
        use std::arch::aarch64::*;
        let mut hp_arr = [0.0f32; 8];
        let mut enl_arr = [0.0f32; 8];
        unsafe {
            let z = vdupq_n_f32(0.0);
            let bx0 = vdupq_n_s32(b_min_x);
            let by0 = vdupq_n_s32(b_min_y);
            let bx1 = vdupq_n_s32(b_max_x);
            let by1 = vdupq_n_s32(b_max_y);
            for half in [0usize, 4usize] {
                let vx0 = vld1q_s32(min_x.as_ptr().add(half));
                let vy0 = vld1q_s32(min_y.as_ptr().add(half));
                let vx1 = vld1q_s32(max_x.as_ptr().add(half));
                let vy1 = vld1q_s32(max_y.as_ptr().add(half));
                let hp = vaddq_f32(
                    vmaxq_f32(vsubq_f32(decode_f32_neon(vx1), decode_f32_neon(vx0)), z),
                    vmaxq_f32(vsubq_f32(decode_f32_neon(vy1), decode_f32_neon(vy0)), z),
                );
                let ux0 = vminq_s32(vx0, bx0);
                let ux1 = vmaxq_s32(vx1, bx1);
                let uy0 = vminq_s32(vy0, by0);
                let uy1 = vmaxq_s32(vy1, by1);
                let u_hp = vaddq_f32(
                    vmaxq_f32(vsubq_f32(decode_f32_neon(ux1), decode_f32_neon(ux0)), z),
                    vmaxq_f32(vsubq_f32(decode_f32_neon(uy1), decode_f32_neon(uy0)), z),
                );
                let enl = vsubq_f32(u_hp, hp);
                vst1q_f32(hp_arr.as_mut_ptr().add(half), hp);
                vst1q_f32(enl_arr.as_mut_ptr().add(half), enl);
            }
        }
        pick_best_subtree(&hp_arr, &enl_arr, len)
    }

    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn intersection_mask_scalar(
        min_x: &[i32; 8],
        min_y: &[i32; 8],
        max_x: &[i32; 8],
        max_y: &[i32; 8],
        q_min_x: i32,
        q_min_y: i32,
        q_max_x: i32,
        q_max_y: i32,
    ) -> u8 {
        let mut mask = 0u8;
        for slot in 0..8 {
            let hit = (min_x[slot] < q_max_x)
                & (max_x[slot] > q_min_x)
                & (min_y[slot] < q_max_y)
                & (max_y[slot] > q_min_y);
            mask |= (hit as u8) << slot;
        }
        mask
    }

    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn contained_by_mask_scalar(
        min_x: &[i32; 8],
        min_y: &[i32; 8],
        max_x: &[i32; 8],
        max_y: &[i32; 8],
        o_min_x: i32,
        o_min_y: i32,
        o_max_x: i32,
        o_max_y: i32,
    ) -> u8 {
        let mut mask = 0u8;
        for slot in 0..8 {
            let inside = (o_min_x <= min_x[slot])
                & (max_x[slot] <= o_max_x)
                & (o_min_y <= min_y[slot])
                & (max_y[slot] <= o_max_y);
            mask |= (inside as u8) << slot;
        }
        mask
    }

    #[cfg(not(target_arch = "aarch64"))]
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn choose_subtree_scalar(
        min_x: &[i32; 8],
        min_y: &[i32; 8],
        max_x: &[i32; 8],
        max_y: &[i32; 8],
        len: usize,
        b_min_x: i32,
        b_min_y: i32,
        b_max_x: i32,
        b_max_y: i32,
    ) -> usize {
        let clamped = |lo: i32, hi: i32| -> f32 {
            let e = decode_f32(hi) - decode_f32(lo);
            if e > 0.0 { e } else { 0.0 }
        };
        let mut hp_arr = [0.0f32; 8];
        let mut enl_arr = [0.0f32; 8];
        for slot in 0..len {
            let hp = clamped(min_x[slot], max_x[slot]) + clamped(min_y[slot], max_y[slot]);
            let u_hp = clamped(min_x[slot].min(b_min_x), max_x[slot].max(b_max_x))
                + clamped(min_y[slot].min(b_min_y), max_y[slot].max(b_max_y));
            hp_arr[slot] = hp;
            enl_arr[slot] = u_hp - hp;
        }
        pick_best_subtree(&hp_arr, &enl_arr, len)
    }

    #[inline(always)]
    fn pick_best_subtree(hp_arr: &[f32; 8], enl_arr: &[f32; 8], len: usize) -> usize {
        let mut best_slot = 0;
        for slot in 1..len {
            let is_better = match enl_arr[slot].partial_cmp(&enl_arr[best_slot]) {
                Some(Ordering::Less) => true,
                Some(Ordering::Equal) => hp_arr[slot] < hp_arr[best_slot],
                _ => false,
            };
            if is_better {
                best_slot = slot;
            }
        }
        best_slot
    }
}

/// A spatial tree optimized for finding the maximum `(DrawOrder, PrimitiveKind)` key
/// among intersecting clipped bounds.
#[derive(Clone, Debug, Default)]
pub(crate) struct BoundsTree {
    /// From largest to smallest bounds.
    tiers: [PageTree; TIER_COUNT],
    /// Union of every stored bounds.
    scene_bounds: Option<NodeBounds>,
    /// Bounds and key of a stored bounds with the greatest key, answering any
    /// query that intersects it without traversing the tree.
    max_leaf: Option<(NodeBounds, Key)>,
    /// Reusable stack of internal pages and slots visited while inserting.
    insert_path: Vec<PathStep>,
    /// Reusable stack of internal page indices and their max keys for searching.
    search_stack: Vec<(usize, Key)>,
}

#[derive(Clone, Debug, Default)]
struct PageTree {
    leaf_pages: Vec<LeafPage>,
    internal_pages: Vec<InternalPage>,
    root: Option<NodeId>,
    /// Union of every bounds in this tree, valid when `root` is set.
    root_bounds: NodeBounds,
    /// Greatest key in this tree, valid when `root` is set.
    root_max_key: Key,
}

/// Ordering in the high bits, then kind in the low 8 bits.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
struct Key(u64);

impl Key {
    /// Orderings start at 1, so this compares below every stored key.
    const MIN: Key = Key(0);

    #[inline]
    fn new(ordering: DrawOrder, kind: PrimitiveKind) -> Self {
        Self((u64::from(ordering) << 8) | (kind as u64))
    }

    #[inline]
    fn ordering(self) -> DrawOrder {
        (self.0 >> 8) as DrawOrder
    }
}

/// Identifies a leaf page or an internal page.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct NodeId(u32);

enum PageIndex {
    Leaf(usize),
    Internal(usize),
}

impl NodeId {
    const LEAF_PAGE_BIT: u32 = 1 << 31;

    #[inline]
    fn leaf_page(index: usize) -> Self {
        debug_assert!(
            index < Self::LEAF_PAGE_BIT as usize,
            "page index {index} collides with the leaf page bit"
        );
        Self(index as u32 | Self::LEAF_PAGE_BIT)
    }

    #[inline]
    fn internal_page(index: usize) -> Self {
        debug_assert!(
            index < Self::LEAF_PAGE_BIT as usize,
            "page index {index} collides with the leaf page bit"
        );
        Self(index as u32)
    }

    #[inline]
    fn is_leaf_page(self) -> bool {
        self.0 & Self::LEAF_PAGE_BIT != 0
    }

    #[inline]
    fn index(self) -> usize {
        (self.0 & !Self::LEAF_PAGE_BIT) as usize
    }

    #[inline]
    fn page_index(self) -> PageIndex {
        if self.is_leaf_page() {
            PageIndex::Leaf(self.index())
        } else {
            PageIndex::Internal(self.index())
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct PathStep {
    page_index: usize,
    slot: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct NodeBounds {
    min_x: i32,
    min_y: i32,
    max_x: i32,
    max_y: i32,
}

impl NodeBounds {
    #[inline]
    fn from_rect(bounds: Rect) -> Self {
        let max_x = bounds.x + bounds.width;
        let max_y = bounds.y + bounds.height;
        Self {
            min_x: encode_f32(bounds.x),
            min_y: encode_f32(bounds.y),
            max_x: encode_f32(max_x),
            max_y: encode_f32(max_y),
        }
    }

    #[inline]
    fn heuristic_half_perimeter(&self) -> f32 {
        heuristic_extent(self.min_x, self.max_x) + heuristic_extent(self.min_y, self.max_y)
    }

    #[inline]
    fn intersects(&self, other: &Self) -> bool {
        self.min_x < other.max_x
            && self.max_x > other.min_x
            && self.min_y < other.max_y
            && self.max_y > other.min_y
    }

    #[inline]
    fn contains(&self, inner: &Self) -> bool {
        self.min_x <= inner.min_x
            && inner.max_x <= self.max_x
            && self.min_y <= inner.min_y
            && inner.max_y <= self.max_y
    }

    #[inline]
    fn union(&self, other: &Self) -> Self {
        Self {
            min_x: self.min_x.min(other.min_x),
            min_y: self.min_y.min(other.min_y),
            max_x: self.max_x.max(other.max_x),
            max_y: self.max_y.max(other.max_y),
        }
    }
}

#[derive(Clone, Debug)]
#[repr(C, align(32))]
struct BoundsLanes {
    min_x: [i32; PAGE_CAPACITY],
    min_y: [i32; PAGE_CAPACITY],
    max_x: [i32; PAGE_CAPACITY],
    max_y: [i32; PAGE_CAPACITY],
}

impl BoundsLanes {
    fn new() -> Self {
        Self {
            min_x: [0; PAGE_CAPACITY],
            min_y: [0; PAGE_CAPACITY],
            max_x: [0; PAGE_CAPACITY],
            max_y: [0; PAGE_CAPACITY],
        }
    }

    #[inline]
    fn get(&self, slot: usize) -> NodeBounds {
        NodeBounds {
            min_x: self.min_x[slot],
            min_y: self.min_y[slot],
            max_x: self.max_x[slot],
            max_y: self.max_y[slot],
        }
    }

    #[inline]
    fn set(&mut self, slot: usize, bounds: NodeBounds) {
        self.min_x[slot] = bounds.min_x;
        self.min_y[slot] = bounds.min_y;
        self.max_x[slot] = bounds.max_x;
        self.max_y[slot] = bounds.max_y;
    }

    #[inline]
    fn swap(&mut self, a: usize, b: usize) {
        self.min_x.swap(a, b);
        self.min_y.swap(a, b);
        self.max_x.swap(a, b);
        self.max_y.swap(a, b);
    }

    #[inline(always)]
    fn intersection_mask(&self, query: &NodeBounds) -> u8 {
        #[cfg(target_arch = "x86_64")]
        {
            simd::intersection_mask_sse2(
                &self.min_x,
                &self.min_y,
                &self.max_x,
                &self.max_y,
                query.min_x,
                query.min_y,
                query.max_x,
                query.max_y,
            )
        }
        #[cfg(target_arch = "aarch64")]
        {
            simd::intersection_mask_neon(
                &self.min_x,
                &self.min_y,
                &self.max_x,
                &self.max_y,
                query.min_x,
                query.min_y,
                query.max_x,
                query.max_y,
            )
        }
        #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
        {
            simd::intersection_mask_scalar(
                &self.min_x,
                &self.min_y,
                &self.max_x,
                &self.max_y,
                query.min_x,
                query.min_y,
                query.max_x,
                query.max_y,
            )
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    #[inline]
    unsafe fn intersection_mask_avx2(&self, query: &NodeBounds) -> u8 {
        unsafe {
            simd::intersection_mask_avx2(
                &self.min_x,
                &self.min_y,
                &self.max_x,
                &self.max_y,
                query.min_x,
                query.min_y,
                query.max_x,
                query.max_y,
            )
        }
    }

    #[inline(always)]
    fn contained_by_mask(&self, outer: &NodeBounds) -> u8 {
        #[cfg(target_arch = "x86_64")]
        {
            simd::contained_by_mask_sse2(
                &self.min_x,
                &self.min_y,
                &self.max_x,
                &self.max_y,
                outer.min_x,
                outer.min_y,
                outer.max_x,
                outer.max_y,
            )
        }
        #[cfg(target_arch = "aarch64")]
        {
            simd::contained_by_mask_neon(
                &self.min_x,
                &self.min_y,
                &self.max_x,
                &self.max_y,
                outer.min_x,
                outer.min_y,
                outer.max_x,
                outer.max_y,
            )
        }
        #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
        {
            simd::contained_by_mask_scalar(
                &self.min_x,
                &self.min_y,
                &self.max_x,
                &self.max_y,
                outer.min_x,
                outer.min_y,
                outer.max_x,
                outer.max_y,
            )
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    #[inline]
    unsafe fn contained_by_mask_avx2(&self, outer: &NodeBounds) -> u8 {
        unsafe {
            simd::contained_by_mask_avx2(
                &self.min_x,
                &self.min_y,
                &self.max_x,
                &self.max_y,
                outer.min_x,
                outer.min_y,
                outer.max_x,
                outer.max_y,
            )
        }
    }

    #[inline(always)]
    fn slot_contains(&self, slot: usize, inner: &NodeBounds) -> bool {
        self.min_x[slot] <= inner.min_x
            && inner.max_x <= self.max_x[slot]
            && self.min_y[slot] <= inner.min_y
            && inner.max_y <= self.max_y[slot]
    }
}

#[derive(Clone, Copy, Debug)]
struct Entry<Child> {
    bounds: NodeBounds,
    key: Key,
    child: Child,
}

#[derive(Clone, Debug)]
struct Page<Child> {
    lanes: BoundsLanes,
    keys: [Key; PAGE_CAPACITY],
    children: [Child; PAGE_CAPACITY],
    len: u8,
}

type LeafPage = Page<()>;
type InternalPage = Page<NodeId>;

impl<Child: Copy + Default> Page<Child> {
    fn new() -> Self {
        Self {
            lanes: BoundsLanes::new(),
            keys: [Key::MIN; PAGE_CAPACITY],
            children: [Child::default(); PAGE_CAPACITY],
            len: 0,
        }
    }

    #[inline]
    fn len(&self) -> usize {
        self.len as usize
    }

    #[inline]
    fn is_full(&self) -> bool {
        self.len() == PAGE_CAPACITY
    }

    #[inline]
    fn max_key(&self) -> Key {
        self.keys[self.len() - 1]
    }

    #[inline(always)]
    fn intersection_mask(&self, query: &NodeBounds) -> u8 {
        let used_slots = ((1u16 << self.len) - 1) as u8;
        self.lanes.intersection_mask(query) & used_slots
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    #[inline]
    unsafe fn intersection_mask_avx2(&self, query: &NodeBounds) -> u8 {
        let used_slots = ((1u16 << self.len) - 1) as u8;
        unsafe { self.lanes.intersection_mask_avx2(query) & used_slots }
    }

    #[inline]
    fn entry(&self, slot: usize) -> Entry<Child> {
        Entry {
            bounds: self.lanes.get(slot),
            key: self.keys[slot],
            child: self.children[slot],
        }
    }

    fn bounds(&self) -> NodeBounds {
        let mut bounds = self.lanes.get(0);
        for slot in 1..self.len() {
            bounds = bounds.union(&self.lanes.get(slot));
        }
        bounds
    }

    #[inline]
    fn swap_slots(&mut self, a: usize, b: usize) {
        self.lanes.swap(a, b);
        self.keys.swap(a, b);
        self.children.swap(a, b);
    }

    #[inline]
    fn restore_key_order(&mut self, mut slot: usize) {
        while slot > 0 && self.keys[slot - 1] > self.keys[slot] {
            self.swap_slots(slot - 1, slot);
            slot -= 1;
        }
        while slot + 1 < self.len() && self.keys[slot + 1] < self.keys[slot] {
            self.swap_slots(slot, slot + 1);
            slot += 1;
        }
    }

    #[inline]
    fn update_slot(&mut self, slot: usize, bounds: NodeBounds, key: Key) {
        self.lanes.set(slot, bounds);
        self.keys[slot] = key;
        self.restore_key_order(slot);
    }

    #[inline]
    fn push(&mut self, entry: Entry<Child>) {
        debug_assert!(!self.is_full());
        let slot = self.len();
        self.lanes.set(slot, entry.bounds);
        self.keys[slot] = entry.key;
        self.children[slot] = entry.child;
        self.len += 1;
        self.restore_key_order(slot);
    }

    fn split(&mut self, extra: Entry<Child>) -> Self {
        debug_assert!(self.is_full());
        let mut entries: [Entry<Child>; PAGE_CAPACITY + 1] = std::array::from_fn(|slot| {
            if slot < PAGE_CAPACITY {
                self.entry(slot)
            } else {
                extra
            }
        });

        let mut union = entries[0].bounds;
        for entry in &entries[1..] {
            union = union.union(&entry.bounds);
        }
        let width = heuristic_extent(union.min_x, union.max_x);
        let height = heuristic_extent(union.min_y, union.max_y);
        let split_along_x = height.partial_cmp(&width) != Some(Ordering::Greater);
        let mut centers: [f32; PAGE_CAPACITY + 1] = std::array::from_fn(|slot| {
            let bounds = &entries[slot].bounds;
            if split_along_x {
                heuristic_center(bounds.min_x, bounds.max_x)
            } else {
                heuristic_center(bounds.min_y, bounds.max_y)
            }
        });

        for start in 1..entries.len() {
            let mut slot = start;
            while slot > 0 && centers[slot - 1].total_cmp(&centers[slot]) == Ordering::Greater {
                centers.swap(slot - 1, slot);
                entries.swap(slot - 1, slot);
                slot -= 1;
            }
        }

        let mut entries = entries.into_iter();
        self.len = 0;
        for entry in entries.by_ref().take(SPLIT_LEFT_LEN) {
            self.push(entry);
        }
        let mut sibling = Self::new();
        for entry in entries {
            sibling.push(entry);
        }
        sibling
    }
}

impl LeafPage {
    fn subsumed_slot(&self, bounds: &NodeBounds, key: Key) -> Option<usize> {
        let used_slots = ((1u16 << self.len) - 1) as u8;
        let mut cand = self.lanes.contained_by_mask(bounds) & used_slots;
        while cand != 0 {
            let slot = cand.trailing_zeros() as usize;
            cand &= cand - 1;
            if self.keys[slot] <= key {
                return Some(slot);
            }
        }
        None
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    #[inline]
    unsafe fn subsumed_slot_avx2(&self, bounds: &NodeBounds, key: Key) -> Option<usize> {
        let used_slots = ((1u16 << self.len) - 1) as u8;
        let mut cand = unsafe { self.lanes.contained_by_mask_avx2(bounds) } & used_slots;
        while cand != 0 {
            let slot = cand.trailing_zeros() as usize;
            cand &= cand - 1;
            if self.keys[slot] <= key {
                return Some(slot);
            }
        }
        None
    }

    #[inline(always)]
    fn scan(&self, tier: usize, page_index: usize, query: &NodeBounds, best: &mut SearchResult) {
        if self.max_key() <= best.key {
            return;
        }
        let mask = self.intersection_mask(query);
        if mask == 0 {
            return;
        }
        let slot = highest_slot(mask);
        if self.keys[slot] > best.key {
            best.key = self.keys[slot];
            best.location = Some(WinnerLocation::Leaf {
                tier,
                page_index,
                slot,
            });
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    #[inline]
    unsafe fn scan_avx2(
        &self,
        tier: usize,
        page_index: usize,
        query: &NodeBounds,
        best: &mut SearchResult,
    ) {
        if self.max_key() <= best.key {
            return;
        }
        let mask = unsafe { self.intersection_mask_avx2(query) };
        if mask == 0 {
            return;
        }
        let slot = highest_slot(mask);
        if self.keys[slot] > best.key {
            best.key = self.keys[slot];
            best.location = Some(WinnerLocation::Leaf {
                tier,
                page_index,
                slot,
            });
        }
    }
}

impl InternalPage {
    fn choose_subtree(&self, bounds: &NodeBounds) -> usize {
        #[cfg(target_arch = "aarch64")]
        {
            simd::choose_subtree_neon(
                &self.lanes.min_x,
                &self.lanes.min_y,
                &self.lanes.max_x,
                &self.lanes.max_y,
                self.len(),
                bounds.min_x,
                bounds.min_y,
                bounds.max_x,
                bounds.max_y,
            )
        }
        #[cfg(not(target_arch = "aarch64"))]
        {
            simd::choose_subtree_scalar(
                &self.lanes.min_x,
                &self.lanes.min_y,
                &self.lanes.max_x,
                &self.lanes.max_y,
                self.len(),
                bounds.min_x,
                bounds.min_y,
                bounds.max_x,
                bounds.max_y,
            )
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    #[inline]
    unsafe fn choose_subtree_avx2(&self, bounds: &NodeBounds) -> usize {
        unsafe {
            simd::choose_subtree_avx2(
                &self.lanes.min_x,
                &self.lanes.min_y,
                &self.lanes.max_x,
                &self.lanes.max_y,
                self.len(),
                bounds.min_x,
                bounds.min_y,
                bounds.max_x,
                bounds.max_y,
            )
        }
    }
}

#[inline(always)]
fn highest_slot(mask: u8) -> usize {
    debug_assert_ne!(mask, 0, "callers skip pages with no intersecting slots");
    7 - mask.leading_zeros() as usize
}

#[derive(Clone, Copy, Debug)]
enum WinnerLocation {
    MaxLeaf,
    Leaf {
        tier: usize,
        page_index: usize,
        slot: usize,
    },
}

struct SearchResult {
    key: Key,
    location: Option<WinnerLocation>,
}

struct Split {
    left: Entry<NodeId>,
    right: Entry<NodeId>,
}

impl PageTree {
    fn clear(&mut self) {
        self.leaf_pages.clear();
        self.internal_pages.clear();
        self.root = None;
    }

    fn search(
        &self,
        tier: usize,
        query: &NodeBounds,
        global_max_key: Key,
        best: &mut SearchResult,
        search_stack: &mut Vec<(usize, Key)>,
    ) {
        let Some(root) = self.root else {
            return;
        };
        if self.root_max_key <= best.key || !self.root_bounds.intersects(query) {
            return;
        }
        search_stack.clear();
        match root.page_index() {
            PageIndex::Leaf(page_index) => {
                self.leaf_pages[page_index].scan(tier, page_index, query, best);
            }
            PageIndex::Internal(page_index) => {
                search_stack.push((page_index, self.root_max_key));
            }
        }

        while let Some((page_index, max_key)) = search_stack.pop() {
            if max_key <= best.key {
                continue;
            }
            let page = &self.internal_pages[page_index];
            let mut mask = page.intersection_mask(query);
            if mask == 0 {
                continue;
            }
            if page.children[0].is_leaf_page() {
                while mask != 0 {
                    let slot = highest_slot(mask);
                    mask &= !(1 << slot);
                    if page.keys[slot] <= best.key {
                        break;
                    }
                    let leaf_index = page.children[slot].index();
                    self.leaf_pages[leaf_index].scan(tier, leaf_index, query, best);
                }
            } else {
                while mask != 0 {
                    let slot = mask.trailing_zeros() as usize;
                    mask &= mask - 1;
                    if page.keys[slot] > best.key {
                        search_stack.push((page.children[slot].index(), page.keys[slot]));
                    }
                }
            }
            if best.key == global_max_key {
                break;
            }
        }
        search_stack.clear();
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    unsafe fn search_avx2(
        &self,
        tier: usize,
        query: &NodeBounds,
        global_max_key: Key,
        best: &mut SearchResult,
        search_stack: &mut Vec<(usize, Key)>,
    ) {
        let Some(root) = self.root else {
            return;
        };
        if self.root_max_key <= best.key || !self.root_bounds.intersects(query) {
            return;
        }
        search_stack.clear();
        match root.page_index() {
            PageIndex::Leaf(page_index) => unsafe {
                self.leaf_pages[page_index].scan_avx2(tier, page_index, query, best);
            },
            PageIndex::Internal(page_index) => {
                search_stack.push((page_index, self.root_max_key));
            }
        }

        while let Some((page_index, max_key)) = search_stack.pop() {
            if max_key <= best.key {
                continue;
            }
            let page = &self.internal_pages[page_index];
            let mut mask = unsafe { page.intersection_mask_avx2(query) };
            if mask == 0 {
                continue;
            }
            if page.children[0].is_leaf_page() {
                while mask != 0 {
                    let slot = highest_slot(mask);
                    mask &= !(1 << slot);
                    if page.keys[slot] <= best.key {
                        break;
                    }
                    let leaf_index = page.children[slot].index();
                    unsafe {
                        self.leaf_pages[leaf_index].scan_avx2(tier, leaf_index, query, best);
                    }
                }
            } else {
                while mask != 0 {
                    let slot = mask.trailing_zeros() as usize;
                    mask &= mask - 1;
                    if page.keys[slot] > best.key {
                        search_stack.push((page.children[slot].index(), page.keys[slot]));
                    }
                }
            }
            if best.key == global_max_key {
                break;
            }
        }
        search_stack.clear();
    }

    fn insert(&mut self, bounds: NodeBounds, key: Key, insert_path: &mut Vec<PathStep>) {
        #[cfg(target_arch = "x86_64")]
        if simd::has_avx2() {
            // SAFETY: runtime-verified AVX2 support.
            unsafe { self.insert_avx2(bounds, key, insert_path) };
            return;
        }
        self.insert_default(bounds, key, insert_path);
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    unsafe fn insert_avx2(
        &mut self,
        bounds: NodeBounds,
        key: Key,
        insert_path: &mut Vec<PathStep>,
    ) {
        let Some(root) = self.root else {
            let mut page = LeafPage::new();
            page.push(Entry {
                bounds,
                key,
                child: (),
            });
            self.root = Some(NodeId::leaf_page(self.leaf_pages.len()));
            self.root_bounds = bounds;
            self.root_max_key = key;
            self.leaf_pages.push(page);
            return;
        };
        self.root_bounds = self.root_bounds.union(&bounds);
        self.root_max_key = cmp::max(self.root_max_key, key);

        insert_path.clear();
        let mut node = root;
        let leaf_index = loop {
            match node.page_index() {
                PageIndex::Leaf(page_index) => break page_index,
                PageIndex::Internal(page_index) => {
                    let page = &self.internal_pages[page_index];
                    let slot = unsafe { page.choose_subtree_avx2(&bounds) };
                    insert_path.push(PathStep { page_index, slot });
                    node = page.children[slot];
                }
            }
        };

        let mut split = None;
        let leaf_page = &mut self.leaf_pages[leaf_index];
        if let Some(slot) = unsafe { leaf_page.subsumed_slot_avx2(&bounds, key) } {
            leaf_page.update_slot(slot, bounds, key);
        } else if !leaf_page.is_full() {
            leaf_page.push(Entry {
                bounds,
                key,
                child: (),
            });
        } else {
            let sibling = leaf_page.split(Entry {
                bounds,
                key,
                child: (),
            });
            let left = Entry {
                bounds: leaf_page.bounds(),
                key: leaf_page.max_key(),
                child: NodeId::leaf_page(leaf_index),
            };
            let right = Entry {
                bounds: sibling.bounds(),
                key: sibling.max_key(),
                child: NodeId::leaf_page(self.leaf_pages.len()),
            };
            self.leaf_pages.push(sibling);
            split = Some(Split { left, right });
        }

        for step in insert_path.iter().rev() {
            let page = &mut self.internal_pages[step.page_index];
            let Some(Split { left, right }) = split.take() else {
                if key <= page.keys[step.slot] && page.lanes.slot_contains(step.slot, &bounds) {
                    break;
                }
                let merged_bounds = page.lanes.get(step.slot).union(&bounds);
                let merged_key = cmp::max(page.keys[step.slot], key);
                page.update_slot(step.slot, merged_bounds, merged_key);
                continue;
            };

            page.update_slot(step.slot, left.bounds, left.key);
            if !page.is_full() {
                page.push(right);
                continue;
            }
            let sibling = page.split(right);
            let left = Entry {
                bounds: page.bounds(),
                key: page.max_key(),
                child: NodeId::internal_page(step.page_index),
            };
            let right = Entry {
                bounds: sibling.bounds(),
                key: sibling.max_key(),
                child: NodeId::internal_page(self.internal_pages.len()),
            };
            self.internal_pages.push(sibling);
            split = Some(Split { left, right });
        }

        if let Some(Split { left, right }) = split {
            let mut new_root = InternalPage::new();
            new_root.push(left);
            new_root.push(right);
            self.root = Some(NodeId::internal_page(self.internal_pages.len()));
            self.internal_pages.push(new_root);
        }
    }

    fn insert_default(&mut self, bounds: NodeBounds, key: Key, insert_path: &mut Vec<PathStep>) {
        let Some(root) = self.root else {
            let mut page = LeafPage::new();
            page.push(Entry {
                bounds,
                key,
                child: (),
            });
            self.root = Some(NodeId::leaf_page(self.leaf_pages.len()));
            self.root_bounds = bounds;
            self.root_max_key = key;
            self.leaf_pages.push(page);
            return;
        };
        self.root_bounds = self.root_bounds.union(&bounds);
        self.root_max_key = cmp::max(self.root_max_key, key);

        insert_path.clear();
        let mut node = root;
        let leaf_index = loop {
            match node.page_index() {
                PageIndex::Leaf(page_index) => break page_index,
                PageIndex::Internal(page_index) => {
                    let page = &self.internal_pages[page_index];
                    let slot = page.choose_subtree(&bounds);
                    insert_path.push(PathStep { page_index, slot });
                    node = page.children[slot];
                }
            }
        };

        let mut split = None;
        let leaf_page = &mut self.leaf_pages[leaf_index];
        if let Some(slot) = leaf_page.subsumed_slot(&bounds, key) {
            leaf_page.update_slot(slot, bounds, key);
        } else if !leaf_page.is_full() {
            leaf_page.push(Entry {
                bounds,
                key,
                child: (),
            });
        } else {
            let sibling = leaf_page.split(Entry {
                bounds,
                key,
                child: (),
            });
            let left = Entry {
                bounds: leaf_page.bounds(),
                key: leaf_page.max_key(),
                child: NodeId::leaf_page(leaf_index),
            };
            let right = Entry {
                bounds: sibling.bounds(),
                key: sibling.max_key(),
                child: NodeId::leaf_page(self.leaf_pages.len()),
            };
            self.leaf_pages.push(sibling);
            split = Some(Split { left, right });
        }

        for step in insert_path.iter().rev() {
            let page = &mut self.internal_pages[step.page_index];
            let Some(Split { left, right }) = split.take() else {
                if key <= page.keys[step.slot] && page.lanes.slot_contains(step.slot, &bounds) {
                    break;
                }
                let merged_bounds = page.lanes.get(step.slot).union(&bounds);
                let merged_key = cmp::max(page.keys[step.slot], key);
                page.update_slot(step.slot, merged_bounds, merged_key);
                continue;
            };

            page.update_slot(step.slot, left.bounds, left.key);
            if !page.is_full() {
                page.push(right);
                continue;
            }
            let sibling = page.split(right);
            let left = Entry {
                bounds: page.bounds(),
                key: page.max_key(),
                child: NodeId::internal_page(step.page_index),
            };
            let right = Entry {
                bounds: sibling.bounds(),
                key: sibling.max_key(),
                child: NodeId::internal_page(self.internal_pages.len()),
            };
            self.internal_pages.push(sibling);
            split = Some(Split { left, right });
        }

        if let Some(Split { left, right }) = split {
            let mut new_root = InternalPage::new();
            new_root.push(left);
            new_root.push(right);
            self.root = Some(NodeId::internal_page(self.internal_pages.len()));
            self.internal_pages.push(new_root);
        }
    }
}

impl BoundsTree {
    pub(crate) fn clear(&mut self) {
        for tier in &mut self.tiers {
            tier.clear();
        }
        self.scene_bounds = None;
        self.max_leaf = None;
        self.insert_path.clear();
        self.search_stack.clear();
    }

    pub(crate) fn insert(
        &mut self,
        new_bounds: Rect,
        kind: PrimitiveKind,
        max_shared_kind: PrimitiveKind,
    ) -> DrawOrder {
        let new_bounds = NodeBounds::from_rect(new_bounds);
        let max_intersecting = self.find_max_key(&new_bounds);
        let ordering = match &max_intersecting {
            None => 1,
            Some((max_key, _)) if *max_key <= Key::new(max_key.ordering(), max_shared_kind) => {
                max_key.ordering()
            }
            Some((max_key, _)) => max_key.ordering().saturating_add(1),
        };
        let key = Key::new(ordering, kind);

        if let Some((max_key, winner)) = max_intersecting
            && key <= max_key
            && self.winner_contains(winner, &new_bounds)
        {
            return ordering;
        }

        let is_new_max = match &self.max_leaf {
            None => true,
            Some((_, max_key)) => key >= *max_key,
        };
        if is_new_max {
            self.max_leaf = Some((new_bounds, key));
        }
        let scene_bounds = match &self.scene_bounds {
            None => new_bounds,
            Some(scene_bounds) => scene_bounds.union(&new_bounds),
        };
        self.scene_bounds = Some(scene_bounds);
        let tier = Self::tier_for(&new_bounds, &scene_bounds);
        self.tiers[tier].insert(new_bounds, key, &mut self.insert_path);

        ordering
    }

    #[inline]
    fn tier_for(bounds: &NodeBounds, scene_bounds: &NodeBounds) -> usize {
        let half_perimeter = bounds.heuristic_half_perimeter();
        let scene_half_perimeter = scene_bounds.heuristic_half_perimeter();
        if half_perimeter > scene_half_perimeter * LARGE_TIER_MIN_FRACTION {
            0
        } else if half_perimeter > scene_half_perimeter * MEDIUM_TIER_MIN_FRACTION {
            1
        } else {
            2
        }
    }

    #[inline]
    fn winner_contains(&self, winner: WinnerLocation, inner: &NodeBounds) -> bool {
        match winner {
            WinnerLocation::MaxLeaf => self
                .max_leaf
                .as_ref()
                .is_some_and(|(bounds, _)| bounds.contains(inner)),
            WinnerLocation::Leaf {
                tier,
                page_index,
                slot,
            } => self.tiers[tier].leaf_pages[page_index]
                .lanes
                .slot_contains(slot, inner),
        }
    }

    fn find_max_key(&mut self, query: &NodeBounds) -> Option<(Key, WinnerLocation)> {
        let (global_max_bounds, global_max_key) = self.max_leaf.as_ref()?;
        if global_max_bounds.intersects(query) {
            return Some((*global_max_key, WinnerLocation::MaxLeaf));
        }
        let global_max_key = *global_max_key;

        let mut best = SearchResult {
            key: Key::MIN,
            location: None,
        };
        #[cfg(target_arch = "x86_64")]
        let use_avx2 = simd::has_avx2();
        for (tier_index, tier) in self.tiers.iter().enumerate() {
            #[cfg(target_arch = "x86_64")]
            if use_avx2 {
                // SAFETY: runtime-verified AVX2 support.
                unsafe {
                    tier.search_avx2(
                        tier_index,
                        query,
                        global_max_key,
                        &mut best,
                        &mut self.search_stack,
                    );
                }
                if best.key == global_max_key {
                    break;
                }
                continue;
            }
            tier.search(
                tier_index,
                query,
                global_max_key,
                &mut best,
                &mut self.search_stack,
            );
            if best.key == global_max_key {
                break;
            }
        }
        Some((best.key, best.location?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounds_tree_non_overlapping_and_overlapping_draw_order() {
        let mut tree = BoundsTree::default();
        let a = tree.insert(
            Rect::new(0.0, 0.0, 20.0, 20.0),
            PrimitiveKind::Quad,
            PrimitiveKind::Quad,
        );
        let b = tree.insert(
            Rect::new(40.0, 0.0, 20.0, 20.0),
            PrimitiveKind::Quad,
            PrimitiveKind::Quad,
        );
        let c = tree.insert(
            Rect::new(10.0, 10.0, 20.0, 20.0),
            PrimitiveKind::MonochromeSprite,
            PrimitiveKind::Quad,
        );
        let d = tree.insert(
            Rect::new(12.0, 12.0, 10.0, 10.0),
            PrimitiveKind::Quad,
            PrimitiveKind::Quad,
        );
        assert_eq!(a, 1);
        assert_eq!(b, 1);
        assert_eq!(c, 1);
        assert_eq!(d, 2);

        // Exercise multi-page splits across tiers and verify SIMD matches naive reference.
        tree.clear();
        let mut naive: Vec<(Rect, DrawOrder, PrimitiveKind)> = Vec::new();
        for i in 0..256usize {
            let x = ((i * 37) % 180) as f32;
            let y = ((i * 53) % 140) as f32;
            let w = (12 + (i * 17) % 60) as f32;
            let h = (10 + (i * 29) % 50) as f32;
            let rect = Rect::new(x, y, w, h);
            let kind = match i % 3 {
                0 => PrimitiveKind::Quad,
                1 => PrimitiveKind::Underline,
                _ => PrimitiveKind::MonochromeSprite,
            };
            let got = tree.insert(rect, kind, kind);
            let max_key = naive
                .iter()
                .filter(|(r, _, _)| {
                    r.x < rect.x + rect.width
                        && r.x + r.width > rect.x
                        && r.y < rect.y + rect.height
                        && r.y + r.height > rect.y
                })
                .map(|(_, o, k)| Key::new(*o, *k))
                .max();
            let expected = match max_key {
                None => 1,
                Some(mk) if mk <= Key::new(mk.ordering(), kind) => mk.ordering(),
                Some(mk) => mk.ordering().saturating_add(1),
            };
            assert_eq!(got, expected, "mismatch at insert {i}");
            naive.push((rect, expected, kind));
        }
    }
}
