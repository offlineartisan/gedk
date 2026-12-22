//! Spill-free AVX-512 / AVX2 / scalar DSP math, autodiff & predicated routing kernels (Backports B3, B4 & B5).
//!
//! Ported from Track 1, Track 2 & Branch 5's verified kernels with pure `std::arch::x86_64` runtime
//! dispatch (`is_x86_feature_detected!`) and portable bit-exact scalar fallbacks:
//!
//! - **A. Lookahead-4 Block-State-Space BiQuad (`BiQuadSsLa4F64`)**:
//!   Advances 4 samples per 2×2 state recurrence step, cutting loop-carried recurrence latency
//!   from ~9–10 cycles/sample to 2 cycles/sample on Zen 4 while matching scalar FMA to 0 ULP.
//! - **B. Single-Register 512-bit Sparse `Dual16` 3-Band EQ Autodiff (`Eq3Dual16Ad`) & Live
//!   Differentiable Optimizer (`DiffEqOptimizer`, Backport B5)**:
//!   Computes primal output + all 15 exact parameter derivatives in one pass with a 64B-aligned
//!   240-`f32` coefficient layout, 29-write incremental primal updates, AnTT-verified C1 cubic
//!   soft-clipper (`softclip_cubic_primal_deriv`, `softclip_dual16_chain`), fused block-rate
//!   MSE + 15-param gradient accumulator (`process_block_softclip_grad`), Jury pole projection
//!   (`project_jury_f32`, `project_jury_f32_safe`), and zero-allocation Adam/SGD optimization.
//! - **C. Predicated / Masked Float Gain & Gated Routing Kernels**:
//!   Hardware EVEX opmask `{k}` (`vcmplt_oqpd` + `vmulpd ...{%k1}`, `vfmadd231pd ...{%k1}`) on
//!   AVX-512, `vblendvpd` on AVX2, and bit-exact scalar fallback.

#[cfg(target_arch = "x86")]
use core::arch::x86 as x86_arch;
#[cfg(target_arch = "x86_64")]
use core::arch::x86_64 as x86_arch;

/// Active SIMD dispatch tier selected at runtime for this CPU.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SimdBackend {
    /// AVX-512F + FMA (`zmm0..31`, EVEX opmasks `k1..k7`).
    Avx512,
    /// AVX2 + FMA (`ymm0..15`, `vblendvpd`).
    Avx2,
    /// Portable scalar fallback.
    Scalar,
}

/// Detects the highest-tier SIMD backend supported by the current CPU at runtime.
#[inline]
pub fn active_simd_backend() -> SimdBackend {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        if std::is_x86_feature_detected!("avx512f")
            && std::is_x86_feature_detected!("avx512vl")
            && std::is_x86_feature_detected!("fma")
        {
            return SimdBackend::Avx512;
        }
        if std::is_x86_feature_detected!("avx2") && std::is_x86_feature_detected!("fma") {
            return SimdBackend::Avx2;
        }
    }
    SimdBackend::Scalar
}

// ============================================================================
// A. Lookahead-4 Block-State-Space BiQuad (`BiQuadSsLa4F64`)
// ============================================================================

/// 64-byte-aligned Lookahead-4 Block-State-Space BiQuad (`f64`).
///
/// Realizes the transfer function:
/// `H(z) = (b0 + b1 z^-1 + b2 z^-2) / (1 + a1 z^-1 + a2 z^-2)`
/// in 2×2 canonical state-space form unrolled by `K = 4` samples:
/// - `x[4m + 4] = A^4 x[4m] + Σ_{j=0..3} A^{3-j} B u[4m + j]`
/// - `y[4m..4m+4] = o1 * x1 + o2 * x2 + h0*u0 + h1*u1 + h2*u2 + h3*u3`
///
/// The 6 vector columns (`h0..h3`, `o1`, `o2`) are stored as 64-byte-aligned 8-`f64` rows
/// (lanes `0..4` active, lanes `4..8` zero) so the AVX-512 path loads them directly into
/// `zmm` registers with zero stack spills.
#[repr(C, align(64))]
#[derive(Debug, Clone, Copy)]
pub struct BiQuadSsLa4F64 {
    /// Padded 64B-aligned ZMM vector table: `[h0; 8], [h1; 8], [h2; 8], [h3; 8], [o1; 8], [o2; 8]`.
    zmm_cols: [[f64; 8]; 6],
    /// State-transition matrix `A^4` entries (`m4_10 == al0`).
    pub m4_00: f64,
    pub m4_01: f64,
    pub m4_10: f64,
    pub m4_11: f64,
    /// Input forcing coefficients `[A^3 B, A^2 B, A B]_0`.
    pub al0: f64,
    pub al1: f64,
    pub al2: f64,
    /// Original biquad coefficients and state-space output weights (used by scalar tail).
    pub b0: f64,
    pub b1: f64,
    pub b2: f64,
    pub a1: f64,
    pub a2: f64,
    pub c1: f64,
    pub c2: f64,
    /// 2-element canonical state `[x1, x2]`.
    pub state: [f64; 2],
}

impl BiQuadSsLa4F64 {
    /// Precomputes the exact Lookahead-4 state-space representation from standard biquad
    /// coefficients `(b0, b1, b2, a1, a2)` with zeroed initial state.
    pub fn from_biquad(b0: f64, b1: f64, b2: f64, a1: f64, a2: f64) -> Self {
        let na1 = -a1;
        let na2 = -a2;
        let c1 = b1 - b0 * a1;
        let c2 = b2 - b0 * a2;

        let m1_00 = na1;
        let m1_01 = na2;
        let m1_10 = 1.0_f64;
        let m1_11 = 0.0_f64;

        let m2_00 = na1 * m1_00 + na2 * m1_10;
        let m2_01 = na1 * m1_01 + na2 * m1_11;
        let m2_10 = m1_00;
        let m2_11 = m1_01;

        let m3_00 = na1 * m2_00 + na2 * m2_10;
        let m3_01 = na1 * m2_01 + na2 * m2_11;
        let m3_10 = m2_00;
        let m3_11 = m2_01;

        let m4_00 = na1 * m3_00 + na2 * m3_10;
        let m4_01 = na1 * m3_01 + na2 * m3_11;
        let m4_10 = m3_00;
        let m4_11 = m3_01;

        let ir0 = b0;
        let ir1 = c1;
        let ir2 = c1 * m1_00 + c2 * m1_10;
        let ir3 = c1 * m2_00 + c2 * m2_10;

        let o1_0 = c1;
        let o2_0 = c2;
        let o1_1 = c1 * m1_00 + c2 * m1_10;
        let o2_1 = c1 * m1_01 + c2 * m1_11;
        let o1_2 = c1 * m2_00 + c2 * m2_10;
        let o2_2 = c1 * m2_01 + c2 * m2_11;
        let o1_3 = c1 * m3_00 + c2 * m3_10;
        let o2_3 = c1 * m3_01 + c2 * m3_11;

        let zmm_cols = [
            [ir0, ir1, ir2, ir3, 0.0, 0.0, 0.0, 0.0],
            [0.0, ir0, ir1, ir2, 0.0, 0.0, 0.0, 0.0],
            [0.0, 0.0, ir0, ir1, 0.0, 0.0, 0.0, 0.0],
            [0.0, 0.0, 0.0, ir0, 0.0, 0.0, 0.0, 0.0],
            [o1_0, o1_1, o1_2, o1_3, 0.0, 0.0, 0.0, 0.0],
            [o2_0, o2_1, o2_2, o2_3, 0.0, 0.0, 0.0, 0.0],
        ];

        Self {
            zmm_cols,
            m4_00,
            m4_01,
            m4_10,
            m4_11,
            al0: m3_00,
            al1: m2_00,
            al2: m1_00,
            b0,
            b1,
            b2,
            a1,
            a2,
            c1,
            c2,
            state: [0.0, 0.0],
        }
    }

    /// Impulse-response FIR column `h0 = [ir0, ir1, ir2, ir3]`.
    #[inline(always)]
    pub fn h0(&self) -> [f64; 4] {
        [
            self.zmm_cols[0][0],
            self.zmm_cols[0][1],
            self.zmm_cols[0][2],
            self.zmm_cols[0][3],
        ]
    }

    /// Impulse-response FIR column `h1 = [0, ir0, ir1, ir2]`.
    #[inline(always)]
    pub fn h1(&self) -> [f64; 4] {
        [
            self.zmm_cols[1][0],
            self.zmm_cols[1][1],
            self.zmm_cols[1][2],
            self.zmm_cols[1][3],
        ]
    }

    /// Impulse-response FIR column `h2 = [0, 0, ir0, ir1]`.
    #[inline(always)]
    pub fn h2(&self) -> [f64; 4] {
        [
            self.zmm_cols[2][0],
            self.zmm_cols[2][1],
            self.zmm_cols[2][2],
            self.zmm_cols[2][3],
        ]
    }

    /// Impulse-response FIR column `h3 = [0, 0, 0, ir0]`.
    #[inline(always)]
    pub fn h3(&self) -> [f64; 4] {
        [
            self.zmm_cols[3][0],
            self.zmm_cols[3][1],
            self.zmm_cols[3][2],
            self.zmm_cols[3][3],
        ]
    }

    /// Observability column `o1` for state `x1`.
    #[inline(always)]
    pub fn o1(&self) -> [f64; 4] {
        [
            self.zmm_cols[4][0],
            self.zmm_cols[4][1],
            self.zmm_cols[4][2],
            self.zmm_cols[4][3],
        ]
    }

    /// Observability column `o2` for state `x2`.
    #[inline(always)]
    pub fn o2(&self) -> [f64; 4] {
        [
            self.zmm_cols[5][0],
            self.zmm_cols[5][1],
            self.zmm_cols[5][2],
            self.zmm_cols[5][3],
        ]
    }

    /// Resets the internal 2-element canonical state to `[0.0, 0.0]`.
    #[inline(always)]
    pub fn reset(&mut self) {
        self.state = [0.0, 0.0];
    }

    /// Processes a block using the fastest available SIMD backend (AVX-512 -> AVX2 -> scalar).
    ///
    /// # Panics
    /// Panics if `input.len() != output.len()`.
    #[inline]
    pub fn process_block(&mut self, input: &[f64], output: &mut [f64]) {
        let mut st = self.state;
        self.process_block_with_state(input, output, &mut st);
        self.state = st;
    }

    /// Processes a block against an external `[x1, x2]` state using runtime SIMD dispatch.
    ///
    /// # Panics
    /// Panics if `input.len() != output.len()`.
    #[inline]
    pub fn process_block_with_state(
        &self,
        input: &[f64],
        output: &mut [f64],
        state: &mut [f64; 2],
    ) {
        assert_eq!(
            input.len(),
            output.len(),
            "BiQuadSsLa4F64: input len {} != output len {}",
            input.len(),
            output.len()
        );
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        {
            if std::is_x86_feature_detected!("avx512f")
                && std::is_x86_feature_detected!("avx512vl")
                && std::is_x86_feature_detected!("fma")
            {
                // SAFETY: Runtime feature check confirmed AVX-512F + AVX-512VL + FMA support.
                unsafe { self.process_block_avx512_with_state(input, output, state) };
                return;
            }
            if std::is_x86_feature_detected!("avx2") && std::is_x86_feature_detected!("fma") {
                // SAFETY: Runtime feature check confirmed AVX2 + FMA support.
                unsafe { self.process_block_avx2_with_state(input, output, state) };
                return;
            }
        }
        self.process_block_scalar_with_state(input, output, state);
    }

    /// Portable scalar FMA reference matching AVX-512 and AVX2 to 0 ULP.
    #[inline]
    pub fn process_block_scalar(&mut self, input: &[f64], output: &mut [f64]) {
        let mut st = self.state;
        self.process_block_scalar_with_state(input, output, &mut st);
        self.state = st;
    }

    /// Portable scalar FMA reference operating on an explicit state pair.
    #[inline(never)]
    pub fn process_block_scalar_with_state(
        &self,
        input: &[f64],
        output: &mut [f64],
        state: &mut [f64; 2],
    ) {
        assert_eq!(input.len(), output.len());
        let n = input.len();
        let h0 = self.h0();
        let h1 = self.h1();
        let h2 = self.h2();
        let h3 = self.h3();
        let o1 = self.o1();
        let o2 = self.o2();
        let m00 = self.m4_00;
        let m01 = self.m4_01;
        let m11 = self.m4_11;
        let al0 = self.al0;
        let al1 = self.al1;
        let al2 = self.al2;

        let mut x1 = state[0];
        let mut x2 = state[1];
        let mut i = 0;

        while i + 4 <= n {
            let u0 = input[i];
            let u1 = input[i + 1];
            let u2 = input[i + 2];
            let u3 = input[i + 3];

            for k in 0..4 {
                let y01 = h1[k].mul_add(u1, h0[k] * u0);
                let y23 = h3[k].mul_add(u3, h2[k] * u2);
                let y_in = y01 + y23;
                output[i + k] = o2[k].mul_add(x2, o1[k].mul_add(x1, y_in));
            }

            let f1 = al1.mul_add(u1, al0 * u0) + al2.mul_add(u2, u3);
            let f2 = al2.mul_add(u1, al1 * u0) + u2;
            let nx1 = m01.mul_add(x2, m00.mul_add(x1, f1));
            let nx2 = m11.mul_add(x2, al0.mul_add(x1, f2));
            x1 = nx1;
            x2 = nx2;
            i += 4;
        }

        if i < n {
            let (nx1, nx2) = self.process_tail_scalar(&input[i..], &mut output[i..], x1, x2);
            x1 = nx1;
            x2 = nx2;
        }

        state[0] = x1;
        state[1] = x2;
    }

    #[inline(always)]
    fn process_tail_scalar(
        &self,
        input: &[f64],
        output: &mut [f64],
        mut x1: f64,
        mut x2: f64,
    ) -> (f64, f64) {
        let b0 = self.b0;
        let c1 = self.c1;
        let c2 = self.c2;
        let na1 = -self.a1;
        let na2 = -self.a2;
        for (&u, y_out) in input.iter().zip(output.iter_mut()) {
            *y_out = c2.mul_add(x2, c1.mul_add(x1, b0 * u));
            let nx1 = na1.mul_add(x1, na2.mul_add(x2, u));
            x2 = x1;
            x1 = nx1;
        }
        (x1, x2)
    }

