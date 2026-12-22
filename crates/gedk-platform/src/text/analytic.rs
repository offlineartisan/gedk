//! Analytic nonzero-fill scan conversion, matching HarfBuzz's scalar rasterizer.
//!
//! Bézier subdivision runs in floating point, endpoints use 24.8 fixed point,
//! slopes use 16.16 fixed point, and coverage rounds to the nearest alpha byte
//! via flat intrusive row buckets and SIMD Kogge-Stone prefix-sum sweeps
//! (16-wide + 8-wide AVX2 / 4-wide SSE2 on x86_64, 16-wide + 8-wide + 4-wide
//! NEON on aarch64, and scalar fallback).
//
// Based on the analytic edge-sweep algorithm in HarfBuzz hb-raster-draw.cc.
// Copyright © 2026 Behdad Esfahbod
//
// Permission is hereby granted, without written agreement and without
// license or royalty fees, to use, copy, modify, and distribute this
// software and its documentation for any purpose, provided that the
// above copyright notice and the following two paragraphs appear in
// all copies of this software.
//
// IN NO EVENT SHALL THE COPYRIGHT HOLDER BE LIABLE TO ANY PARTY FOR
// DIRECT, INDIRECT, SPECIAL, INCIDENTAL, OR CONSEQUENTIAL DAMAGES
// ARISING OUT OF THE USE OF THIS SOFTWARE AND ITS DOCUMENTATION, EVEN
// IF THE COPYRIGHT HOLDER HAS BEEN ADVISED OF THE POSSIBILITY OF SUCH
// DAMAGE.
//
// THE COPYRIGHT HOLDER SPECIFICALLY DISCLAIMS ANY WARRANTIES, INCLUDING,
// BUT NOT LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND
// FITNESS FOR A PARTICULAR PURPOSE. THE SOFTWARE PROVIDED HEREUNDER IS
// ON AN "AS IS" BASIS, AND THE COPYRIGHT HOLDER HAS NO OBLIGATION TO
// PROVIDE MAINTENANCE, SUPPORT, UPDATES, ENHANCEMENTS, OR MODIFICATIONS.

pub(super) type Point = [f32; 2];

#[derive(Clone, Copy)]
pub(super) enum Command {
    MoveTo([Point; 1]),
    LineTo([Point; 1]),
    QuadTo([Point; 2]),
    CurveTo([Point; 3]),
    Close,
}
impl Command {
    pub fn points_mut(&mut self) -> &mut [Point] {
        match self {
            Self::MoveTo(p) | Self::LineTo(p) => p,
            Self::QuadTo(p) => p,
            Self::CurveTo(p) => p,
            Self::Close => &mut [],
        }
    }
}

const PIXEL: i32 = 256;
const ANALYTIC_FULL: i32 = 2 * 256 * 256; // 131_072 = 1 << 17
const ANALYTIC_HALF: i32 = ANALYTIC_FULL >> 1; // 65_536

#[derive(Clone, Copy)]
struct Edge {
    low: [i32; 2],
    high: [i32; 2],
    slope: i64,
    wind: i32,
    next_in_bucket: i32,
}

#[cfg(target_arch = "x86_64")]
static AVX2_STATE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

#[cfg(target_arch = "x86_64")]
#[inline(always)]
fn has_avx2() -> bool {
    let state = AVX2_STATE.load(std::sync::atomic::Ordering::Relaxed);
    if state != 0 {
        return state == 2;
    }
    let detected = std::is_x86_feature_detected!("avx2");
    AVX2_STATE.store(
        if detected { 2 } else { 1 },
        std::sync::atomic::Ordering::Relaxed,
    );
    detected
}

