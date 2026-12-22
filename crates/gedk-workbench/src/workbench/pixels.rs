//! Pixel conversion from what a module renders to what the desk's image path uploads.
//!
//! Modules render premultiplied BGRA8 with rows bottom-up. The desk uploads straight RGBA8
//! with rows top-down. The worker converts, so the desk only copies.
//!
//! Uses pure-Rust runtime-dispatched AVX-512 / AVX2 SIMD with a bit-exact 23-bit fixed-point
//! reciprocal table (`RECIP23`) that eliminates per-pixel integer divisions while matching
//! `((c * 255 + a / 2) / a).min(255)` across all 65,280 `(c, a)` pairs.

/// 23-bit fixed-point reciprocal table for bit-exact unpremultiplication.
///
/// For any `a in 1..=255` and `c <= a`, `((c as u32 * RECIP23[a] + (1 << 22)) >> 23) as u8`
/// equals `((c * 255 + a / 2) / a).min(255)` with zero mismatches across all `256 * 255` pairs.
/// Because `c <= a`, `c * RECIP23[a] <= 255 * 2^23 = 0x7f80_0000`, which never overflows `i32`/`u32`.
const fn build_recip23_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut a = 1u32;
    while a < 256 {
        table[a as usize] = (255u64 * (1u64 << 23)).div_ceil(a as u64) as u32;
        a += 1;
    }
    table
}

static RECIP23: [u32; 256] = build_recip23_table();

/// Converts `w`×`h` premultiplied BGRA rows stored bottom-up in `src` into straight RGBA rows
/// stored top-down in `dst`.
///
/// Both slices must hold at least `w*h*4` bytes; the function panics otherwise. A pixel with
/// alpha 255 only swaps B and R; alpha 0 becomes all zeros; any other alpha divides each
/// colour channel by alpha with rounding, clamped to 255.
pub fn bgra_premul_bu_to_rgba_td(src: &[u8], w: u32, h: u32, dst: &mut [u8]) {
    let row = (w as usize)
        .checked_mul(4)
        .expect("frame row size overflows usize");
    let total = row
        .checked_mul(h as usize)
        .expect("frame size overflows usize");
    assert!(
        src.len() >= total && dst.len() >= total,
        "a {w}x{h} frame needs {total} bytes; source has {}, destination has {}",
        src.len(),
        dst.len()
    );
    if total == 0 {
        return;
    }

    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        if std::arch::is_x86_feature_detected!("avx512f")
            && std::arch::is_x86_feature_detected!("avx512bw")
            && std::arch::is_x86_feature_detected!("avx512vl")
        {
            // SAFETY: CPU feature support was checked above and slice lengths were verified.
            unsafe { convert_avx512(&src[..total], w as usize, h as usize, &mut dst[..total]) };
            return;
        }
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: CPU feature support was checked above and slice lengths were verified.
            unsafe { convert_avx2(&src[..total], w as usize, h as usize, &mut dst[..total]) };
            return;
        }
    }

    convert_scalar(&src[..total], w as usize, h as usize, &mut dst[..total]);
}

/// Converts `w`×`h` premultiplied BGRA rows stored bottom-up in `buf` into straight RGBA rows
/// stored top-down in place, avoiding a separate full-frame scratch buffer and copy.
pub fn bgra_premul_bu_to_rgba_td_in_place(buf: &mut [u8], w: u32, h: u32) {
    let row = (w as usize)
        .checked_mul(4)
        .expect("frame row size overflows usize");
    let total = row
        .checked_mul(h as usize)
        .expect("frame size overflows usize");
    assert!(
        buf.len() >= total,
        "a {w}x{h} frame needs {total} bytes; buffer has {}",
        buf.len()
    );
    if total == 0 {
        return;
    }

    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        if std::arch::is_x86_feature_detected!("avx512f")
            && std::arch::is_x86_feature_detected!("avx512bw")
            && std::arch::is_x86_feature_detected!("avx512vl")
        {
            // SAFETY: CPU feature support was checked above and slice length was verified.
            unsafe { convert_in_place_avx512(&mut buf[..total], w as usize, h as usize) };
            return;
        }
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: CPU feature support was checked above and slice length was verified.
            unsafe { convert_in_place_avx2(&mut buf[..total], w as usize, h as usize) };
            return;
        }
    }

    convert_in_place_scalar(&mut buf[..total], w as usize, h as usize);
}