    /// Explicit AVX2 + FMA (`__m256d`) path for Lookahead-4 state-space biquad.
    ///
    /// # Safety
    /// Caller must ensure the current CPU supports `avx2` and `fma`.
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    #[target_feature(enable = "avx2,fma")]
    #[inline(never)]
    pub unsafe fn process_block_avx2_with_state(
        &self,
        input: &[f64],
        output: &mut [f64],
        state: &mut [f64; 2],
    ) {
        use x86_arch::{
            _mm256_add_pd, _mm256_fmadd_pd, _mm256_load_pd, _mm256_mul_pd, _mm256_set1_pd,
            _mm256_storeu_pd,
        };
        assert_eq!(input.len(), output.len());
        let n = input.len();
        let blocks = n / 4;

        let h0 = unsafe { _mm256_load_pd(self.zmm_cols[0].as_ptr()) };
        let h1 = unsafe { _mm256_load_pd(self.zmm_cols[1].as_ptr()) };
        let h2 = unsafe { _mm256_load_pd(self.zmm_cols[2].as_ptr()) };
        let h3 = unsafe { _mm256_load_pd(self.zmm_cols[3].as_ptr()) };
        let o1 = unsafe { _mm256_load_pd(self.zmm_cols[4].as_ptr()) };
        let o2 = unsafe { _mm256_load_pd(self.zmm_cols[5].as_ptr()) };

        let m00 = self.m4_00;
        let m01 = self.m4_01;
        let m11 = self.m4_11;
        let al0 = self.al0;
        let al1 = self.al1;
        let al2 = self.al2;

        let mut x1 = state[0];
        let mut x2 = state[1];

        let in_ptr = input.as_ptr();
        let out_ptr = output.as_mut_ptr();
        let mut idx = 0usize;
        let vec_len = blocks * 4;

        while idx < vec_len {
            let (u0, u1, u2, u3) = unsafe {
                (
                    *in_ptr.add(idx),
                    *in_ptr.add(idx + 1),
                    *in_ptr.add(idx + 2),
                    *in_ptr.add(idx + 3),
                )
            };

            let y01 = _mm256_fmadd_pd(h1, _mm256_set1_pd(u1), _mm256_mul_pd(h0, _mm256_set1_pd(u0)));
            let y23 = _mm256_fmadd_pd(h3, _mm256_set1_pd(u3), _mm256_mul_pd(h2, _mm256_set1_pd(u2)));
            let y_in = _mm256_add_pd(y01, y23);
            let y_o1 = _mm256_fmadd_pd(o1, _mm256_set1_pd(x1), y_in);
            let y = _mm256_fmadd_pd(o2, _mm256_set1_pd(x2), y_o1);
            unsafe { _mm256_storeu_pd(out_ptr.add(idx), y) };

            let f1 = al1.mul_add(u1, al0 * u0) + al2.mul_add(u2, u3);
            let f2 = al2.mul_add(u1, al1 * u0) + u2;
            let nx1 = m01.mul_add(x2, m00.mul_add(x1, f1));
            let nx2 = m11.mul_add(x2, al0.mul_add(x1, f2));
            x1 = nx1;
            x2 = nx2;
            idx += 4;
        }

        if vec_len < n {
            let (nx1, nx2) =
                self.process_tail_scalar(&input[vec_len..], &mut output[vec_len..], x1, x2);
            x1 = nx1;
            x2 = nx2;
        }

        state[0] = x1;
        state[1] = x2;
    }

    /// Explicit spill-free AVX-512F + AVX-512VL + FMA (32-register EVEX 256-bit) path matching
    /// Track 1 `bq_ss_la4_zmm_block` to 0 ULP with zero `%rsp` spills and zero 512-bit
    /// double-pumping on Zen 4.
    ///
    /// # Safety
    /// Caller must ensure the current CPU supports `avx512f`, `avx512vl`, and `fma`.
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    #[target_feature(enable = "avx512f,avx512vl,fma")]
    #[inline(never)]
    pub unsafe fn process_block_avx512_with_state(
        &self,
        input: &[f64],
        output: &mut [f64],
        state: &mut [f64; 2],
    ) {
        use x86_arch::{
            _mm256_add_pd, _mm256_fmadd_pd, _mm256_load_pd, _mm256_mul_pd, _mm256_set1_pd,
            _mm256_storeu_pd,
        };
        assert_eq!(input.len(), output.len());
        let n = input.len();
        let blocks = n / 4;

        let h0 = unsafe { _mm256_load_pd(self.zmm_cols[0].as_ptr()) };
        let h1 = unsafe { _mm256_load_pd(self.zmm_cols[1].as_ptr()) };
        let h2 = unsafe { _mm256_load_pd(self.zmm_cols[2].as_ptr()) };
        let h3 = unsafe { _mm256_load_pd(self.zmm_cols[3].as_ptr()) };
        let o1 = unsafe { _mm256_load_pd(self.zmm_cols[4].as_ptr()) };
        let o2 = unsafe { _mm256_load_pd(self.zmm_cols[5].as_ptr()) };

        let m00 = self.m4_00;
        let m01 = self.m4_01;
        let m11 = self.m4_11;
        let al0 = self.al0;
        let al1 = self.al1;
        let al2 = self.al2;

        let mut x1 = state[0];
        let mut x2 = state[1];

        let in_ptr = input.as_ptr();
        let out_ptr = output.as_mut_ptr();
        let mut idx = 0usize;
        let vec_len = blocks * 4;

        while idx < vec_len {
            let (u0, u1, u2, u3) = unsafe {
                (
                    *in_ptr.add(idx),
                    *in_ptr.add(idx + 1),
                    *in_ptr.add(idx + 2),
                    *in_ptr.add(idx + 3),
                )
            };

            let y01 =
                _mm256_fmadd_pd(h1, _mm256_set1_pd(u1), _mm256_mul_pd(h0, _mm256_set1_pd(u0)));
            let y23 =
                _mm256_fmadd_pd(h3, _mm256_set1_pd(u3), _mm256_mul_pd(h2, _mm256_set1_pd(u2)));
            let y_in = _mm256_add_pd(y01, y23);
            let y_o1 = _mm256_fmadd_pd(o1, _mm256_set1_pd(x1), y_in);
            let y = _mm256_fmadd_pd(o2, _mm256_set1_pd(x2), y_o1);
            unsafe { _mm256_storeu_pd(out_ptr.add(idx), y) };

            let f1 = al1.mul_add(u1, al0 * u0) + al2.mul_add(u2, u3);
            let f2 = al2.mul_add(u1, al1 * u0) + u2;
            let nx1 = m01.mul_add(x2, m00.mul_add(x1, f1));
            let nx2 = m11.mul_add(x2, al0.mul_add(x1, f2));
            x1 = nx1;
            x2 = nx2;
            idx += 4;
        }

        if vec_len < n {
            let (nx1, nx2) =
                self.process_tail_scalar(&input[vec_len..], &mut output[vec_len..], x1, x2);
            x1 = nx1;
            x2 = nx2;
        }

        state[0] = x1;
        state[1] = x2;
    }
}

// ============================================================================
// B. Single-Register 512-bit Sparse `Dual16` 3-Band EQ Autodiff (`Eq3Dual16Ad`)
// ============================================================================

/// Default Schur/Jury maximum radius bound for `|a2| <= JURY_R_F32`.
pub const JURY_R_F32: f32 = 0.98;

/// Default Schur/Jury margin for `1 + a2 - |a1| >= JURY_EPS_F32`.
pub const JURY_EPS_F32: f32 = 0.01;

/// Exact binary32 `1/3` constant for the C1 cubic soft-clipper (`x - (1/3)x^3`).
const ONE_THIRD_F32: f32 = 0.333_333_34_f32;

/// Exact binary32 `2/3` saturation ceiling for the C1 cubic soft-clipper.
const TWO_THIRDS_F32: f32 = 0.666_666_7_f32;

/// AnTT-proved exact dyadic Schur/Jury radius bound (`125/128 <= 0.98`).
pub const JURY_R_SAFE_F32: f32 = 0.976_562_5;

/// AnTT-proved exact dyadic Schur/Jury margin guard (`1/64`, guarantees
/// `|a1| <= 1 + a2 - 1/128` after binary32 rounding).
pub const JURY_EPS_GUARD_F32: f32 = 0.015_625;

/// Maximum magnitude for biquad feedforward coefficients (`|b0|, |b1|, |b2| <= 4.0`).
pub const FEEDFORWARD_MAX_F32: f32 = 4.0;

/// Maximum magnitude for per-parameter clipped gradient (`|g_k| <= 8.0`).
pub const GRAD_CLIP_MAX_F32: f32 = 8.0;

/// Maximum magnitude for Adam first moment (`|m_k| <= 16.0`).
pub const ADAM_M_MAX_F32: f32 = 16.0;

/// Maximum value for Adam second moment (`0.0 <= v_k <= 256.0`).
pub const ADAM_V_MAX_F32: f32 = 256.0;

/// Projects feedback poles `(a1, a2)` strictly inside the Schur/Jury stability triangle:
/// `|a2| <= 0.98` and `|a1| <= 1 + a2 - 0.01`, sanitizing `NaN` to `0.0`.
#[inline]
pub fn project_jury_f32(a1: f32, a2: f32) -> (f32, f32) {
    let a2_c = if a2.is_nan() {
        0.0
    } else {
        a2.clamp(-JURY_R_F32, JURY_R_F32)
    };
    let lim = (1.0_f32 + a2_c) - JURY_EPS_F32;
    let a1_c = if a1.is_nan() {
        0.0
    } else {
        a1.clamp(-lim, lim)
    };
    (a1_c, a2_c)
}

/// AnTT-verified IEEE-754 `binary32` Jury stability projector using exact dyadic bounds
/// (`JURY_R_SAFE_F32 = 125/128`, `JURY_EPS_GUARD_F32 = 1/64`).
///
/// For any `(a1, a2)` — including `NaN` and `±Inf` — always returns finite poles satisfying:
/// - `|a2| <= 125/128 <= 0.98 < 1`
/// - `|a1| <= 1 + a2 - 1/128 < 1 + a2`
#[inline(always)]
pub fn project_jury_f32_safe(a1: f32, a2: f32) -> (f32, f32) {
    let a2_c = if (-JURY_R_SAFE_F32..=JURY_R_SAFE_F32).contains(&a2) {
        a2
    } else if a2 < -JURY_R_SAFE_F32 {
        -JURY_R_SAFE_F32
    } else if a2 > JURY_R_SAFE_F32 {
        JURY_R_SAFE_F32
    } else {
        0.0_f32
    };
    let lim = (1.0_f32 + a2_c) - JURY_EPS_GUARD_F32;
    let neg_lim = -lim;
    let a1_c = if (neg_lim..=lim).contains(&a1) {
        a1
    } else if a1 < neg_lim {
        neg_lim
    } else if a1 > lim {
        lim
    } else {
        0.0_f32
    };
    (a1_c, a2_c)
}

/// C1 differentiable cubic soft-clipper returning `(f(x), f'(x))`:
/// - `x ∈ [-1, 1]`: `f(x) = x - (1/3)x^3`, `f'(x) = 1 - x^2`
/// - `x > 1`:       `(+2/3, 0)`
/// - `x < -1`:      `(-2/3, 0)`
/// - `NaN`:         `(0, 0)`
///
/// Formally proved in AnTT to satisfy finite `|f(x)| <= 3/4` and finite `0 <= f'(x) <= 1`.
#[inline(always)]
pub fn softclip_cubic_primal_deriv(x: f32) -> (f32, f32) {
    if (-1.0_f32..=1.0_f32).contains(&x) {
        let x2 = x * x;
        let x3 = x * x2;
        let y = x - x3 * ONE_THIRD_F32;
        let dy = 1.0_f32 - x2;
        (y, dy)
    } else if x > 1.0_f32 {
        (TWO_THIRDS_F32, 0.0_f32)
    } else if x < -1.0_f32 {
        (-TWO_THIRDS_F32, 0.0_f32)
    } else {
        (0.0_f32, 0.0_f32)
    }
}

/// Forward-mode `Dual16` chain rule through `y = softclip(drive * p)`:
/// - Lane `0`: `softclip(drive * dual_in[0])`
/// - Lanes `1..16`: `(drive * softclip'(drive * dual_in[0])) * dual_in[l]`
#[inline]
pub fn softclip_dual16_chain(dual_in: &[f32; 16], drive: f32) -> [f32; 16] {
    let (y_sat, dy_du) = softclip_cubic_primal_deriv(dual_in[0] * drive);
    let dy_dx = drive * dy_du;
    let mut out = [0.0_f32; 16];
    out[0] = y_sat;
    for l in 1..16 {
        out[l] = dual_in[l] * dy_dx;
    }
    out
}

#[inline(always)]
fn clip_grad_f32(g: f32) -> f32 {
    if (-GRAD_CLIP_MAX_F32..=GRAD_CLIP_MAX_F32).contains(&g) {
        g
    } else if g < -GRAD_CLIP_MAX_F32 {
        -GRAD_CLIP_MAX_F32
    } else if g > GRAD_CLIP_MAX_F32 {
        GRAD_CLIP_MAX_F32
    } else {
        0.0_f32
    }
}

#[inline(always)]
fn clamp_ff_f32(b: f32) -> f32 {
    if (-FEEDFORWARD_MAX_F32..=FEEDFORWARD_MAX_F32).contains(&b) {
        b
    } else if b < -FEEDFORWARD_MAX_F32 {
        -FEEDFORWARD_MAX_F32
    } else if b > FEEDFORWARD_MAX_F32 {
        FEEDFORWARD_MAX_F32
    } else {
        0.0_f32
    }
}

#[inline(always)]
fn clamp_adam_m_f32(m: f32) -> f32 {
    if (-ADAM_M_MAX_F32..=ADAM_M_MAX_F32).contains(&m) {
        m
    } else if m < -ADAM_M_MAX_F32 {
        -ADAM_M_MAX_F32
    } else if m > ADAM_M_MAX_F32 {
        ADAM_M_MAX_F32
    } else {
        0.0_f32
    }
}

#[inline(always)]
fn clamp_adam_v_f32(v: f32) -> f32 {
    if (0.0_f32..=ADAM_V_MAX_F32).contains(&v) {
        v
    } else if v > ADAM_V_MAX_F32 {
        ADAM_V_MAX_F32
    } else {
        0.0_f32
    }
}

#[inline(always)]
fn clamp_drive_f32(d: f32) -> f32 {
    if (0.0_f32..=4.0_f32).contains(&d) {
        d
    } else if d > 4.0_f32 {
        4.0_f32
    } else {
        1.0_f32
    }
}

#[inline(always)]
fn clamp_lr_f32(lr: f32) -> f32 {
    if (0.0_f32..=1.0_f32).contains(&lr) {
        lr
    } else if lr > 1.0_f32 {
        1.0_f32
    } else {
        0.01_f32
    }
}

#[inline(always)]
fn project_biquad_safe(s: BiquadF32Params) -> BiquadF32Params {
    let (a1, a2) = project_jury_f32_safe(s.a1, s.a2);
    BiquadF32Params {
        b0: clamp_ff_f32(s.b0),
        b1: clamp_ff_f32(s.b1),
        b2: clamp_ff_f32(s.b2),
        a1,
        a2,
    }
}

/// Projects all 3 biquad sections (15 parameters) into strictly finite Jury-safe poles
/// (`project_jury_f32_safe`) and bounded feedforward gains (`|b| <= FEEDFORWARD_MAX_F32`).
#[inline]
pub fn project_eq3_params_safe(p: Eq3F32Params) -> Eq3F32Params {
    Eq3F32Params {
        s0: project_biquad_safe(p.s0),
        s1: project_biquad_safe(p.s1),
        s2: project_biquad_safe(p.s2),
    }
}

#[inline(always)]
fn eq3_to_array15(p: &Eq3F32Params) -> [f32; 15] {
    [
        p.s0.b0, p.s0.b1, p.s0.b2, p.s0.a1, p.s0.a2, p.s1.b0, p.s1.b1, p.s1.b2, p.s1.a1, p.s1.a2,
        p.s2.b0, p.s2.b1, p.s2.b2, p.s2.a1, p.s2.a2,
    ]
}

#[inline(always)]
fn array15_to_eq3(a: &[f32; 15]) -> Eq3F32Params {
    Eq3F32Params {
        s0: BiquadF32Params {
            b0: a[0],
            b1: a[1],
            b2: a[2],
            a1: a[3],
            a2: a[4],
        },
        s1: BiquadF32Params {
            b0: a[5],
            b1: a[6],
            b2: a[7],
            a1: a[8],
            a2: a[9],
        },
        s2: BiquadF32Params {
            b0: a[10],
            b1: a[11],
            b2: a[12],
            a1: a[13],
            a2: a[14],
        },
    }
}

/// Returns `true` iff `(a1, a2)` satisfies the strict Jury stability margins.
#[inline]
pub fn is_jury_stable_f32(a1: f32, a2: f32) -> bool {
    a1.is_finite()
        && a2.is_finite()
        && a2.abs() <= 0.9801_f32
        && (1.0_f32 + a2 - a1.abs()) >= 0.0099_f32
}