#[inline(always)]
fn analytic_scanline_tail(
    cover: &[i32],
    area: &[i32],
    out: &mut [u8],
    mut x: usize,
    mut running: i32,
) {
    let w = out.len();
    while x < w {
        running = running.wrapping_add(cover[x]);
        let raw = (running << 9).wrapping_sub(area[x]);
        let abs_raw = raw.abs();
        let clamped = if abs_raw < ANALYTIC_FULL {
            abs_raw
        } else {
            ANALYTIC_FULL
        };
        out[x] = (((clamped << 8) - clamped + ANALYTIC_HALF) >> 17) as u8;
        x += 1;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn analytic_scanline_sweep_avx2(cover: &[i32], area: &[i32], out: &mut [u8]) {
    use std::arch::x86_64::*;

    let w = out.len();
    let v_full = _mm256_set1_epi32(ANALYTIC_FULL);
    let v_half = _mm256_set1_epi32(ANALYTIC_HALF);
    let cover_p = cover.as_ptr();
    let area_p = area.as_ptr();
    let out_p = out.as_mut_ptr();

    let mut running = 0i32;
    let mut x = 0usize;
    while x + 16 <= w {
        unsafe {
            let mut c0 = _mm256_loadu_si256(cover_p.add(x) as *const __m256i);
            let mut c1 = _mm256_loadu_si256(cover_p.add(x + 8) as *const __m256i);

            c0 = _mm256_add_epi32(c0, _mm256_slli_si256::<4>(c0));
            c1 = _mm256_add_epi32(c1, _mm256_slli_si256::<4>(c1));
            c0 = _mm256_add_epi32(c0, _mm256_slli_si256::<8>(c0));
            c1 = _mm256_add_epi32(c1, _mm256_slli_si256::<8>(c1));

            let carry0 = _mm256_shuffle_epi32::<0xFF>(_mm256_permute2x128_si256::<0x08>(c0, c0));
            let carry1 = _mm256_shuffle_epi32::<0xFF>(_mm256_permute2x128_si256::<0x08>(c1, c1));
            c0 = _mm256_add_epi32(c0, carry0);
            c1 = _mm256_add_epi32(c1, carry1);

            c0 = _mm256_add_epi32(c0, _mm256_set1_epi32(running));
            let c0_end = _mm256_shuffle_epi32::<0xFF>(_mm256_permute2x128_si256::<0x11>(c0, c0));
            c1 = _mm256_add_epi32(c1, c0_end);

            let c1_hi = _mm256_extracti128_si256::<1>(c1);
            running = _mm_cvtsi128_si32(_mm_shuffle_epi32::<0xFF>(c1_hi));

            let a0 = _mm256_loadu_si256(area_p.add(x) as *const __m256i);
            let a1 = _mm256_loadu_si256(area_p.add(x + 8) as *const __m256i);

            let raw0 = _mm256_sub_epi32(_mm256_slli_epi32::<9>(c0), a0);
            let raw1 = _mm256_sub_epi32(_mm256_slli_epi32::<9>(c1), a1);
            let cl0 = _mm256_min_epi32(_mm256_abs_epi32(raw0), v_full);
            let cl1 = _mm256_min_epi32(_mm256_abs_epi32(raw1), v_full);
            let prod0 = _mm256_sub_epi32(_mm256_slli_epi32::<8>(cl0), cl0);
            let prod1 = _mm256_sub_epi32(_mm256_slli_epi32::<8>(cl1), cl1);
            let alpha0 = _mm256_srli_epi32::<17>(_mm256_add_epi32(prod0, v_half));
            let alpha1 = _mm256_srli_epi32::<17>(_mm256_add_epi32(prod1, v_half));

            let p16 = _mm256_permute4x64_epi64::<0xD8>(_mm256_packus_epi32(alpha0, alpha1));
            let p8 = _mm_packus_epi16(
                _mm256_castsi256_si128(p16),
                _mm256_extracti128_si256::<1>(p16),
            );
            _mm_storeu_si128(out_p.add(x) as *mut __m128i, p8);
        }
        x += 16;
    }

    // 8-wide step so standard 8-15 px wide UI glyphs execute in SIMD.
    if x + 8 <= w {
        unsafe {
            let mut c0 = _mm256_loadu_si256(cover_p.add(x) as *const __m256i);
            c0 = _mm256_add_epi32(c0, _mm256_slli_si256::<4>(c0));
            c0 = _mm256_add_epi32(c0, _mm256_slli_si256::<8>(c0));
            let carry0 = _mm256_shuffle_epi32::<0xFF>(_mm256_permute2x128_si256::<0x08>(c0, c0));
            c0 = _mm256_add_epi32(c0, carry0);
            c0 = _mm256_add_epi32(c0, _mm256_set1_epi32(running));

            let c0_hi = _mm256_extracti128_si256::<1>(c0);
            running = _mm_cvtsi128_si32(_mm_shuffle_epi32::<0xFF>(c0_hi));

            let a0 = _mm256_loadu_si256(area_p.add(x) as *const __m256i);
            let raw0 = _mm256_sub_epi32(_mm256_slli_epi32::<9>(c0), a0);
            let cl0 = _mm256_min_epi32(_mm256_abs_epi32(raw0), v_full);
            let prod0 = _mm256_sub_epi32(_mm256_slli_epi32::<8>(cl0), cl0);
            let alpha0 = _mm256_srli_epi32::<17>(_mm256_add_epi32(prod0, v_half));

            let lo = _mm256_castsi256_si128(alpha0);
            let hi = _mm256_extracti128_si256::<1>(alpha0);
            let p16 = _mm_packs_epi32(lo, hi);
            let p8 = _mm_packus_epi16(p16, p16);
            _mm_storel_epi64(out_p.add(x) as *mut __m128i, p8);
        }
        x += 8;
    }

    if x < w {
        analytic_scanline_tail(cover, area, out, x, running);
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse2")]
unsafe fn analytic_scanline_sweep_sse2(cover: &[i32], area: &[i32], out: &mut [u8]) {
    use std::arch::x86_64::*;

    #[target_feature(enable = "sse2")]
    #[inline]
    unsafe fn prefix4(mut v: __m128i) -> __m128i {
        v = _mm_add_epi32(v, _mm_slli_si128::<4>(v));
        _mm_add_epi32(v, _mm_slli_si128::<8>(v))
    }

    #[target_feature(enable = "sse2")]
    #[inline]
    unsafe fn cov_to_u8_4(c: __m128i, a: __m128i, v_full: __m128i, v_half: __m128i) -> __m128i {
        let raw = _mm_sub_epi32(_mm_slli_epi32::<9>(c), a);
        let sign = _mm_srai_epi32::<31>(raw);
        let abs_v = _mm_sub_epi32(_mm_xor_si128(raw, sign), sign);
        let gt = _mm_cmpgt_epi32(abs_v, v_full);
        let cl = _mm_or_si128(_mm_and_si128(gt, v_full), _mm_andnot_si128(gt, abs_v));
        let prod = _mm_sub_epi32(_mm_slli_epi32::<8>(cl), cl);
        _mm_srli_epi32::<17>(_mm_add_epi32(prod, v_half))
    }

    let w = out.len();
    let v_full = _mm_set1_epi32(ANALYTIC_FULL);
    let v_half = _mm_set1_epi32(ANALYTIC_HALF);
    let cover_p = cover.as_ptr();
    let area_p = area.as_ptr();
    let out_p = out.as_mut_ptr();

    let mut running = 0i32;
    let mut x = 0usize;
    while x + 16 <= w {
        unsafe {
            let mut c0 = prefix4(_mm_loadu_si128(cover_p.add(x) as *const __m128i));
            let mut c1 = prefix4(_mm_loadu_si128(cover_p.add(x + 4) as *const __m128i));
            let mut c2 = prefix4(_mm_loadu_si128(cover_p.add(x + 8) as *const __m128i));
            let mut c3 = prefix4(_mm_loadu_si128(cover_p.add(x + 12) as *const __m128i));

            c0 = _mm_add_epi32(c0, _mm_set1_epi32(running));
            c1 = _mm_add_epi32(c1, _mm_shuffle_epi32::<0xFF>(c0));
            c2 = _mm_add_epi32(c2, _mm_shuffle_epi32::<0xFF>(c1));
            c3 = _mm_add_epi32(c3, _mm_shuffle_epi32::<0xFF>(c2));
            running = _mm_cvtsi128_si32(_mm_shuffle_epi32::<0xFF>(c3));

            let a0 = cov_to_u8_4(
                c0,
                _mm_loadu_si128(area_p.add(x) as *const __m128i),
                v_full,
                v_half,
            );
            let a1 = cov_to_u8_4(
                c1,
                _mm_loadu_si128(area_p.add(x + 4) as *const __m128i),
                v_full,
                v_half,
            );
            let a2 = cov_to_u8_4(
                c2,
                _mm_loadu_si128(area_p.add(x + 8) as *const __m128i),
                v_full,
                v_half,
            );
            let a3 = cov_to_u8_4(
                c3,
                _mm_loadu_si128(area_p.add(x + 12) as *const __m128i),
                v_full,
                v_half,
            );

            let p16_lo = _mm_packs_epi32(a0, a1);
            let p16_hi = _mm_packs_epi32(a2, a3);
            let p8 = _mm_packus_epi16(p16_lo, p16_hi);
            _mm_storeu_si128(out_p.add(x) as *mut __m128i, p8);
        }
        x += 16;
    }

    while x + 4 <= w {
        unsafe {
            let mut c0 = prefix4(_mm_loadu_si128(cover_p.add(x) as *const __m128i));
            c0 = _mm_add_epi32(c0, _mm_set1_epi32(running));
            running = _mm_cvtsi128_si32(_mm_shuffle_epi32::<0xFF>(c0));
            let a0 = cov_to_u8_4(
                c0,
                _mm_loadu_si128(area_p.add(x) as *const __m128i),
                v_full,
                v_half,
            );
            let p16 = _mm_packs_epi32(a0, a0);
            let p8 = _mm_packus_epi16(p16, p16);
            let packed = _mm_cvtsi128_si32(p8) as u32;
            std::ptr::copy_nonoverlapping(packed.to_ne_bytes().as_ptr(), out_p.add(x), 4);
        }
        x += 4;
    }

    if x < w {
        analytic_scanline_tail(cover, area, out, x, running);
    }
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn analytic_scanline_sweep_neon(cover: &[i32], area: &[i32], out: &mut [u8]) {
    use std::arch::aarch64::*;

    #[target_feature(enable = "neon")]
    #[inline]
    unsafe fn prefix4(v: int32x4_t, zero: int32x4_t) -> int32x4_t {
        let s1 = vaddq_s32(v, vextq_s32::<3>(zero, v));
        vaddq_s32(s1, vextq_s32::<2>(zero, s1))
    }

    #[target_feature(enable = "neon")]
    #[inline]
    unsafe fn cov_to_u16_4(
        c: int32x4_t,
        a: int32x4_t,
        v_full: int32x4_t,
        v_half: int32x4_t,
    ) -> uint16x4_t {
        let raw = vsubq_s32(vshlq_n_s32::<9>(c), a);
        let cl = vminq_s32(vabsq_s32(raw), v_full);
        let prod = vsubq_s32(vshlq_n_s32::<8>(cl), cl);
        let alpha = vshrq_n_s32::<17>(vaddq_s32(prod, v_half));
        vqmovun_s32(alpha)
    }

    let w = out.len();
    let zero = vdupq_n_s32(0);
    let v_full = vdupq_n_s32(ANALYTIC_FULL);
    let v_half = vdupq_n_s32(ANALYTIC_HALF);
    let cover_p = cover.as_ptr();
    let area_p = area.as_ptr();
    let out_p = out.as_mut_ptr();

    let mut running = 0i32;
    let mut x = 0usize;
    while x + 16 <= w {
        unsafe {
            let mut c0 = prefix4(vld1q_s32(cover_p.add(x)), zero);
            let mut c1 = prefix4(vld1q_s32(cover_p.add(x + 4)), zero);
            let mut c2 = prefix4(vld1q_s32(cover_p.add(x + 8)), zero);
            let mut c3 = prefix4(vld1q_s32(cover_p.add(x + 12)), zero);

            c0 = vaddq_s32(c0, vdupq_n_s32(running));
            c1 = vaddq_s32(c1, vdupq_laneq_s32::<3>(c0));
            c2 = vaddq_s32(c2, vdupq_laneq_s32::<3>(c1));
            c3 = vaddq_s32(c3, vdupq_laneq_s32::<3>(c2));
            running = vgetq_lane_s32::<3>(c3);

            let a0 = cov_to_u16_4(c0, vld1q_s32(area_p.add(x)), v_full, v_half);
            let a1 = cov_to_u16_4(c1, vld1q_s32(area_p.add(x + 4)), v_full, v_half);
            let a2 = cov_to_u16_4(c2, vld1q_s32(area_p.add(x + 8)), v_full, v_half);
            let a3 = cov_to_u16_4(c3, vld1q_s32(area_p.add(x + 12)), v_full, v_half);

            let lo = vqmovn_u16(vcombine_u16(a0, a1));
            let hi = vqmovn_u16(vcombine_u16(a2, a3));
            vst1q_u8(out_p.add(x), vcombine_u8(lo, hi));
        }
        x += 16;
    }

    if x + 8 <= w {
        unsafe {
            let mut c0 = prefix4(vld1q_s32(cover_p.add(x)), zero);
            let mut c1 = prefix4(vld1q_s32(cover_p.add(x + 4)), zero);
            c0 = vaddq_s32(c0, vdupq_n_s32(running));
            c1 = vaddq_s32(c1, vdupq_laneq_s32::<3>(c0));
            running = vgetq_lane_s32::<3>(c1);
            let a0 = cov_to_u16_4(c0, vld1q_s32(area_p.add(x)), v_full, v_half);
            let a1 = cov_to_u16_4(c1, vld1q_s32(area_p.add(x + 4)), v_full, v_half);
            let lo = vqmovn_u16(vcombine_u16(a0, a1));
            vst1_u8(out_p.add(x), lo);
        }
        x += 8;
    }

    if x < w {
        analytic_scanline_tail(cover, area, out, x, running);
    }
}

#[inline]
fn analytic_scanline_sweep(cover: &[i32], area: &[i32], out: &mut [u8]) {
    let w = out.len();
    debug_assert!(cover.len() >= w && area.len() >= w);
    if w < 8 {
        analytic_scanline_tail(cover, area, out, 0, 0);
        return;
    }
    #[cfg(target_arch = "x86_64")]
    {
        if has_avx2() {
            // SAFETY: runtime-verified AVX2 support and slice lengths verified above.
            unsafe { analytic_scanline_sweep_avx2(cover, area, out) };
        } else {
            // SAFETY: SSE2 is baseline on x86_64 and slice lengths verified above.
            unsafe { analytic_scanline_sweep_sse2(cover, area, out) };
        }
    }
    #[cfg(target_arch = "aarch64")]
    {
        // SAFETY: NEON is baseline on aarch64 and slice lengths verified above.
        unsafe { analytic_scanline_sweep_neon(cover, area, out) };
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    {
        analytic_scanline_tail(cover, area, out, 0, 0);
    }
}

// HarfBuzz's half rounding goes toward positive infinity, including negative ties.
fn endpoint(v: f32) -> i32 {
    (f64::from(v * PIXEL as f32) + 0.5).floor() as i32
}

fn emit(edges: &mut Vec<Edge>, a: Point, b: Point) {
    let (mut low, mut high) = (a.map(endpoint), b.map(endpoint));
    if low[1] == high[1] {
        return;
    }
    let wind = if low[1] < high[1] { 1 } else { -1 };
    if wind < 0 {
        std::mem::swap(&mut low, &mut high);
    }
    let slope = ((i64::from(high[0]) - i64::from(low[0])) * 65536)
        / (i64::from(high[1]) - i64::from(low[1]));
    edges.push(Edge {
        low,
        high,
        slope,
        wind,
        next_in_bucket: -1,
    });
}

// Iterative de Casteljau subdivision keeps both stack size and recursion depth bounded.
fn flatten<const N: usize>(edges: &mut Vec<Edge>, mut p: [Point; N]) {
    let mut stack = [([[0.; 2]; N], 0u8); 16];
    let (mut top, mut depth) = (0, 0);
    loop {
        let flat = depth == 16
            || (0..2).all(|axis| {
                if N == 3 {
                    (p[0][axis] + p[2][axis] - 2. * p[1][axis]).abs() <= 0.25
                } else {
                    (2. * p[0][axis] - 3. * p[1][axis] + p[3][axis]).abs() <= 0.5
                        && (p[0][axis] - 3. * p[2][axis] + 2. * p[3][axis]).abs() <= 0.5
                }
            });
        if flat {
            emit(edges, p[0], p[N - 1]);
            if top == 0 {
                return;
            }
            top -= 1;
            (p, depth) = stack[top];
            continue;
        }
        let mut left = p;
        let mut right = p;
        for level in 1..N {
            for i in 0..N - level {
                p[i] = [(p[i][0] + p[i + 1][0]) * 0.5, (p[i][1] + p[i + 1][1]) * 0.5];
            }
            left[level] = p[0];
            right[N - 1 - level] = p[N - 1 - level];
        }
        stack[top] = (right, depth + 1);
        top += 1;
        p = left;
        depth += 1;
    }
}

/// Reuses flat edge storage, intrusive linked-list row buckets, active edge indexes,
/// and 32-bit coverage accumulators for SIMD Kogge-Stone scanline sweeps.
#[derive(Default)]
pub(in crate::text) struct Scratch {
    edges: Vec<Edge>,
    area: Vec<i32>,
    cover: Vec<i32>,
    bucket_head: Vec<i32>,
    active: Vec<u32>,
}

impl Scratch {
    /// Input is baseline-relative Y-up; output rows are top-to-bottom at `origin` in Y-down space.
    pub(super) fn render(
        &mut self,
        commands: &[Command],
        origin: [i32; 2],
        width: u32,
        height: u32,
    ) -> Vec<u8> {
        self.edges.clear();
        let screen = |p: Point| [p[0], -p[1]];
        let (mut current, mut start, mut open) = ([0.; 2], [0.; 2], false);
        for command in commands {
            match *command {
                Command::MoveTo([p]) => {
                    if open {
                        emit(&mut self.edges, screen(current), screen(start));
                    }
                    current = p;
                    start = p;
                    open = true;
                }
                Command::LineTo([p]) => {
                    emit(&mut self.edges, screen(current), screen(p));
                    current = p;
                }
                Command::QuadTo([control, p]) => {
                    flatten(
                        &mut self.edges,
                        [screen(current), screen(control), screen(p)],
                    );
                    current = p;
                }
                Command::CurveTo([a, b, p]) => {
                    flatten(
                        &mut self.edges,
                        [screen(current), screen(a), screen(b), screen(p)],
                    );
                    current = p;
                }
                Command::Close => {
                    if open {
                        emit(&mut self.edges, screen(current), screen(start));
                    }
                    current = start;
                    open = false;
                }
            }
        }
        if open {
            emit(&mut self.edges, screen(current), screen(start));
        }
        let (w, h) = (width as usize, height as usize);
        let mut alpha = vec![0; w * h];
        if w == 0 || h == 0 {
            return alpha;
        }
        self.area.resize(w, 0);
        self.cover.resize(w, 0);
        self.bucket_head.resize(h, -1);
        self.bucket_head[..h].fill(-1);
        for i in 0..self.edges.len() {
            let row = ((self.edges[i].low[1] >> 8) - origin[1]).max(0) as usize;
            if row < h {
                self.edges[i].next_in_bucket = self.bucket_head[row];
                self.bucket_head[row] = i as i32;
            }
        }
        self.active.clear();
        for row in 0..h {
            let y_top = (origin[1] + row as i32) * PIXEL;
            let y_bottom = y_top + PIXEL;
            let mut eidx = self.bucket_head[row];
            while eidx >= 0 {
                let ue = eidx as u32;
                self.active.push(ue);
                eidx = self.edges[ue as usize].next_in_bucket;
            }
            self.area[..w].fill(0);
            self.cover[..w].fill(0);

            // Single-pass in-place active-edge compaction + rasterization
            let mut write_pos = 0usize;
            for read_pos in 0..self.active.len() {
                let ei = self.active[read_pos];
                let edge = self.edges[ei as usize];
                if edge.high[1] <= y_top {
                    continue;
                }
                self.active[write_pos] = ei;
                write_pos += 1;

                let y0 = edge.low[1].max(y_top);
                let y1 = edge.high[1].min(y_bottom);
                if y0 >= y1 {
                    continue;
                }
                let at_x = |y| {
                    (i64::from(edge.low[0]) + ((i64::from(y - edge.low[1]) * edge.slope) >> 16))
                        as i32
                };
                let (x0, x1) = (at_x(y0), at_x(y1));
                let (fy0, fy1) = (y0 - y_top, y1 - y_top);
                let (col0, col1) = (x0 >> 8, x1 >> 8);
                let (fx0, fx1) = (x0 & 255, x1 & 255);
                let mut cell = |col: i32, a: i32, b: i32, c: i32, d: i32| {
                    let col = col - origin[0];
                    let dy = (d - b) * edge.wind;
                    if col < 0 {
                        self.cover[0] = self.cover[0].wrapping_add(dy);
                    } else if (col as usize) < w {
                        let ucol = col as usize;
                        self.area[ucol] = self.area[ucol].wrapping_add((a + c) * dy);
                        self.cover[ucol] = self.cover[ucol].wrapping_add(dy);
                    }
                };
                if col0 == col1 {
                    cell(col0, fx0, fy0, fx1, fy1);
                    continue;
                }
                let dx = i64::from(x1) - i64::from(x0);
                let dy = i64::from(fy1 - fy0);
                let step = (i64::from(PIXEL) * dy / dx) as i32;
                let boundary = if dx > 0 {
                    (col0 + 1) * PIXEL
                } else {
                    col0 * PIXEL
                };
                let mut fy = fy0 + ((i64::from(boundary - x0) * dy) / dx) as i32;
                if dx > 0 {
                    cell(col0, fx0, fy0, PIXEL, fy);
                    for col in col0 + 1..col1 {
                        cell(col, 0, fy, PIXEL, fy + step);
                        fy += step;
                    }
                    cell(col1, 0, fy, fx1, fy1);
                } else {
                    cell(col0, fx0, fy0, 0, fy);
                    for col in (col1 + 1..col0).rev() {
                        cell(col, PIXEL, fy, 0, fy - step);
                        fy -= step;
                    }
                    cell(col1, PIXEL, fy, fx1, fy1);
                }
            }
            self.active.truncate(write_pos);

            analytic_scanline_sweep(
                &self.cover[..w],
                &self.area[..w],
                &mut alpha[row * w..(row + 1) * w],
            );
        }
        alpha
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn rectangle(left: f32, bottom: f32, right: f32, top: f32) -> Vec<Command> {
        vec![
            Command::MoveTo([[left, bottom]]),
            Command::LineTo([[right, bottom]]),
            Command::LineTo([[right, top]]),
            Command::LineTo([[left, top]]),
            Command::Close,
        ]
    }
    #[test]
    fn low_coverage_rounds_up_at_the_native_boundary() {
        let mut scratch = Scratch::default();
        assert_eq!(
            scratch.render(&rectangle(0., -0.5, 1. / 256., 0.), [0, 0], 1, 1),
            [0]
        );
        assert_eq!(
            scratch.render(&rectangle(0., -129. / 256., 1. / 256., 0.), [0, 0], 1, 1),
            [1]
        );
        assert_eq!(endpoint(-0.5 / 256.), 0);
        assert_eq!(endpoint(0.5 / 256.), 1);
    }
    #[test]
    fn nonzero_holes_clipping_and_scratch_reuse() {
        let mut scratch = Scratch::default();
        let mut path = rectangle(-20., -3., 4., 0.);
        let mut hole = rectangle(1., -2., 3., -1.);
        hole = vec![hole[0], hole[3], hole[2], hole[1], Command::Close];
        path.extend(hole);
        assert_eq!(
            scratch.render(&path, [0, 0], 4, 3),
            [255, 255, 255, 255, 255, 0, 0, 255, 255, 255, 255, 255]
        );
        assert_eq!(scratch.render(&[], [0, 0], 4, 3), [0; 12]);
        assert!(scratch.render(&path, [0, 0], 0, 3).is_empty());
    }
    #[test]
    fn wide_simd_kogge_stone_scanline_matches_exact_coverage() {
        // Verify 16-wide + 8-wide + tail SIMD paths across 8-15 px UI glyphs and wide glyphs.
        for &w in &[8usize, 10, 13, 15, 16, 24, 37, 64] {
            let mut cover = vec![0i32; w];
            let mut area = vec![0i32; w];
            for x in 0..w {
                cover[x] = ((x as i32 * 37) % 19) - 9;
                area[x] = ((x as i32 * 101) % 65536) - 32768;
            }
            let mut simd_out = vec![0u8; w];
            let mut scalar_out = vec![0u8; w];
            analytic_scanline_sweep(&cover, &area, &mut simd_out);
            analytic_scanline_tail(&cover, &area, &mut scalar_out, 0, 0);
            assert_eq!(simd_out, scalar_out, "SIMD/scalar mismatch at width {w}");
        }

        let mut scratch = Scratch::default();
        let rect = rectangle(2.25, -20.0, 34.75, -1.0);
        let alpha = scratch.render(&rect, [0, 0], 37, 22);
        assert_eq!(alpha.len(), 37 * 22);
        assert_eq!(alpha[5 * 37 + 1], 0);
        assert_eq!(alpha[5 * 37 + 2], 191);
        assert_eq!(alpha[5 * 37 + 16], 255);
        assert_eq!(alpha[5 * 37 + 34], 191);
        assert_eq!(alpha[5 * 37 + 35], 0);
    }
}