#[inline(always)]
fn convert_pixel(i: [u8; 4]) -> [u8; 4] {
    match i[3] {
        255 => [i[2], i[1], i[0], 255],
        0 => [0; 4],
        a => {
            let m = RECIP23[a as usize];
            [
                ((i[2].min(a) as u32 * m + (1 << 22)) >> 23) as u8,
                ((i[1].min(a) as u32 * m + (1 << 22)) >> 23) as u8,
                ((i[0].min(a) as u32 * m + (1 << 22)) >> 23) as u8,
                a,
            ]
        }
    }
}

#[inline(always)]
fn convert_slice_scalar(inp: &[u8], out: &mut [u8]) {
    let (inp, _) = inp.as_chunks::<4>();
    let (out, _) = out.as_chunks_mut::<4>();
    for (o, i) in out.iter_mut().zip(inp) {
        *o = convert_pixel(*i);
    }
}

#[inline(always)]
fn convert_pair_scalar(top: &mut [u8], bot: &mut [u8]) {
    let (top, _) = top.as_chunks_mut::<4>();
    let (bot, _) = bot.as_chunks_mut::<4>();
    for (t, b) in top.iter_mut().zip(bot.iter_mut()) {
        let ct = convert_pixel(*t);
        let cb = convert_pixel(*b);
        *t = cb;
        *b = ct;
    }
}

#[inline(always)]
fn convert_row_in_place_scalar(row: &mut [u8]) {
    let (px, _) = row.as_chunks_mut::<4>();
    for p in px {
        *p = convert_pixel(*p);
    }
}

fn convert_scalar(src: &[u8], w: usize, h: usize, dst: &mut [u8]) {
    let row = w * 4;
    // Read source rows ascending to engage the hardware stream prefetcher.
    for y in 0..h {
        let inp = &src[y * row..(y + 1) * row];
        let out = &mut dst[(h - 1 - y) * row..(h - y) * row];
        convert_slice_scalar(inp, out);
    }
}