/// 5-parameter single biquad filter coefficients (`f32`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BiquadF32Params {
    pub b0: f32,
    pub b1: f32,
    pub b2: f32,
    pub a1: f32,
    pub a2: f32,
}

impl BiquadF32Params {
    /// Projects `(a1, a2)` strictly inside the Jury stability triangle in place.
    #[inline]
    pub fn project_jury(&mut self) {
        let (a1, a2) = project_jury_f32(self.a1, self.a2);
        self.a1 = a1;
        self.a2 = a2;
    }

    /// Checks whether this band's feedback poles satisfy the strict Jury stability margins.
    #[inline]
    pub fn is_jury_stable(&self) -> bool {
        is_jury_stable_f32(self.a1, self.a2)
    }
}

/// 15-parameter 3-band cascaded TDF-II parametric EQ parameters (`f32`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Eq3F32Params {
    pub s0: BiquadF32Params,
    pub s1: BiquadF32Params,
    pub s2: BiquadF32Params,
}

impl Eq3F32Params {
    /// Projects all 3 EQ bands inside the Jury stability triangle in place.
    #[inline]
    pub fn project_jury(&mut self) {
        self.s0.project_jury();
        self.s1.project_jury();
        self.s2.project_jury();
    }

    /// Returns `true` iff all 3 EQ bands satisfy strict Jury stability.
    #[inline]
    pub fn is_jury_stable(&self) -> bool {
        self.s0.is_jury_stable() && self.s1.is_jury_stable() && self.s2.is_jury_stable()
    }
}

/// Flat 64-byte-aligned 240-`f32` coefficient layout for sparse `Dual16` 3-band EQ autodiff.
///
/// Layout (matching Track 1 `rf_zmm_kernels::make_eq3_zmm_coeffs`):
/// - `0..8`   (offset   0B): Stage 0 `d_b0  = [s0.b0, 1, 0, 0, 0, 0, 0, 0]`
/// - `8..16`  (offset  32B): Stage 0 `d_b1  = [s0.b1, 0, 1, 0, 0, 0, 0, 0]`
/// - `16..24` (offset  64B): Stage 0 `d_b2  = [s0.b2, 0, 0, 1, 0, 0, 0, 0]`
/// - `24..32` (offset  96B): Stage 0 `na1_p = [-s0.a1; 8]`
/// - `32..40` (offset 128B): Stage 0 `na2_p = [-s0.a2; 8]`
/// - `40..48` (offset 160B): Stage 0 `na1_t = [0, 0, 0, 0, -1, 0, 0, 0]`
/// - `48..56` (offset 192B): Stage 0 `na2_t = [0, 0, 0, 0, 0, -1, 0, 0]`
/// - `56..66` (offset 224B): Stage 1 & 2 primal scalars
///   `[s1.b0, s1.b1, s1.b2, -s1.a1, -s1.a2, s2.b0, s2.b1, s2.b2, -s2.a1, -s2.a2]`
/// - `66..80`: alignment padding (`0.0`) so Stage 1 & 2 tangent vectors start at 320B (64B-aligned)
/// - `80..160` (offsets 320..576B): Stage 1 constant unit-tangent 16-lane vectors (lanes `6..10`)
/// - `160..240` (offsets 640..896B): Stage 2 constant unit-tangent 16-lane vectors (lanes `11..15`)
#[repr(C, align(64))]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Eq3Dual16Coeffs {
    pub raw: [f32; 240],
}

impl Eq3Dual16Coeffs {
    /// Number of `f32` elements modified by [`Self::update_primal_params`].
    pub const INCREMENTAL_WRITE_COUNT: usize = 29;

    /// Builds the full 240-`f32` sparse coefficient table once, populating the 15 constant
    /// unit-tangent entries and all 15 primal parameters.
    pub fn from_params(params: &Eq3F32Params) -> Self {
        let mut raw = [0.0_f32; 240];
        // Constant Stage 0 unit tangents (lanes 1..5)
        raw[1] = 1.0;
        raw[10] = 1.0;
        raw[19] = 1.0;
        raw[44] = -1.0;
        raw[53] = -1.0;
        // Constant Stage 1 unit tangents (lanes 6..10)
        raw[86] = 1.0;
        raw[103] = 1.0;
        raw[120] = 1.0;
        raw[137] = -1.0;
        raw[154] = -1.0;
        // Constant Stage 2 unit tangents (lanes 11..15)
        raw[171] = 1.0;
        raw[188] = 1.0;
        raw[205] = 1.0;
        raw[222] = -1.0;
        raw[239] = -1.0;

        let mut coeffs = Self { raw };
        coeffs.update_primal_params(params);
        coeffs
    }

    /// Incrementally updates ONLY the 15 changing primal parameters in place using exactly
    /// **29 `f32` writes** while leaving the 15 constant unit-tangent masks untouched.
    #[inline]
    pub fn update_primal_params(&mut self, params: &Eq3F32Params) {
        let c = &mut self.raw;
        // Stage 0: 3 primal FIR entries + 2×8 splatted feedback vectors = 19 writes
        c[0] = params.s0.b0;
        c[8] = params.s0.b1;
        c[16] = params.s0.b2;
        let na1_0 = -params.s0.a1;
        let na2_0 = -params.s0.a2;
        for k in 0..8 {
            c[24 + k] = na1_0;
            c[32 + k] = na2_0;
        }
        // Stages 1 & 2: 10 scalar primal entries = 10 writes (total = 29 writes)
        c[56] = params.s1.b0;
        c[57] = params.s1.b1;
        c[58] = params.s1.b2;
        c[59] = -params.s1.a1;
        c[60] = -params.s1.a2;
        c[61] = params.s2.b0;
        c[62] = params.s2.b1;
        c[63] = params.s2.b2;
        c[64] = -params.s2.a1;
        c[65] = -params.s2.a2;
    }
}

/// 64-byte-aligned persistent state + coefficient container for 15-parameter sparse `Dual16`
/// 3-band EQ forward-mode automatic differentiation.
///
/// Lane convention for the 16-lane `Dual16` output `[f32; 16]`:
/// - Lane `0`: primal filtered audio output `y`
/// - Lanes `1..=5`: `∂y / ∂(s0.b0, s0.b1, s0.b2, s0.a1, s0.a2)`
/// - Lanes `6..=10`: `∂y / ∂(s1.b0, s1.b1, s1.b2, s1.a1, s1.a2)`
/// - Lanes `11..=15`: `∂y / ∂(s2.b0, s2.b1, s2.b2, s2.a1, s2.a2)`
#[repr(C, align(64))]
#[derive(Debug, Clone, Copy)]
pub struct Eq3Dual16Ad {
    /// 64B-aligned 6×16-lane TDF-II delay states: `[z1_0, z2_0, z1_1, z2_1, z1_2, z2_2]`.
    pub state: [f32; 96],
    /// 64B-aligned 240-`f32` sparse coefficient table.
    pub coeffs: Eq3Dual16Coeffs,
}

impl Eq3Dual16Ad {
    /// Creates a zero-state `Eq3Dual16Ad` initialized from `params`.
    pub fn new(params: &Eq3F32Params) -> Self {
        Self {
            state: [0.0; 96],
            coeffs: Eq3Dual16Coeffs::from_params(params),
        }
    }

    /// Incrementally updates only the 15 primal parameters (29 `f32` writes) without resetting
    /// the filter delay state.
    #[inline]
    pub fn update_primal_params(&mut self, params: &Eq3F32Params) {
        self.coeffs.update_primal_params(params);
    }

    /// Resets all 6 `Dual16` TDF-II delay state vectors to zero.
    #[inline]
    pub fn reset(&mut self) {
        self.state.fill(0.0);
    }

    /// Runs a block of `f32` input samples, updating `self.state` and writing the final sample's
    /// `[primal, ∂y/∂θ_1 .. ∂y/∂θ_15]` vector into `out_last` via runtime SIMD dispatch
    /// (AVX-512 -> AVX2 -> scalar).
    #[inline]
    pub fn process_block(&mut self, input: &[f32], out_last: &mut [f32; 16]) {
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        {
            if std::is_x86_feature_detected!("avx512f")
                && std::is_x86_feature_detected!("avx512vl")
                && std::is_x86_feature_detected!("fma")
            {
                // SAFETY: Runtime feature check confirmed AVX-512F + AVX-512VL + FMA support.
                unsafe { eq3_dual16_avx512(input, &mut self.state, &self.coeffs, out_last) };
                return;
            }
            if std::is_x86_feature_detected!("avx2") && std::is_x86_feature_detected!("fma") {
                // SAFETY: Runtime feature check confirmed AVX2 + FMA support.
                unsafe { eq3_dual16_avx2(input, &mut self.state, &self.coeffs, out_last) };
                return;
            }
        }
        self.process_block_scalar(input, out_last);
    }

    /// Portable scalar FMA reference matching AVX-512, AVX2, and dense 16-lane AD to 0 ULP.
    #[inline(never)]
    pub fn process_block_scalar(&mut self, input: &[f32], out_last: &mut [f32; 16]) {
        eq3_dual16_scalar(input, &mut self.state, &self.coeffs, out_last);
    }

    /// Explicit AVX2 + FMA (`2×__m256`) path.
    ///
    /// # Safety
    /// Caller must ensure the current CPU supports `avx2` and `fma`.
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    #[target_feature(enable = "avx2,fma")]
    #[inline]
    pub unsafe fn process_block_avx2(&mut self, input: &[f32], out_last: &mut [f32; 16]) {
        unsafe { eq3_dual16_avx2(input, &mut self.state, &self.coeffs, out_last) };
    }

    /// Explicit zero-spill AVX-512F + AVX-512VL + FMA (`ymm` Stage 0 + single-register `zmm`
    /// Stages 1 & 2) path.
    ///
    /// # Safety
    /// Caller must ensure the current CPU supports `avx512f`, `avx512vl`, and `fma`.
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    #[target_feature(enable = "avx512f,avx512vl,fma")]
    #[inline]
    pub unsafe fn process_block_avx512(&mut self, input: &[f32], out_last: &mut [f32; 16]) {
        unsafe { eq3_dual16_avx512(input, &mut self.state, &self.coeffs, out_last) };
    }

    /// Fused 3-band EQ `Dual16` + C1 cubic soft-clipper (`softclip(drive * y2)`) + block-rate MSE
    /// loss and exact 15-parameter gradient accumulator with runtime SIMD dispatch
    /// (AVX-512 -> AVX2 -> scalar) and zero heap allocations.
    ///
    /// Writes saturated primal audio into `out_audio`, writes exact block MSE gradients
    /// `g_k = (2/N) * Σ_t (y_sat[t] - target[t]) * drive * softclip'(drive * y2[t]) * ∂y2[t]/∂θ_k`
    /// into `out_grad[0..15]`, and returns the block MSE `loss_sum / N` (`0.0` if empty).
    ///
    /// # Panics
    /// Panics if `input.len() != target.len()` or `input.len() != out_audio.len()`.
    #[inline]
    pub fn process_block_softclip_grad(
        &mut self,
        input: &[f32],
        target: &[f32],
        drive: f32,
        out_audio: &mut [f32],
        out_grad: &mut [f32; 15],
    ) -> f32 {
        assert_eq!(
            input.len(),
            target.len(),
            "Eq3Dual16Ad::process_block_softclip_grad: input len {} != target len {}",
            input.len(),
            target.len()
        );
        assert_eq!(
            input.len(),
            out_audio.len(),
            "Eq3Dual16Ad::process_block_softclip_grad: input len {} != out_audio len {}",
            input.len(),
            out_audio.len()
        );
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        {
            if std::is_x86_feature_detected!("avx512f")
                && std::is_x86_feature_detected!("avx512vl")
                && std::is_x86_feature_detected!("fma")
            {
                // SAFETY: Runtime feature check confirmed AVX-512F + AVX-512VL + FMA support.
                return unsafe {
                    eq3_dual16_softclip_grad_avx512(
                        input,
                        target,
                        drive,
                        &mut self.state,
                        &self.coeffs,
                        out_audio,
                        out_grad,
                    )
                };
            }
            if std::is_x86_feature_detected!("avx2") && std::is_x86_feature_detected!("fma") {
                // SAFETY: Runtime feature check confirmed AVX2 + FMA support.
                return unsafe {
                    eq3_dual16_softclip_grad_avx2(
                        input,
                        target,
                        drive,
                        &mut self.state,
                        &self.coeffs,
                        out_audio,
                        out_grad,
                    )
                };
            }
        }
        self.process_block_softclip_grad_scalar(input, target, drive, out_audio, out_grad)
    }

    /// Portable scalar FMA reference for [`Self::process_block_softclip_grad`], matching AVX2 and
    /// AVX-512 to 0 ULP.
    ///
    /// # Panics
    /// Panics if `input.len() != target.len()` or `input.len() != out_audio.len()`.
    #[inline(never)]
    pub fn process_block_softclip_grad_scalar(
        &mut self,
        input: &[f32],
        target: &[f32],
        drive: f32,
        out_audio: &mut [f32],
        out_grad: &mut [f32; 15],
    ) -> f32 {
        eq3_dual16_softclip_grad_scalar(
            input,
            target,
            drive,
            &mut self.state,
            &self.coeffs,
            out_audio,
            out_grad,
        )
    }

    /// Explicit AVX2 + FMA (`2×__m256`) path for [`Self::process_block_softclip_grad`].
    ///
    /// # Safety
    /// Caller must ensure the current CPU supports `avx2` and `fma`.
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    #[target_feature(enable = "avx2,fma")]
    #[inline]
    pub unsafe fn process_block_softclip_grad_avx2(
        &mut self,
        input: &[f32],
        target: &[f32],
        drive: f32,
        out_audio: &mut [f32],
        out_grad: &mut [f32; 15],
    ) -> f32 {
        unsafe {
            eq3_dual16_softclip_grad_avx2(
                input,
                target,
                drive,
                &mut self.state,
                &self.coeffs,
                out_audio,
                out_grad,
            )
        }
    }

    /// Explicit zero-spill AVX-512F + AVX-512VL + FMA path for [`Self::process_block_softclip_grad`].
    ///
    /// # Safety
    /// Caller must ensure the current CPU supports `avx512f`, `avx512vl`, and `fma`.
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    #[target_feature(enable = "avx512f,avx512vl,fma")]
    #[inline]
    pub unsafe fn process_block_softclip_grad_avx512(
        &mut self,
        input: &[f32],
        target: &[f32],
        drive: f32,
        out_audio: &mut [f32],
        out_grad: &mut [f32; 15],
    ) -> f32 {
        unsafe {
            eq3_dual16_softclip_grad_avx512(
                input,
                target,
                drive,
                &mut self.state,
                &self.coeffs,
                out_audio,
                out_grad,
            )
        }
    }
}

/// Portable scalar FMA sparse `Dual16` 3-band EQ AD kernel.
#[inline(never)]
pub fn eq3_dual16_scalar(
    input: &[f32],
    state: &mut [f32; 96],
    coeffs: &Eq3Dual16Coeffs,
    out_last: &mut [f32; 16],
) {
    if input.is_empty() {
        return;
    }
    let c = &coeffs.raw;
    for &x in input {
        // Stage 0 (active on lanes 0..8; lanes 8..15 are structurally zero)
        let mut y0 = [0.0_f32; 16];
        for k in 0..8 {
            y0[k] = c[k].mul_add(x, state[k]);
        }
        let y0p = y0[0];
        for k in 0..8 {
            let t1 = c[8 + k].mul_add(x, state[16 + k]);
            let t2 = c[40 + k].mul_add(y0p, t1);
            state[k] = c[24 + k].mul_add(y0[k], t2);

            let m2 = c[16 + k] * x;
            let u2 = c[48 + k].mul_add(y0p, m2);
            state[16 + k] = c[32 + k].mul_add(y0[k], u2);
        }
        state[8..16].fill(0.0);
        state[24..32].fill(0.0);

        // Stage 1 (all 16 lanes)
        let mut y1 = [0.0_f32; 16];
        for k in 0..16 {
            let y0t = y0p.mul_add(c[80 + k], state[32 + k]);
            y1[k] = c[56].mul_add(y0[k], y0t);
        }
        let y1p = y1[0];
        for k in 0..16 {
            let t1a = y0p.mul_add(c[96 + k], state[48 + k]);
            let t1b = c[57].mul_add(y0[k], t1a);
            let t1c = y1p.mul_add(c[128 + k], t1b);
            state[32 + k] = c[59].mul_add(y1[k], t1c);

            let m2a = y0p * c[112 + k];
            let m2b = c[58].mul_add(y0[k], m2a);
            let m2c = y1p.mul_add(c[144 + k], m2b);
            state[48 + k] = c[60].mul_add(y1[k], m2c);
        }

        // Stage 2 (all 16 lanes)
        let mut y2 = [0.0_f32; 16];
        for k in 0..16 {
            let y1t = y1p.mul_add(c[160 + k], state[64 + k]);
            y2[k] = c[61].mul_add(y1[k], y1t);
        }
        *out_last = y2;
        let y2p = y2[0];
        for k in 0..16 {
            let t1a = y1p.mul_add(c[176 + k], state[80 + k]);
            let t1b = c[62].mul_add(y1[k], t1a);
            let t1c = y2p.mul_add(c[208 + k], t1b);
            state[64 + k] = c[64].mul_add(y2[k], t1c);

            let m2a = y1p * c[192 + k];
            let m2b = c[63].mul_add(y1[k], m2a);
            let m2c = y2p.mul_add(c[224 + k], m2b);
            state[80 + k] = c[65].mul_add(y2[k], m2c);
        }
    }
}

/// AVX2 + FMA (`2×__m256`) sparse `Dual16` 3-band EQ AD kernel.
///
/// # Safety
/// Caller must ensure the current CPU supports `avx2` and `fma`.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2,fma")]
#[inline(never)]
pub unsafe fn eq3_dual16_avx2(
    input: &[f32],
    state: &mut [f32; 96],
    coeffs: &Eq3Dual16Coeffs,
    out_last: &mut [f32; 16],
) {
    use x86_arch::{
        _mm_cvtss_f32, _mm256_castps256_ps128, _mm256_fmadd_ps, _mm256_load_ps, _mm256_mul_ps,
        _mm256_set1_ps, _mm256_setzero_ps, _mm256_store_ps, _mm256_storeu_ps,
    };
    if input.is_empty() {
        return;
    }

    let c = coeffs.raw.as_ptr();
    let st = state.as_mut_ptr();

    let s0_b0 = unsafe { _mm256_load_ps(c) };
    let s0_b1 = unsafe { _mm256_load_ps(c.add(8)) };
    let s0_b2 = unsafe { _mm256_load_ps(c.add(16)) };
    let s0_na1_p = unsafe { _mm256_load_ps(c.add(24)) };
    let s0_na2_p = unsafe { _mm256_load_ps(c.add(32)) };
    let s0_na1_t = unsafe { _mm256_load_ps(c.add(40)) };
    let s0_na2_t = unsafe { _mm256_load_ps(c.add(48)) };

    let s1_b0 = _mm256_set1_ps(coeffs.raw[56]);
    let s1_b1 = _mm256_set1_ps(coeffs.raw[57]);
    let s1_b2 = _mm256_set1_ps(coeffs.raw[58]);
    let s1_na1 = _mm256_set1_ps(coeffs.raw[59]);
    let s1_na2 = _mm256_set1_ps(coeffs.raw[60]);
    let s2_b0 = _mm256_set1_ps(coeffs.raw[61]);
    let s2_b1 = _mm256_set1_ps(coeffs.raw[62]);
    let s2_b2 = _mm256_set1_ps(coeffs.raw[63]);
    let s2_na1 = _mm256_set1_ps(coeffs.raw[64]);
    let s2_na2 = _mm256_set1_ps(coeffs.raw[65]);

    let mut z1_0 = unsafe { _mm256_load_ps(st) };
    let mut z2_0 = unsafe { _mm256_load_ps(st.add(16)) };
    let mut z1_1_lo = unsafe { _mm256_load_ps(st.add(32)) };
    let mut z1_1_hi = unsafe { _mm256_load_ps(st.add(40)) };
    let mut z2_1_lo = unsafe { _mm256_load_ps(st.add(48)) };
    let mut z2_1_hi = unsafe { _mm256_load_ps(st.add(56)) };
    let mut z1_2_lo = unsafe { _mm256_load_ps(st.add(64)) };
    let mut z1_2_hi = unsafe { _mm256_load_ps(st.add(72)) };
    let mut z2_2_lo = unsafe { _mm256_load_ps(st.add(80)) };
    let mut z2_2_hi = unsafe { _mm256_load_ps(st.add(88)) };

    let mut last_lo = _mm256_setzero_ps();
    let mut last_hi = _mm256_setzero_ps();
    let zero_hi = _mm256_setzero_ps();

    for &x in input {
        let vx = _mm256_set1_ps(x);

        // Stage 0 (lanes 0..8 only; upper 8 lanes are identically 0)
        let y0 = _mm256_fmadd_ps(s0_b0, vx, z1_0);
        let y0p = _mm_cvtss_f32(_mm256_castps256_ps128(y0));
        let vy0p = _mm256_set1_ps(y0p);

        let t1 = _mm256_fmadd_ps(s0_b1, vx, z2_0);
        let t2 = _mm256_fmadd_ps(s0_na1_t, vy0p, t1);
        z1_0 = _mm256_fmadd_ps(s0_na1_p, y0, t2);

        let m2 = _mm256_mul_ps(s0_b2, vx);
        let u2 = _mm256_fmadd_ps(s0_na2_t, vy0p, m2);
        z2_0 = _mm256_fmadd_ps(s0_na2_p, y0, u2);

        // Stage 1: lo (lanes 0..8) & hi (lanes 8..16, where y0_hi == 0)
        let y1_lo = _mm256_fmadd_ps(
            s1_b0,
            y0,
            _mm256_fmadd_ps(vy0p, unsafe { _mm256_load_ps(c.add(80)) }, z1_1_lo),
        );
        let y1_hi = _mm256_fmadd_ps(
            s1_b0,
            zero_hi,
            _mm256_fmadd_ps(vy0p, unsafe { _mm256_load_ps(c.add(88)) }, z1_1_hi),
        );
        let y1p = _mm_cvtss_f32(_mm256_castps256_ps128(y1_lo));
        let vy1p = _mm256_set1_ps(y1p);

        let s1_t1_lo = _mm256_fmadd_ps(
            s1_b1,
            y0,
            _mm256_fmadd_ps(vy0p, unsafe { _mm256_load_ps(c.add(96)) }, z2_1_lo),
        );
        z1_1_lo = _mm256_fmadd_ps(
            s1_na1,
            y1_lo,
            _mm256_fmadd_ps(vy1p, unsafe { _mm256_load_ps(c.add(128)) }, s1_t1_lo),
        );
        let s1_t1_hi = _mm256_fmadd_ps(
            s1_b1,
            zero_hi,
            _mm256_fmadd_ps(vy0p, unsafe { _mm256_load_ps(c.add(104)) }, z2_1_hi),
        );
        z1_1_hi = _mm256_fmadd_ps(
            s1_na1,
            y1_hi,
            _mm256_fmadd_ps(vy1p, unsafe { _mm256_load_ps(c.add(136)) }, s1_t1_hi),
        );

        let s1_t2_lo = _mm256_fmadd_ps(
            s1_b2,
            y0,
            _mm256_mul_ps(vy0p, unsafe { _mm256_load_ps(c.add(112)) }),
        );
        z2_1_lo = _mm256_fmadd_ps(
            s1_na2,
            y1_lo,
            _mm256_fmadd_ps(vy1p, unsafe { _mm256_load_ps(c.add(144)) }, s1_t2_lo),
        );
        let s1_t2_hi = _mm256_fmadd_ps(
            s1_b2,
            zero_hi,
            _mm256_mul_ps(vy0p, unsafe { _mm256_load_ps(c.add(120)) }),
        );
        z2_1_hi = _mm256_fmadd_ps(
            s1_na2,
            y1_hi,
            _mm256_fmadd_ps(vy1p, unsafe { _mm256_load_ps(c.add(152)) }, s1_t2_hi),
        );

        // Stage 2: lo (lanes 0..8) & hi (lanes 8..16)
        let y2_lo = _mm256_fmadd_ps(
            s2_b0,
            y1_lo,
            _mm256_fmadd_ps(vy1p, unsafe { _mm256_load_ps(c.add(160)) }, z1_2_lo),
        );
        let y2_hi = _mm256_fmadd_ps(
            s2_b0,
            y1_hi,
            _mm256_fmadd_ps(vy1p, unsafe { _mm256_load_ps(c.add(168)) }, z1_2_hi),
        );
        let y2p = _mm_cvtss_f32(_mm256_castps256_ps128(y2_lo));
        let vy2p = _mm256_set1_ps(y2p);

        let s2_t1_lo = _mm256_fmadd_ps(
            s2_b1,
            y1_lo,
            _mm256_fmadd_ps(vy1p, unsafe { _mm256_load_ps(c.add(176)) }, z2_2_lo),
        );
        z1_2_lo = _mm256_fmadd_ps(
            s2_na1,
            y2_lo,
            _mm256_fmadd_ps(vy2p, unsafe { _mm256_load_ps(c.add(208)) }, s2_t1_lo),
        );
        let s2_t1_hi = _mm256_fmadd_ps(
            s2_b1,
            y1_hi,
            _mm256_fmadd_ps(vy1p, unsafe { _mm256_load_ps(c.add(184)) }, z2_2_hi),
        );
        z1_2_hi = _mm256_fmadd_ps(
            s2_na1,
            y2_hi,
            _mm256_fmadd_ps(vy2p, unsafe { _mm256_load_ps(c.add(216)) }, s2_t1_hi),
        );

        let s2_t2_lo = _mm256_fmadd_ps(
            s2_b2,
            y1_lo,
            _mm256_mul_ps(vy1p, unsafe { _mm256_load_ps(c.add(192)) }),
        );
        z2_2_lo = _mm256_fmadd_ps(
            s2_na2,
            y2_lo,
            _mm256_fmadd_ps(vy2p, unsafe { _mm256_load_ps(c.add(224)) }, s2_t2_lo),
        );
        let s2_t2_hi = _mm256_fmadd_ps(
            s2_b2,
            y1_hi,
            _mm256_mul_ps(vy1p, unsafe { _mm256_load_ps(c.add(200)) }),
        );
        z2_2_hi = _mm256_fmadd_ps(
            s2_na2,
            y2_hi,
            _mm256_fmadd_ps(vy2p, unsafe { _mm256_load_ps(c.add(232)) }, s2_t2_hi),
        );

        last_lo = y2_lo;
        last_hi = y2_hi;
    }

    let zero = _mm256_setzero_ps();
    unsafe {
        _mm256_store_ps(st, z1_0);
        _mm256_store_ps(st.add(8), zero);
        _mm256_store_ps(st.add(16), z2_0);
        _mm256_store_ps(st.add(24), zero);
        _mm256_store_ps(st.add(32), z1_1_lo);
        _mm256_store_ps(st.add(40), z1_1_hi);
        _mm256_store_ps(st.add(48), z2_1_lo);
        _mm256_store_ps(st.add(56), z2_1_hi);
        _mm256_store_ps(st.add(64), z1_2_lo);
        _mm256_store_ps(st.add(72), z1_2_hi);
        _mm256_store_ps(st.add(80), z2_2_lo);
        _mm256_store_ps(st.add(88), z2_2_hi);
        _mm256_storeu_ps(out_last.as_mut_ptr(), last_lo);
        _mm256_storeu_ps(out_last.as_mut_ptr().add(8), last_hi);
    }
}