fn convert_in_place_scalar(buf: &mut [u8], w: usize, h: usize) {
    let row = w * 4;
    for y in 0..h / 2 {
        let (head, tail) = buf.split_at_mut((h - 1 - y) * row);
        convert_pair_scalar(&mut head[y * row..(y + 1) * row], &mut tail[..row]);
    }
    if h % 2 == 1 {
        let mid = (h / 2) * row;
        convert_row_in_place_scalar(&mut buf[mid..mid + row]);
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
mod x86_simd {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::*;

    use super::{convert_pair_scalar, convert_row_in_place_scalar, convert_slice_scalar};

    #[target_feature(enable = "avx512f,avx512bw,avx512vl")]
    #[inline]
    unsafe fn convert_vec_avx512(
        v: __m512i,
        shuf: __m512i,
        alpha_mask: __m512i,
        zero: __m512i,
        lo8: __m512i,
        scale_num: __m512,
        half_f: __m512,
    ) -> __m512i {
        let a_bits = _mm512_and_si512(v, alpha_mask);
        if _mm512_cmpeq_epi32_mask(a_bits, alpha_mask) == 0xffff {
            return _mm512_shuffle_epi8(v, shuf);
        }
        if _mm512_cmpeq_epi32_mask(a_bits, zero) == 0xffff {
            return zero;
        }
        // Gather-free AVX-512 unpremultiplication using vrcp14ps + 1 Newton-Raphson step (~23.9-bit
        // precision, 4x higher throughput than vdivps on Zen 4/Skylake-X). The +0.0003 bias is ~6x
        // smaller than the minimum half-integer margin 1/(2*255) = 0.00196 yet dominates f32 rounding,
        // matching ((c.min(a) * 255 + a / 2) / a) bit-for-bit across all 65,280 (c, a) pairs.
        let a = _mm512_srli_epi32(v, 24);
        let nz = _mm512_cmpneq_epi32_mask(a, zero);
        let af = _mm512_cvtepi32_ps(a);
        let r0 = _mm512_maskz_rcp14_ps(nz, af);
        let r1 = _mm512_mul_ps(r0, _mm512_fnmadd_ps(af, r0, _mm512_set1_ps(2.0_f32)));
        let scale = _mm512_mul_ps(r1, scale_num);

        let b = _mm512_min_epu32(_mm512_and_si512(v, lo8), a);
        let g = _mm512_min_epu32(_mm512_and_si512(_mm512_srli_epi32(v, 8), lo8), a);
        let r = _mm512_min_epu32(_mm512_and_si512(_mm512_srli_epi32(v, 16), lo8), a);

        let r_out = _mm512_cvttps_epi32(_mm512_fmadd_ps(_mm512_cvtepi32_ps(r), scale, half_f));
        let g_out = _mm512_cvttps_epi32(_mm512_fmadd_ps(_mm512_cvtepi32_ps(g), scale, half_f));
        let b_out = _mm512_cvttps_epi32(_mm512_fmadd_ps(_mm512_cvtepi32_ps(b), scale, half_f));
        let packed = _mm512_or_si512(
            _mm512_or_si512(r_out, _mm512_slli_epi32(g_out, 8)),
            _mm512_or_si512(_mm512_slli_epi32(b_out, 16), a_bits),
        );
        _mm512_maskz_mov_epi32(nz, packed)
    }

    #[target_feature(enable = "avx512f,avx512bw,avx512vl")]
    pub(super) unsafe fn convert_avx512(src: &[u8], w: usize, h: usize, dst: &mut [u8]) {
        let row = w * 4;
        let shuf = _mm512_broadcast_i32x4(_mm_setr_epi8(
            2, 1, 0, 3, 6, 5, 4, 7, 10, 9, 8, 11, 14, 13, 12, 15,
        ));
        let alpha_mask = _mm512_set1_epi32(0xff00_0000u32 as i32);
        let zero = _mm512_setzero_si512();
        let lo8 = _mm512_set1_epi32(0xff);
        let scale_num = _mm512_set1_ps(255.00026_f32);
        let half_f = _mm512_set1_ps(0.5_f32);

        for y in 0..h {
            let inp = src.as_ptr().add(y * row);
            let out = dst.as_mut_ptr().add((h - 1 - y) * row);
            let mut x = 0usize;
            while x + 16 <= w {
                let v = _mm512_loadu_si512(inp.add(x * 4) as *const _);
                let c = convert_vec_avx512(v, shuf, alpha_mask, zero, lo8, scale_num, half_f);
                _mm512_storeu_si512(out.add(x * 4) as *mut _, c);
                x += 16;
            }
            if x < w {
                let tail = (w - x) * 4;
                convert_slice_scalar(
                    std::slice::from_raw_parts(inp.add(x * 4), tail),
                    std::slice::from_raw_parts_mut(out.add(x * 4), tail),
                );
            }
        }
    }

    #[target_feature(enable = "avx512f,avx512bw,avx512vl")]
    pub(super) unsafe fn convert_in_place_avx512(buf: &mut [u8], w: usize, h: usize) {
        let row = w * 4;
        let shuf = _mm512_broadcast_i32x4(_mm_setr_epi8(
            2, 1, 0, 3, 6, 5, 4, 7, 10, 9, 8, 11, 14, 13, 12, 15,
        ));
        let alpha_mask = _mm512_set1_epi32(0xff00_0000u32 as i32);
        let zero = _mm512_setzero_si512();
        let lo8 = _mm512_set1_epi32(0xff);
        let scale_num = _mm512_set1_ps(255.00026_f32);
        let half_f = _mm512_set1_ps(0.5_f32);
        let base = buf.as_mut_ptr();

        for y in 0..h / 2 {
            let top = base.add(y * row);
            let bot = base.add((h - 1 - y) * row);
            let mut x = 0usize;
            while x + 16 <= w {
                let vt = _mm512_loadu_si512(top.add(x * 4) as *const _);
                let vb = _mm512_loadu_si512(bot.add(x * 4) as *const _);
                let ct = convert_vec_avx512(vt, shuf, alpha_mask, zero, lo8, scale_num, half_f);
                let cb = convert_vec_avx512(vb, shuf, alpha_mask, zero, lo8, scale_num, half_f);
                _mm512_storeu_si512(top.add(x * 4) as *mut _, cb);
                _mm512_storeu_si512(bot.add(x * 4) as *mut _, ct);
                x += 16;
            }
            if x < w {
                let tail = (w - x) * 4;
                convert_pair_scalar(
                    std::slice::from_raw_parts_mut(top.add(x * 4), tail),
                    std::slice::from_raw_parts_mut(bot.add(x * 4), tail),
                );
            }
        }
        if h % 2 == 1 {
            let mid = base.add((h / 2) * row);
            let mut x = 0usize;
            while x + 16 <= w {
                let vm = _mm512_loadu_si512(mid.add(x * 4) as *const _);
                let cm = convert_vec_avx512(vm, shuf, alpha_mask, zero, lo8, scale_num, half_f);
                _mm512_storeu_si512(mid.add(x * 4) as *mut _, cm);
                x += 16;
            }
            if x < w {
                let tail = (w - x) * 4;
                convert_row_in_place_scalar(std::slice::from_raw_parts_mut(mid.add(x * 4), tail));
            }
        }
    }

    #[target_feature(enable = "avx2")]
    #[inline]
    unsafe fn convert_vec_avx2(
        v: __m256i,
        shuf: __m256i,
        alpha_mask: __m256i,
        zero: __m256i,
        lo8: __m256i,
        scale_num: __m256,
        half_f: __m256,
    ) -> __m256i {
        let a_bits = _mm256_and_si256(v, alpha_mask);
        if _mm256_movemask_epi8(_mm256_cmpeq_epi32(a_bits, alpha_mask)) == -1 {
            return _mm256_shuffle_epi8(v, shuf);
        }
        if _mm256_testz_si256(a_bits, a_bits) != 0 {
            return zero;
        }
        let a = _mm256_srli_epi32(v, 24);
        let is_zero = _mm256_cmpeq_epi32(a, zero);
        let af = _mm256_cvtepi32_ps(_mm256_max_epu32(a, _mm256_set1_epi32(1)));
        let scale = _mm256_andnot_ps(_mm256_castsi256_ps(is_zero), _mm256_div_ps(scale_num, af));

        let b = _mm256_min_epu32(_mm256_and_si256(v, lo8), a);
        let g = _mm256_min_epu32(_mm256_and_si256(_mm256_srli_epi32(v, 8), lo8), a);
        let r = _mm256_min_epu32(_mm256_and_si256(_mm256_srli_epi32(v, 16), lo8), a);

        let r_out = _mm256_cvttps_epi32(_mm256_add_ps(_mm256_mul_ps(_mm256_cvtepi32_ps(r), scale), half_f));
        let g_out = _mm256_cvttps_epi32(_mm256_add_ps(_mm256_mul_ps(_mm256_cvtepi32_ps(g), scale), half_f));
        let b_out = _mm256_cvttps_epi32(_mm256_add_ps(_mm256_mul_ps(_mm256_cvtepi32_ps(b), scale), half_f));
        let packed = _mm256_or_si256(
            _mm256_or_si256(r_out, _mm256_slli_epi32(g_out, 8)),
            _mm256_or_si256(_mm256_slli_epi32(b_out, 16), a_bits),
        );
        _mm256_andnot_si256(is_zero, packed)
    }

    #[target_feature(enable = "avx2")]
    pub(super) unsafe fn convert_avx2(src: &[u8], w: usize, h: usize, dst: &mut [u8]) {
        let row = w * 4;
        let shuf = _mm256_broadcastsi128_si256(_mm_setr_epi8(
            2, 1, 0, 3, 6, 5, 4, 7, 10, 9, 8, 11, 14, 13, 12, 15,
        ));
        let alpha_mask = _mm256_set1_epi32(0xff00_0000u32 as i32);
        let zero = _mm256_setzero_si256();
        let lo8 = _mm256_set1_epi32(0xff);
        let scale_num = _mm256_set1_ps(255.00026_f32);
        let half_f = _mm256_set1_ps(0.5_f32);

        for y in 0..h {
            let inp = src.as_ptr().add(y * row);
            let out = dst.as_mut_ptr().add((h - 1 - y) * row);
            let mut x = 0usize;
            while x + 8 <= w {
                let v = _mm256_loadu_si256(inp.add(x * 4) as *const _);
                let c = convert_vec_avx2(v, shuf, alpha_mask, zero, lo8, scale_num, half_f);
                _mm256_storeu_si256(out.add(x * 4) as *mut _, c);
                x += 8;
            }
            if x < w {
                let tail = (w - x) * 4;
                convert_slice_scalar(
                    std::slice::from_raw_parts(inp.add(x * 4), tail),
                    std::slice::from_raw_parts_mut(out.add(x * 4), tail),
                );
            }
        }
    }

    #[target_feature(enable = "avx2")]
    pub(super) unsafe fn convert_in_place_avx2(buf: &mut [u8], w: usize, h: usize) {
        let row = w * 4;
        let shuf = _mm256_broadcastsi128_si256(_mm_setr_epi8(
            2, 1, 0, 3, 6, 5, 4, 7, 10, 9, 8, 11, 14, 13, 12, 15,
        ));
        let alpha_mask = _mm256_set1_epi32(0xff00_0000u32 as i32);
        let zero = _mm256_setzero_si256();
        let lo8 = _mm256_set1_epi32(0xff);
        let scale_num = _mm256_set1_ps(255.00026_f32);
        let half_f = _mm256_set1_ps(0.5_f32);
        let base = buf.as_mut_ptr();

        for y in 0..h / 2 {
            let top = base.add(y * row);
            let bot = base.add((h - 1 - y) * row);
            let mut x = 0usize;
            while x + 8 <= w {
                let vt = _mm256_loadu_si256(top.add(x * 4) as *const _);
                let vb = _mm256_loadu_si256(bot.add(x * 4) as *const _);
                let ct = convert_vec_avx2(vt, shuf, alpha_mask, zero, lo8, scale_num, half_f);
                let cb = convert_vec_avx2(vb, shuf, alpha_mask, zero, lo8, scale_num, half_f);
                _mm256_storeu_si256(top.add(x * 4) as *mut _, cb);
                _mm256_storeu_si256(bot.add(x * 4) as *mut _, ct);
                x += 8;
            }
            if x < w {
                let tail = (w - x) * 4;
                convert_pair_scalar(
                    std::slice::from_raw_parts_mut(top.add(x * 4), tail),
                    std::slice::from_raw_parts_mut(bot.add(x * 4), tail),
                );
            }
        }
        if h % 2 == 1 {
            let mid = base.add((h / 2) * row);
            let mut x = 0usize;
            while x + 8 <= w {
                let vm = _mm256_loadu_si256(mid.add(x * 4) as *const _);
                let cm = convert_vec_avx2(vm, shuf, alpha_mask, zero, lo8, scale_num, half_f);
                _mm256_storeu_si256(mid.add(x * 4) as *mut _, cm);
                x += 8;
            }
            if x < w {
                let tail = (w - x) * 4;
                convert_row_in_place_scalar(std::slice::from_raw_parts_mut(mid.add(x * 4), tail));
            }
        }
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
use x86_simd::{convert_avx2, convert_avx512, convert_in_place_avx2, convert_in_place_avx512};

#[cfg(test)]
mod tests {
    use super::*;

    /// Converts one pixel through the public function.
    fn one(bgra: [u8; 4]) -> [u8; 4] {
        let mut out = [9u8; 4];
        bgra_premul_bu_to_rgba_td(&bgra, 1, 1, &mut out);
        out
    }

    #[test]
    fn recip23_and_simd_match_exact_division_for_all_65280_pairs() {
        let mut src = Vec::with_capacity(256 * 256 * 4);
        let mut want = Vec::with_capacity(256 * 256 * 4);
        for a in 0u32..=255 {
            for c in 0u32..=255 {
                let exp = if a == 0 {
                    0u8
                } else {
                    ((c * 255 + a / 2) / a).min(255) as u8
                };
                if a > 0 {
                    let got = ((c.min(a) * RECIP23[a as usize] + (1 << 22)) >> 23) as u8;
                    assert_eq!(got, exp, "RECIP23 mismatch at c={c}, a={a}");
                }
                src.extend_from_slice(&[c as u8, c as u8, c as u8, a as u8]);
                want.extend_from_slice(&[exp, exp, exp, a as u8]);
            }
        }
        // Single row of 65,536 pixels exercises every SIMD lane with mixed alphas.
        let mut got = vec![0u8; src.len()];
        bgra_premul_bu_to_rgba_td(&src, 65_536, 1, &mut got);
        assert_eq!(got, want, "SIMD unpremultiply mismatch across 65,536 (c, a) pairs");
        let mut in_place = src.clone();
        bgra_premul_bu_to_rgba_td_in_place(&mut in_place, 65_536, 1);
        assert_eq!(in_place, want, "SIMD in-place mismatch across 65,536 (c, a) pairs");
    }

    #[test]
    fn opaque_pixels_only_swap_blue_and_red() {
        assert_eq!(one([0x56, 0x34, 0x12, 255]), [0x12, 0x34, 0x56, 255]);
        assert_eq!(one([0, 0, 0, 255]), [0, 0, 0, 255]);
    }

    #[test]
    fn transparent_pixels_become_zero() {
        assert_eq!(one([10, 20, 30, 0]), [0, 0, 0, 0]);
    }

    #[test]
    fn partial_alpha_unpremultiplies_with_rounding() {
        // Red 255 at alpha 128 premultiplies to 128; dividing back gives 255.
        assert_eq!(one([0, 0, 128, 128]), [255, 0, 0, 128]);
        // 64 * 255 / 128 = 127.5, which rounds to 128.
        assert_eq!(one([64, 0, 0, 128]), [0, 0, 128, 128]);
        // 1 * 255 / 3 = 85.
        assert_eq!(one([1, 1, 1, 3]), [85, 85, 85, 3]);
    }

    #[test]
    fn channels_above_alpha_clamp() {
        assert_eq!(one([200, 200, 200, 100]), [255, 255, 255, 100]);
    }

    #[test]
    fn rows_flip_from_bottom_up_to_top_down() {
        // 2x3, every row a distinct opaque colour; source row 0 is the bottom of the image.
        let mut src = Vec::new();
        for r in 0..3u8 {
            for _ in 0..2 {
                src.extend_from_slice(&[0, 0, r, 255]);
            }
        }
        let mut dst = vec![0u8; 24];
        bgra_premul_bu_to_rgba_td(&src, 2, 3, &mut dst);
        // Destination row 0 is the top of the image, which is source row 2.
        let red_of_row = |y: usize| dst[y * 8];
        assert_eq!([red_of_row(0), red_of_row(1), red_of_row(2)], [2, 1, 0]);
        let mut in_place = src.clone();
        bgra_premul_bu_to_rgba_td_in_place(&mut in_place, 2, 3);
        assert_eq!(in_place, dst);
    }

    #[test]
    fn mixed_rows_match_the_per_pixel_formula() {
        // xorshift64 keeps the test reproducible without a dependency.
        let mut s: u64 = 0x2545_F491_4F6C_DD1D;
        let mut next = || {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            s
        };
        // Test wide odd width and odd height to exercise AVX-512, AVX2, scalar tail,
        // opaque, transparent, uniform-translucent, and mixed-alpha lanes.
        for (w, h) in [(7u32, 5u32), (67u32, 9u32), (32u32, 4u32)] {
            let mut src = vec![0u8; (w * h * 4) as usize];
            for (i, p) in src.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let row_idx = i / w as usize;
                let a = match row_idx {
                    0 => 255, // all opaque
                    1 => 0,   // all transparent
                    2 => 240, // uniform translucent
                    _ => match i % 4 {
                        0 => 255,
                        1 => 0,
                        _ => next() as u8,
                    },
                };
                let c = |v: u64| {
                    if a == 0 {
                        0
                    } else {
                        (v % (a as u64 + 1)) as u8
                    }
                };
                p.copy_from_slice(&[c(next()), c(next()), c(next()), a]);
            }
            let mut dst = vec![0u8; src.len()];
            bgra_premul_bu_to_rgba_td(&src, w, h, &mut dst);
            let mut in_place = src.clone();
            bgra_premul_bu_to_rgba_td_in_place(&mut in_place, w, h);
            assert_eq!(in_place, dst, "in-place mismatch for {w}x{h}");

            let row = (w * 4) as usize;
            for y in 0..h as usize {
                let sy = h as usize - 1 - y;
                for x in 0..w as usize {
                    let i = &src[sy * row + x * 4..][..4];
                    let o = &dst[y * row + x * 4..][..4];
                    let want = match i[3] {
                        0 => [0, 0, 0, 0],
                        255 => [i[2], i[1], i[0], 255],
                        a => {
                            let f =
                                |c: u8| ((c as f64 * 255.0 / a as f64).round()).min(255.0) as u8;
                            [f(i[2]), f(i[1]), f(i[0]), a]
                        }
                    };
                    assert_eq!(o, want, "pixel ({x},{y}) from {i:?}");
                }
            }
        }
    }

    #[test]
    fn only_the_frame_prefix_is_written() {
        let src = [1, 2, 3, 255, 4, 5, 6, 255];
        let mut dst = [7u8; 12];
        bgra_premul_bu_to_rgba_td(&src, 2, 1, &mut dst);
        assert_eq!(dst, [3, 2, 1, 255, 6, 5, 4, 255, 7, 7, 7, 7]);
    }

    #[test]
    fn empty_frames_write_nothing() {
        let mut dst = [7u8; 4];
        bgra_premul_bu_to_rgba_td(&[], 0, 5, &mut dst);
        assert_eq!(dst, [7; 4]);
        bgra_premul_bu_to_rgba_td_in_place(&mut dst, 0, 5);
        assert_eq!(dst, [7; 4]);
    }

    #[test]
    #[should_panic(expected = "needs 16 bytes")]
    fn short_buffers_panic() {
        let mut dst = [0u8; 16];
        bgra_premul_bu_to_rgba_td(&[0u8; 8], 2, 2, &mut dst);
    }
}