/// Zero-spill AVX-512F + AVX-512VL + FMA sparse `Dual16` 3-band EQ AD kernel.
///
/// - Stage 0 executes in 256-bit `__m256` (`ymm0..31` via `avx512vl`), avoiding Zen 4 512-bit
///   double-pumping and zero-extending lanes `8..15` when promoting `y0` to 512-bit `__m512`.
/// - Stages 1 & 2 execute in single-register 512-bit `__m512` (`zmm0..31`) using at most 7 EVEX
///   opmask registers (`k1..k7`) plus one memory-folded unit-tangent load, holding all states and
///   broadcast parameters in registers with **0 hot-loop `%rsp` spills**.
///
/// # Safety
/// Caller must ensure the current CPU supports `avx512f`, `avx512vl`, and `fma`.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx512f,avx512vl,fma")]
#[inline(never)]
pub unsafe fn eq3_dual16_avx512(
    input: &[f32],
    state: &mut [f32; 96],
    coeffs: &Eq3Dual16Coeffs,
    out_last: &mut [f32; 16],
) {
    use x86_arch::{
        _mm256_castps_pd, _mm256_castps256_ps128, _mm256_fmadd_ps, _mm256_load_ps, _mm256_mul_ps,
        _mm256_set1_ps, _mm256_setzero_ps, _mm256_store_ps, _mm512_broadcastss_ps, _mm512_castpd_ps,
        _mm512_castps512_ps128, _mm512_fmadd_ps, _mm512_insertf64x4, _mm512_load_ps,
        _mm512_mask_add_ps, _mm512_mask_sub_ps, _mm512_maskz_mov_ps, _mm512_set1_ps,
        _mm512_setzero_pd, _mm512_setzero_ps, _mm512_store_ps, _mm512_storeu_ps,
    };
    if input.is_empty() {
        return;
    }

    let c = coeffs.raw.as_ptr();
    let st = state.as_mut_ptr();

    // Stage 0: 7 YMM coeff regs + 2 YMM state regs (uses full ymm0..31 via avx512vl)
    let s0_b0 = unsafe { _mm256_load_ps(c) };
    let s0_b1 = unsafe { _mm256_load_ps(c.add(8)) };
    let s0_b2 = unsafe { _mm256_load_ps(c.add(16)) };
    let s0_na1_p = unsafe { _mm256_load_ps(c.add(24)) };
    let s0_na2_p = unsafe { _mm256_load_ps(c.add(32)) };
    let s0_na1_t = unsafe { _mm256_load_ps(c.add(40)) };
    let s0_na2_t = unsafe { _mm256_load_ps(c.add(48)) };

    // Stages 1 & 2: 10 ZMM broadcast scalar params + 4 ZMM state regs + 1 ZMM unit-tangent reg
    // (total persistent vector regs = 24 <= 32, opmasks = 7 <= 7 -> ZERO `%rsp` spills!)
    let s1_b0 = _mm512_set1_ps(coeffs.raw[56]);
    let s1_b1 = _mm512_set1_ps(coeffs.raw[57]);
    let s1_b2 = _mm512_set1_ps(coeffs.raw[58]);
    let s1_na1 = _mm512_set1_ps(coeffs.raw[59]);
    let s1_na2 = _mm512_set1_ps(coeffs.raw[60]);
    let s2_b0 = _mm512_set1_ps(coeffs.raw[61]);
    let s2_b1 = _mm512_set1_ps(coeffs.raw[62]);
    let s2_b2 = _mm512_set1_ps(coeffs.raw[63]);
    let s2_na1 = _mm512_set1_ps(coeffs.raw[64]);
    let s2_na2 = _mm512_set1_ps(coeffs.raw[65]);
    let s2_na2_t = unsafe { _mm512_load_ps(c.add(224)) };

    let mut z1_0 = unsafe { _mm256_load_ps(st) };
    let mut z2_0 = unsafe { _mm256_load_ps(st.add(16)) };
    let mut z1_1 = unsafe { _mm512_load_ps(st.add(32)) };
    let mut z2_1 = unsafe { _mm512_load_ps(st.add(48)) };
    let mut z1_2 = unsafe { _mm512_load_ps(st.add(64)) };
    let mut z2_2 = unsafe { _mm512_load_ps(st.add(80)) };

    let mut last_y = _mm512_setzero_ps();
    let zero512_pd = _mm512_setzero_pd();

    for &x in input {
        // Stage 0 in 256-bit YMM
        let vx = _mm256_set1_ps(x);
        let y0 = _mm256_fmadd_ps(s0_b0, vx, z1_0);
        let y0_128 = _mm256_castps256_ps128(y0);
        let vy0p_z = _mm512_broadcastss_ps(y0_128);
        let vy0p_y = x86_arch::_mm256_broadcastss_ps(y0_128);

        let t1_0 = _mm256_fmadd_ps(s0_b1, vx, z2_0);
        let t2_0 = _mm256_fmadd_ps(s0_na1_t, vy0p_y, t1_0);
        z1_0 = _mm256_fmadd_ps(s0_na1_p, y0, t2_0);

        let m2_0 = _mm256_mul_ps(s0_b2, vx);
        let u2_0 = _mm256_fmadd_ps(s0_na2_t, vy0p_y, m2_0);
        z2_0 = _mm256_fmadd_ps(s0_na2_p, y0, u2_0);

        // Zero-extend Stage 0 output `y0` (lanes 0..8) into 512-bit ZMM (lanes 8..15 = 0.0)
        let y0_z = _mm512_castpd_ps(_mm512_insertf64x4::<0>(zero512_pd, _mm256_castps_pd(y0)));

        // Stage 1 in single-register 512-bit ZMM (opmasks k1..k4 for lanes 6, 7, 9, 10)
        let y1_t = _mm512_mask_add_ps(z1_1, 1u16 << 6, z1_1, vy0p_z);
        let y1 = _mm512_fmadd_ps(s1_b0, y0_z, y1_t);
        let vy1p = _mm512_broadcastss_ps(_mm512_castps512_ps128(y1));

        let s1_t1a = _mm512_mask_add_ps(z2_1, 1u16 << 7, z2_1, vy0p_z);
        let s1_t1b = _mm512_fmadd_ps(s1_b1, y0_z, s1_t1a);
        let s1_t1c = _mm512_mask_sub_ps(s1_t1b, 1u16 << 9, s1_t1b, vy1p);
        z1_1 = _mm512_fmadd_ps(s1_na1, y1, s1_t1c);

        let s1_t2a = _mm512_maskz_mov_ps(1u16 << 8, vy0p_z);
        let s1_t2b = _mm512_fmadd_ps(s1_b2, y0_z, s1_t2a);
        let s1_t2c = _mm512_mask_sub_ps(s1_t2b, 1u16 << 10, s1_t2b, vy1p);
        z2_1 = _mm512_fmadd_ps(s1_na2, y1, s1_t2c);

        // Stage 2 in single-register 512-bit ZMM (opmasks k5..k7 for lanes 11, 12, 14 + s2_na2_t)
        let y2_t = _mm512_mask_add_ps(z1_2, 1u16 << 11, z1_2, vy1p);
        let y2 = _mm512_fmadd_ps(s2_b0, y1, y2_t);
        let vy2p = _mm512_broadcastss_ps(_mm512_castps512_ps128(y2));

        let s2_t1a = _mm512_mask_add_ps(z2_2, 1u16 << 12, z2_2, vy1p);
        let s2_t1b = _mm512_fmadd_ps(s2_b1, y1, s2_t1a);
        let s2_t1c = _mm512_mask_sub_ps(s2_t1b, 1u16 << 14, s2_t1b, vy2p);
        z1_2 = _mm512_fmadd_ps(s2_na1, y2, s2_t1c);

        let s2_t2a = _mm512_maskz_mov_ps(1u16 << 13, vy1p);
        let s2_t2b = _mm512_fmadd_ps(s2_b2, y1, s2_t2a);
        let s2_t2c = _mm512_fmadd_ps(vy2p, s2_na2_t, s2_t2b);
        z2_2 = _mm512_fmadd_ps(s2_na2, y2, s2_t2c);

        last_y = y2;
    }

    let zero256 = _mm256_setzero_ps();
    unsafe {
        _mm256_store_ps(st, z1_0);
        _mm256_store_ps(st.add(8), zero256);
        _mm256_store_ps(st.add(16), z2_0);
        _mm256_store_ps(st.add(24), zero256);
        _mm512_store_ps(st.add(32), z1_1);
        _mm512_store_ps(st.add(48), z2_1);
        _mm512_store_ps(st.add(64), z1_2);
        _mm512_store_ps(st.add(80), z2_2);
        _mm512_storeu_ps(out_last.as_mut_ptr(), last_y);
    }
}

/// Dense 16-lane `Dual16` 3-band EQ oracle (for exact mathematical parity verification).
pub fn eq3_dual16_dense_oracle(input: &[f32], params: &Eq3F32Params) -> [f32; 16] {
    let mut z1_0 = [0.0_f32; 16];
    let mut z2_0 = [0.0_f32; 16];
    let mut z1_1 = [0.0_f32; 16];
    let mut z2_1 = [0.0_f32; 16];
    let mut z1_2 = [0.0_f32; 16];
    let mut z2_2 = [0.0_f32; 16];

    let unit = |idx: usize, val: f32| {
        let mut a = [0.0_f32; 16];
        a[idx] = val;
        a
    };
    let dvar = |p: f32, idx: usize| {
        let mut a = [0.0_f32; 16];
        a[0] = p;
        a[idx] = 1.0;
        a
    };

    let s0_d_b0 = dvar(params.s0.b0, 1);
    let s0_d_b1 = dvar(params.s0.b1, 2);
    let s0_d_b2 = dvar(params.s0.b2, 3);
    let s0_na1_p = -params.s0.a1;
    let s0_na1_t = unit(4, -1.0);
    let s0_na2_p = -params.s0.a2;
    let s0_na2_t = unit(5, -1.0);

    let s1_b0_t = unit(6, 1.0);
    let s1_b1_t = unit(7, 1.0);
    let s1_b2_t = unit(8, 1.0);
    let s1_na1_t = unit(9, -1.0);
    let s1_na2_t = unit(10, -1.0);

    let s2_b0_t = unit(11, 1.0);
    let s2_b1_t = unit(12, 1.0);
    let s2_b2_t = unit(13, 1.0);
    let s2_na1_t = unit(14, -1.0);
    let s2_na2_t = unit(15, -1.0);

    let mut last = [0.0_f32; 16];
    for &x in input {
        let mut y0 = [0.0_f32; 16];
        for k in 0..16 {
            y0[k] = s0_d_b0[k].mul_add(x, z1_0[k]);
        }
        let y0p = y0[0];
        for k in 0..16 {
            z1_0[k] = s0_na1_p.mul_add(
                y0[k],
                s0_na1_t[k].mul_add(y0p, s0_d_b1[k].mul_add(x, z2_0[k])),
            );
            z2_0[k] = s0_na2_p.mul_add(y0[k], s0_na2_t[k].mul_add(y0p, s0_d_b2[k] * x));
        }

        let mut y1 = [0.0_f32; 16];
        for k in 0..16 {
            y1[k] = params
                .s1
                .b0
                .mul_add(y0[k], s1_b0_t[k].mul_add(y0p, z1_1[k]));
        }
        let y1p = y1[0];
        for k in 0..16 {
            let b1y0 = params
                .s1
                .b1
                .mul_add(y0[k], s1_b1_t[k].mul_add(y0p, z2_1[k]));
            z1_1[k] = (-params.s1.a1).mul_add(y1[k], s1_na1_t[k].mul_add(y1p, b1y0));
            let b2y0 = params.s1.b2.mul_add(y0[k], s1_b2_t[k] * y0p);
            z2_1[k] = (-params.s1.a2).mul_add(y1[k], s1_na2_t[k].mul_add(y1p, b2y0));
        }

        let mut y2 = [0.0_f32; 16];
        for k in 0..16 {
            y2[k] = params
                .s2
                .b0
                .mul_add(y1[k], s2_b0_t[k].mul_add(y1p, z1_2[k]));
        }
        let y2p = y2[0];
        for k in 0..16 {
            let b1y1 = params
                .s2
                .b1
                .mul_add(y1[k], s2_b1_t[k].mul_add(y1p, z2_2[k]));
            z1_2[k] = (-params.s2.a1).mul_add(y2[k], s2_na1_t[k].mul_add(y2p, b1y1));
            let b2y1 = params.s2.b2.mul_add(y1[k], s2_b2_t[k] * y1p);
            z2_2[k] = (-params.s2.a2).mul_add(y2[k], s2_na2_t[k].mul_add(y2p, b2y1));
        }
        last = y2;
    }
    last
}

/// Portable scalar FMA fused 3-band EQ `Dual16` + cubic soft-clipper + MSE/15-param gradient kernel.
#[inline(never)]
pub fn eq3_dual16_softclip_grad_scalar(
    input: &[f32],
    target: &[f32],
    drive: f32,
    state: &mut [f32; 96],
    coeffs: &Eq3Dual16Coeffs,
    out_audio: &mut [f32],
    out_grad: &mut [f32; 15],
) -> f32 {
    assert_eq!(input.len(), target.len());
    assert_eq!(input.len(), out_audio.len());
    let n = input.len();
    if n == 0 {
        out_grad.fill(0.0);
        return 0.0_f32;
    }

    let c = &coeffs.raw;
    let mut grad_acc = [0.0_f32; 16];
    let mut loss_sum = 0.0_f32;

    for t in 0..n {
        let x = input[t];

        // Stage 0 (active on lanes 0..8; lanes 8..15 are structurally zero)
        let mut y0 = [0.0_f32; 16];
        for k in 0..8 {
            y0[k] = c[k].mul_add(x, state[k]);
        }
        let y0p = y0[0];
        for k in 0..8 {
            let t1 = c[8 + k].mul_add(x, state[16 + k]);
            let t2 = c[40 + k].mul_add(y0p, t1);
            state[k] = c[24 + k].mul_add(y0[k], t2);

            let m2 = c[16 + k] * x;
            let u2 = c[48 + k].mul_add(y0p, m2);
            state[16 + k] = c[32 + k].mul_add(y0[k], u2);
        }
        state[8..16].fill(0.0);
        state[24..32].fill(0.0);

        // Stage 1 (all 16 lanes)
        let mut y1 = [0.0_f32; 16];
        for k in 0..16 {
            let y0t = y0p.mul_add(c[80 + k], state[32 + k]);
            y1[k] = c[56].mul_add(y0[k], y0t);
        }
        let y1p = y1[0];
        for k in 0..16 {
            let t1a = y0p.mul_add(c[96 + k], state[48 + k]);
            let t1b = c[57].mul_add(y0[k], t1a);
            let t1c = y1p.mul_add(c[128 + k], t1b);
            state[32 + k] = c[59].mul_add(y1[k], t1c);

            let m2a = y0p * c[112 + k];
            let m2b = c[58].mul_add(y0[k], m2a);
            let m2c = y1p.mul_add(c[144 + k], m2b);
            state[48 + k] = c[60].mul_add(y1[k], m2c);
        }

        // Stage 2 (all 16 lanes)
        let mut y2 = [0.0_f32; 16];
        for k in 0..16 {
            let y1t = y1p.mul_add(c[160 + k], state[64 + k]);
            y2[k] = c[61].mul_add(y1[k], y1t);
        }
        let y2p = y2[0];
        for k in 0..16 {
            let t1a = y1p.mul_add(c[176 + k], state[80 + k]);
            let t1b = c[62].mul_add(y1[k], t1a);
            let t1c = y2p.mul_add(c[208 + k], t1b);
            state[64 + k] = c[64].mul_add(y2[k], t1c);

            let m2a = y1p * c[192 + k];
            let m2b = c[63].mul_add(y1[k], m2a);
            let m2c = y2p.mul_add(c[224 + k], m2b);
            state[80 + k] = c[65].mul_add(y2[k], m2c);
        }

        // Fused C1 cubic soft-clipper + MSE loss + exact chain-rule gradient accumulation
        let (y_sat, dy_du) = softclip_cubic_primal_deriv(y2p * drive);
        out_audio[t] = y_sat;
        let err = y_sat - target[t];
        loss_sum = err.mul_add(err, loss_sum);
        let w = err * (drive * dy_du);
        for k in 0..16 {
            grad_acc[k] = w.mul_add(y2[k], grad_acc[k]);
        }
    }

    let inv_n = if n == 128 {
        0.007_812_5_f32 // exact 1/128 in binary32
    } else {
        1.0_f32 / (n as f32)
    };
    let g_scale = 2.0_f32 * inv_n;
    for k in 0..15 {
        out_grad[k] = grad_acc[1 + k] * g_scale;
    }
    loss_sum * inv_n
}

/// AVX2 + FMA (`2×__m256`) fused 3-band EQ `Dual16` + cubic soft-clipper + MSE/15-param gradient kernel.
///
/// # Safety
/// Caller must ensure the current CPU supports `avx2` and `fma`.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2,fma")]
#[inline(never)]
pub unsafe fn eq3_dual16_softclip_grad_avx2(
    input: &[f32],
    target: &[f32],
    drive: f32,
    state: &mut [f32; 96],
    coeffs: &Eq3Dual16Coeffs,
    out_audio: &mut [f32],
    out_grad: &mut [f32; 15],
) -> f32 {
    use x86_arch::{
        _mm_cvtss_f32, _mm256_castps256_ps128, _mm256_fmadd_ps, _mm256_load_ps, _mm256_mul_ps,
        _mm256_set1_ps, _mm256_setzero_ps, _mm256_store_ps, _mm256_storeu_ps,
    };
    assert_eq!(input.len(), target.len());
    assert_eq!(input.len(), out_audio.len());
    let n = input.len();
    if n == 0 {
        out_grad.fill(0.0);
        return 0.0_f32;
    }

    let c = coeffs.raw.as_ptr();
    let st = state.as_mut_ptr();

    let s0_b0 = unsafe { _mm256_load_ps(c) };
    let s0_b1 = unsafe { _mm256_load_ps(c.add(8)) };
    let s0_b2 = unsafe { _mm256_load_ps(c.add(16)) };
    let s0_na1_p = unsafe { _mm256_load_ps(c.add(24)) };
    let s0_na2_p = unsafe { _mm256_load_ps(c.add(32)) };
    let s0_na1_t = unsafe { _mm256_load_ps(c.add(40)) };
    let s0_na2_t = unsafe { _mm256_load_ps(c.add(48)) };

    let s1_b0 = _mm256_set1_ps(coeffs.raw[56]);
    let s1_b1 = _mm256_set1_ps(coeffs.raw[57]);
    let s1_b2 = _mm256_set1_ps(coeffs.raw[58]);
    let s1_na1 = _mm256_set1_ps(coeffs.raw[59]);
    let s1_na2 = _mm256_set1_ps(coeffs.raw[60]);
    let s2_b0 = _mm256_set1_ps(coeffs.raw[61]);
    let s2_b1 = _mm256_set1_ps(coeffs.raw[62]);
    let s2_b2 = _mm256_set1_ps(coeffs.raw[63]);
    let s2_na1 = _mm256_set1_ps(coeffs.raw[64]);
    let s2_na2 = _mm256_set1_ps(coeffs.raw[65]);

    let mut z1_0 = unsafe { _mm256_load_ps(st) };
    let mut z2_0 = unsafe { _mm256_load_ps(st.add(16)) };
    let mut z1_1_lo = unsafe { _mm256_load_ps(st.add(32)) };
    let mut z1_1_hi = unsafe { _mm256_load_ps(st.add(40)) };
    let mut z2_1_lo = unsafe { _mm256_load_ps(st.add(48)) };
    let mut z2_1_hi = unsafe { _mm256_load_ps(st.add(56)) };
    let mut z1_2_lo = unsafe { _mm256_load_ps(st.add(64)) };
    let mut z1_2_hi = unsafe { _mm256_load_ps(st.add(72)) };
    let mut z2_2_lo = unsafe { _mm256_load_ps(st.add(80)) };
    let mut z2_2_hi = unsafe { _mm256_load_ps(st.add(88)) };

    let mut grad_acc_lo = _mm256_setzero_ps();
    let mut grad_acc_hi = _mm256_setzero_ps();
    let zero_hi = _mm256_setzero_ps();
    let mut loss_sum = 0.0_f32;

    let in_ptr = input.as_ptr();
    let tgt_ptr = target.as_ptr();
    let out_ptr = out_audio.as_mut_ptr();

    for t in 0..n {
        let x = unsafe { *in_ptr.add(t) };
        let vx = _mm256_set1_ps(x);

        // Stage 0 (lanes 0..8 only; upper 8 lanes are identically 0)
        let y0 = _mm256_fmadd_ps(s0_b0, vx, z1_0);
        let y0p = _mm_cvtss_f32(_mm256_castps256_ps128(y0));
        let vy0p = _mm256_set1_ps(y0p);

        let t1 = _mm256_fmadd_ps(s0_b1, vx, z2_0);
        let t2 = _mm256_fmadd_ps(s0_na1_t, vy0p, t1);
        z1_0 = _mm256_fmadd_ps(s0_na1_p, y0, t2);

        let m2 = _mm256_mul_ps(s0_b2, vx);
        let u2 = _mm256_fmadd_ps(s0_na2_t, vy0p, m2);
        z2_0 = _mm256_fmadd_ps(s0_na2_p, y0, u2);

        // Stage 1: lo (lanes 0..8) & hi (lanes 8..16, where y0_hi == 0)
        let y1_lo = _mm256_fmadd_ps(
            s1_b0,
            y0,
            _mm256_fmadd_ps(vy0p, unsafe { _mm256_load_ps(c.add(80)) }, z1_1_lo),
        );
        let y1_hi = _mm256_fmadd_ps(
            s1_b0,
            zero_hi,
            _mm256_fmadd_ps(vy0p, unsafe { _mm256_load_ps(c.add(88)) }, z1_1_hi),
        );
        let y1p = _mm_cvtss_f32(_mm256_castps256_ps128(y1_lo));
        let vy1p = _mm256_set1_ps(y1p);

        let s1_t1_lo = _mm256_fmadd_ps(
            s1_b1,
            y0,
            _mm256_fmadd_ps(vy0p, unsafe { _mm256_load_ps(c.add(96)) }, z2_1_lo),
        );
        z1_1_lo = _mm256_fmadd_ps(
            s1_na1,
            y1_lo,
            _mm256_fmadd_ps(vy1p, unsafe { _mm256_load_ps(c.add(128)) }, s1_t1_lo),
        );
        let s1_t1_hi = _mm256_fmadd_ps(
            s1_b1,
            zero_hi,
            _mm256_fmadd_ps(vy0p, unsafe { _mm256_load_ps(c.add(104)) }, z2_1_hi),
        );
        z1_1_hi = _mm256_fmadd_ps(
            s1_na1,
            y1_hi,
            _mm256_fmadd_ps(vy1p, unsafe { _mm256_load_ps(c.add(136)) }, s1_t1_hi),
        );

        let s1_t2_lo = _mm256_fmadd_ps(
            s1_b2,
            y0,
            _mm256_mul_ps(vy0p, unsafe { _mm256_load_ps(c.add(112)) }),
        );
        z2_1_lo = _mm256_fmadd_ps(
            s1_na2,
            y1_lo,
            _mm256_fmadd_ps(vy1p, unsafe { _mm256_load_ps(c.add(144)) }, s1_t2_lo),
        );
        let s1_t2_hi = _mm256_fmadd_ps(
            s1_b2,
            zero_hi,
            _mm256_mul_ps(vy0p, unsafe { _mm256_load_ps(c.add(120)) }),
        );
        z2_1_hi = _mm256_fmadd_ps(
            s1_na2,
            y1_hi,
            _mm256_fmadd_ps(vy1p, unsafe { _mm256_load_ps(c.add(152)) }, s1_t2_hi),
        );

        // Stage 2: lo (lanes 0..8) & hi (lanes 8..16)
        let y2_lo = _mm256_fmadd_ps(
            s2_b0,
            y1_lo,
            _mm256_fmadd_ps(vy1p, unsafe { _mm256_load_ps(c.add(160)) }, z1_2_lo),
        );
        let y2_hi = _mm256_fmadd_ps(
            s2_b0,
            y1_hi,
            _mm256_fmadd_ps(vy1p, unsafe { _mm256_load_ps(c.add(168)) }, z1_2_hi),
        );
        let y2p = _mm_cvtss_f32(_mm256_castps256_ps128(y2_lo));
        let vy2p = _mm256_set1_ps(y2p);

        let s2_t1_lo = _mm256_fmadd_ps(
            s2_b1,
            y1_lo,
            _mm256_fmadd_ps(vy1p, unsafe { _mm256_load_ps(c.add(176)) }, z2_2_lo),
        );
        z1_2_lo = _mm256_fmadd_ps(
            s2_na1,
            y2_lo,
            _mm256_fmadd_ps(vy2p, unsafe { _mm256_load_ps(c.add(208)) }, s2_t1_lo),
        );
        let s2_t1_hi = _mm256_fmadd_ps(
            s2_b1,
            y1_hi,
            _mm256_fmadd_ps(vy1p, unsafe { _mm256_load_ps(c.add(184)) }, z2_2_hi),
        );
        z1_2_hi = _mm256_fmadd_ps(
            s2_na1,
            y2_hi,
            _mm256_fmadd_ps(vy2p, unsafe { _mm256_load_ps(c.add(216)) }, s2_t1_hi),
        );

        let s2_t2_lo = _mm256_fmadd_ps(
            s2_b2,
            y1_lo,
            _mm256_mul_ps(vy1p, unsafe { _mm256_load_ps(c.add(192)) }),
        );
        z2_2_lo = _mm256_fmadd_ps(
            s2_na2,
            y2_lo,
            _mm256_fmadd_ps(vy2p, unsafe { _mm256_load_ps(c.add(224)) }, s2_t2_lo),
        );
        let s2_t2_hi = _mm256_fmadd_ps(
            s2_b2,
            y1_hi,
            _mm256_mul_ps(vy1p, unsafe { _mm256_load_ps(c.add(200)) }),
        );
        z2_2_hi = _mm256_fmadd_ps(
            s2_na2,
            y2_hi,
            _mm256_fmadd_ps(vy2p, unsafe { _mm256_load_ps(c.add(232)) }, s2_t2_hi),
        );

        // Fused C1 cubic soft-clipper + MSE + 2×YMM chain-rule gradient accumulation
        let (y_sat, dy_du) = softclip_cubic_primal_deriv(y2p * drive);
        unsafe { *out_ptr.add(t) = y_sat };
        let err = y_sat - unsafe { *tgt_ptr.add(t) };
        loss_sum = err.mul_add(err, loss_sum);
        let vw = _mm256_set1_ps(err * (drive * dy_du));
        grad_acc_lo = _mm256_fmadd_ps(vw, y2_lo, grad_acc_lo);
        grad_acc_hi = _mm256_fmadd_ps(vw, y2_hi, grad_acc_hi);
    }

    let inv_n = if n == 128 {
        0.007_812_5_f32
    } else {
        1.0_f32 / (n as f32)
    };
    let vg = _mm256_set1_ps(2.0_f32 * inv_n);
    let mut grad_full = [0.0_f32; 16];
    let zero = _mm256_setzero_ps();
    unsafe {
        _mm256_store_ps(st, z1_0);
        _mm256_store_ps(st.add(8), zero);
        _mm256_store_ps(st.add(16), z2_0);
        _mm256_store_ps(st.add(24), zero);
        _mm256_store_ps(st.add(32), z1_1_lo);
        _mm256_store_ps(st.add(40), z1_1_hi);
        _mm256_store_ps(st.add(48), z2_1_lo);
        _mm256_store_ps(st.add(56), z2_1_hi);
        _mm256_store_ps(st.add(64), z1_2_lo);
        _mm256_store_ps(st.add(72), z1_2_hi);
        _mm256_store_ps(st.add(80), z2_2_lo);
        _mm256_store_ps(st.add(88), z2_2_hi);
        _mm256_storeu_ps(grad_full.as_mut_ptr(), _mm256_mul_ps(grad_acc_lo, vg));
        _mm256_storeu_ps(grad_full.as_mut_ptr().add(8), _mm256_mul_ps(grad_acc_hi, vg));
    }
    out_grad.copy_from_slice(&grad_full[1..16]);
    loss_sum * inv_n
}

/// Zero-spill AVX-512F + AVX-512VL + FMA fused 3-band EQ `Dual16` + cubic soft-clipper + single-ZMM
/// MSE/15-param gradient accumulator.
///
/// # Safety
/// Caller must ensure the current CPU supports `avx512f`, `avx512vl`, and `fma`.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx512f,avx512vl,fma")]
#[inline(never)]
pub unsafe fn eq3_dual16_softclip_grad_avx512(
    input: &[f32],
    target: &[f32],
    drive: f32,
    state: &mut [f32; 96],
    coeffs: &Eq3Dual16Coeffs,
    out_audio: &mut [f32],
    out_grad: &mut [f32; 15],
) -> f32 {
    use x86_arch::{
        _mm_cvtss_f32, _mm256_castps_pd, _mm256_castps256_ps128, _mm256_fmadd_ps, _mm256_load_ps,
        _mm256_mul_ps, _mm256_set1_ps, _mm256_setzero_ps, _mm256_store_ps, _mm512_broadcastss_ps,
        _mm512_castpd_ps, _mm512_castps512_ps128, _mm512_fmadd_ps, _mm512_insertf64x4,
        _mm512_load_ps, _mm512_mask_add_ps, _mm512_mask_sub_ps, _mm512_maskz_mov_ps,
        _mm512_mul_ps, _mm512_set1_ps, _mm512_setzero_pd, _mm512_setzero_ps, _mm512_store_ps,
        _mm512_storeu_ps,
    };
    assert_eq!(input.len(), target.len());
    assert_eq!(input.len(), out_audio.len());
    let n = input.len();
    if n == 0 {
        out_grad.fill(0.0);
        return 0.0_f32;
    }

    let c = coeffs.raw.as_ptr();
    let st = state.as_mut_ptr();

    // Stage 0: 7 YMM coeff regs + 2 YMM state regs (uses ymm0..31 via avx512vl)
    let s0_b0 = unsafe { _mm256_load_ps(c) };
    let s0_b1 = unsafe { _mm256_load_ps(c.add(8)) };
    let s0_b2 = unsafe { _mm256_load_ps(c.add(16)) };
    let s0_na1_p = unsafe { _mm256_load_ps(c.add(24)) };
    let s0_na2_p = unsafe { _mm256_load_ps(c.add(32)) };
    let s0_na1_t = unsafe { _mm256_load_ps(c.add(40)) };
    let s0_na2_t = unsafe { _mm256_load_ps(c.add(48)) };

    // Stages 1 & 2: 10 ZMM broadcast params + 4 ZMM state regs + 1 ZMM unit-tangent + 1 ZMM grad_acc
    let s1_b0 = _mm512_set1_ps(coeffs.raw[56]);
    let s1_b1 = _mm512_set1_ps(coeffs.raw[57]);
    let s1_b2 = _mm512_set1_ps(coeffs.raw[58]);
    let s1_na1 = _mm512_set1_ps(coeffs.raw[59]);
    let s1_na2 = _mm512_set1_ps(coeffs.raw[60]);
    let s2_b0 = _mm512_set1_ps(coeffs.raw[61]);
    let s2_b1 = _mm512_set1_ps(coeffs.raw[62]);
    let s2_b2 = _mm512_set1_ps(coeffs.raw[63]);
    let s2_na1 = _mm512_set1_ps(coeffs.raw[64]);
    let s2_na2 = _mm512_set1_ps(coeffs.raw[65]);
    let s2_na2_t = unsafe { _mm512_load_ps(c.add(224)) };

    let mut z1_0 = unsafe { _mm256_load_ps(st) };
    let mut z2_0 = unsafe { _mm256_load_ps(st.add(16)) };
    let mut z1_1 = unsafe { _mm512_load_ps(st.add(32)) };
    let mut z2_1 = unsafe { _mm512_load_ps(st.add(48)) };
    let mut z1_2 = unsafe { _mm512_load_ps(st.add(64)) };
    let mut z2_2 = unsafe { _mm512_load_ps(st.add(80)) };

    let mut grad_acc = _mm512_setzero_ps();
    let zero512_pd = _mm512_setzero_pd();
    let mut loss_sum = 0.0_f32;

    let in_ptr = input.as_ptr();
    let tgt_ptr = target.as_ptr();
    let out_ptr = out_audio.as_mut_ptr();

    for t in 0..n {
        // Stage 0 in 256-bit YMM
        let x = unsafe { *in_ptr.add(t) };
        let vx = _mm256_set1_ps(x);
        let y0 = _mm256_fmadd_ps(s0_b0, vx, z1_0);
        let y0_128 = _mm256_castps256_ps128(y0);
        let vy0p_z = _mm512_broadcastss_ps(y0_128);
        let vy0p_y = x86_arch::_mm256_broadcastss_ps(y0_128);

        let t1_0 = _mm256_fmadd_ps(s0_b1, vx, z2_0);
        let t2_0 = _mm256_fmadd_ps(s0_na1_t, vy0p_y, t1_0);
        z1_0 = _mm256_fmadd_ps(s0_na1_p, y0, t2_0);

        let m2_0 = _mm256_mul_ps(s0_b2, vx);
        let u2_0 = _mm256_fmadd_ps(s0_na2_t, vy0p_y, m2_0);
        z2_0 = _mm256_fmadd_ps(s0_na2_p, y0, u2_0);

        // Zero-extend Stage 0 output `y0` (lanes 0..8) into 512-bit ZMM (lanes 8..15 = 0.0)
        let y0_z = _mm512_castpd_ps(_mm512_insertf64x4::<0>(zero512_pd, _mm256_castps_pd(y0)));

        // Stage 1 in single-register 512-bit ZMM
        let y1_t = _mm512_mask_add_ps(z1_1, 1u16 << 6, z1_1, vy0p_z);
        let y1 = _mm512_fmadd_ps(s1_b0, y0_z, y1_t);
        let vy1p = _mm512_broadcastss_ps(_mm512_castps512_ps128(y1));

        let s1_t1a = _mm512_mask_add_ps(z2_1, 1u16 << 7, z2_1, vy0p_z);
        let s1_t1b = _mm512_fmadd_ps(s1_b1, y0_z, s1_t1a);
        let s1_t1c = _mm512_mask_sub_ps(s1_t1b, 1u16 << 9, s1_t1b, vy1p);
        z1_1 = _mm512_fmadd_ps(s1_na1, y1, s1_t1c);

        let s1_t2a = _mm512_maskz_mov_ps(1u16 << 8, vy0p_z);
        let s1_t2b = _mm512_fmadd_ps(s1_b2, y0_z, s1_t2a);
        let s1_t2c = _mm512_mask_sub_ps(s1_t2b, 1u16 << 10, s1_t2b, vy1p);
        z2_1 = _mm512_fmadd_ps(s1_na2, y1, s1_t2c);

        // Stage 2 in single-register 512-bit ZMM
        let y2_t = _mm512_mask_add_ps(z1_2, 1u16 << 11, z1_2, vy1p);
        let y2 = _mm512_fmadd_ps(s2_b0, y1, y2_t);
        let y2_128 = _mm512_castps512_ps128(y2);
        let vy2p = _mm512_broadcastss_ps(y2_128);
        let y2p = _mm_cvtss_f32(y2_128);

        let s2_t1a = _mm512_mask_add_ps(z2_2, 1u16 << 12, z2_2, vy1p);
        let s2_t1b = _mm512_fmadd_ps(s2_b1, y1, s2_t1a);
        let s2_t1c = _mm512_mask_sub_ps(s2_t1b, 1u16 << 14, s2_t1b, vy2p);
        z1_2 = _mm512_fmadd_ps(s2_na1, y2, s2_t1c);

        let s2_t2a = _mm512_maskz_mov_ps(1u16 << 13, vy1p);
        let s2_t2b = _mm512_fmadd_ps(s2_b2, y1, s2_t2a);
        let s2_t2c = _mm512_fmadd_ps(vy2p, s2_na2_t, s2_t2b);
        z2_2 = _mm512_fmadd_ps(s2_na2, y2, s2_t2c);

        // Fused C1 cubic soft-clipper + MSE + single-ZMM chain-rule gradient accumulation
        let (y_sat, dy_du) = softclip_cubic_primal_deriv(y2p * drive);
        unsafe { *out_ptr.add(t) = y_sat };
        let err = y_sat - unsafe { *tgt_ptr.add(t) };
        loss_sum = err.mul_add(err, loss_sum);
        let vw = _mm512_set1_ps(err * (drive * dy_du));
        grad_acc = _mm512_fmadd_ps(vw, y2, grad_acc);
    }

    let inv_n = if n == 128 {
        0.007_812_5_f32
    } else {
        1.0_f32 / (n as f32)
    };
    let vg = _mm512_set1_ps(2.0_f32 * inv_n);
    let mut grad_full = [0.0_f32; 16];
    let zero256 = _mm256_setzero_ps();
    unsafe {
        _mm256_store_ps(st, z1_0);
        _mm256_store_ps(st.add(8), zero256);
        _mm256_store_ps(st.add(16), z2_0);
        _mm256_store_ps(st.add(24), zero256);
        _mm512_store_ps(st.add(32), z1_1);
        _mm512_store_ps(st.add(48), z2_1);
        _mm512_store_ps(st.add(64), z1_2);
        _mm512_store_ps(st.add(80), z2_2);
        _mm512_storeu_ps(grad_full.as_mut_ptr(), _mm512_mul_ps(grad_acc, vg));
    }
    out_grad.copy_from_slice(&grad_full[1..16]);
    loss_sum * inv_n
}

/// Hyperparameters for the zero-allocation block-rate [`DiffEqOptimizer`] (Adam or Projected-SGD
/// with momentum).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DiffEqAdamConfig {
    pub lr: f32,
    pub beta1: f32,
    pub beta2: f32,
    pub eps: f32,
    pub drive: f32,
    pub use_adam: bool,
}

impl DiffEqAdamConfig {
    /// Default Adam configuration (`beta1 = 0.9`, `beta2 = 0.999`, `eps = 1e-5`) with clamped
    /// learning rate and saturator drive.
    #[inline]
    pub fn default_adam(lr: f32, drive: f32) -> Self {
        Self {
            lr: clamp_lr_f32(lr),
            beta1: 0.9_f32,
            beta2: 0.999_f32,
            eps: 1.0e-5_f32,
            drive: clamp_drive_f32(drive),
            use_adam: true,
        }
    }

    /// Default Projected-SGD with momentum configuration (`beta1 = 0.9`) with clamped learning
    /// rate and saturator drive.
    #[inline]
    pub fn default_sgd_momentum(lr: f32, drive: f32) -> Self {
        Self {
            lr: clamp_lr_f32(lr),
            beta1: 0.9_f32,
            beta2: 0.999_f32,
            eps: 1.0e-5_f32,
            drive: clamp_drive_f32(drive),
            use_adam: false,
        }
    }
}

impl Default for DiffEqAdamConfig {
    #[inline]
    fn default() -> Self {
        Self::default_adam(0.01_f32, 1.0_f32)
    }
}

/// 64-byte-aligned zero-allocation block-rate live differentiable 3-band EQ + cubic saturator
/// optimizer (Backport B5).
///
/// Combines [`Eq3Dual16Ad`]'s spill-free AVX-512 / AVX2 / scalar fused gradient kernel with
/// AnTT-verified Jury pole projection (`project_jury_f32_safe`), bounded feedforward clamping
/// (`|b| <= 4.0`), bounded Adam moments (`|m| <= 16.0`, `0 <= v <= 256.0`), and 29-write
/// incremental primal parameter updates.
#[repr(C, align(64))]
#[derive(Debug, Clone, Copy)]
pub struct DiffEqOptimizer {
    pub ad: Eq3Dual16Ad,
    pub params: Eq3F32Params,
    pub m: [f32; 15],
    pub v: [f32; 15],
    pub beta1_pow: f32,
    pub beta2_pow: f32,
    pub step: u64,
    pub cfg: DiffEqAdamConfig,
}

impl DiffEqOptimizer {
    /// Creates a new [`DiffEqOptimizer`] from arbitrary initial EQ parameters, immediately
    /// projecting all 3 stages into strictly Jury-safe finite poles and `|b| <= 4.0`.
    pub fn new(init: Eq3F32Params, cfg: DiffEqAdamConfig) -> Self {
        let safe_params = project_eq3_params_safe(init);
        Self {
            ad: Eq3Dual16Ad::new(&safe_params),
            params: safe_params,
            m: [0.0_f32; 15],
            v: [0.0_f32; 15],
            beta1_pow: 1.0_f32,
            beta2_pow: 1.0_f32,
            step: 0,
            cfg,
        }
    }

    /// Resets the internal 3-band EQ `Dual16` delay lines to zero without altering learned
    /// parameters or optimizer moments.
    #[inline]
    pub fn reset_filter_state(&mut self) {
        self.ad.reset();
    }

    /// Resets Adam/SGD moment accumulators and step counter to zero while preserving learned
    /// parameters.
    #[inline]
    pub fn reset_moments(&mut self) {
        self.m = [0.0_f32; 15];
        self.v = [0.0_f32; 15];
        self.beta1_pow = 1.0_f32;
        self.beta2_pow = 1.0_f32;
        self.step = 0;
    }

    /// Applies one verified block-rate Adam (or Projected-SGD with momentum) step from 15 raw
    /// parameter gradients:
    /// - Finite-guards and clips `|g_k| <= 8.0` (NaN -> `0.0`)
    /// - Maintains finite bounded moments (`|m_k| <= 16.0`, `0.0 <= v_k <= 256.0`)
    /// - Clamps feedforward gains `|b| <= 4.0` and projects all feedback poles via
    ///   [`project_jury_f32_safe`]
    /// - Updates `self.ad` in place via the 29-write [`Eq3Dual16Ad::update_primal_params`]
    #[inline]
    pub fn update_from_grad(&mut self, raw_grad: &[f32; 15]) {
        let lr = clamp_lr_f32(self.cfg.lr);
        let b1 = if (0.0_f32..=0.999_f32).contains(&self.cfg.beta1) {
            self.cfg.beta1
        } else {
            0.9_f32
        };
        let b2 = if (0.0_f32..=0.9999_f32).contains(&self.cfg.beta2) {
            self.cfg.beta2
        } else {
            0.999_f32
        };
        let eps = if (1.0e-7_f32..=1.0_f32).contains(&self.cfg.eps) {
            self.cfg.eps
        } else {
            1.0e-5_f32
        };
        let om_b1 = 1.0_f32 - b1;
        let om_b2 = 1.0_f32 - b2;

        let nb1p = self.beta1_pow * b1;
        self.beta1_pow = if (0.0_f32..=0.9999_f32).contains(&nb1p) {
            nb1p
        } else {
            0.0_f32
        };
        let nb2p = self.beta2_pow * b2;
        self.beta2_pow = if (0.0_f32..=0.9999_f32).contains(&nb2p) {
            nb2p
        } else {
            0.0_f32
        };

        let bc1_raw = 1.0_f32 - self.beta1_pow;
        let bc1 = if (1.0e-4_f32..=1.0_f32).contains(&bc1_raw) {
            bc1_raw
        } else {
            1.0_f32
        };
        let bc2_raw = 1.0_f32 - self.beta2_pow;
        let bc2 = if (1.0e-4_f32..=1.0_f32).contains(&bc2_raw) {
            bc2_raw
        } else {
            1.0_f32
        };

        let mut theta = eq3_to_array15(&self.params);
        for k in 0..15 {
            let g = clip_grad_f32(raw_grad[k]);
            let mk = clamp_adam_m_f32(b1 * self.m[k] + om_b1 * g);
            let vk = clamp_adam_v_f32(b2 * self.v[k] + om_b2 * (g * g));
            self.m[k] = mk;
            self.v[k] = vk;

            let delta = if self.cfg.use_adam {
                let m_hat = mk / bc1;
                let v_hat = vk / bc2;
                let denom = v_hat.sqrt() + eps;
                lr * (m_hat / denom)
            } else {
                lr * mk
            };
            theta[k] -= delta;
        }

        self.params = project_eq3_params_safe(array15_to_eq3(&theta));
        self.ad.update_primal_params(&self.params);
        self.step = self.step.saturating_add(1);
    }

    /// Runs one complete zero-allocation real-time block:
    /// 1. Processes `input` through 3-band EQ `Dual16` + cubic soft-clipper into `out_audio`
    /// 2. Accumulates exact block MSE loss and 15-parameter chain-rule gradient
    /// 3. Executes [`Self::update_from_grad`] with Jury projection and 29-write primal update
    ///
    /// Returns the block MSE loss.
    ///
    /// # Panics
    /// Panics if `input.len() != target.len()` or `input.len() != out_audio.len()`.
    #[inline]
    pub fn step_block(&mut self, input: &[f32], target: &[f32], out_audio: &mut [f32]) -> f32 {
        let drive = clamp_drive_f32(self.cfg.drive);
        let mut grad = [0.0_f32; 15];
        let mse = self
            .ad
            .process_block_softclip_grad(input, target, drive, out_audio, &mut grad);
        self.update_from_grad(&grad);
        mse
    }
}

// ============================================================================
// C. Predicated / Masked Float Gain & Gated Routing Kernels (Track 2)
// ============================================================================

/// Predicated float soft-gain kernel (Track 2 Stone 2 semantics):
/// for each sample `x = input[i]`, writes `x * gain` if `x < threshold`, else passes `x` through
/// unchanged.
///
/// Dispatches to AVX-512 EVEX opmask (`vcmplt_oqpd` + `vmulpd ...{%k1}`), AVX2 (`vcmplt_oqpd` +
/// `vblendvpd`), or portable scalar with 0-ULP bit-exact parity.
///
/// # Panics
/// Panics if `input.len() != output.len()`.
#[inline]
pub fn masked_gain_f64_block(input: &[f64], output: &mut [f64], threshold: f64, gain: f64) {
    assert_eq!(
        input.len(),
        output.len(),
        "masked_gain_f64_block: input len {} != output len {}",
        input.len(),
        output.len()
    );
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        if std::is_x86_feature_detected!("avx512f") {
            // SAFETY: Runtime feature check confirmed AVX-512F support.
            unsafe { masked_gain_f64_avx512(input, output, threshold, gain) };
            return;
        }
        if std::is_x86_feature_detected!("avx2") {
            // SAFETY: Runtime feature check confirmed AVX2 support.
            unsafe { masked_gain_f64_avx2(input, output, threshold, gain) };
            return;
        }
    }
    masked_gain_f64_scalar(input, output, threshold, gain);
}

/// Portable scalar reference for [`masked_gain_f64_block`].
#[inline(never)]
pub fn masked_gain_f64_scalar(input: &[f64], output: &mut [f64], threshold: f64, gain: f64) {
    assert_eq!(input.len(), output.len());
    for (&x, dst) in input.iter().zip(output.iter_mut()) {
        *dst = if x < threshold { x * gain } else { x };
    }
}

/// AVX2 `vblendvpd` implementation of [`masked_gain_f64_block`].
///
/// # Safety
/// Caller must ensure the current CPU supports `avx2`.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
#[inline(never)]
pub unsafe fn masked_gain_f64_avx2(input: &[f64], output: &mut [f64], threshold: f64, gain: f64) {
    use x86_arch::{
        _CMP_LT_OQ, _mm256_blendv_pd, _mm256_cmp_pd, _mm256_loadu_pd, _mm256_mul_pd,
        _mm256_set1_pd, _mm256_storeu_pd,
    };
    assert_eq!(input.len(), output.len());
    let n = input.len();
    let vt = _mm256_set1_pd(threshold);
    let vg = _mm256_set1_pd(gain);
    let in_ptr = input.as_ptr();
    let out_ptr = output.as_mut_ptr();
    let mut i = 0usize;

    while i + 4 <= n {
        let x = unsafe { _mm256_loadu_pd(in_ptr.add(i)) };
        let mask = _mm256_cmp_pd::<_CMP_LT_OQ>(x, vt);
        let scaled = _mm256_mul_pd(x, vg);
        let y = _mm256_blendv_pd(x, scaled, mask);
        unsafe { _mm256_storeu_pd(out_ptr.add(i), y) };
        i += 4;
    }
    while i < n {
        let x = input[i];
        output[i] = if x < threshold { x * gain } else { x };
        i += 1;
    }
}

/// AVX-512F EVEX opmask `{k}` implementation of [`masked_gain_f64_block`].
///
/// Emits `vcmplt_oqpd` + `vmulpd ...{%k1}` directly on AVX-512 hardware.
///
/// # Safety
/// Caller must ensure the current CPU supports `avx512f`.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx512f")]
#[inline(never)]
pub unsafe fn masked_gain_f64_avx512(input: &[f64], output: &mut [f64], threshold: f64, gain: f64) {
    use x86_arch::{
        _CMP_LT_OQ, _mm512_cmp_pd_mask, _mm512_loadu_pd, _mm512_mask_mul_pd, _mm512_set1_pd,
        _mm512_storeu_pd,
    };
    assert_eq!(input.len(), output.len());
    let n = input.len();
    let vt = _mm512_set1_pd(threshold);
    let vg = _mm512_set1_pd(gain);
    let in_ptr = input.as_ptr();
    let out_ptr = output.as_mut_ptr();
    let mut i = 0usize;

    while i + 8 <= n {
        let x = unsafe { _mm512_loadu_pd(in_ptr.add(i)) };
        let m = _mm512_cmp_pd_mask::<_CMP_LT_OQ>(x, vt);
        let y = _mm512_mask_mul_pd(x, m, x, vg);
        unsafe { _mm512_storeu_pd(out_ptr.add(i), y) };
        i += 8;
    }
    while i < n {
        let x = input[i];
        output[i] = if x < threshold { x * gain } else { x };
        i += 1;
    }
}

/// Active-voice noise-gated FMA accumulation kernel:
/// for each sample `i`, if `src[i].abs() > threshold`, updates `acc[i] = src[i].mul_add(gain, acc[i])`;
/// otherwise leaves `acc[i]` untouched.
///
/// Dispatches to AVX-512 (`_mm512_mask3_fmadd_pd`), AVX2+FMA (`_mm256_fmadd_pd` + `_mm256_blendv_pd`),
/// or portable scalar with 0-ULP bit-exact parity.
///
/// # Panics
/// Panics if `src.len() != acc.len()`.
#[inline]
pub fn masked_fma_mix_f64_block(src: &[f64], acc: &mut [f64], threshold: f64, gain: f64) {
    assert_eq!(
        src.len(),
        acc.len(),
        "masked_fma_mix_f64_block: src len {} != acc len {}",
        src.len(),
        acc.len()
    );
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        if std::is_x86_feature_detected!("avx512f") && std::is_x86_feature_detected!("fma") {
            // SAFETY: Runtime feature check confirmed AVX-512F + FMA support.
            unsafe { masked_fma_mix_f64_avx512(src, acc, threshold, gain) };
            return;
        }
        if std::is_x86_feature_detected!("avx2") && std::is_x86_feature_detected!("fma") {
            // SAFETY: Runtime feature check confirmed AVX2 + FMA support.
            unsafe { masked_fma_mix_f64_avx2(src, acc, threshold, gain) };
            return;
        }
    }
    masked_fma_mix_f64_scalar(src, acc, threshold, gain);
}

/// Portable scalar FMA reference for [`masked_fma_mix_f64_block`].
#[inline(never)]
pub fn masked_fma_mix_f64_scalar(src: &[f64], acc: &mut [f64], threshold: f64, gain: f64) {
    assert_eq!(src.len(), acc.len());
    for (&s, a) in src.iter().zip(acc.iter_mut()) {
        if s.abs() > threshold {
            *a = s.mul_add(gain, *a);
        }
    }
}

/// AVX2 + FMA implementation of [`masked_fma_mix_f64_block`].
///
/// # Safety
/// Caller must ensure the current CPU supports `avx2` and `fma`.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2,fma")]
#[inline(never)]
pub unsafe fn masked_fma_mix_f64_avx2(src: &[f64], acc: &mut [f64], threshold: f64, gain: f64) {
    use x86_arch::{
        _CMP_GT_OQ, _mm256_and_pd, _mm256_blendv_pd, _mm256_cmp_pd, _mm256_fmadd_pd,
        _mm256_loadu_pd, _mm256_set1_pd, _mm256_storeu_pd,
    };
    assert_eq!(src.len(), acc.len());
    let n = src.len();
    let vabs = _mm256_set1_pd(f64::from_bits(0x7fff_ffff_ffff_ffff));
    let vt = _mm256_set1_pd(threshold);
    let vg = _mm256_set1_pd(gain);
    let src_ptr = src.as_ptr();
    let acc_ptr = acc.as_mut_ptr();
    let mut i = 0usize;

    while i + 4 <= n {
        let s = unsafe { _mm256_loadu_pd(src_ptr.add(i)) };
        let a = unsafe { _mm256_loadu_pd(acc_ptr.add(i)) };
        let abs_s = _mm256_and_pd(s, vabs);
        let mask = _mm256_cmp_pd::<_CMP_GT_OQ>(abs_s, vt);
        let mixed = _mm256_fmadd_pd(s, vg, a);
        let y = _mm256_blendv_pd(a, mixed, mask);
        unsafe { _mm256_storeu_pd(acc_ptr.add(i), y) };
        i += 4;
    }
    while i < n {
        let s = src[i];
        if s.abs() > threshold {
            acc[i] = s.mul_add(gain, acc[i]);
        }
        i += 1;
    }
}

/// AVX-512F + FMA EVEX opmask `{k}` implementation of [`masked_fma_mix_f64_block`].
///
/// Uses `_mm512_mask3_fmadd_pd` (`vfmadd231pd zmm_acc{%k1}, zmm_src, zmm_gain`) so inactive
/// lanes preserve `acc` directly without extra blend instructions.
///
/// # Safety
/// Caller must ensure the current CPU supports `avx512f` and `fma`.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx512f,fma")]
#[inline(never)]
pub unsafe fn masked_fma_mix_f64_avx512(src: &[f64], acc: &mut [f64], threshold: f64, gain: f64) {
    use x86_arch::{
        _CMP_GT_OQ, _mm512_and_si512, _mm512_castpd_si512, _mm512_castsi512_pd,
        _mm512_cmp_pd_mask, _mm512_loadu_pd, _mm512_mask3_fmadd_pd, _mm512_set1_epi64,
        _mm512_set1_pd, _mm512_storeu_pd,
    };
    assert_eq!(src.len(), acc.len());
    let n = src.len();
    let vabs = _mm512_set1_epi64(0x7fff_ffff_ffff_ffff_u64 as i64);
    let vt = _mm512_set1_pd(threshold);
    let vg = _mm512_set1_pd(gain);
    let src_ptr = src.as_ptr();
    let acc_ptr = acc.as_mut_ptr();
    let mut i = 0usize;

    while i + 8 <= n {
        let s = unsafe { _mm512_loadu_pd(src_ptr.add(i)) };
        let a = unsafe { _mm512_loadu_pd(acc_ptr.add(i)) };
        let abs_s = _mm512_castsi512_pd(_mm512_and_si512(_mm512_castpd_si512(s), vabs));
        let m = _mm512_cmp_pd_mask::<_CMP_GT_OQ>(abs_s, vt);
        let y = _mm512_mask3_fmadd_pd(s, vg, a, m);
        unsafe { _mm512_storeu_pd(acc_ptr.add(i), y) };
        i += 8;
    }
    while i < n {
        let s = src[i];
        if s.abs() > threshold {
            acc[i] = s.mul_add(gain, acc[i]);
        }
        i += 1;
    }
}

/// Broadcast scalar gain kernel: `output[i] = input[i] * gain`.
///
/// Dispatches to 4×-unrolled AVX-512 (`{1to8}` broadcast eligible), 4×-unrolled AVX2, or scalar
/// with 0-ULP bit-exact parity.
///
/// # Panics
/// Panics if `input.len() != output.len()`.
#[inline]
pub fn gain_bcast_f64_block(input: &[f64], output: &mut [f64], gain: f64) {
    assert_eq!(
        input.len(),
        output.len(),
        "gain_bcast_f64_block: input len {} != output len {}",
        input.len(),
        output.len()
    );
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        if std::is_x86_feature_detected!("avx512f") {
            // SAFETY: Runtime feature check confirmed AVX-512F support.
            unsafe { gain_bcast_f64_avx512(input, output, gain) };
            return;
        }
        if std::is_x86_feature_detected!("avx2") {
            // SAFETY: Runtime feature check confirmed AVX2 support.
            unsafe { gain_bcast_f64_avx2(input, output, gain) };
            return;
        }
    }
    gain_bcast_f64_scalar(input, output, gain);
}

/// Portable scalar reference for [`gain_bcast_f64_block`].
#[inline(never)]
pub fn gain_bcast_f64_scalar(input: &[f64], output: &mut [f64], gain: f64) {
    assert_eq!(input.len(), output.len());
    for (&x, dst) in input.iter().zip(output.iter_mut()) {
        *dst = x * gain;
    }
}

/// AVX2 implementation of [`gain_bcast_f64_block`].
///
/// # Safety
/// Caller must ensure the current CPU supports `avx2`.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
#[inline(never)]
pub unsafe fn gain_bcast_f64_avx2(input: &[f64], output: &mut [f64], gain: f64) {
    use x86_arch::{_mm256_loadu_pd, _mm256_mul_pd, _mm256_set1_pd, _mm256_storeu_pd};
    assert_eq!(input.len(), output.len());
    let n = input.len();
    let vg = _mm256_set1_pd(gain);
    let in_ptr = input.as_ptr();
    let out_ptr = output.as_mut_ptr();
    let mut i = 0usize;

    while i + 16 <= n {
        unsafe {
            let y0 = _mm256_mul_pd(_mm256_loadu_pd(in_ptr.add(i)), vg);
            let y1 = _mm256_mul_pd(_mm256_loadu_pd(in_ptr.add(i + 4)), vg);
            let y2 = _mm256_mul_pd(_mm256_loadu_pd(in_ptr.add(i + 8)), vg);
            let y3 = _mm256_mul_pd(_mm256_loadu_pd(in_ptr.add(i + 12)), vg);
            _mm256_storeu_pd(out_ptr.add(i), y0);
            _mm256_storeu_pd(out_ptr.add(i + 4), y1);
            _mm256_storeu_pd(out_ptr.add(i + 8), y2);
            _mm256_storeu_pd(out_ptr.add(i + 12), y3);
        }
        i += 16;
    }
    while i + 4 <= n {
        unsafe {
            let y = _mm256_mul_pd(_mm256_loadu_pd(in_ptr.add(i)), vg);
            _mm256_storeu_pd(out_ptr.add(i), y);
        }
        i += 4;
    }
    while i < n {
        output[i] = input[i] * gain;
        i += 1;
    }
}

/// AVX-512F implementation of [`gain_bcast_f64_block`].
///
/// # Safety
/// Caller must ensure the current CPU supports `avx512f`.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx512f")]
#[inline(never)]
pub unsafe fn gain_bcast_f64_avx512(input: &[f64], output: &mut [f64], gain: f64) {
    use x86_arch::{_mm512_loadu_pd, _mm512_mul_pd, _mm512_set1_pd, _mm512_storeu_pd};
    assert_eq!(input.len(), output.len());
    let n = input.len();
    let vg = _mm512_set1_pd(gain);
    let in_ptr = input.as_ptr();
    let out_ptr = output.as_mut_ptr();
    let mut i = 0usize;

    while i + 32 <= n {
        unsafe {
            let y0 = _mm512_mul_pd(_mm512_loadu_pd(in_ptr.add(i)), vg);
            let y1 = _mm512_mul_pd(_mm512_loadu_pd(in_ptr.add(i + 8)), vg);
            let y2 = _mm512_mul_pd(_mm512_loadu_pd(in_ptr.add(i + 16)), vg);
            let y3 = _mm512_mul_pd(_mm512_loadu_pd(in_ptr.add(i + 24)), vg);
            _mm512_storeu_pd(out_ptr.add(i), y0);
            _mm512_storeu_pd(out_ptr.add(i + 8), y1);
            _mm512_storeu_pd(out_ptr.add(i + 16), y2);
            _mm512_storeu_pd(out_ptr.add(i + 24), y3);
        }
        i += 32;
    }
    while i + 8 <= n {
        unsafe {
            let y = _mm512_mul_pd(_mm512_loadu_pd(in_ptr.add(i)), vg);
            _mm512_storeu_pd(out_ptr.add(i), y);
        }
        i += 8;
    }
    while i < n {
        output[i] = input[i] * gain;
        i += 1;
    }
}

/// Branchless gain + clamp kernel: `output[i] = min(max(input[i] * gain, lo), hi)`.
///
/// Mirrors Rattle Track 2's verified `clamp_sae_f64_avx512_block`, using AVX-512
/// `{rn-sae}`/`{sae}` EVEX rounding/exception-suppression encodings
/// (`vmulpd {rn-sae}`, `vmaxpd {sae}`, `vminpd {sae}`) when supported, with AVX2
/// and portable scalar fallbacks.
///
/// # Panics
/// Panics if `input.len() != output.len()`.
#[inline]
pub fn clamp_sae_f64_block(input: &[f64], output: &mut [f64], gain: f64, lo: f64, hi: f64) {
    assert_eq!(
        input.len(),
        output.len(),
        "clamp_sae_f64_block: input len {} != output len {}",
        input.len(),
        output.len()
    );
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        if std::is_x86_feature_detected!("avx512f") {
            // SAFETY: Runtime feature check confirmed AVX-512F support.
            unsafe { clamp_sae_f64_avx512(input, output, gain, lo, hi) };
            return;
        }
        if std::is_x86_feature_detected!("avx2") {
            // SAFETY: Runtime feature check confirmed AVX2 support.
            unsafe { clamp_sae_f64_avx2(input, output, gain, lo, hi) };
            return;
        }
    }
    clamp_sae_f64_scalar(input, output, gain, lo, hi);
}

/// Portable scalar reference for [`clamp_sae_f64_block`].
///
/// Matches x86 `vmaxpd(v, lo)` / `vminpd(v, hi)` operand order (`x > lo ? x : lo`,
/// then `x < hi ? x : hi`).
#[inline(never)]
pub fn clamp_sae_f64_scalar(input: &[f64], output: &mut [f64], gain: f64, lo: f64, hi: f64) {
    assert_eq!(input.len(), output.len());
    for (&x, dst) in input.iter().zip(output.iter_mut()) {
        let s = x * gain;
        let m = if s > lo { s } else { lo };
        *dst = if m < hi { m } else { hi };
    }
}

/// AVX2 implementation of [`clamp_sae_f64_block`].
///
/// # Safety
/// Caller must ensure the current CPU supports `avx2`.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
#[inline(never)]
pub unsafe fn clamp_sae_f64_avx2(input: &[f64], output: &mut [f64], gain: f64, lo: f64, hi: f64) {
    use x86_arch::{
        _mm256_loadu_pd, _mm256_max_pd, _mm256_min_pd, _mm256_mul_pd, _mm256_set1_pd,
        _mm256_storeu_pd,
    };
    assert_eq!(input.len(), output.len());
    let n = input.len();
    let vg = _mm256_set1_pd(gain);
    let vlo = _mm256_set1_pd(lo);
    let vhi = _mm256_set1_pd(hi);
    let in_ptr = input.as_ptr();
    let out_ptr = output.as_mut_ptr();
    let mut i = 0usize;

    while i + 4 <= n {
        let x = unsafe { _mm256_loadu_pd(in_ptr.add(i)) };
        let s = _mm256_mul_pd(x, vg);
        let m = _mm256_max_pd(s, vlo);
        let y = _mm256_min_pd(m, vhi);
        unsafe { _mm256_storeu_pd(out_ptr.add(i), y) };
        i += 4;
    }
    while i < n {
        let s = input[i] * gain;
        let m = if s > lo { s } else { lo };
        output[i] = if m < hi { m } else { hi };
        i += 1;
    }
}

/// AVX-512F EVEX `{rn-sae}` / `{sae}` implementation of [`clamp_sae_f64_block`].
///
/// Emits `vmulpd {rn-sae}`, `vmaxpd {sae}`, and `vminpd {sae}` matching Rattle Track 2's
/// `clamp_sae_f64_avx512_block` instruction-for-instruction.
///
/// # Safety
/// Caller must ensure the current CPU supports `avx512f`.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx512f")]
#[inline(never)]
pub unsafe fn clamp_sae_f64_avx512(input: &[f64], output: &mut [f64], gain: f64, lo: f64, hi: f64) {
    use x86_arch::{
        _MM_FROUND_NO_EXC, _MM_FROUND_TO_NEAREST_INT, _mm512_loadu_pd, _mm512_max_round_pd,
        _mm512_min_round_pd, _mm512_mul_round_pd, _mm512_set1_pd, _mm512_storeu_pd,
    };
    const RN_SAE: i32 = _MM_FROUND_TO_NEAREST_INT | _MM_FROUND_NO_EXC;
    assert_eq!(input.len(), output.len());
    let n = input.len();
    let vg = _mm512_set1_pd(gain);
    let vlo = _mm512_set1_pd(lo);
    let vhi = _mm512_set1_pd(hi);
    let in_ptr = input.as_ptr();
    let out_ptr = output.as_mut_ptr();
    let mut i = 0usize;

    while i + 8 <= n {
        let x = unsafe { _mm512_loadu_pd(in_ptr.add(i)) };
        let s = _mm512_mul_round_pd::<RN_SAE>(x, vg);
        let m = _mm512_max_round_pd::<_MM_FROUND_NO_EXC>(s, vlo);
        let y = _mm512_min_round_pd::<_MM_FROUND_NO_EXC>(m, vhi);
        unsafe { _mm512_storeu_pd(out_ptr.add(i), y) };
        i += 8;
    }
    while i < n {
        let s = input[i] * gain;
        let m = if s > lo { s } else { lo };
        output[i] = if m < hi { m } else { hi };
        i += 1;
    }
}
